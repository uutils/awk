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
mod symbols;
#[cfg(test)]
mod tests;
pub mod types;

use std::{
    mem::{self, MaybeUninit},
    ops::Range,
    rc::Rc,
    vec::Vec as StdVec,
};

use bumpalo::{Bump, collections::Vec};
use hashbrown::HashMap;
use minrx::RegexError;
use parser::{
    AriadneSpan, Command, FileCache, Identifier, MetaId, MetadataStore, Redirection, Span,
    StaticInterner, Variable,
};
pub use printf::FormatError;
use rc_vec::RcVec;
use smallvec::SmallVec;
pub use symbols::SymbolTable;
use thunderdome::Arena as Thunderdome;

use crate::{
    AssignError, InterpreterError,
    io::IoTable,
    ir::{
        Arg, ArgTy, BuiltInVar, Instruction, IxWidth, Label, PlaceTy, Reg, RegWidth, UserNonLocal,
        lower::{Bytecode, CodeGen},
    },
    vm::{
        io::{IoRequest, IoResponse, StreamId},
        symbols::Record,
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
    ctx: Task<'a>,
    global_reg_hwm: RegWidth,
    pub(crate) symbols: SymbolTable<'a>,
    pub(crate) record: Record,
    /// Unconsumed input left after a regexp `RS` match; cleared on each new file.
    rs_leftover: StdVec<u8>,
    /// Cached regexp `Value` for multi-character `RS`; invalidated when `RS` changes.
    rs_regex_cache: Option<Value<'a>>,
    dynamic_regex_cache: HashMap<StdVec<u8>, Rc<AwkRegex>>,
    consts: Consts<'a>,
    io: IoTable,
    tasks: Thunderdome<Task<'a>>,
    mode: ExecMode,
    metadata: MetadataStore<AriadneSpan>,
}

const DYNAMIC_REGEX_CACHE_LIMIT: usize = 256;

#[derive(Debug)]
enum TaskState<'a> {
    /// Driver-owned task ([`Interpreter::spawn`]); cannot be passed to `join()`.
    Root,
    /// User-spawned `@concurrent` task currently executing with no joiner.
    Running,
    /// User-spawned task currently executing with a waiter parked in `join()`.
    Awaited(TaskId),
    /// Finished user-spawned task holding its return value until joined.
    Done(Value<'a>),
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
    /// use rather than spawning a new task each time.
    ///
    /// If the task was abandoned with an I/O request in flight, re-slots it in
    /// the generational arena so any late completion carrying the old
    /// [`TaskId`] is ignored.
    #[inline]
    pub fn recycle(&mut self, intrp: &mut Interpreter, code: CodeRange) {
        let n_regs = IxWidth::from(intrp.global_reg_hwm) + 1;
        let task = &mut intrp.tasks[self.0];
        let pending = task.pending.take();
        task.program_counter = code.0.start;
        task.code_end = code.0.end;
        task.state = TaskState::Root;
        task.registers.0.fill(Value::new_untyped());
        task.registers.reserve(n_regs);
        task.unwind();
        match pending {
            Some(Pending::Io(_)) => {
                let task = intrp.tasks.remove(self.0).unwrap();
                *self = Self(intrp.tasks.insert(task));
            }
            Some(Pending::Join { target, .. }) => intrp.tasks[target.0].state = TaskState::Running,
            None => {}
        }
    }

    /// Whether the task is live and currently waiting for a completion (an
    /// [`IoResponse`] or for a task to finish).
    #[inline]
    #[must_use]
    pub fn is_suspended(self, intrp: &Interpreter) -> bool {
        intrp
            .tasks
            .get(self.0)
            .is_some_and(|task| matches!(task.pending, Some(Pending::Io(_))))
    }
}

/// Suspension state for a parked task.
#[derive(Clone, Copy, Debug)]
enum Pending {
    /// Waiting on an [`IoResponse`] from the driver.
    Io(StreamId),
    /// Waiting on `target` to finish and write its return value into `dest`.
    Join { target: TaskId, dest: Reg },
}

impl Task<'_> {
    #[inline]
    const fn empty() -> Self {
        Task {
            frames: StdVec::new(),
            program_counter: 0,
            code_end: 0,
            registers: Registers(StdVec::new()),
            reg_offset: 0,
            pending: None,
            state: TaskState::Root,
        }
    }

    #[inline]
    fn unwind(&mut self) {
        self.reg_offset = 0;
        self.frames.clear();
    }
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
    /// The task is parked on [`Pending::Io`]; it is a logic error to wake it
    /// without providing the respective [`IoResponse`]. Do note the program
    /// counter of the task is advanced on resume.
    Suspend(IoRequest),
    /// The task finished with [`CtrlSig`], optionally waking a joiner whose
    /// `join()` on this task was resolved eagerly.
    Terminal(CtrlSig, Option<TaskId>),
    /// The user has spawned a new concurrent task, with the given [`TaskId`].
    /// The driver _should_ give it an execution turn to avoid starvation.
    Spawn(TaskId),
    /// The task has joined another one, and must be parked until woken by a
    /// [`Self::Terminal`] with the [`TaskId`] of this task.
    Join,
    /// The task has forfeited its execution turn. The driver may park another
    /// one, or keep polling this if there are no other ready tasks.
    Yield,
}

/// These are the different signals emitted by the VM that cause a control flow
/// change. These must handled diffently according to the type of rule and other
/// considerations, so it is convenient to design the driver with different
/// states and event loops. Do note that any task may emit any of these.
#[derive(Debug)]
pub enum CtrlSig {
    /// The task has completed its execution. A root task has specific driver
    /// implications; a spawned one is completed and may be joined or dropped.
    End,
    /// Next record; the root task must be reset to the start of the rules by
    /// the driver. If this is a spawned task, it is immediately completed.
    Next,
    /// Next file; the root task must be reset to the start of the rules by
    /// the driver. If this is a spawned task, it is immediately completed.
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
            ctx: Task::empty(),
            global_reg_hwm: code.regs.hwm,
            symbols: code.symbols,
            record: Record::new(),
            rs_leftover: StdVec::new(),
            rs_regex_cache: None,
            dynamic_regex_cache: HashMap::new(),
            consts: code.consts,
            io: IoTable::new(),
            tasks: Thunderdome::new(),
            mode,
            metadata,
        }
    }

    /// Sets `ARGC` and `ARGV` before the program runs. `ARGV[0]` is the program name.
    pub fn set_argv<I, S>(&mut self, args: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<[u8]>,
    {
        self.symbols.set_argc_argv(args);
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

    pub fn has_live_tasks(&self) -> bool {
        self.tasks
            .iter()
            .any(|(_, task)| matches!(task.state, TaskState::Running | TaskState::Awaited(_)))
    }

    pub fn abort_live_tasks(&mut self) {
        self.tasks
            .retain(|_, task| !matches!(task.state, TaskState::Running | TaskState::Awaited(_)));
    }

    /// Creates a valid [`Task`] from a user routine.
    fn spawn_fun(&mut self, code: CodeRange, args: Range<Reg>, hwm_regs: u8) -> TaskId {
        let args = self.read_reg_range(args);
        let n_regs = hwm_regs as usize + 1;
        let task = Task {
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
            state: TaskState::Running,
        };
        TaskId(self.tasks.insert(task))
    }

    /// This is the entry point the VM offers to the runtime for execution. It
    /// advances `task` until it finishes or suspends. `wake` must be `None` if
    /// a task has not suspended, and otherwise the last emitted [`IoResponse`]
    /// of the last [`IoRequest`]. The VM handles the error handling logic and
    /// applies the result onto the program state.
    ///
    /// # Panics
    ///
    /// If `task` is invalid or removed, parked on an `join()` whose task hasn't
    /// completed, or if `wake` is mismatched for the pending operation.
    pub fn poll(
        &mut self,
        task: TaskId,
        bc: &Bytecode,
        wake: Option<std::io::Result<IoResponse>>,
    ) -> Result<Signal> {
        mem::swap(&mut self.ctx, &mut self.tasks[task.0]);
        assert!(
            !matches!(self.ctx.state, TaskState::Done(_)),
            "cannot poll a finished task",
        );
        let res = self
            .complete_pending(wake, &bc.metadata)
            .and_then(|()| self.eval_loop(task, &bc.code, &bc.metadata));
        match res {
            Ok(Signal::Terminal(..)) => {}
            Ok(_) => mem::swap(&mut self.tasks[task.0], &mut self.ctx),
            Err(_) => {
                self.finish_task(task, Value::new_unassigned());
            }
        }
        res
    }

    #[inline]
    fn finish(&mut self, task: TaskId, ctrl: CtrlSig, val: Value<'a>) -> Signal {
        Signal::Terminal(ctrl, self.finish_task(task, val))
    }

    /// Finalizes `self.ctx` after termination, delivering `val` straight into
    /// any parked joiner's destination register and removing awaited tasks
    /// immediately.
    fn finish_task(&mut self, task: TaskId, val: Value<'a>) -> Option<TaskId> {
        match self.ctx.state {
            TaskState::Root => {
                self.ctx.pending = None;
                self.ctx.registers.0.fill(Value::new_untyped());
                self.ctx.unwind();
                mem::swap(&mut self.tasks[task.0], &mut self.ctx);
                None
            }
            TaskState::Running => {
                self.ctx = Task::empty();
                self.tasks[task.0].state = TaskState::Done(val);
                None
            }
            TaskState::Awaited(waiter) => {
                self.ctx = Task::empty();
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

    /// Applies the answer to the installed task's pending request, if any.
    fn complete_pending(
        &mut self,
        wake: Option<std::io::Result<IoResponse>>,
        metadata: &[Option<MetaId>],
    ) -> Result<()> {
        match (self.ctx.pending.take(), wake) {
            (None, None) => Ok(()),
            (Some(Pending::Io(id)), Some(Ok(resp))) => {
                if let IoResponse::Write(buf) = resp {
                    self.io.recycle(id, buf);
                }
                self.ctx.program_counter += 1;
                Ok(())
            }
            (Some(Pending::Io(_)), Some(Err(e))) => {
                Err(InterpreterError::Io(self.get_span_opt(metadata), e))
            }
            (Some(Pending::Join { .. }), _) => {
                panic!("a task waiting on join cannot be polled before its target finishes")
            }
            (None, Some(_)) => panic!("completion delivered to a task that is not suspended"),
            (Some(Pending::Io(_)), None) => {
                panic!("a suspended task must be polled with its completion")
            }
        }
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
        while let Some(&instr) = bytecode.get(self.ctx.program_counter as usize)
            && self.ctx.program_counter < self.ctx.code_end
        {
            match instr {
                Instruction::LoadF { dest, arg, ty } => {
                    let place = self.get_val(arg, ty, metadata, Value::to_int)?;
                    let place = usize::try_from(place).map_err(|_| {
                        InterpreterError::NegativeField(self.get_span(metadata), place)
                    })?;
                    let val = match self.record.get_val(place, &mut self.symbols, self.mode) {
                        Ok(val) => val,
                        Err(e) => {
                            return Err(InterpreterError::Regex(self.get_span_opt(metadata), e));
                        }
                    };
                    self.write_reg(dest, val);
                }
                Instruction::Negation { dest, arg, ty } => {
                    let val = self.get_val(arg, ty, metadata, Value::to_bool)?;
                    self.write_reg(dest, !val);
                }
                Instruction::ToInt { dest, arg, ty } => {
                    let val = self.get_val(arg, ty, metadata, Value::to_num)?;
                    self.write_reg(dest, val);
                }
                Instruction::Negative { dest, arg, ty } => {
                    let val = self.get_val(arg, ty, metadata, Value::to_num)?;
                    self.write_reg(dest, -val);
                }
                Instruction::IncrementPost { dest, arg, ty }
                | Instruction::IncrementPre { dest, arg, ty }
                | Instruction::DecrementPost { dest, arg, ty }
                | Instruction::DecrementPre { dest, arg, ty } => {
                    let rhs = &Value::new_int(match instr {
                        Instruction::IncrementPost { .. } | Instruction::IncrementPre { .. } => 1,
                        _ => -1,
                    });
                    let is_post = matches!(
                        instr,
                        Instruction::IncrementPost { .. } | Instruction::DecrementPost { .. }
                    );

                    let (new_val, observed) = self.get_val(arg, *ty, metadata, |old_val| {
                        let new_val = rhs + old_val;
                        let observed = if is_post {
                            &Value::new_int(0) + old_val
                        } else {
                            new_val.clone()
                        };
                        (new_val, observed)
                    })?;
                    Place::new(arg, ty).write(self, new_val, self.get_span(metadata))?;
                    self.write_reg(dest, observed);
                }
                Instruction::CopyS { dest, arg, ty } => {
                    let val = self.get_val(arg, ty, metadata, Value::clone)?;
                    self.write_reg(dest, val);
                }
                Instruction::CopyA { dest, arg, ty } => {
                    let place = Place::new(arg, ty);
                    let val = self.get_array(place, metadata, |arr| Some(arr.clone()))?;
                    self.write_reg(dest, val);
                }
                Instruction::CopyP { dest, arg, ty } => {
                    let val = arg
                        .get_pure(ty, self, &mut MaybeUninit::uninit())
                        .cloned()
                        .map_err(|e| self.read_error(e, metadata))?;
                    self.write_reg(dest, val);
                }
                Instruction::Eq { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs == rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::NEq { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs != rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Gt { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs > rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Lt { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs < rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::LtE { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs <= rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::GtE { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs >= rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Matches { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.match_regex(lhs, tyl, rhs, tyr, metadata)?;
                    self.write_reg(dest, val);
                }
                Instruction::MatchesNot { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.match_regex(lhs, tyl, rhs, tyr, metadata)?;
                    self.write_reg(dest, !val);
                }
                Instruction::Add { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs + rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Subtract { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs - rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Multiply { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs * rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Divide { dest, lhs, rhs, tyl, tyr } => {
                    let Some(val) =
                        self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs / rhs)?
                    else {
                        return Err(InterpreterError::DivByZeroAttempted(
                            self.get_span(metadata),
                            self.get_val(lhs, tyl, metadata, Value::to_string)?,
                        ));
                    };

                    self.write_reg(dest, val);
                }
                Instruction::Raise { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs ^ rhs)?;
                    self.write_reg(dest, val);
                }
                Instruction::Modulo { dest, lhs, rhs, tyl, tyr } => {
                    let Some(val) =
                        self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| lhs % rhs)?
                    else {
                        return Err(InterpreterError::DivByZeroAttempted(
                            self.get_span(metadata),
                            self.get_val(lhs, tyl, metadata, Value::to_string)?,
                        ));
                    };

                    self.write_reg(dest, val);
                }
                Instruction::Concat { dest, lhs, rhs, tyl, tyr } => {
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        let mut buf =
                            RcVec::with_capacity(lhs.string_size_hint() + rhs.string_size_hint());
                        lhs.write_string(&mut buf);
                        rhs.write_string(&mut buf);
                        buf
                    })?;

                    self.write_reg(dest, val);
                }
                Instruction::IndexS { dest, arg, start, end, ty } => {
                    let key = self.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val = self.get_array(place, metadata, |arr| arr.get_array_elem(&key))?;

                    self.write_reg(dest, val);
                }
                Instruction::IndexA { dest, arg, start, end, ty } => {
                    let key = self.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val = self.get_array(place, metadata, |arr| arr.array_elem_aoa(key))?;

                    self.write_reg(dest, val);
                }
                Instruction::StoreS { dest, ty_place, var, arg, ty } => {
                    debug_assert!(matches!(ty_place, PlaceTy::UserVal | PlaceTy::BtInVal));
                    let val = self.get_val(arg, ty, metadata, Value::clone)?;

                    Place::new(var, ty_place).write(self, val.clone(), self.get_span(metadata))?;
                    self.write_reg(dest, val);
                }
                Instruction::StoreF { dest, src, arg, ty, tys } => {
                    let place = self.get_val(src, tys, metadata, Value::to_int)?;
                    let place = usize::try_from(place).map_err(|_| {
                        InterpreterError::NegativeField(self.get_span(metadata), place)
                    })?;
                    let val = self.get_val(arg, ty, metadata, Value::clone)?;

                    self.record
                        .write_field(val.clone(), place, &mut self.symbols, self.mode)
                        .map_err(|e| InterpreterError::Regex(self.get_span_opt(metadata), e))?;

                    self.write_reg(dest, val);
                }
                Instruction::Insert { dest, lhs, rhs, start, end, tyl, tyr } => {
                    let key = self.make_array_key(start, end);
                    let val = self.get_val(rhs, tyr, metadata, Value::clone)?;
                    let place = Place::new(lhs, tyl);

                    self.get_array(place, metadata, |arr| arr.array_insert(key, val.clone()))?;
                    self.write_reg(dest, val);
                }
                Instruction::DeleteA { arg, ty } => {
                    // Remember typedness
                    self.get_array(Place::new(arg, ty), metadata, Value::reset_array)?;
                }
                Instruction::DeleteP { arg, ty, start, end } => {
                    let key = self.make_array_key(start, end);
                    // Forget typedness
                    self.get_array(Place::new(arg, ty), metadata, |arr| arr.array_remove(&key))?;
                }
                Instruction::ForInKeys { dest, arg, ty } => {
                    let keys = self.get_array(Place::new(arg, ty), metadata, Value::array_keys)?;
                    self.write_reg(dest, keys);
                }
                Instruction::ForInNext { cond, key, keys, idx } => {
                    let i = self.read_reg(idx).to_num() as usize;
                    match self.read_reg(keys).key_at(i) {
                        Some(elem) => {
                            self.write_reg(key, elem);
                            self.write_reg(idx, Value::new_num((i + 1) as f64));
                            self.write_reg(cond, Value::new_int(1));
                        }
                        None => self.write_reg(cond, Value::new_int(0)),
                    }
                }
                Instruction::In { dest, lhs, rhs, tyr, tyl } => {
                    let key = self.get_val(rhs, tyr, metadata, Value::clone)?;
                    let key = key.to_bytes();
                    let place = Place::new(lhs, tyl);
                    let val = self.get_array(place, metadata, |arr| arr.has_array_elem(&key))?;

                    self.write_reg(dest, val);
                }
                Instruction::InA { dest, arg, start, end, ty } => {
                    let key = self.make_array_key(start, end);
                    let place = Place::new(arg, ty);
                    let val = self.get_array(place, metadata, |arr| arr.has_array_elem(&key))?;

                    self.write_reg(dest, val);
                }
                Instruction::ConcatMany { dest, start, end } => {
                    let args = self.read_reg_range(start..end);
                    let mut buf = RcVec::with_capacity(4 * args.len()); // Heuristic

                    for arg in args {
                        arg.write_string(&mut buf);
                    }
                    self.write_reg(dest, Value::new_string(buf));
                }
                Instruction::IntrinsicCall { dest, start, end, fun } => {
                    let args = self.read_reg_range(start..end);

                    match self.call_builtin(fun, args) {
                        Ok(val) => self.write_reg(dest, val),
                        Err(err) => {
                            return Err(err.into_interpreter_error(self.get_span(metadata)));
                        }
                    }
                }
                Instruction::OutputCall { start, end, cmd, redir } => {
                    if let Some(req) = self.print_req(start, end, cmd, redir, metadata)? {
                        let IoRequest::Write { id, .. } = req else {
                            unreachable!()
                        };
                        self.ctx.pending = Some(Pending::Io(id));
                        return Ok(Signal::Suspend(req));
                    }
                }
                Instruction::UserCall { dest, start, end, name } => {
                    self.user_call(dest, start, end, name, metadata)?;
                    continue;
                }
                Instruction::IndirectCall { dest, start, end, name, ty } => {
                    let name = self.get_val(name, ty, metadata, Value::to_string)?;
                    // TODO: Proper parsing, catch indirect calls to built-ins,
                    //       native funs.
                    let (namespace, literal) = name.split_once("::").unwrap_or(("awk", &name));
                    let Some((name, _)) = self.symbols.functions.lookup(Identifier {
                        namespace: StaticInterner::intern_ident(namespace),
                        literal: StaticInterner::intern_ident(literal),
                    }) else {
                        return Err(InterpreterError::UnknownIndFunction(
                            self.get_span(metadata),
                            name,
                        ));
                    };

                    self.user_call(dest, start, end, name, metadata)?;
                    continue;
                }
                Instruction::SpawnUserTask { dest, start, end, name } => {
                    let Function { hwm_regs, code, .. } =
                        self.get_user_fun(name, metadata, end.0 - start.0)?;

                    let task = self.spawn_fun(code.clone(), start..end, hwm_regs);
                    self.write_reg(dest, Value::new_num(f64::from_bits(task.0.to_bits())));

                    self.ctx.program_counter += 1;
                    return Ok(Signal::Spawn(task));
                }
                Instruction::JoinTask { dest, arg, ty } => {
                    // this is a bit hacky lol
                    let val = self.get_val(arg, ty, metadata, |x| x.to_num().to_bits())?;
                    let Some(id) = thunderdome::Index::from_bits(val) else {
                        return Err(InterpreterError::InvalidTask(self.get_span(metadata)));
                    };
                    let target_id = TaskId(id);
                    if target_id == current {
                        return Err(InterpreterError::SelfJoin(self.get_span(metadata)));
                    }
                    let Some(target) = self.tasks.get_mut(id) else {
                        return Err(InterpreterError::InvalidTask(self.get_span(metadata)));
                    };
                    match target.state {
                        TaskState::Running => {
                            target.state = TaskState::Awaited(current);
                            self.ctx.pending = Some(Pending::Join { target: target_id, dest });
                            return Ok(Signal::Join);
                        }
                        TaskState::Root | TaskState::Awaited(_) => {
                            return Err(InterpreterError::InvalidTask(self.get_span(metadata)));
                        }
                        TaskState::Done(_) => {
                            let TaskState::Done(val) = self.tasks.remove(id).unwrap().state else {
                                unreachable!()
                            };
                            self.write_reg(dest, val);
                        }
                    }
                }
                Instruction::Yield { dest } => {
                    self.write_reg(dest, Value::new_unassigned());
                    self.ctx.program_counter += 1;
                    return Ok(Signal::Yield);
                }
                Instruction::Jump { to: Label(label) } => {
                    self.ctx.program_counter = label;
                    continue;
                }
                Instruction::Branch { then_label, else_label, condition } => {
                    if self.read_reg(condition).to_bool() {
                        self.ctx.program_counter = then_label.0;
                    } else {
                        self.ctx.program_counter = else_label.0;
                    }
                    continue;
                }
                Instruction::Exit { arg, ty } => {
                    let val = self.get_val(arg, ty, metadata, Value::to_int)?;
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
                    let val = self.get_val(arg, ty, metadata, Value::clone)?;
                    let Some(val) = self.ret(val) else {
                        continue;
                    };
                    return Ok(self.finish(current, CtrlSig::End, val));
                }
                Instruction::ReturnUnassigned => {
                    if self.ret(Value::new_unassigned()).is_none() {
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
                Instruction::GetlineInput { .. } => todo!(),
                Instruction::GetlineFile { .. } => todo!(),
                Instruction::GetlinePipe { .. } => todo!(),
                Instruction::GetlineCoproc { .. } => todo!(),
                Instruction::PlacingCall { .. } => todo!(),
            }
            self.ctx.program_counter += 1;
        }
        Ok(self.finish(current, CtrlSig::End, Value::new_unassigned()))
    }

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

    fn match_regex(
        &mut self,
        lhs: Arg,
        tyl: ArgTy,
        rhs: Arg,
        tyr: ArgTy,
        metadata: &[Option<MetaId>],
    ) -> Result<bool> {
        let pattern = self.get_val(rhs, tyr, metadata, Value::clone)?;
        let pattern = self.regex_for(&pattern);
        let mode = self.mode;
        self.get_val(lhs, tyl, metadata, |lhs| lhs.matches_regex(&pattern, mode))?
            .map_err(|e| InterpreterError::Regex(self.get_span_opt(metadata), e))
    }

    fn regex_for(&mut self, pattern: &Value<'a>) -> Rc<AwkRegex> {
        if let Some(regex) = pattern.as_regex() {
            return regex.clone();
        }
        let bytes = pattern.to_bytes();
        if let Some(regex) = self.dynamic_regex_cache.get(bytes.as_ref()) {
            return regex.clone();
        }
        if self.dynamic_regex_cache.len() >= DYNAMIC_REGEX_CACHE_LIMIT {
            self.dynamic_regex_cache.clear();
        }
        let source = pattern.regex_source(self.mode);
        let regex = Rc::new(AwkRegex::new(source.as_ref().into()));
        self.dynamic_regex_cache
            .insert(bytes.into_owned(), regex.clone());
        regex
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

    fn read_error(&self, err: ReadError, metadata: &[Option<MetaId>]) -> InterpreterError {
        match err {
            ReadError::NotScalar => InterpreterError::ScalarUseOfArrary(self.get_span(metadata)),
            ReadError::Regex(e) => InterpreterError::Regex(self.get_span_opt(metadata), e),
        }
    }

    /// Reads and triggers side-effects of built-in variables on read.
    ///
    /// Splitting the record to count its fields fails if `FS` or `FPAT` is
    /// not a valid regex.
    pub fn sync_nf_read(&mut self) -> std::result::Result<Value<'a>, RegexError> {
        // Materialize fields if record is unsplit
        self.record.nf(&mut self.symbols, self.mode)
    }

    /// Assigns `value` to `var` as `-v var=value` does, before any rule runs.
    /// The value is a numeric string if it looks like a number, and a built-in
    /// variable gets the same side effects as when the program assigns it.
    pub fn assign_variable(&mut self, var: Variable, value: &[u8]) -> Result<(), AssignError> {
        let val = Value::new_input_string(value.into());
        match BuiltInVar::try_from(&var) {
            Ok(sys) if !sys.is_always_scalar() => Err(AssignError::Array(sys.to_string())),
            Ok(sys) => {
                // Only an invalid value fails here, and the error says so
                // without pointing into the program.
                let span = AriadneSpan(FileCache::Cli(0), Span::default());
                self.sync_btin_write(sys, val, span)
                    .map_err(AssignError::Invalid)
            }
            Err(ident) if self.symbols.is_user_fun(ident) => Err(AssignError::Function(
                StaticInterner::resolve_ident(ident.literal, str::to_string),
            )),
            Err(ident) => {
                let var = self.symbols.register_user_var(ident);
                *self.symbols.user_mut(var) = val;
                Ok(())
            }
        }
    }

    /// Writes and triggers side-effects of built-in variables on write.
    pub fn sync_btin_write(
        &mut self,
        sys: BuiltInVar,
        val: Value<'a>,
        span: AriadneSpan,
    ) -> Result<()> {
        // A new FS, RS, FPAT or FIELDWIDTHS only applies from the next record on:
        // split the current record with the old settings before they change.
        if matches!(
            sys,
            BuiltInVar::Fs | BuiltInVar::Rs | BuiltInVar::Fpat | BuiltInVar::Fieldwidths
        ) {
            self.record
                .nf(&mut self.symbols, self.mode)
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
                    .resize(n, &mut self.symbols, self.mode)
                    .map_err(|e| InterpreterError::Regex(Some(span), e))?;
                return Ok(()); // auto-updated
            }
            BuiltInVar::Fs => {
                self.record
                    .enable_fs_splitting(&val, &self.symbols.rs, self.mode);
            }
            BuiltInVar::Rs => self.record.sync_rs_splitting(&val),
            BuiltInVar::Fpat => self.record.enable_fpat_splitting(),
            BuiltInVar::Fieldwidths => self
                .record
                .enable_fieldwidths_splitting(&val)
                .map_err(|()| InterpreterError::InvalidFieldwidths(span))?,
            _ => {}
        }
        *self.symbols.get_btin_mut(sys) = val;
        Ok(())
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

        let stdout = self.io.stdout();
        let stream = self.io.get_mut(stdout);
        let flush = stream.fill_with(|buf| {
            if matches!(fun, Command::Printf) {
                let (fmt, args) = range.split_first().ok_or(FormatError::NoFormat)?;
                return printf::format(&fmt.to_bytes(), args, self.mode, buf);
            }
            if range.is_empty() {
                buf.extend_from_slice(self.record.raw());
            } else {
                let mut ofs = SmallVec::<[u8; 16]>::new_const();
                self.symbols.ofs.write_string(&mut ofs);

                let mut range = range.iter();
                if let Some(reg) = range.next() {
                    reg.write_string(buf);
                }
                for reg in range {
                    buf.extend_from_slice(&ofs);
                    reg.write_string(buf);
                }
            }
            self.symbols.ors.write_string(buf);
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
                self.symbols.subsep.write_string(&mut buf);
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
        let Some(&Some(ref fun @ Function { arity, .. })) = self.symbols.functions.get_index(name)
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
        let id = metadata[self.ctx.program_counter as usize]?;
        self.metadata.get(id).map(|(_, span)| span.clone())
    }

    fn get_span(&self, metadata: &[Option<MetaId>]) -> AriadneSpan {
        self.get_span_opt(metadata)
            .unwrap_or_else(|| AriadneSpan(FileCache::Cli(0), Span::default()))
    }
}

impl<'a> Registers<'a> {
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
        self.0[dest.0 as usize + offset as usize] = src;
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
        intrp: &'v mut Interpreter<'a>,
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
        intrp: &mut Interpreter<'a>,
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
        intrp: &'v mut Interpreter<'a>,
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
            ArgTy::Cnt => &intrp.consts.0[unsafe { self.cnt.0 } as usize],
            // SAFETY: tag is `UserVal`, so `usr` is the initialized field.
            ArgTy::UserVal => intrp.symbols.user(unsafe { self.usr }),
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => {
                stack_space.write(intrp.sync_nf_read().map_err(ReadError::Regex)?)
            }
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal => intrp.symbols.get_btin(unsafe { self.sys }),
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
        intrp: &mut Interpreter<'a>,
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
            ArgTy::UserVal => intrp.symbols.user_mut(unsafe { self.usr }),
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => {
                stack_space.write(intrp.sync_nf_read().map_err(ReadError::Regex)?)
            }
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal => intrp.symbols.get_btin_mut(unsafe { self.sys }),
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
        intrp: &'v Interpreter<'a>,
        stack_space: &'v MaybeUninit<Value<'a>>,
    ) -> &'v Value<'a> {
        // Union reads rely on the same (arg, tag) invariant as `get_pure`.
        match ty {
            // SAFETY: tag is `Reg`, so `reg` is the initialized field.
            ArgTy::Reg => intrp.read_reg(unsafe { self.reg }),
            // SAFETY: the caller's `prepare` with this `ty` wrote `stack_space`.
            ArgTy::Imm => unsafe { stack_space.assume_init_ref() },
            // SAFETY: tag is `Cnt`, so `cnt` is the initialized field.
            ArgTy::Cnt => &intrp.consts.0[unsafe { self.cnt.0 } as usize],
            // SAFETY: tag is `UserVal`, so `usr` is the initialized field.
            ArgTy::UserVal => intrp.symbols.user(unsafe { self.usr }),
            // SAFETY: tag is `BtInVal`; for `NF`, the caller's `prepare` wrote `stack_space`.
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => unsafe {
                stack_space.assume_init_ref()
            },
            // SAFETY: tag is `BtInVal`, so `sys` holds a valid `BuiltInVar`.
            ArgTy::BtInVal => intrp.symbols.get_btin(unsafe { self.sys }),
        }
    }
}

impl Place {
    #[inline(always)]
    const fn new(arg: Arg, ty: PlaceTy) -> Self {
        Self { arg, ty }
    }

    /// Forces array typeck and returns the resolved place.
    fn array<'v, 'a>(self, intrp: &'v mut Interpreter<'a>) -> Option<&'v mut Value<'a>> {
        // `Place` is built from an instruction's (arg, `PlaceTy`) pair, and the
        // lowering only writes the union field matching that tag.
        match self.ty {
            // SAFETY: tag is `Reg`, so `arg.reg` is the initialized field.
            PlaceTy::Reg => intrp.read_reg_mut(unsafe { self.arg.reg }),
            // SAFETY: tag is `UserVal`, so `arg.usr` is the initialized field.
            PlaceTy::UserVal => intrp.symbols.user_mut(unsafe { self.arg.usr }),
            // SAFETY: tag is `BtInVal`, so `arg.sys` holds a valid `BuiltInVar`.
            PlaceTy::BtInVal if unsafe { self.arg.sys }.is_always_scalar() => return None,
            // SAFETY: tag is `BtInVal`, so `arg.sys` holds a valid `BuiltInVar`.
            PlaceTy::BtInVal => intrp.symbols.get_btin_mut(unsafe { self.arg.sys }),
        }
        .array_context()
    }

    #[inline(always)]
    fn write<'a>(
        self,
        intrp: &mut Interpreter<'a>,
        val: Value<'a>,
        span: AriadneSpan,
    ) -> Result<()> {
        // Same (arg, `PlaceTy`) invariant as in `Place::array`.
        match self.ty {
            PlaceTy::Reg => {
                // SAFETY: tag is `Reg`, so `arg.reg` is the initialized field.
                *intrp.read_reg_mut(unsafe { self.arg.reg }) = val;
                Ok(())
            }
            PlaceTy::UserVal => {
                // SAFETY: tag is `UserVal`, so `arg.usr` is the initialized field.
                let var = intrp.symbols.user_mut(unsafe { self.arg.usr });
                if var.is_array() {
                    return Err(InterpreterError::ScalarUseOfArrary(span));
                }
                *var = val;
                Ok(())
            }
            // SAFETY: tag is `BtInVal`, so `arg.sys` holds a valid `BuiltInVar`.
            PlaceTy::BtInVal => intrp.sync_btin_write(unsafe { self.arg.sys }, val, span),
        }
    }
}

impl CodeRange {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
