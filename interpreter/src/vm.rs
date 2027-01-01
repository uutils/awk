// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! The cornucopia of `inline` attrs is on purpose. I have measured it to 2x
//! performance quite easily. If we switch to a direct, tail-call dispatch,
//! which we should at least _try_[^ref], reassess it during the refactoring.
//!
//! [^ref]: <https://lordgoati.us/blog/tail-call/>

#![allow(clippy::inline_always)]

pub mod io;
mod printf;
mod regex;
pub(crate) mod subst;
mod symbols;
#[cfg(test)]
mod tests;
pub mod types;

use std::{
    collections::HashSet, io::Result as IoResult, mem::MaybeUninit, ops::Range, rc::Rc,
    vec::Vec as StdVec,
};

use bumpalo::{Bump, collections::Vec};
use minrx::RegexError;
use parser::{
    AriadneSpan, Command, FileCache, Identifier, MetaId, MetadataStore, Redirection, Span,
    StaticInterner, Variable,
};
pub use printf::FormatError;
use rc_vec::RcVec;
use smallvec::SmallVec;
pub(crate) use symbols::Record;
pub use symbols::SymbolTable;
use thunderdome::Arena as Thunderdome;

use crate::{
    AssignError, InterpreterError, InterpreterWarning,
    builtins::{call_builtin, substitute_value},
    io::IoTable,
    ir::{
        Arg, ArgTy, BuiltInVar, Instruction, IxWidth, Label, PlaceTy, Reg, RegWidth, UserNonLocal,
        lower::{Bytecode, CodeGen},
    },
    vm::{
        io::{IoRequest, StreamId},
        regex::RegexCache,
        types::{AwkRegex, Value},
    },
};

pub type Result<T, E = InterpreterError> = std::result::Result<T, E>;

/// Different settings for the behavior of the VM, depending on the
/// compatibility mode. It is likely we're missing some things, since gawk
/// does make some amount of distinction between "compatibility" and "POSIX
/// compatibility".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecMode {
    Uu,
    Gnu,
    Posix,
}

/// An instance of the AWK virtual machine. This is supposed to live for the
/// whole duration of the program, and is externally driven. That is, the VM
/// is agnostic to the current state of the program (current rules, if they are
/// special, etc.). This makes our codebase incredible maintainable and
/// flexible, as it creates a very composable environment where all the trickery
/// is conveniently hidden away from our runtime.
///
/// Furthermore, this is designed to be fully reentrant and sans-io, so it is
/// trivial to build a solid concurrency model on top and support different
/// kinds of I/O models. However, this does introduce the challenge that I/O
/// signals or other requests to the driver must be atomic with respect to the
/// triggering instruction, so instructions that need multiple I/O operations
/// must pass them batched (akin to what `io_uring` offers).
///
/// Note that the VM owns the global state; that is, code generation must
/// take into account that variables can change across I/O boundaries with
/// side-effects, and user code must be aware that globals can suffer from
/// spooky action at a distance in concurrent code.
///
/// Do also note that the VM owns the concurrent tasks bookkeeping for pure
/// convenience. Earlier revisions, to my delight, made this fully external,
/// but passing around 100-bytes-long structs that then are moved to the heap
/// is not really the path to fast context switches, so we own the task arena
/// here and give the driver [`u64`]-sized [`TaskId`] handles.
pub struct Interpreter<'a> {
    global_reg_hwm: RegWidth,
    pub(crate) vm: VmState<'a>,
    tasks: Thunderdome<Task<'a>>,
}

/// Settings that affect how text is matched and split.
#[derive(Clone, Copy, Debug)]
pub struct VmSettings {
    pub mode: ExecMode,
    // TODO: IGNORECASE also applies to string comparisons and `index`.
    pub icase: bool,
}

/// Shared VM state accessed inside [`Interpreter::eval_loop`]. Grouped into a
/// single struct so [`Ctx`] only needs two pointers (`&mut Task` and
/// `&mut VmState`), keeping single-base-pointer addressing and low register
/// pressure in the dispatch loop.
pub(crate) struct VmState<'a> {
    pub(crate) symbols: SymbolTable<'a>,
    pub(crate) record: Record,
    pub(crate) regexes: RegexCache,
    /// Spare buffer for a new `$0`.
    pub(crate) subst_buf: StdVec<u8>,
    /// Regex for the current `RS`, if it was needed; reset when `RS` is assigned.
    rs_regex: Option<Rc<AwkRegex>>,
    /// Invalid `OFMT` values already warned about.
    bad_ofmts: HashSet<Box<[u8]>>,
    consts: Consts<'a>,
    pub(crate) io: IoTable,
    pub(crate) settings: VmSettings,
    metadata: MetadataStore<AriadneSpan>,
}

#[derive(Debug)]
enum TaskState<'a> {
    /// Driver-owned task ([`Interpreter::spawn`]); cannot be passed to `join()`.
    Root,
    /// User-spawned `@concurrent` task currently executing with no joiner.
    Running,
    /// User-spawned task whose handle was discarded, so it cannot be joined.
    Detached,
    /// User-spawned task currently executing with a waiter parked in `join()`.
    Awaited(TaskId),
    /// Finished user-spawned task holding its return value until joined.
    Done(Value<'a>),
}

impl TaskState<'_> {
    const fn is_live(&self) -> bool {
        matches!(self, Self::Running | Self::Detached | Self::Awaited(_))
    }
}

/// An independent flow of execution. These are created by the VM's
/// [`Interpreter::spawn`] & [`Interpreter::spawn_fun`].
#[derive(Debug)]
struct Task<'a> {
    frames: StdVec<CallFrame>,
    program_counter: IxWidth,
    code_end: IxWidth,
    registers: Registers<'a>,
    reg_offset: IxWidth,
    pending: Option<Pending>,
    state: TaskState<'a>,
}

/// A cheap handle to a task. Internally, this is a [`thunderdome::Index`],
/// a [`u64`]-sized index into the generational arena. This is the only way the
/// driver has to speak of tasks, since they are owned by the [`Interpreter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct TaskId(thunderdome::Index);

impl TaskId {
    /// Points a root task at a new chunk of code, keeping its allocations.
    /// This is what a driver that runs the same rules for every record should
    /// use rather than spawning a new task each time. Gives back a write error
    /// the task would have observed.
    #[inline]
    pub fn recycle(&mut self, intrp: &mut Interpreter, code: CodeRange) -> IoResult<()> {
        let n_regs = IxWidth::from(intrp.global_reg_hwm) + 1;
        let task = &mut intrp.tasks[self.0];
        let pending = task.pending.take();
        task.program_counter = code.0.start;
        task.code_end = code.0.end;
        task.state = TaskState::Root;
        task.registers.clear();
        task.registers.reserve(n_regs);
        task.unwind();
        match pending {
            Some(Pending::Write(_)) => {
                let task = intrp.tasks.remove(self.0).unwrap();
                *self = Self(intrp.tasks.insert(task));
            }
            Some(Pending::Read(stream)) => intrp.vm.io.clear_read_waiter(stream, *self),
            Some(Pending::Join { target, .. }) => intrp.tasks[target.0].state = TaskState::Running,
            Some(Pending::WriteErr(err)) => return Err(err),
            None => {}
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) enum Pending {
    Write(StreamId),
    WriteErr(std::io::Error),
    Read(StreamId),
    Join { target: TaskId, dest: Reg },
}

impl Task<'_> {
    #[inline]
    fn unwind(&mut self) {
        self.reg_offset = 0;
        self.frames.clear();
    }
}

/// Disjoint borrow view of the active task and shared VM state used inside
/// [`Interpreter::eval_loop`] so `self.tasks` is not borrowed on hot paths.
pub(crate) struct Ctx<'vm, 'a> {
    ctx: &'vm mut Task<'a>,
    pub(crate) vm: &'vm mut VmState<'a>,
}

/// We use a virtual stack because this way we never overflow the stack,
/// reentrancy is super easy, and our AWK debugger doesn't depend on UB or
/// inline assembly to pop the stack. Each call frame stores the previous VM
/// state, and the return address and value register destination.
#[derive(Debug)]
pub struct CallFrame {
    ret_addr: IxWidth,
    ret_dest: Reg,
    prev_code_end: IxWidth,
    prev_reg_offset: IxWidth,
}

/// The VM follows a sans-io model and copies Rust's async model; this means
/// that it is externally driven by a driver that polls it and all I/O is
/// modeled in an API between them. [`Signal`] represents each time a task
/// halts and asks its driver/harness to do something. This is for a variety of
/// reasons, but most importantly, maintainability and stateless reentrancy.
/// This means it is trivially usable in different contexts and OSes with varied
/// I/O APIs, and concurrency is essentially given for free.
#[derive(Debug)]
pub enum Signal {
    /// The task is parked awaiting an [`Interpreter::complete_read`] or
    /// [`Interpreter::complete_write`] before polling again.
    Suspend(IoRequest),
    /// The task finished with [`CtrlSig`], optionally waking a joiner whose
    /// `join()` on this task was resolved eagerly.
    Terminal(CtrlSig, Option<TaskId>),
    /// The user has spawned a new concurrent task, with the given [`TaskId`].
    /// The driver _should_ give it an execution turn to avoid starvation.
    Spawn(TaskId),
    /// The task is either waiting for a read in flight, which is woken by
    /// [`Interpreter::complete_read`], or pending on another task, indirectly
    /// woken by [`Self::Terminal`] with a `Some(waiter)`.
    Wait,
    /// The task has forfeited its execution turn. The driver may park another
    /// one, or keep polling this if there are no other ready tasks.
    Yield,
    /// The task did something suspicious. The driver should report it, and keep
    /// polling the task.
    Warn(Box<InterpreterWarning>),
}

/// These are the different signals emitted by the VM that cause a control flow
/// change. These must handled diffently according to the type of rule and other
/// considerations, so it is convenient to design the driver with different
/// states and event loops. Do note that any task may emit any of these.
#[derive(Debug, PartialEq, Eq)]
pub enum CtrlSig {
    /// The task has completed its execution. A root task has specific driver
    /// implications; a spawned one is completed and may be joined or dropped.
    End,
    /// Next record; the root task must be reset to the start of the rules by
    /// the driver. If this is a spawned task, it is immediately completed.
    Next,
    /// Next file; the root task must be reset to the start of the rules by
    /// the driver. If this is a spawned task, it is immediately completed.
    /// This is also emitted by [`Instruction::ReadRecord`] internally.
    NextFile,
    /// `None` for an `exit` without a status.
    Exit(Option<i32>),
}

/// Register array, allocating based on statically-analyzed space on-demand.
#[derive(Debug)]
pub struct Registers<'a>(StdVec<Value<'a>>);

/// This is the information the VM needs to know ahead-of-time before executing
/// a call into a user function. Notably, its arity, how many registers to
/// reserve and its bytecode slice.
#[derive(Clone, Debug)]
pub struct Function {
    pub arity: RegWidth,
    pub hwm_regs: RegWidth,
    pub code: CodeRange,
}

#[derive(Debug)]
pub struct Consts<'a>(pub(crate) Vec<'a, Value<'a>>);

/// A valid slice of bytecode into an instruction buffer. We should probably
/// lifetime-brand it in the future so we can safely avoid checks.
#[derive(Debug, Clone, Default)]
pub struct CodeRange(pub(crate) Range<IxWidth>);

/// Newtype of `(Arg, PlaceTy)`.
#[derive(Clone, Copy)]
struct Place {
    arg: Arg,
    ty: PlaceTy,
}

impl<'a> Interpreter<'a> {
    pub fn new(mode: ExecMode, code: CodeGen<'a>, metadata: MetadataStore<AriadneSpan>) -> Self {
        Self {
            global_reg_hwm: code.regs.hwm,
            vm: VmState {
                symbols: code.symbols,
                record: Record::new(),
                regexes: RegexCache::default(),
                subst_buf: StdVec::new(),
                rs_regex: None,
                bad_ofmts: HashSet::new(),
                consts: code.consts,
                io: IoTable::new(),
                settings: VmSettings { mode, icase: false },
                metadata,
            },
            tasks: Thunderdome::new(),
        }
    }

    /// Sets `ARGC` and `ARGV` before the program runs. `ARGV[0]` is the program name.
    pub fn set_argv<I, S>(&mut self, args: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<[u8]>,
    {
        self.vm.symbols.set_argc_argv(args);
    }

    /// Reads and triggers side-effects of built-in variables on read.
    ///
    /// Splitting the record to count its fields fails if `FS` or `FPAT` is
    /// not a valid regex.
    pub fn sync_nf_read(&mut self) -> std::result::Result<Value<'a>, RegexError> {
        self.vm.sync_nf_read()
    }

    /// Assigns `value` to `var` as `-v var=value` does, before any rule runs.
    /// The value is a numeric string if it looks like a number, and a built-in
    /// variable gets the same side effects as when the program assigns it.
    /// Gives back a warning to report, if any.
    pub fn assign_variable(
        &mut self,
        var: Variable,
        value: &[u8],
    ) -> Result<Option<Box<InterpreterWarning>>, AssignError> {
        let val = Value::new_input_string(value.into());
        match BuiltInVar::try_from(&var) {
            Ok(sys) if !sys.is_always_scalar() => Err(AssignError::Array(sys.to_string())),
            Ok(sys) => {
                // Only an invalid value fails here, and the error says so
                // without pointing into the program.
                let span = AriadneSpan(FileCache::Cli(0), Span::default());
                self.vm
                    .sync_btin_write(sys, val, span)
                    .map_err(AssignError::Invalid)
            }
            Err(ident) if self.vm.symbols.is_user_fun(ident) => Err(AssignError::Function(
                StaticInterner::resolve_ident(ident.literal, str::to_string),
            )),
            Err(ident) => {
                let var = self.vm.symbols.register_user_var(ident);
                *self.vm.symbols.user_mut(var) = val;
                Ok(None)
            }
        }
    }
}

impl<'a> Consts<'a> {
    pub fn new_in(arena: &'a Bump) -> Self {
        Self(Vec::new_in(arena))
    }
}

impl<'a> Interpreter<'a> {
    /// Allocates a new task that can execute code independently. This is not
    /// necessary to call if a finished task can be [`TaskId::recycle`]d.
    pub fn spawn(&mut self, code: CodeRange) -> TaskId {
        let n_regs = self.global_reg_hwm as usize + 1;
        let task = Task {
            frames: StdVec::new(),
            program_counter: code.0.start,
            code_end: code.0.end,
            registers: Registers(vec![Value::new_untyped(); n_regs]),
            reg_offset: 0,
            pending: None,
            state: TaskState::Root,
        };
        TaskId(self.tasks.insert(task))
    }

    /// Whether there are live tasks, excluding the main one.
    pub fn has_live_tasks(&self) -> bool {
        self.tasks.iter().any(|(_, task)| task.state.is_live())
    }

    /// Whether there is a suspended live task waiting on I/O, including the
    /// main task.
    pub fn has_pending_io(&self) -> bool {
        self.tasks
            .iter()
            .any(|(_, task)| matches!(task.pending, Some(Pending::Write(_) | Pending::Read(_))))
    }

    /// Kills all live tasks, and clears their reading stream's waiter. Gives
    /// back a write error they would have observed.
    pub fn abort_live_tasks(&mut self) -> IoResult<()> {
        let mut res = Ok(());
        self.tasks.retain(|idx, task| {
            let live = task.state.is_live();
            if live {
                match task.pending.take() {
                    Some(Pending::Read(stream)) => {
                        self.vm.io.clear_read_waiter(stream, TaskId(idx));
                    }
                    Some(Pending::WriteErr(e)) if res.is_ok() => res = Err(e),
                    _ => {}
                }
            }
            !live
        });
        res
    }

    /// Creates a valid [`Task`] from a user routine.
    fn build_fun_task(
        caller: &Task<'a>,
        code: CodeRange,
        args: Range<Reg>,
        hwm_regs: u8,
        state: TaskState<'a>,
    ) -> Task<'a> {
        let args = caller.registers.get_range(args, caller.reg_offset);
        let n_regs = hwm_regs as usize + 1;
        Task {
            frames: StdVec::new(),
            program_counter: code.0.start,
            code_end: code.0.end,
            registers: Registers({
                // TODO(Alonely0): revisit after I land an optimized value repr.
                let mut regs = StdVec::with_capacity(n_regs);
                regs.extend_from_slice(args);
                regs.resize(n_regs, Value::new_untyped());
                regs
            }),
            reg_offset: 0,
            pending: None,
            state,
        }
    }

    /// This is the entry point the VM offers to the runtime for execution. It
    /// advances `task` until it finishes or suspends. The `complete_*` methods
    /// for the last [`IoRequest`] must be called first if applicable; it's how
    /// we store I/O completion results for later handling by the task's logic.
    /// These are push-based completions (this is mostly to simplify checks on
    /// the driver's side, and let it immediately apply completions even if the
    /// task isn't immediately resumed).
    ///
    /// # Panics
    ///
    /// If `task` is invalid, completed (zombie), already removed, or parked
    /// on some pending completion.
    pub fn poll(&mut self, task: TaskId, bc: &Bytecode) -> Result<Signal> {
        assert!(
            !matches!(self.tasks[task.0].state, TaskState::Done(_)),
            "cannot poll a finished task",
        );
        let res = self
            .complete_pending(task, &bc.metadata)
            .and_then(|()| self.eval_loop(task, &bc.code, &bc.metadata));
        if res.is_err() {
            self.finish_task(task, Value::new_unassigned());
        }
        res
    }

    #[inline]
    fn finish(&mut self, task: TaskId, ctrl: CtrlSig, val: Value<'a>) -> Signal {
        Signal::Terminal(ctrl, self.finish_task(task, val))
    }

    /// Finalizes `task` after termination, delivering `val` straight into any
    /// parked joiner's destination register and removing awaited tasks
    /// immediately.
    fn finish_task(&mut self, task: TaskId, val: Value<'a>) -> Option<TaskId> {
        let ctx = &mut self.tasks[task.0];
        match ctx.state {
            TaskState::Root => {
                ctx.pending = None;
                ctx.unwind();
                val.discard();
                None
            }
            TaskState::Running => {
                ctx.frames = StdVec::new();
                ctx.registers = Registers(StdVec::new());
                ctx.pending = None;
                ctx.state = TaskState::Done(val);
                None
            }
            TaskState::Detached => {
                self.tasks.remove(task.0);
                None
            }
            TaskState::Awaited(waiter) => {
                self.tasks.remove(task.0);
                let w = &mut self.tasks[waiter.0];
                let Some(Pending::Join { dest, .. }) = w.pending.take() else {
                    unreachable!("awaited task's waiter must be parked on join");
                };
                w.registers.write(dest, w.reg_offset, val);
                w.program_counter += 1;
                Some(waiter)
            }
            TaskState::Done(_) => unreachable!(),
        }
    }

    fn complete_pending(&mut self, task: TaskId, metadata: &[Option<MetaId>]) -> Result<()> {
        let ctx = &mut self.tasks[task.0];
        match ctx.pending.take() {
            None => Ok(()),
            Some(Pending::WriteErr(e)) => {
                let pc = ctx.program_counter;
                Err(InterpreterError::Io(self.vm.span_opt_at(pc, metadata), e))
            }
            Some(Pending::Write(_)) => {
                panic!("a task waiting on a write cannot be polled before it completes")
            }
            Some(Pending::Read(_)) => {
                panic!("a task waiting on a read cannot be polled before its stream completes")
            }
            Some(Pending::Join { .. }) => {
                panic!("a task waiting on join cannot be polled before its target finishes")
            }
        }
    }

    /// Sets FS before any rule runs, as `-F` does.
    pub fn set_field_separator(&mut self, fs: &[u8]) {
        let val = Value::new_string(fs.into());
        self.vm.record.enable_fs_splitting(
            &val,
            &self.vm.symbols.rs,
            &mut self.vm.regexes,
            self.vm.settings.mode,
        );
        *self.vm.symbols.get_btin_mut(BuiltInVar::Fs) = val;
    }

    /// This giant function executes instructions. Right now it handles
    /// instruction fetch and decode; operator fetch and decode; and includes
    /// all instruction handlers. We really want to move this to computed goto
    /// by using tail-calls into a handler table, but the feature is yet to be
    /// finished.
    fn eval_loop(
        &mut self,
        current: TaskId,
        bytecode: &[Instruction],
        metadata: &[Option<MetaId>],
    ) -> Result<Signal> {
        let mut ctx = Ctx { ctx: &mut self.tasks[current.0], vm: &mut self.vm };
        while let Some(&instr) = bytecode.get(ctx.ctx.program_counter as usize)
            && ctx.ctx.program_counter < ctx.ctx.code_end
        {
            match instr {
                Instruction::LoadF { dest, arg, ty } => {
                    ctx.load_field(dest, arg, ty, metadata, Record::get_val)?;
                }
                Instruction::TouchF { dest, arg, ty } => {
                    ctx.load_field(dest, arg, ty, metadata, Record::touch_field)?;
                }
                Instruction::Negation { dest, arg, ty } => {
                    let val = ctx.get_val(arg, ty, metadata, Value::to_bool)?;
                    ctx.write_reg(dest, !val);
                }
                Instruction::ToInt { dest, arg, ty } => {
                    let val = ctx.get_val(arg, ty, metadata, Value::to_num)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Negative { dest, arg, ty } => {
                    let val = ctx.get_val(arg, ty, metadata, Value::to_num)?;
                    ctx.write_reg(dest, -val);
                }
                Instruction::IncrementPost { dest, arg, ty }
                | Instruction::IncrementPre { dest, arg, ty }
                | Instruction::DecrementPost { dest, arg, ty }
                | Instruction::DecrementPre { dest, arg, ty } => {
                    let step = match instr {
                        Instruction::IncrementPost { .. } | Instruction::IncrementPre { .. } => 1.,
                        _ => -1.,
                    };
                    let is_post = matches!(
                        instr,
                        Instruction::IncrementPost { .. } | Instruction::DecrementPost { .. }
                    );

                    let (new_val, observed) = ctx.get_val(arg, *ty, metadata, |old_val| {
                        let old = old_val.to_num();
                        let new = step + old;
                        (Value::new_num(new), if is_post { 0. + old } else { new })
                    })?;
                    let warning = Place::new(arg, ty).write(&mut ctx, new_val, metadata)?;
                    ctx.write_reg(dest, observed);
                    if let Some(warning) = warning {
                        return Ok(ctx.warn(warning));
                    }
                }
                Instruction::CopyS { dest, arg, ty } => {
                    let val = ctx.get_val(arg, ty, metadata, Value::clone)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::CopyA { dest, arg, ty } => {
                    let place = Place::new(arg, ty);
                    let val = ctx.get_array(place, metadata, |arr| Some(arr.clone()))?;
                    ctx.write_reg(dest, val);
                }
                Instruction::CopyP { dest, arg, ty } => {
                    let val = arg
                        .get_pure(ty, &mut ctx, &mut MaybeUninit::uninit())
                        .cloned()
                        .map_err(|e| ctx.read_error(e, metadata))?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Eq { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs == rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::NEq { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs != rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Gt { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs > rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Lt { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs < rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::LtE { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs <= rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::GtE { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs >= rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Matches { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.match_regex(lhs, tyl, rhs, tyr, metadata)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::MatchesNot { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.match_regex(lhs, tyl, rhs, tyr, metadata)?;
                    ctx.write_reg(dest, !val);
                }
                Instruction::Add { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs + rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Subtract { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs - rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Multiply { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs * rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Divide { dest, lhs, rhs, tyl, tyr } => {
                    let Some(val) =
                        ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs / rhs)?
                    else {
                        return Err(InterpreterError::DivByZeroAttempted(
                            ctx.get_span(metadata),
                            ctx.get_val(lhs, tyl, metadata, Value::to_string)?,
                        ));
                    };

                    ctx.write_reg(dest, val);
                }
                Instruction::Raise { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs ^ rhs)?;
                    ctx.write_reg(dest, val);
                }
                Instruction::Modulo { dest, lhs, rhs, tyl, tyr } => {
                    let Some(val) =
                        ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs % rhs)?
                    else {
                        return Err(InterpreterError::DivByZeroAttempted(
                            ctx.get_span(metadata),
                            ctx.get_val(lhs, tyl, metadata, Value::to_string)?,
                        ));
                    };

                    ctx.write_reg(dest, val);
                }
                Instruction::Concat { dest, lhs, rhs, tyl, tyr } => {
                    let val = ctx.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        let mut buf =
                            RcVec::with_capacity(lhs.string_size_hint() + rhs.string_size_hint());
                        lhs.write_string(&mut buf);
                        rhs.write_string(&mut buf);
                        buf
                    })?;

                    ctx.write_reg(dest, val);
                }
                Instruction::IndexS { dest, arg, start, end, ty } => {
                    let key = ctx.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val = ctx.get_array(place, metadata, |arr| arr.get_array_elem(&key))?;

                    ctx.write_reg(dest, val);
                }
                Instruction::IndexP { dest, arg, start, end, ty } => {
                    let key = ctx.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val =
                        ctx.get_array(place, metadata, |arr| arr.get_array_elem_pure(&key))?;

                    ctx.write_reg(dest, val);
                }
                Instruction::IndexA { dest, arg, start, end, ty } => {
                    let key = ctx.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val = ctx.get_array(place, metadata, |arr| arr.array_elem_aoa(key))?;

                    ctx.write_reg(dest, val);
                }
                Instruction::StoreS { dest, ty_place, var, arg, ty } => {
                    debug_assert!(matches!(ty_place, PlaceTy::UserVal | PlaceTy::BtInVal));
                    let val = ctx.get_val(arg, ty, metadata, Value::clone)?;

                    let warning =
                        Place::new(var, ty_place).write(&mut ctx, val.clone(), metadata)?;
                    ctx.write_reg(dest, val);
                    if let Some(warning) = warning {
                        return Ok(ctx.warn(warning));
                    }
                }
                Instruction::StoreF { dest, src, arg, ty, tys } => {
                    let place = ctx.get_val(src, tys, metadata, Value::to_int)?;
                    let place = usize::try_from(place).map_err(|_| {
                        InterpreterError::NegativeField(ctx.get_span(metadata), place)
                    })?;
                    let val = ctx.get_val(arg, ty, metadata, Value::clone)?;

                    ctx.vm
                        .record
                        .write_field(val.clone(), place, &mut ctx.vm.symbols, ctx.vm.settings)
                        .map_err(|e| InterpreterError::Regex(ctx.get_span_opt(metadata), e))?;

                    ctx.write_reg(dest, val);
                }
                Instruction::Insert { dest, lhs, rhs, start, end, tyl, tyr } => {
                    let key = ctx.make_array_key(start, end);
                    let val = ctx.get_val(rhs, tyr, metadata, Value::clone)?;
                    let place = Place::new(lhs, tyl);

                    ctx.get_array(place, metadata, |arr| arr.array_insert(key, val.clone()))?;
                    ctx.write_reg(dest, val);
                }
                Instruction::DeleteA { arg, ty } => {
                    // Remember typedness
                    ctx.get_array(Place::new(arg, ty), metadata, Value::reset_array)?;
                }
                Instruction::DeleteP { arg, ty, start, end } => {
                    let key = ctx.make_array_key(start, end);
                    // Forget typedness
                    ctx.get_array(Place::new(arg, ty), metadata, |arr| arr.array_remove(&key))?;
                }
                Instruction::ForInKeys { dest, arg, ty } => {
                    let keys = ctx.get_array(Place::new(arg, ty), metadata, Value::array_keys)?;
                    ctx.write_reg(dest, keys);
                }
                Instruction::ForInNext { cond, key, keys, idx } => {
                    let i = ctx.read_reg(idx).to_num() as usize;
                    match ctx.read_reg(keys).key_at(i) {
                        Some(elem) => {
                            ctx.write_reg(key, elem);
                            ctx.write_reg(idx, Value::new_num((i + 1) as f64));
                            ctx.write_reg(cond, Value::new_int(1));
                        }
                        None => ctx.write_reg(cond, Value::new_int(0)),
                    }
                }
                Instruction::In { dest, lhs, rhs, tyr, tyl } => {
                    let key = ctx.get_val(rhs, tyr, metadata, Value::clone)?;
                    let key = key.to_bytes();
                    let place = Place::new(lhs, tyl);
                    let val = ctx.get_array(place, metadata, |arr| arr.has_array_elem(&key))?;

                    ctx.write_reg(dest, val);
                }
                Instruction::InA { dest, arg, start, end, ty } => {
                    let key = ctx.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val = ctx.get_array(place, metadata, |arr| arr.has_array_elem(&key))?;

                    ctx.write_reg(dest, val);
                }
                Instruction::ConcatMany { dest, start, end } => {
                    let args = ctx.read_reg_range(start..end);
                    let mut buf = RcVec::with_capacity(4 * args.len()); // Heuristic

                    for arg in args {
                        arg.write_string(&mut buf);
                    }
                    ctx.write_reg(dest, Value::new_string(buf));
                }
                Instruction::IntrinsicCall { dest, start, end, fun } => {
                    let args = ctx.ctx.registers.get_range(start..end, ctx.ctx.reg_offset);

                    match call_builtin(ctx.vm, fun, args) {
                        Ok(val) => ctx.write_reg(dest, val),
                        Err(err) => {
                            return Err(err.into_interpreter_error(ctx.get_span(metadata)));
                        }
                    }
                }
                Instruction::PlacingCall { dest, start, end, place, ty, fun } => {
                    let target = ctx.get_val(place, *ty, metadata, Value::clone)?;
                    let args = ctx.ctx.registers.get_range(start..end, ctx.ctx.reg_offset);
                    let new = match substitute_value(ctx.vm, fun.into(), args, &target) {
                        Ok(new) => new,
                        Err(err) => {
                            return Err(err.into_interpreter_error(ctx.get_span(metadata)));
                        }
                    };
                    let (count, warning) = match new {
                        Some((matches, new)) => {
                            let warning = Place::new(place, ty).write(&mut ctx, new, metadata)?;
                            (matches.get(), warning)
                        }
                        None => (0, None),
                    };
                    ctx.write_reg(dest, count as f64);
                    if let Some(warning) = warning {
                        return Ok(ctx.warn(warning));
                    }
                }
                Instruction::OutputCall { start, end, cmd, redir } => {
                    if let Some(req) = ctx.print_req(start, end, cmd, redir, metadata)? {
                        let IoRequest::Write { id, .. } = req else {
                            unreachable!()
                        };
                        ctx.ctx.pending = Some(Pending::Write(id));
                        return Ok(Signal::Suspend(req));
                    }
                }
                Instruction::UserCall { dest, start, end, name } => {
                    ctx.user_call(dest, start, end, name, metadata)?;
                    continue;
                }
                Instruction::IndirectCall { dest, start, end, name, ty } => {
                    let name = ctx.get_val(name, ty, metadata, Value::to_string)?;
                    // TODO: Proper parsing, catch indirect calls to built-ins,
                    //       native funs.
                    let (namespace, literal) = name.split_once("::").unwrap_or(("awk", &name));
                    let Some((name, _)) = ctx.vm.symbols.functions.lookup(Identifier {
                        namespace: StaticInterner::intern_ident(namespace),
                        literal: StaticInterner::intern_ident(literal),
                    }) else {
                        return Err(InterpreterError::UnknownIndFunction(
                            ctx.get_span(metadata),
                            name,
                        ));
                    };

                    ctx.user_call(dest, start, end, name, metadata)?;
                    continue;
                }
                Instruction::SpawnUserTask { dest, start, end, name } => {
                    let Function { hwm_regs, code, .. } =
                        ctx.get_user_fun(name, metadata, end.0 - start.0)?;

                    let new_task = Self::build_fun_task(
                        ctx.ctx,
                        code,
                        start..end,
                        hwm_regs,
                        TaskState::Running,
                    );
                    ctx.ctx.program_counter += 1;
                    let task = TaskId(self.tasks.insert(new_task));
                    let t = &mut self.tasks[current.0];
                    t.registers.write(
                        dest,
                        t.reg_offset,
                        Value::new_num(f64::from_bits(task.0.to_bits())),
                    );
                    return Ok(Signal::Spawn(task));
                }
                Instruction::SpawnDetachedTask { start, end, name } => {
                    let Function { hwm_regs, code, .. } =
                        ctx.get_user_fun(name, metadata, end.0 - start.0)?;

                    let new_task = Self::build_fun_task(
                        ctx.ctx,
                        code,
                        start..end,
                        hwm_regs,
                        TaskState::Detached,
                    );
                    ctx.ctx.program_counter += 1;
                    return Ok(Signal::Spawn(TaskId(self.tasks.insert(new_task))));
                }
                Instruction::JoinTask { dest, arg, ty } => {
                    let pc = ctx.ctx.program_counter;
                    // this is a bit hacky lol
                    let val = ctx.get_val(arg, ty, metadata, |x| x.to_num().to_bits())?;
                    let Some(id) = thunderdome::Index::from_bits(val) else {
                        return Err(InterpreterError::InvalidTask(self.vm.span_at(pc, metadata)));
                    };
                    let target_id = TaskId(id);
                    if target_id == current {
                        return Err(InterpreterError::SelfJoin(self.vm.span_at(pc, metadata)));
                    }
                    let Some(target) = self.tasks.get_mut(id) else {
                        return Err(InterpreterError::InvalidTask(self.vm.span_at(pc, metadata)));
                    };
                    match target.state {
                        TaskState::Running => {
                            target.state = TaskState::Awaited(current);
                            self.tasks[current.0].pending =
                                Some(Pending::Join { target: target_id, dest });
                            return Ok(Signal::Wait);
                        }
                        TaskState::Root | TaskState::Detached | TaskState::Awaited(_) => {
                            return Err(InterpreterError::InvalidTask(
                                self.vm.span_at(pc, metadata),
                            ));
                        }
                        TaskState::Done(_) => {
                            let TaskState::Done(val) = self.tasks.remove(id).unwrap().state else {
                                unreachable!()
                            };
                            ctx = Ctx { ctx: &mut self.tasks[current.0], vm: &mut self.vm };
                            ctx.write_reg(dest, val);
                        }
                    }
                }
                Instruction::Yield { dest } => {
                    ctx.write_reg(dest, Value::new_unassigned());
                    ctx.ctx.program_counter += 1;
                    return Ok(Signal::Yield);
                }
                Instruction::Jump { to: Label(label) } => {
                    ctx.ctx.program_counter = label;
                    continue;
                }
                Instruction::Branch { then_label, else_label, condition } => {
                    if ctx.read_reg(condition).to_bool() {
                        ctx.ctx.program_counter = then_label.0;
                    } else {
                        ctx.ctx.program_counter = else_label.0;
                    }
                    continue;
                }
                Instruction::Exit { arg, ty } => {
                    let val = ctx.get_val(arg, ty, metadata, Value::to_int)?;
                    return Ok(self.finish(
                        current,
                        CtrlSig::Exit(Some(val)),
                        Value::new_unassigned(),
                    ));
                }
                Instruction::ExitKeep => {
                    return Ok(self.finish(current, CtrlSig::Exit(None), Value::new_unassigned()));
                }
                Instruction::Return { arg, ty } => {
                    let val = ctx.get_val(arg, ty, metadata, Value::clone)?;
                    let Some(val) = ctx.ret(val) else {
                        continue;
                    };
                    return Ok(self.finish(current, CtrlSig::End, val));
                }
                Instruction::ReturnUnassigned => {
                    if ctx.ret(Value::new_unassigned()).is_none() {
                        continue;
                    }
                    return Ok(self.finish(current, CtrlSig::End, Value::new_unassigned()));
                }
                Instruction::Next => {
                    return Ok(self.finish(current, CtrlSig::Next, Value::new_unassigned()));
                }
                Instruction::NextFile => {
                    return Ok(self.finish(current, CtrlSig::NextFile, Value::new_unassigned()));
                }
                Instruction::ReadRecord => {
                    if let Some(sig) = self.step_read_record(current, metadata)? {
                        return Ok(sig);
                    }
                    ctx = Ctx { ctx: &mut self.tasks[current.0], vm: &mut self.vm };
                }
                Instruction::GetlineInput { .. } => todo!(),
                Instruction::GetlineFile { .. } => todo!(),
                Instruction::GetlinePipe { .. } => todo!(),
                Instruction::GetlineCoproc { .. } => todo!(),
            }
            ctx.ctx.program_counter += 1;
        }
        Ok(self.finish(current, CtrlSig::End, Value::new_unassigned()))
    }
}

impl<'a> Ctx<'_, 'a> {
    /// Convenience wrapper to add errors from context metadata.
    #[inline(always)]
    fn get_val<T>(
        &mut self,
        arg: Arg,
        ty: ArgTy,
        metadata: &[Option<MetaId>],
        f: impl FnOnce(&Value<'a>) -> T,
    ) -> Result<T> {
        match arg.get_val(ty, self, &mut MaybeUninit::uninit()) {
            Ok(x) => Ok(f(x)),
            Err(e) => Err(self.read_error(e, metadata)),
        }
    }

    /// Writes to `dest` what `load` gives for the field that `arg` numbers.
    #[inline(always)]
    fn load_field(
        &mut self,
        dest: Reg,
        arg: Arg,
        ty: ArgTy,
        metadata: &[Option<MetaId>],
        load: impl FnOnce(&mut Record, usize, VmSettings) -> std::result::Result<Value<'a>, RegexError>,
    ) -> Result<()> {
        let field = self.get_val(arg, ty, metadata, Value::to_int)?;
        let field = usize::try_from(field)
            .map_err(|_| InterpreterError::NegativeField(self.get_span(metadata), field))?;
        let val = load(&mut self.vm.record, field, self.vm.settings)
            .map_err(|e| InterpreterError::Regex(self.get_span_opt(metadata), e))?;
        self.write_reg(dest, val);
        Ok(())
    }

    fn match_regex(
        &mut self,
        lhs: Arg,
        tyl: ArgTy,
        rhs: Arg,
        tyr: ArgTy,
        metadata: &[Option<MetaId>],
    ) -> Result<bool> {
        let pattern = self.get_val(rhs, tyr, metadata, Value::clone)?;
        let settings = self.vm.settings;
        let pattern = self.vm.regexes.resolve(&pattern, settings.mode);
        self.get_val(lhs, tyl, metadata, |lhs| {
            lhs.matches_regex(&pattern, settings)
        })?
        .map_err(|e| InterpreterError::Regex(self.get_span_opt(metadata), e))
    }

    /// Convenience wrapper to add errors from context metadata.
    #[inline(always)]
    fn get_val2<T>(
        &mut self,
        lhs: Arg,
        tyl: ArgTy,
        rhs: Arg,
        tyr: ArgTy,
        metadata: &[Option<MetaId>],
        f: impl FnOnce(&Value<'a>, &Value<'a>) -> T,
    ) -> Result<T> {
        match Arg::get_val2(lhs, tyl, rhs, tyr, self, f) {
            Ok(x) => Ok(x),
            Err(e) => Err(self.read_error(e, metadata)),
        }
    }

    /// Ends the current instruction to have `warning` reported right away.
    #[cold]
    const fn warn(&mut self, warning: Box<InterpreterWarning>) -> Signal {
        self.ctx.program_counter += 1;
        Signal::Warn(warning)
    }

    fn read_error(&self, err: ReadError, metadata: &[Option<MetaId>]) -> InterpreterError {
        match err {
            ReadError::NotScalar => InterpreterError::ScalarUseOfArrary(self.get_span(metadata)),
            ReadError::Regex(e) => InterpreterError::Regex(self.get_span_opt(metadata), e),
        }
    }

    /// Convenience wrapper to add errors from context metadata.
    fn get_array<T>(
        &mut self,
        place: Place,
        metadata: &[Option<MetaId>],
        f: impl FnOnce(&mut Value<'a>) -> Option<T>,
    ) -> Result<T> {
        place
            .array(self)
            .and_then(f)
            .ok_or_else(|| InterpreterError::ArrayUseOfScalar(self.get_span(metadata)))
    }

    /// Convenience wrapper to write a value at the current reg slice.
    #[inline(always)]
    fn write_reg(&mut self, dest: Reg, val: impl Into<Value<'a>>) {
        self.ctx
            .registers
            .write(dest, self.ctx.reg_offset, val.into());
    }

    /// Convenience wrapper to read a value from the current reg slice.
    #[inline(always)]
    fn read_reg(&self, src: Reg) -> &Value<'a> {
        self.ctx.registers.get(src, self.ctx.reg_offset)
    }

    /// Convenience wrapper to read a value from the current reg slice.
    #[inline(always)]
    fn read_reg_mut(&mut self, src: Reg) -> &mut Value<'a> {
        self.ctx.registers.get_mut(src, self.ctx.reg_offset)
    }

    /// Convenience wrapper to read ranges from the current reg slice.
    #[inline(always)]
    fn read_reg_range(&self, src: Range<Reg>) -> &[Value<'a>] {
        self.ctx.registers.get_range(src, self.ctx.reg_offset)
    }

    fn ret(&mut self, val: Value<'a>) -> Option<Value<'a>> {
        let Some(CallFrame { ret_addr, ret_dest, prev_code_end, prev_reg_offset }) =
            self.ctx.frames.pop()
        else {
            // Only reachable when a user-spawned task returns, since they are
            // regular functions at the top level.
            return Some(val);
        };

        self.ctx.registers.write(ret_dest, prev_reg_offset, val);
        self.ctx.program_counter = ret_addr;
        self.ctx.code_end = prev_code_end;
        self.ctx.reg_offset = prev_reg_offset;
        None
    }

    /// Formats a `print` or `printf` straight into the stream's buffer and returns
    /// a write request only when the stream's flush policy says the bytes are due.
    fn print_req(
        &mut self,
        start: Reg,
        end: Reg,
        fun: Command,
        redir: Option<Redirection>,
        metadata: &[Option<MetaId>],
    ) -> Result<Option<IoRequest>> {
        let None = redir else { todo!() };
        let offset = self.ctx.reg_offset;
        let range = self.ctx.registers.get_range(start..end, offset);

        let stdout = self.vm.io.stdout();
        let stream = self.vm.io.get_mut(stdout);
        let flush = stream.fill_with(|buf| {
            if matches!(fun, Command::Printf) {
                let (fmt, args) = range.split_first().ok_or(FormatError::NoFormat)?;
                return printf::format(&fmt.to_bytes(), args, self.vm.settings.mode, buf);
            }
            if range.is_empty() {
                buf.extend_from_slice(self.vm.record.raw());
            } else {
                let mut ofs = SmallVec::<[u8; 16]>::new_const();
                self.vm.symbols.ofs.write_string(&mut ofs);

                let mut range = range.iter();
                if let Some(reg) = range.next() {
                    reg.write_string(buf);
                }
                for reg in range {
                    buf.extend_from_slice(&ofs);
                    reg.write_string(buf);
                }
            }
            self.vm.symbols.ors.write_string(buf);
            Ok(())
        });
        match flush {
            Ok(flush) => Ok(flush.map(|buf| IoRequest::Write { id: stdout, buf })),
            Err(err) => Err(InterpreterError::Printf(self.get_span(metadata), err)),
        }
    }

    /// Join index register values with `SUBSEP` into an array key (gawk-compatible).
    fn make_array_key(&mut self, start: Reg, end: Reg) -> StdVec<u8> {
        let range = self.read_reg_range(start..end);
        let mut buf = StdVec::with_capacity(8 * end.0.saturating_sub(start.0) as usize);
        for (i, value) in range.iter().enumerate() {
            if i > 0 {
                self.vm.symbols.subsep.write_string(&mut buf);
            }
            value.write_string(&mut buf);
        }
        buf
    }

    fn get_user_fun(
        &mut self,
        name: UserNonLocal,
        metadata: &[Option<MetaId>],
        call_arity: u8,
    ) -> Result<Function> {
        let Some(&Some(ref fun @ Function { arity, .. })) =
            self.vm.symbols.functions.get_index(name)
        else {
            return Err(InterpreterError::UnknownFunction(self.get_span(metadata)));
        };

        if arity < call_arity {
            return Err(InterpreterError::ArityMismatch(
                self.get_span(metadata),
                arity,
                call_arity,
            ));
        }
        Ok(fun.clone())
    }

    fn user_call(
        &mut self,
        dest: Reg,
        start: Reg,
        end: Reg,
        name: UserNonLocal,
        metadata: &[Option<MetaId>],
    ) -> Result<()> {
        let reg_offset = start.0 as IxWidth + self.ctx.reg_offset;
        let call_arity = end.0 - start.0;
        let Function { arity, hwm_regs, code } = self.get_user_fun(name, metadata, call_arity)?;

        self.ctx.registers.reserve(reg_offset + hwm_regs as IxWidth);
        for reg in call_arity..arity {
            // Fill in remaining arguments / local variables.
            self.ctx
                .registers
                .write(Reg(reg), reg_offset, Value::new_untyped());
        }

        // Avoid infinite recursion
        if self.ctx.frames.len() > 4096 {
            return Err(InterpreterError::RecursionDepth(self.get_span(metadata)));
        }

        self.ctx.frames.push(CallFrame {
            ret_addr: self.ctx.program_counter + 1,
            ret_dest: dest,
            prev_code_end: self.ctx.code_end,
            prev_reg_offset: self.ctx.reg_offset,
        });
        self.ctx.code_end = code.0.end;
        self.ctx.program_counter = code.0.start;
        self.ctx.reg_offset = reg_offset;
        Ok(())
    }

    pub(crate) fn get_span_opt(&self, metadata: &[Option<MetaId>]) -> Option<AriadneSpan> {
        self.vm.span_opt_at(self.ctx.program_counter, metadata)
    }

    fn get_span(&self, metadata: &[Option<MetaId>]) -> AriadneSpan {
        self.vm.span_at(self.ctx.program_counter, metadata)
    }
}

impl<'a> VmState<'a> {
    pub(crate) fn span_opt_at(
        &self,
        pc: IxWidth,
        metadata: &[Option<MetaId>],
    ) -> Option<AriadneSpan> {
        let id = metadata[pc as usize]?;
        self.metadata.get(id).map(|(_, span)| span.clone())
    }

    pub(crate) fn span_at(&self, pc: IxWidth, metadata: &[Option<MetaId>]) -> AriadneSpan {
        self.span_opt_at(pc, metadata)
            .unwrap_or_else(|| AriadneSpan(FileCache::Cli(0), Span::default()))
    }

    /// Reads and triggers side-effects of built-in variables on read.
    ///
    /// Splitting the record to count its fields fails if `FS` or `FPAT` is
    /// not a valid regex.
    fn sync_nf_read(&mut self) -> std::result::Result<Value<'a>, RegexError> {
        // Materialize fields if record is unsplit
        self.record.nf(self.settings)
    }

    /// Writes and triggers side-effects of built-in variables on write. Gives
    /// back a warning to report, if any.
    fn sync_btin_write(
        &mut self,
        sys: BuiltInVar,
        val: Value<'a>,
        span: AriadneSpan,
    ) -> Result<Option<Box<InterpreterWarning>>> {
        let mut warning = None;
        // A new FS, RS, FPAT, FIELDWIDTHS or IGNORECASE only applies from the next record on:
        // split the current record with the old settings before they change.
        if sys.forces_record_split() {
            self.record
                .nf(self.settings)
                .map_err(|e| InterpreterError::Regex(Some(span.clone()), e))?;
        }
        // Apply side effects before writing the value
        match sys {
            BuiltInVar::Nf => {
                // TODO: this can also fail on overflow: `to_int` saturates, so
                // `NF = 1e20` silently becomes `i32::MAX`. Report it as an error
                // too once errors here are more comprehensive.
                let nf = val.to_int();
                let n = usize::try_from(nf)
                    .map_err(|_| InterpreterError::NegativeNf(span.clone(), nf))?;
                self.record
                    .resize(n, &mut self.symbols, self.settings)
                    .map_err(|e| InterpreterError::Regex(Some(span), e))?;
                return Ok(None); // auto-updated
            }
            BuiltInVar::Fs => {
                self.record.enable_fs_splitting(
                    &val,
                    &self.symbols.rs,
                    &mut self.regexes,
                    self.settings.mode,
                );
            }
            BuiltInVar::Rs => {
                self.rs_regex = None;
                self.record.sync_rs_splitting(&val);
            }
            BuiltInVar::Fpat => self
                .record
                .enable_fpat_splitting(self.regexes.resolve(&val, self.settings.mode)),
            BuiltInVar::Fieldwidths => self
                .record
                .enable_fieldwidths_splitting(&val)
                .map_err(|()| InterpreterError::InvalidFieldwidths(span))?,
            // BUG(gawk): `FPAT` keeps the `IGNORECASE` it was set with, unlike `FS`.
            BuiltInVar::Ignorecase => self.settings.icase = val.to_bool(),
            // TODO: `print` does not apply `OFMT` yet.
            BuiltInVar::Ofmt => {
                let format = val.to_bytes();
                if !is_float_format(&format) && self.bad_ofmts.insert(Box::from(&*format)) {
                    let format = String::from_utf8_lossy(&format).into_owned();
                    warning = Some(Box::new(InterpreterWarning::BadOfmt(span, format)));
                }
            }
            _ => {}
        }
        *self.symbols.get_btin_mut(sys) = val;
        Ok(warning)
    }
}

/// Whether `format` is a lone floating-point conversion, e.g. `%.6g`.
fn is_float_format(format: &[u8]) -> bool {
    fn skip(s: &[u8], f: impl Fn(&u8) -> bool) -> &[u8] {
        &s[s.iter().take_while(|&c| f(c)).count()..]
    }
    let Some(rest) = format.strip_prefix(b"%") else {
        return false;
    };
    let rest = skip(rest, |c| b"-+ #0'".contains(c));
    let rest = skip(rest, u8::is_ascii_digit);
    let rest = match rest.strip_prefix(b".") {
        Some(precision) => skip(precision, u8::is_ascii_digit),
        None => rest,
    };
    matches!(rest, [b'e' | b'E' | b'f' | b'F' | b'g' | b'G'])
}

impl<'a> Registers<'a> {
    #[inline(always)]
    fn clear(&mut self) {
        for reg in &mut self.0 {
            reg.set(Value::new_untyped());
        }
    }
    #[inline(always)]
    fn reserve(&mut self, len: IxWidth) {
        let len = len as usize;
        if self.0.len() < len {
            self.0.resize(len, Value::new_untyped());
        }
    }
    #[inline(always)]
    const fn index_of(reg: Reg, offset: IxWidth) -> usize {
        reg.0 as usize + offset as usize
    }
    #[inline(always)]
    fn get(&self, src: Reg, offset: IxWidth) -> &Value<'a> {
        let ix = Self::index_of(src, offset);
        &self.0[ix]
    }
    #[inline(always)]
    fn get_mut(&mut self, src: Reg, offset: IxWidth) -> &mut Value<'a> {
        let ix = Self::index_of(src, offset);
        &mut self.0[ix]
    }
    #[inline(always)]
    fn write(&mut self, dest: Reg, offset: IxWidth, src: Value<'a>) {
        self.get_mut(dest, offset).set(src);
    }
    #[inline(always)]
    fn get_range(&self, regs: Range<Reg>, offset: IxWidth) -> &[Value<'a>] {
        let start = Self::index_of(regs.start, offset);
        let end = Self::index_of(regs.end, offset);
        &self.0[start..end]
    }
}

/// Why an argument could not be read.
enum ReadError {
    /// An array was used where a scalar is expected.
    NotScalar,
    /// Counting the fields for `NF` hit an invalid `FS` or `FPAT` regex.
    Regex(RegexError),
}

impl Arg {
    #[inline(always)]
    fn get_val<'v, 'a>(
        self,
        ty: ArgTy,
        intrp: &'v mut Ctx<'_, 'a>,
        // We have super let at home.
        stack_space: &'v mut MaybeUninit<Value<'a>>,
    ) -> Result<&'v Value<'a>, ReadError> {
        self.prepare(ty, intrp, stack_space)?;

        // SAFETY: called `Arg::prepare` beforehand with the right args.
        Ok(unsafe { self.read_already_prepared(ty, intrp, stack_space) })
    }

    #[inline(always)]
    fn get_val2<'a, T>(
        lhs: Self,
        tyl: ArgTy,
        rhs: Self,
        tyr: ArgTy,
        intrp: &mut Ctx<'_, 'a>,
        f: impl FnOnce(&Value<'a>, &Value<'a>) -> T,
    ) -> Result<T, ReadError> {
        let mut stack_space_lhs = MaybeUninit::uninit();
        let mut stack_space_rhs = MaybeUninit::uninit();
        lhs.prepare(tyl, intrp, &mut stack_space_lhs)?;
        rhs.prepare(tyr, intrp, &mut stack_space_rhs)?;

        // SAFETY: called `Arg::prepare` beforehand with the right args.
        let lhs = unsafe { lhs.read_already_prepared(tyl, intrp, &stack_space_lhs) };
        // SAFETY: `rhs.prepare` ran above with the same `tyr`, `intrp` and `stack_space_rhs`.
        let rhs = unsafe { rhs.read_already_prepared(tyr, intrp, &stack_space_rhs) };

        Ok(f(lhs, rhs))
    }

    /// Gets a value without scalar/array side-effects.
    #[inline(always)]
    fn get_pure<'v, 'a>(
        self,
        ty: ArgTy,
        intrp: &'v mut Ctx<'_, 'a>,
        stack_space: &'v mut MaybeUninit<Value<'a>>,
    ) -> Result<&'v Value<'a>, ReadError> {
        // `self` and `ty` are an (arg, tag) pair taken from one instruction;
        // the lowering (`TypedArg`/`TypedPlace`) only ever writes the union
        // field that matches the tag, so each arm reads the field its tag names.
        Ok(match ty {
            // SAFETY: tag is `Reg`, so `reg` is the initialized field.
            ArgTy::Reg => intrp.read_reg(unsafe { self.reg }),
            // SAFETY: tag is `Imm`, so `imm` is the initialized field.
            ArgTy::Imm => stack_space.write(Value::new_int(unsafe { self.imm })),
            // SAFETY: tag is `Cnt`, so `cnt` is the initialized field.
            ArgTy::Cnt => &intrp.vm.consts.0[unsafe { self.cnt.0 } as usize],
            // SAFETY: tag is `UserVal`, so `usr` is the initialized field.
            ArgTy::UserVal => intrp.vm.symbols.user(unsafe { self.usr }),
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => {
                stack_space.write(intrp.vm.sync_nf_read().map_err(ReadError::Regex)?)
            }
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal => intrp.vm.symbols.get_btin(unsafe { self.sys }),
        })
    }

    /// Only exists to make the borrow checker happy. To be used in conjunction
    /// w/ [`Self::read_already_prepared`]. Please, don't use either of these if
    /// you can help it; use [`Self::get_val`] or [`Self::get_val2`] instead.
    /// The purpose of this function is to trigger value side-effects before
    /// reading or writing.
    #[inline(always)]
    fn prepare<'a>(
        self,
        ty: ArgTy,
        intrp: &mut Ctx<'_, 'a>,
        stack_space: &mut MaybeUninit<Value<'a>>,
    ) -> Result<(), ReadError> {
        // Same (arg, tag) invariant as in `get_pure`: each arm reads the union
        // field named by `ty`.
        match ty {
            // SAFETY: tag is `Reg`, so `reg` is the initialized field.
            ArgTy::Reg => intrp.read_reg_mut(unsafe { self.reg }),
            ArgTy::Imm => {
                // SAFETY: tag is `Imm`, so `imm` is the initialized field.
                stack_space.write(Value::new_int(unsafe { self.imm }));
                return Ok(());
            }
            ArgTy::Cnt => return Ok(()),
            // SAFETY: tag is `UserVal`, so `usr` is the initialized field.
            ArgTy::UserVal => intrp.vm.symbols.user_mut(unsafe { self.usr }),
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => {
                stack_space.write(intrp.vm.sync_nf_read().map_err(ReadError::Regex)?)
            }
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal => intrp.vm.symbols.get_btin_mut(unsafe { self.sys }),
        }
        .scalar_context()
        .map(drop)
        .ok_or(ReadError::NotScalar)
    }

    /// # SAFETY
    ///
    /// Must have called [`Self::prepare`] with the exact same arguments. Only
    /// exists to make the borrowck happy via two-phased initialization (yuck).
    #[inline(always)]
    unsafe fn read_already_prepared<'v, 'a>(
        self,
        ty: ArgTy,
        intrp: &'v Ctx<'_, 'a>,
        stack_space: &'v MaybeUninit<Value<'a>>,
    ) -> &'v Value<'a> {
        // Union reads rely on the same (arg, tag) invariant as `get_pure`.
        match ty {
            // SAFETY: tag is `Reg`, so `reg` is the initialized field.
            ArgTy::Reg => intrp.read_reg(unsafe { self.reg }),
            // SAFETY: the caller's `prepare` with this `ty` wrote `stack_space`.
            ArgTy::Imm => unsafe { stack_space.assume_init_ref() },
            // SAFETY: tag is `Cnt`, so `cnt` is the initialized field.
            ArgTy::Cnt => &intrp.vm.consts.0[unsafe { self.cnt.0 } as usize],
            // SAFETY: tag is `UserVal`, so `usr` is the initialized field.
            ArgTy::UserVal => intrp.vm.symbols.user(unsafe { self.usr }),
            // SAFETY: tag is `BtInVal`; for `NF`, the caller's `prepare` wrote `stack_space`.
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => unsafe {
                stack_space.assume_init_ref()
            },
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal => intrp.vm.symbols.get_btin(unsafe { self.sys }),
        }
    }
}

impl Place {
    #[inline(always)]
    const fn new(arg: Arg, ty: PlaceTy) -> Self {
        Self { arg, ty }
    }

    /// Forces array typeck and returns the resolved place.
    fn array<'v, 'a>(self, intrp: &'v mut Ctx<'_, 'a>) -> Option<&'v mut Value<'a>> {
        // `Place` is built from an instruction's (arg, `PlaceTy`) pair, and the
        // lowering only writes the union field matching that tag.
        match self.ty {
            // SAFETY: tag is `Reg`, so `arg.reg` is the initialized field.
            PlaceTy::Reg => intrp.read_reg_mut(unsafe { self.arg.reg }),
            // SAFETY: tag is `UserVal`, so `arg.usr` is the initialized field.
            PlaceTy::UserVal => intrp.vm.symbols.user_mut(unsafe { self.arg.usr }),
            // SAFETY: tag is `BtInVal`, so `arg.sys` holds a valid `BuiltInVar`.
            PlaceTy::BtInVal if unsafe { self.arg.sys }.is_always_scalar() => return None,
            // SAFETY: tag is `BtInVal`, so `arg.sys` holds a valid `BuiltInVar`.
            PlaceTy::BtInVal => intrp.vm.symbols.get_btin_mut(unsafe { self.arg.sys }),
        }
        .array_context()
    }

    #[inline(always)]
    fn write<'a>(
        self,
        intrp: &mut Ctx<'_, 'a>,
        val: Value<'a>,
        metadata: &[Option<MetaId>],
    ) -> Result<Option<Box<InterpreterWarning>>> {
        // Same (arg, `PlaceTy`) invariant as in `Place::array`.
        match self.ty {
            PlaceTy::Reg => {
                // SAFETY: tag is `Reg`, so `arg.reg` is the initialized field.
                intrp.read_reg_mut(unsafe { self.arg.reg }).set(val);
                Ok(None)
            }
            PlaceTy::UserVal => {
                // SAFETY: tag is `UserVal`, so `arg.usr` is the initialized field.
                let var = intrp.vm.symbols.user_mut(unsafe { self.arg.usr });
                if var.is_array() {
                    return Err(InterpreterError::ScalarUseOfArrary(
                        intrp.get_span(metadata),
                    ));
                }
                var.set(val);
                Ok(None)
            }
            PlaceTy::BtInVal => {
                let span = intrp.get_span(metadata);
                // SAFETY: tag is `BtInVal`, so `arg.sys` holds a valid `BuiltInVar`.
                intrp.vm.sync_btin_write(unsafe { self.arg.sys }, val, span)
            }
        }
    }
}

impl CodeRange {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
