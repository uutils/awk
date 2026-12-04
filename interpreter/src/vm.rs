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
pub(crate) mod numfmt;
mod regex;
mod symbols;
pub mod types;

use std::{
    cmp::Ordering, io::Result as IoResult, mem::MaybeUninit, ops::Range, vec::Vec as StdVec,
};

use bumpalo::{Bump, collections::Vec};
use parser::{
    AriadneSpan, Command, Identifier, MetaId, MetadataStore, Redirection, StaticInterner,
};
use rc_vec::RcVec;
use smallvec::SmallVec;
pub use symbols::SymbolTable;

use crate::{
    InterpreterError,
    ir::{
        Arg, ArgTy, BuiltInVar, Instruction, IxWidth, Label, PlaceTy, Reg, RegWidth, UserNonLocal,
        lower::{Bytecode, CodeGen},
    },
    vm::{
        io::{FilePath, IoRequest, IoResponse},
        symbols::Record,
        types::Value,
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

// TODO struct ReentrantPoint that contains PC, code_end, offset, frames, regs.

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
pub struct Interpreter<'a> {
    program_counter: IxWidth,
    code_end: IxWidth,
    reg_offset: IxWidth,
    registers: Registers<'a>,
    pub(crate) symbols: SymbolTable<'a>,
    pub(crate) record: Record,
    /// Unconsumed input left after a regexp `RS` match; cleared on each new file.
    rs_leftover: StdVec<u8>,
    /// Cached regexp `Value` for multi-character `RS`; invalidated when `RS` changes.
    rs_regex_cache: Option<Value<'a>>,
    consts: Consts<'a>,
    mode: ExecMode,
    frames: StdVec<CallFrame>,
    metadata: MetadataStore<AriadneSpan>,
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
/// modeled in an API between them. [`Signal`] represents each time the VM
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
pub struct Registers<'a>(Vec<'a, Value<'a>>);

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
#[derive(Debug, Clone)]
pub struct CodeRange(pub(crate) Range<IxWidth>);

/// Newtype of `(Arg, PlaceTy)`.
#[derive(Clone, Copy)]
struct Place {
    arg: Arg,
    ty: PlaceTy,
}

impl<'a> Interpreter<'a> {
    pub fn new(mode: ExecMode, code: CodeGen<'a>, metadata: MetadataStore<AriadneSpan>) -> Self {
        let n_regs = code.regs.hwm as usize + 1;
        Self {
            program_counter: 0,
            code_end: 0,
            reg_offset: 0,
            registers: Registers(bumpalo::vec![in code.arena; Value::new_untyped(); n_regs + 1]),
            symbols: code.symbols,
            record: Record::new(),
            rs_leftover: StdVec::new(),
            rs_regex_cache: None,
            consts: code.consts,
            mode,
            frames: StdVec::new(),
            metadata,
        }
    }
}

impl<'a> Consts<'a> {
    pub fn new_in(arena: &'a Bump) -> Self {
        Self(Vec::new_in(arena))
    }
}

impl<'a> Interpreter<'a> {
    /// This is the entry point the VM offers to the runtime. This function
    /// executes the given bytecode range and returns each signal or error.
    /// This is essentially the polling model.
    #[inline(always)]
    pub fn run_code(&mut self, bc: &Bytecode, span: CodeRange) -> Result<Signal> {
        self.program_counter = span.0.start;
        self.code_end = span.0.end;

        self.run_chunk(&bc.code, &bc.metadata)
    }

    /// This giant function executes instructions. Right now it handles
    /// instruction fetch and decode; operator fetch and decode; and includes
    /// all instruction handlers. We really want to move this to computed goto
    /// by using tail-calls into a handler table, but the feature is yet to be
    /// finished.
    fn run_chunk(&mut self, bytecode: &[Instruction], metadata: &[MetaId]) -> Result<Signal> {
        while let Some(&instr) = bytecode.get(self.program_counter as usize)
            && self.program_counter < self.code_end
        {
            match instr {
                Instruction::LoadF { dest, arg, ty } => {
                    let place = self.get_val(arg, ty, metadata, Value::to_int)?;
                    let place = usize::try_from(place).unwrap(); // TODO: error handle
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
                    let val = arg.get_pure(ty, self, &mut MaybeUninit::uninit()).clone();
                    self.write_reg(dest, val);
                }
                Instruction::Eq { dest, lhs, rhs, tyl, tyr } => {
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        lhs.eq_with_num_fmt(rhs, &convfmt)
                    })?;
                    self.write_reg(dest, val);
                }
                Instruction::NEq { dest, lhs, rhs, tyl, tyr } => {
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        !lhs.eq_with_num_fmt(rhs, &convfmt)
                    })?;
                    self.write_reg(dest, val);
                }
                Instruction::Gt { dest, lhs, rhs, tyl, tyr } => {
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        lhs.cmp_with_num_fmt(rhs, &convfmt) == Some(Ordering::Greater)
                    })?;
                    self.write_reg(dest, val);
                }
                Instruction::Lt { dest, lhs, rhs, tyl, tyr } => {
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        lhs.cmp_with_num_fmt(rhs, &convfmt) == Some(Ordering::Less)
                    })?;
                    self.write_reg(dest, val);
                }
                Instruction::LtE { dest, lhs, rhs, tyl, tyr } => {
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        matches!(
                            lhs.cmp_with_num_fmt(rhs, &convfmt),
                            Some(Ordering::Less | Ordering::Equal)
                        )
                    })?;
                    self.write_reg(dest, val);
                }
                Instruction::GtE { dest, lhs, rhs, tyl, tyr } => {
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        matches!(
                            lhs.cmp_with_num_fmt(rhs, &convfmt),
                            Some(Ordering::Greater | Ordering::Equal)
                        )
                    })?;
                    self.write_reg(dest, val);
                }
                Instruction::Matches { dest, lhs, rhs, tyl, tyr } => {
                    let mode = self.mode;
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        lhs.matches_regex(rhs, mode, &convfmt)
                    })?;
                    let val =
                        val.map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))?;

                    self.write_reg(dest, val);
                }
                Instruction::MatchesNot { dest, lhs, rhs, tyl, tyr } => {
                    let mode = self.mode;
                    let convfmt = self.symbols.convfmt_bytes().into_owned();
                    let val = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        lhs.matches_regex(rhs, mode, &convfmt).map(|m| !m)
                    })?;
                    let val =
                        val.map_err(|e| InterpreterError::Regex(self.get_span(metadata), e))?;

                    self.write_reg(dest, val);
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
                    // String-only concat never needs CONVFMT; only allocate the
                    // format bytes when a numeric operand must be converted.
                    let parts = self.get_val2(lhs, tyl, rhs, tyr, metadata, |lhs, rhs| {
                        match (lhs.as_str(), rhs.as_str()) {
                            (Some(a), Some(b)) => {
                                let mut buf = RcVec::with_capacity(a.len() + b.len());
                                buf.extend_from_slice(a);
                                buf.extend_from_slice(b);
                                Ok(buf)
                            }
                            _ => Err((lhs.clone(), rhs.clone())),
                        }
                    })?;
                    let val = match parts {
                        Ok(buf) => buf,
                        Err((lhs, rhs)) => {
                            let convfmt = self.symbols.convfmt_bytes();
                            let mut buf = RcVec::with_capacity(
                                lhs.string_size_hint() + rhs.string_size_hint(),
                            );
                            lhs.write_string(&mut buf, &convfmt);
                            rhs.write_string(&mut buf, &convfmt);
                            buf
                        }
                    };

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
                    let place = usize::try_from(place).unwrap(); // TODO: error handle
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
                Instruction::In { dest, lhs, rhs, tyr, tyl } => {
                    let key = self.get_val(rhs, tyr, metadata, Value::clone)?;
                    let convfmt = self.symbols.convfmt_bytes();
                    let key = key.to_bytes_fmt(&convfmt);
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
                    if args.iter().all(|a| a.as_str().is_some()) {
                        for arg in args {
                            buf.extend_from_slice(arg.as_str().unwrap());
                        }
                    } else {
                        let convfmt = self.symbols.convfmt_bytes();
                        for arg in args {
                            arg.write_string(&mut buf, &convfmt);
                        }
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
                    return Ok(Signal::Suspend(self.print_req(start, end, cmd, redir)));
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
                    self.program_counter = label;
                    continue;
                }
                Instruction::Branch { then_label, else_label, condition } => {
                    if self.read_reg(condition).to_bool() {
                        self.program_counter = then_label.0;
                    } else {
                        self.program_counter = else_label.0;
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
                Instruction::PlacingCall { .. } => todo!(),
            }
            self.program_counter += 1;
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
            Some(x) => Ok(f(x)),
            None => Err(InterpreterError::ScalarUseOfArrary(self.get_span(metadata))),
        }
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
            Some(x) => Ok(x),
            None => Err(InterpreterError::ScalarUseOfArrary(self.get_span(metadata))),
        }
    }

    /// Reads and triggers side-effects of built-in variables on read.
    pub fn sync_nf_read(&mut self) -> Value<'a> {
        // Materialize fields if record is unsplit
        // TODO: refactor so there are no errors at this point
        self.record.nf(&mut self.symbols, self.mode).unwrap()
    }

    /// Sets FS before any rule runs, as `-F` does.
    pub fn set_field_separator(&mut self, fs: &[u8]) {
        let val = Value::new_string(fs.into());
        self.record.enable_fs_splitting(&val, self.mode);
        *self.symbols.get_btin_mut(BuiltInVar::Fs) = val;
    }

    /// Writes and triggers side-effects of built-in variables on write.
    pub fn sync_btin_write(
        &mut self,
        sys: BuiltInVar,
        val: Value<'a>,
        span: AriadneSpan,
    ) -> Result<()> {
        // Apply side effects before writing the value
        match sys {
            BuiltInVar::Nf => {
                // TODO: this can also fail on overflow: `to_int` saturates, so
                // `NF = 1e20` silently becomes `i32::MAX`. Report it as an error
                // too once errors here are more comprehensive.
                let nf = val.to_int();
                let n = usize::try_from(nf).map_err(|_| InterpreterError::NegativeNf(span, nf))?;
                let _ = self.record.resize(n, &mut self.symbols, self.mode);
                return Ok(()); // auto-updated
            }
            BuiltInVar::Fs => self.record.enable_fs_splitting(&val, self.mode),
            BuiltInVar::Fpat => self.record.enable_fpat_splitting(),
            BuiltInVar::Fieldwidths => self
                .record
                .enable_fieldwidths_splitting(&val)
                .map_err(|()| InterpreterError::InvalidFieldwidths(span))?,
            BuiltInVar::Ofs => self.record.invalidate(),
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
        self.registers.write(dest, self.reg_offset, val.into());
    }

    /// Convenience wrapper to read a value from the current reg slice.
    #[inline(always)]
    fn read_reg(&self, src: Reg) -> &Value<'a> {
        self.registers.get(src, self.reg_offset)
    }

    /// Convenience wrapper to read a value from the current reg slice.
    #[inline(always)]
    fn read_reg_mut(&mut self, src: Reg) -> &mut Value<'a> {
        self.registers.get_mut(src, self.reg_offset)
    }

    /// Convenience wrapper to read ranges from the current reg slice.
    #[inline(always)]
    fn read_reg_range(&self, src: Range<Reg>) -> &[Value<'a>] {
        self.registers.get_range(src, self.reg_offset)
    }

    fn ret(&mut self, val: Value<'a>) {
        let Some(CallFrame { ret_addr, ret_dest, prev_code_end, prev_reg_offset }) =
            self.frames.pop()
        else {
            unreachable!()
        };

        self.registers.write(ret_dest, prev_reg_offset, val);
        self.program_counter = ret_addr;
        self.code_end = prev_code_end;
        self.reg_offset = prev_reg_offset;
    }

    /// Resumes execution from a suspend/yield point. Receives the request
    /// since we might need to uniquely identify it (with pipes, for instance).
    /// Also takes the response in a [`io::Result`] because AWK has error
    /// recovery mechanisms (ERRNO variable, etc.).
    ///
    /// Allows us to trivially drive multiple code blocks concurrently.
    pub fn resume(
        &mut self,
        bytecode: &Bytecode,
        _req: IoRequest,
        _res: IoResult<IoResponse>,
    ) -> IoResult<Result<Signal>> {
        self.program_counter += 1;
        Ok(self.run_chunk(&bytecode.code, &bytecode.metadata))
    }

    fn print_req(
        &mut self,
        start: Reg,
        end: Reg,
        fun: Command,
        redir: Option<Redirection>,
    ) -> IoRequest {
        let Command::Print = fun else { todo!() };
        let None = redir else { todo!() };
        let mut buf = StdVec::with_capacity(64);
        let range = self.read_reg_range(start..end);
        let ofmt = self.symbols.ofmt_bytes().into_owned();
        // OFS/ORS are strings; the format is ignored for them.

        if range.is_empty() {
            buf.extend_from_slice(self.record.raw());
        } else {
            let mut ofs = SmallVec::<[u8; 16]>::new_const();
            self.symbols
                .ofs
                .write_string(&mut ofs, numfmt::DEFAULT_NUM_FMT);

            let mut range = range.iter();
            if let Some(reg) = range.next() {
                reg.write_string(&mut buf, &ofmt);
            }
            for reg in range {
                buf.extend_from_slice(&ofs);
                reg.write_string(&mut buf, &ofmt);
            }
        }
        self.symbols
            .ors
            .write_string(&mut buf, numfmt::DEFAULT_NUM_FMT);

        IoRequest::FileWrite { buf, at: FilePath::Stdout }
    }

    /// Join index register values with `SUBSEP` into an array key (gawk-compatible).
    fn make_array_key(&mut self, start: Reg, end: Reg) -> StdVec<u8> {
        let range = self.read_reg_range(start..end);
        let convfmt = self.symbols.convfmt_bytes();
        let mut buf = StdVec::with_capacity(8 * end.0.saturating_sub(start.0) as usize);
        for (i, value) in range.iter().enumerate() {
            if i > 0 {
                self.symbols
                    .subsep
                    .write_string(&mut buf, numfmt::DEFAULT_NUM_FMT);
            }
            value.write_string(&mut buf, &convfmt);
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
        let reg_offset = start.0 as IxWidth + self.reg_offset;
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

        self.registers.reserve(reg_offset + hwm_regs as IxWidth);
        for reg in call_arity..arity {
            // Fill in remaining arguments / local variables.
            self.registers
                .write(Reg(reg), reg_offset, Value::new_untyped());
        }

        // Avoid infinite recursion
        if self.frames.len() > 4096 {
            return Err(InterpreterError::RecursionDepth(self.get_span(metadata)));
        }

        self.frames.push(CallFrame {
            ret_addr: self.program_counter + 1,
            ret_dest: dest,
            prev_code_end: self.code_end,
            prev_reg_offset: self.reg_offset,
        });
        self.code_end = code.0.end;
        self.program_counter = code.0.start;
        self.reg_offset = reg_offset;
        Ok(())
    }

    fn get_span(&self, metadata: &[MetaId]) -> AriadneSpan {
        self.metadata[metadata[self.program_counter as usize]].clone()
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

impl Arg {
    #[inline(always)]
    fn get_val<'v, 'a>(
        self,
        ty: ArgTy,
        intrp: &'v mut Interpreter<'a>,
        // We have super let at home.
        stack_space: &'v mut MaybeUninit<Value<'a>>,
    ) -> Option<&'v Value<'a>> {
        self.prepare(ty, intrp, stack_space)?;

        // SAFETY: called `Arg::prepare` beforehand with the right args.
        Some(unsafe { self.read_already_prepared(ty, intrp, stack_space) })
    }

    #[inline(always)]
    fn get_val2<'a, T>(
        lhs: Self,
        tyl: ArgTy,
        rhs: Self,
        tyr: ArgTy,
        intrp: &mut Interpreter<'a>,
        f: impl FnOnce(&Value<'a>, &Value<'a>) -> T,
    ) -> Option<T> {
        let mut stack_space_lhs = MaybeUninit::uninit();
        let mut stack_space_rhs = MaybeUninit::uninit();
        lhs.prepare(tyl, intrp, &mut stack_space_lhs)?;
        rhs.prepare(tyr, intrp, &mut stack_space_rhs)?;

        // SAFETY: called `Arg::prepare` beforehand with the right args.
        let lhs = unsafe { lhs.read_already_prepared(tyl, intrp, &stack_space_lhs) };
        let rhs = unsafe { rhs.read_already_prepared(tyr, intrp, &stack_space_rhs) };

        Some(f(lhs, rhs))
    }

    /// Gets a value without scalar/array side-effects.
    #[inline(always)]
    fn get_pure<'v, 'a>(
        self,
        ty: ArgTy,
        intrp: &'v mut Interpreter<'a>,
        stack_space: &'v mut MaybeUninit<Value<'a>>,
    ) -> &'v Value<'a> {
        match ty {
            ArgTy::Reg => intrp.read_reg(unsafe { self.reg }),
            ArgTy::Imm => stack_space.write(Value::new_int(unsafe { self.imm })),
            ArgTy::Cnt => &intrp.consts.0[unsafe { self.cnt.0 } as usize],
            ArgTy::UserVal => intrp.symbols.user(unsafe { self.usr }),
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => {
                stack_space.write(intrp.sync_nf_read())
            }
            ArgTy::BtInVal => intrp.symbols.get_btin(unsafe { self.sys }),
        }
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
    ) -> Option<()> {
        match ty {
            ArgTy::Reg => intrp.read_reg_mut(unsafe { self.reg }),
            ArgTy::Imm => {
                stack_space.write(Value::new_int(unsafe { self.imm }));
                return Some(());
            }
            ArgTy::Cnt => return Some(()),
            ArgTy::UserVal => intrp.symbols.user_mut(unsafe { self.usr }),
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => {
                stack_space.write(intrp.sync_nf_read())
            }
            ArgTy::BtInVal => intrp.symbols.get_btin_mut(unsafe { self.sys }),
        }
        .scalar_context()
        .map(drop)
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
        match ty {
            ArgTy::Reg => intrp.read_reg(unsafe { self.reg }),
            ArgTy::Imm => unsafe { stack_space.assume_init_ref() },
            ArgTy::Cnt => &intrp.consts.0[unsafe { self.cnt.0 } as usize],
            ArgTy::UserVal => intrp.symbols.user(unsafe { self.usr }),
            ArgTy::BtInVal if unsafe { self.sys } == BuiltInVar::Nf => unsafe {
                stack_space.assume_init_ref()
            },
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
        match self.ty {
            PlaceTy::Reg => intrp.read_reg_mut(unsafe { self.arg.reg }),
            PlaceTy::UserVal => intrp.symbols.user_mut(unsafe { self.arg.usr }),
            PlaceTy::BtInVal if unsafe { self.arg.sys }.is_always_scalar() => return None,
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
        match self.ty {
            PlaceTy::Reg => {
                *intrp.read_reg_mut(unsafe { self.arg.reg }) = val;
                Ok(())
            }
            PlaceTy::UserVal => {
                *intrp.symbols.user_mut(unsafe { self.arg.usr }) = val;
                Ok(())
            }
            PlaceTy::BtInVal => intrp.sync_btin_write(unsafe { self.arg.sys }, val, span),
        }
    }
}

impl CodeRange {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
