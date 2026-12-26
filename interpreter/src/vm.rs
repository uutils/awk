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
mod subst;
mod symbols;
#[cfg(test)]
mod tests;
pub mod types;

use std::{
    iter,
    mem::{self, MaybeUninit},
    ops::Range,
    vec::Vec as StdVec,
};

use bumpalo::{Bump, collections::Vec};
use hashbrown::HashMap;
use memchr::memmem;
use minrx::{Match, RegexError};
use parser::{
    AriadneSpan, BuiltinFunction, Command, FileCache, Identifier, MetaId, MetadataStore,
    Redirection, Span, StaticInterner, Variable,
};
pub use printf::FormatError;
use rc_vec::RcVec;
use smallvec::SmallVec;
pub use symbols::SymbolTable;

use crate::{
    AssignError, InterpreterError,
    builtins::require_args,
    io::IoTable,
    ir::{
        Arg, ArgTy, BuiltInVar, Instruction, IxWidth, Label, PlaceTy, Reg, RegWidth, UserNonLocal,
        lower::{Bytecode, CodeGen},
    },
    vm::{
        io::{IoRequest, IoResponse, StreamId},
        subst::{Escapes, Replacement, Which},
        symbols::Record,
        types::{Value, VecAdaptor},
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
pub struct Interpreter<'a> {
    ctx: Task<'a>,
    global_reg_hwm: RegWidth,
    pub(crate) symbols: SymbolTable<'a>,
    pub(crate) record: Record,
    /// Unconsumed input left after a regexp `RS` match; cleared on each new file.
    rs_leftover: StdVec<u8>,
    /// Cached regexp `Value` for multi-character `RS`; invalidated when `RS` changes.
    rs_regex_cache: Option<Value<'a>>,
    dynamic_regex_cache: HashMap<StdVec<u8>, Value<'a>>,
    subst_buf: StdVec<u8>,
    consts: Consts<'a>,
    io: IoTable,
    mode: ExecMode,
    metadata: MetadataStore<AriadneSpan>,
}

const DYNAMIC_REGEX_CACHE_LIMIT: usize = 256;

/// An independent flow of execution. These are created by the VM's
/// [`Interpreter::spawn`] and can coexist.
pub struct Task<'a> {
    frames: StdVec<CallFrame>,
    program_counter: IxWidth,
    code_end: IxWidth,
    registers: Registers<'a>,
    reg_offset: IxWidth,
    pending: Option<Pending>,
}

/// Some information about the state the VM needs to update after an I/O
/// operation.
#[derive(Clone, Copy, Debug)]
enum Pending {
    /// Any request that does not need further processing.
    Generic,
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
        }
    }

    /// Points a finished task at a new chunk of code, keeping its allocations.
    /// This is what a driver that runs the same rules for every record should
    /// use rather than spawning a new task each time.
    #[inline]
    pub fn recycle(&mut self, code: CodeRange) {
        self.program_counter = code.0.start;
        self.code_end = code.0.end;
        self.pending = None;
        self.unwind();
    }

    /// Whether the task is suspended and waiting for an [`IoResponse`].
    #[inline]
    pub const fn is_suspended(&self) -> bool {
        self.pending.is_some()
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
    Suspend(IoRequest),
    Terminal(CtrlSig),
}

/// These are the different signals emitted by the VM that cause a control flow
/// change. These must handled diffently according to the type of rule and other
/// considerations, so it is convenient to design the driver with different
/// states and event loops.
#[derive(Debug)]
pub enum CtrlSig {
    End,
    Next,
    NextFile,
    /// `None` for an `exit` without a status.
    Exit(Option<i32>),
}

#[derive(Debug)]
pub struct Registers<'a>(StdVec<Value<'a>>);

/// This is the information the VM needs to know ahead-of-time before executing
/// a call into a user function. Notably, its arity, how many registers to
/// reserve and its bytecode slice.
#[derive(Debug)]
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
            subst_buf: StdVec::new(),
            consts: code.consts,
            io: IoTable::new(),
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
    /// necessary to call if a finished task can be [`Task::recycle`]d.
    pub fn spawn(&self, code: CodeRange) -> Task<'a> {
        let n_regs = self.global_reg_hwm as usize + 1;
        Task {
            frames: StdVec::new(),
            program_counter: code.0.start,
            code_end: code.0.end,
            registers: Registers(vec![Value::new_untyped(); n_regs]),
            reg_offset: 0,
            pending: None,
        }
    }

    /// This is the entry point the VM offers to the runtime for execution. It
    /// advances `task` until it finishes or suspends. `wake` must be `None` if
    /// a task has not suspended, and otherwise the last emitted [`IoResponse`]
    /// of the last [`IoRequest`]. The VM handles the error handling logic and
    /// applies the result onto the program state.
    pub fn poll(
        &mut self,
        task: &mut Task<'a>,
        bc: &Bytecode,
        wake: Option<std::io::Result<IoResponse>>,
    ) -> Result<Signal> {
        mem::swap(&mut self.ctx, task);
        let res = self
            .complete_pending(wake, &bc.metadata)
            .and_then(|()| self.run_chunk(&bc.code, &bc.metadata));
        mem::swap(&mut self.ctx, task);
        res
    }

    fn run_chunk(&mut self, bytecode: &[Instruction], metadata: &[MetaId]) -> Result<Signal> {
        let sig = self.eval_loop(bytecode, metadata);
        if let Ok(Signal::Terminal(_)) = sig {
            self.ctx.unwind();
        }
        sig
    }

    /// Applies the answer to the installed task's pending request, if any.
    fn complete_pending(
        &mut self,
        wake: Option<std::io::Result<IoResponse>>,
        metadata: &[MetaId],
    ) -> Result<()> {
        match (self.ctx.pending.take(), wake) {
            (None, None) => Ok(()),
            (Some(Pending::Generic), Some(Ok(_))) => {
                self.ctx.program_counter += 1;
                Ok(())
            }
            (Some(_), Some(Err(e))) => Err(InterpreterError::Io(self.get_span(metadata), e)),
            (None, Some(_)) => panic!("completion delivered to a task that is not suspended"),
            (Some(_), None) => panic!("a suspended task must be polled with its completion"),
        }
    }

    /// This giant function executes instructions. Right now it handles
    /// instruction fetch and decode; operator fetch and decode; and includes
    /// all instruction handlers. We really want to move this to computed goto
    /// by using tail-calls into a handler table, but the feature is yet to be
    /// finished.
    fn eval_loop(&mut self, bytecode: &[Instruction], metadata: &[MetaId]) -> Result<Signal> {
        while let Some(&instr) = bytecode.get(self.ctx.program_counter as usize)
            && self.ctx.program_counter < self.ctx.code_end
        {
            match instr {
                Instruction::TouchF { dest, arg, ty } => {
                    let place = self.get_val(arg, ty, metadata, Value::to_int)?;
                    let place = usize::try_from(place).map_err(|_| {
                        InterpreterError::NegativeField(self.get_span(metadata), place)
                    })?;
                    let val = self
                        .record
                        .touch_field(place, &mut self.symbols, self.mode)
                        .map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))?;
                    self.write_reg(dest, val);
                }
                Instruction::LoadF { dest, arg, ty } => {
                    let place = self.get_val(arg, ty, metadata, Value::to_int)?;
                    let place = usize::try_from(place).map_err(|_| {
                        InterpreterError::NegativeField(self.get_span(metadata), place)
                    })?;
                    let val = match self.record.get_val(place, &mut self.symbols, self.mode) {
                        Ok(val) => val,
                        Err(e) => return Err(InterpreterError::Regex(self.get_span(metadata), e)),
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
                        .map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))?;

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
                Instruction::IntrinsicCall {
                    dest,
                    start,
                    end,
                    fun: fun @ (BuiltinFunction::Sub | BuiltinFunction::Gsub),
                } => {
                    let target = self
                        .scalar_args(start..end, 2, 3, metadata)?
                        .get(2)
                        .cloned();
                    let count = match target {
                        Some(target) => self.substitute(fun, start, &target, metadata)?.0,
                        None => self.substitute_record(fun, start, metadata)?,
                    };
                    self.write_reg(dest, count as f64);
                }
                Instruction::IntrinsicCall { dest, start, end, fun: BuiltinFunction::Gensub } => {
                    let val = self.gensub(start..end, metadata)?;
                    self.write_reg(dest, val);
                }
                Instruction::PlacingCall { dest, start, end, place, ty, fun } => {
                    self.scalar_args(start..end, 2, 2, metadata)?;
                    let target = self.get_val(place, *ty, metadata, Value::clone)?;
                    let (count, new) = self.substitute(fun.into(), start, &target, metadata)?;
                    if let Some(new) = new {
                        Place::new(place, ty).write(self, new, self.get_span(metadata))?;
                    }
                    self.write_reg(dest, count as f64);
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
                        self.ctx.pending = Some(Pending::Generic);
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
                    return Ok(Signal::Terminal(CtrlSig::Exit(Some(val))));
                }
                Instruction::ExitKeep => return Ok(Signal::Terminal(CtrlSig::Exit(None))),
                Instruction::Return { arg, ty } => {
                    let val = self.get_val(arg, ty, metadata, Value::clone)?;
                    self.ret(val);
                    continue;
                }
                Instruction::ReturnUnassigned => {
                    self.ret(Value::new_unassigned());
                    continue;
                }
                Instruction::Next => return Ok(Signal::Terminal(CtrlSig::Next)),
                Instruction::NextFile => return Ok(Signal::Terminal(CtrlSig::NextFile)),
                Instruction::GetlineInput { .. } => todo!(),
                Instruction::GetlineFile { .. } => todo!(),
                Instruction::GetlinePipe { .. } => todo!(),
                Instruction::GetlineCoproc { .. } => todo!(),
            }
            self.ctx.program_counter += 1;
        }
        Ok(Signal::Terminal(CtrlSig::End))
    }

    /// Convenience wrapper to add errors from context metadata.
    #[inline(always)]
    fn get_val<T>(
        &mut self,
        arg: Arg,
        ty: ArgTy,
        metadata: &[MetaId],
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
        metadata: &[MetaId],
    ) -> Result<bool> {
        let pattern = self.get_val(rhs, tyr, metadata, Value::clone)?;
        let pattern = self.regex_for(pattern);
        let mode = self.mode;
        let icase = self.symbols.ignore_case(mode);
        self.get_val(lhs, tyl, metadata, |lhs| {
            lhs.matches_regex(&pattern, mode, icase)
        })?
        .map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))
    }

    fn scalar_args(
        &self,
        args: Range<Reg>,
        min: u8,
        max: u8,
        metadata: &[MetaId],
    ) -> Result<&[Value<'a>]> {
        let args = require_args(self.read_reg_range(args), min, max)
            .map_err(|e| e.into_interpreter_error(self.get_span(metadata)))?;
        if args.iter().any(Value::is_array) {
            return Err(InterpreterError::ScalarUseOfArrary(self.get_span(metadata)));
        }
        Ok(args)
    }

    fn substitute(
        &mut self,
        fun: BuiltinFunction,
        args: Reg,
        target: &Value<'a>,
        metadata: &[MetaId],
    ) -> Result<(usize, Option<Value<'a>>)> {
        let mut out = RcVec::new();
        let count = self
            .sub_into(fun, args, &target.to_bytes(), &mut out)
            .map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))?;
        let new = (count > 0).then(|| {
            if target.is_regex() {
                Value::new_regex(out)
            } else {
                Value::new_string(out)
            }
        });
        Ok((count, new))
    }

    fn substitute_record(
        &mut self,
        fun: BuiltinFunction,
        args: Reg,
        metadata: &[MetaId],
    ) -> Result<usize> {
        let mut out = mem::take(&mut self.subst_buf);
        out.clear();
        let record = mem::take(&mut self.record);
        let count = self.sub_into(fun, args, record.raw(), &mut out);
        self.record = record;
        if let Ok(1..) = count {
            self.record.swap_raw(&mut out);
        }
        self.subst_buf = out;
        count.map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))
    }

    fn gensub(&mut self, args: Range<Reg>, metadata: &[MetaId]) -> Result<Value<'a>> {
        let start = args.start;
        let args = self.scalar_args(args, 3, 4, metadata)?;
        let how = &args[2];
        let which = match (how.as_str(), how.to_num()) {
            (Some([b'g' | b'G', ..]), _) if !how.is_regex() => Which::All,
            (_, n) if n.is_nan() => Which::Nth(u64::MAX),
            (_, n) => Which::Nth(n.max(1.) as u64),
        };
        let target = args.get(3).cloned();

        let mut out = RcVec::new();
        let record = mem::take(&mut self.record);
        let subject = match &target {
            Some(target) => target.to_bytes(),
            None => record.raw().into(),
        };
        let count = self.substitute_into(start, Escapes::Gensub, which, &subject, &mut out);
        drop(subject);
        self.record = record;

        match (count, target) {
            (Ok(1..), _) => Ok(Value::new_string(out)),
            (Ok(0), Some(target)) => Ok(target.into_text()),
            (Ok(0), None) => self.record.get_val(0, &mut self.symbols, self.mode),
            (Err(e), _) => Err(e),
        }
        .map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))
    }

    fn sub_into(
        &mut self,
        fun: BuiltinFunction,
        args: Reg,
        subject: &[u8],
        out: &mut impl VecAdaptor<u8>,
    ) -> Result<usize, RegexError> {
        let escapes = if self.mode == ExecMode::Posix {
            Escapes::Posix
        } else {
            Escapes::Sub
        };
        let which = if matches!(fun, BuiltinFunction::Sub) {
            Which::Nth(1)
        } else {
            Which::All
        };
        self.substitute_into(args, escapes, which, subject, out)
    }

    fn substitute_into(
        &mut self,
        args: Reg,
        escapes: Escapes,
        which: Which,
        subject: &[u8],
        out: &mut impl VecAdaptor<u8>,
    ) -> Result<usize, RegexError> {
        let pattern = self.read_reg(args).clone();
        let pattern = self.regex_for(pattern);
        let mode = self.mode;
        let icase = self.symbols.ignore_case(mode);
        let replacement = self.read_reg(Reg(args.0 + 1)).to_bytes();
        let replacement = Replacement::parse(&replacement, escapes);

        if let Some(text) = pattern.literal_regex(icase) {
            let matches = memmem::find_iter(subject, text)
                .map(|start| Ok(Match { start, end: start + text.len() }));
            let groups_of = |m: Match| Ok(subst::no_groups(&subject[m.start..m.end]));
            return subst::substitute(matches, &replacement, which, subject, groups_of, out);
        }
        let Some(regex) = pattern.regex(mode, icase)? else {
            unreachable!("`regex_for` returns a regex")
        };
        if !replacement.has_groups() {
            let groups_of = |m: Match| Ok(subst::no_groups(&subject[m.start..m.end]));
            let matches = regex.find_iter(subject);
            return subst::substitute(matches, &replacement, which, subject, groups_of, out);
        }

        let Some((first, groups)) = pattern.first_groups(subject, mode, icase)? else {
            return Ok(0);
        };
        let rest = regex.find_iter(subject);
        let rest = rest.skip_while(|m| matches!(m, Ok(m) if *m == first));
        let matches = iter::once(Ok(first)).chain(rest);
        let groups_of = |m| {
            if m == first {
                Ok(groups)
            } else {
                pattern.later_groups(subject, m, mode, icase)
            }
        };
        subst::substitute(matches, &replacement, which, subject, groups_of, out)
    }

    fn regex_for(&mut self, pattern: Value<'a>) -> Value<'a> {
        if pattern.is_regex() {
            return pattern;
        }
        let bytes = pattern.to_bytes();
        if let Some(regex) = self.dynamic_regex_cache.get(bytes.as_ref()) {
            return regex.clone();
        }
        if self.dynamic_regex_cache.len() >= DYNAMIC_REGEX_CACHE_LIMIT {
            self.dynamic_regex_cache.clear();
        }
        let regex = Value::new_regex(pattern.regex_source(self.mode).as_ref().into());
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
        metadata: &[MetaId],
        f: impl FnOnce(&Value<'a>, &Value<'a>) -> T,
    ) -> Result<T> {
        match Arg::get_val2(lhs, tyl, rhs, tyr, self, f) {
            Ok(x) => Ok(x),
            Err(e) => Err(self.read_error(e, metadata)),
        }
    }

    fn read_error(&self, err: ReadError, metadata: &[MetaId]) -> InterpreterError {
        let span = self.get_span(metadata);
        match err {
            ReadError::NotScalar => InterpreterError::ScalarUseOfArrary(span),
            ReadError::Regex(e) => InterpreterError::Regex(span, e),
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
        let var = match var {
            Variable::Ignorecase if self.mode == ExecMode::Posix => Variable::User(Identifier {
                namespace: StaticInterner::awk_ident(),
                literal: StaticInterner::intern_ident("IGNORECASE"),
            }),
            var => var,
        };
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
                .map_err(|e| InterpreterError::Regex(span.clone(), e))?;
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
                    .map_err(|e| InterpreterError::Regex(span, e))?;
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
        metadata: &[MetaId],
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

    fn ret(&mut self, val: Value<'a>) {
        let Some(CallFrame { ret_addr, ret_dest, prev_code_end, prev_reg_offset }) =
            self.ctx.frames.pop()
        else {
            unreachable!()
        };

        self.ctx.registers.write(ret_dest, prev_reg_offset, val);
        self.ctx.program_counter = ret_addr;
        self.ctx.code_end = prev_code_end;
        self.ctx.reg_offset = prev_reg_offset;
    }

    /// Formats a `print` or `printf` straight into the stream's buffer and returns
    /// a write request only when the stream's flush policy says the bytes are due.
    fn print_req(
        &mut self,
        start: Reg,
        end: Reg,
        fun: Command,
        redir: Option<Redirection>,
        metadata: &[MetaId],
    ) -> Result<Option<IoRequest>> {
        let None = redir else { todo!() };
        let offset = self.ctx.reg_offset;
        let range = self.ctx.registers.get_range(start..end, offset);

        let stream = self.io.get_mut(StreamId::STDOUT);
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
            Ok(flush) => Ok(flush.map(|buf| IoRequest::Write { id: StreamId::STDOUT, buf })),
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

    fn user_call(
        &mut self,
        dest: Reg,
        start: Reg,
        end: Reg,
        name: UserNonLocal,
        metadata: &[MetaId],
    ) -> Result<()> {
        let reg_offset = start.0 as IxWidth + self.ctx.reg_offset;
        let Some(&Some(Function { arity, hwm_regs, ref code })) =
            self.symbols.functions.get_index(name)
        else {
            return Err(InterpreterError::UnknownFunction(self.get_span(metadata)));
        };
        let call_arity = end.0 - start.0;

        if arity < call_arity {
            return Err(InterpreterError::ArityMismatch(
                self.get_span(metadata),
                arity,
                call_arity,
            ));
        }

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

    fn get_span(&self, metadata: &[MetaId]) -> AriadneSpan {
        self.metadata[metadata[self.ctx.program_counter as usize]].clone()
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
