// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Built-in function implementations for the VM.
//!
//! Call sites lower to [`crate::ir::Instruction::IntrinsicCall`]; the VM passes
//! argument registers as a slice via [`Registers::get_range`](crate::vm::Registers)
//! and dispatches through [`Interpreter::call_builtin`]. Arity overloading
//! (e.g. `length`, `substr`, `and`) is handled per function.
//!
//! Behavior follows the [gawk built-in function](https://www.gnu.org/software/gawk/manual/html_node/Built_002din.html)
//! documentation. Non-trivial builtins are stubbed with `todo!` until implemented.

use std::{mem::take, num::NonZeroUsize, vec::Vec as StdVec};

use minrx::{Match, MatchError, RegexError};
use parser::{AriadneSpan, BuiltinFunction, PlacingFunction};
use rc_vec::RcVec as Vec;
use smallvec::SmallVec;

#[cfg(test)]
use crate::vm::Interpreter;
use crate::{
    ExecMode, InterpreterError,
    vm::{
        Record, SplitMode, VmState,
        subst::{self, Escapes, Replacement, Which},
        types::{ArrayMap, Value, VecAdaptor, str_to_num},
    },
};

/// Bit width used by gawk bitwise ops on ordinary (non-MPFR) numbers.
const BIT_MASK: u64 = (1u64 << 53) - 1;

#[derive(Debug)]
pub(crate) enum BuiltinError {
    /// Wrong number of arguments; `expected` is the arity bound shown to the user.
    Arity {
        expected: u8,
        given: u8,
    },
    /// A negative number was passed to a bitwise function.
    NegativeOperand(f64),
    ArrayAsScalar,
    ScalarAsArray,
    OverlappingArrays,
    Regex(RegexError),
}

impl From<RegexError> for BuiltinError {
    fn from(err: RegexError) -> Self {
        Self::Regex(err)
    }
}

impl From<MatchError> for BuiltinError {
    fn from(err: MatchError) -> Self {
        Self::Regex(err.into())
    }
}

impl BuiltinError {
    pub(crate) fn into_interpreter_error(self, span: AriadneSpan) -> InterpreterError {
        match self {
            Self::Arity { expected, given } => {
                InterpreterError::ArityMismatch(span, expected, given)
            }
            Self::NegativeOperand(n) => {
                InterpreterError::NegativeBitwiseOperand(span, n.to_string())
            }
            Self::ArrayAsScalar => InterpreterError::ScalarUseOfArrary(span),
            Self::ScalarAsArray => InterpreterError::ArrayUseOfScalar(span),
            Self::OverlappingArrays => InterpreterError::OverlappingArrays(span),
            Self::Regex(err) => InterpreterError::Regex(Some(span), err),
        }
    }
}

#[cfg(test)]
impl<'a> Interpreter<'a> {
    pub(crate) fn call_builtin(
        &mut self,
        fun: BuiltinFunction,
        args: &[Value<'a>],
    ) -> Result<Value<'a>, BuiltinError> {
        call_builtin(&mut self.vm, fun, args)
    }
}

/// Dispatch a built-in function over `args`.
pub(crate) fn call_builtin<'a>(
    vm: &mut VmState<'a>,
    fun: BuiltinFunction,
    args: &[Value<'a>],
) -> Result<Value<'a>, BuiltinError> {
    match fun {
        BuiltinFunction::Int => Ok(Value::new_num(
            require_args(args, 1, 1)?[0].to_num().trunc(),
        )),
        BuiltinFunction::Sqrt => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().sqrt())),
        BuiltinFunction::Exp => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().exp())),
        BuiltinFunction::Log => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().ln())),
        BuiltinFunction::Sin => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().sin())),
        BuiltinFunction::Cos => Ok(Value::new_num(require_args(args, 1, 1)?[0].to_num().cos())),
        BuiltinFunction::Atan2 => {
            let args = require_args(args, 2, 2)?;
            Ok(Value::new_num(args[0].to_num().atan2(args[1].to_num())))
        }
        BuiltinFunction::Length => builtin_length(&vm.record, args),
        BuiltinFunction::Index => index(args),
        BuiltinFunction::Substr => substr(args),
        BuiltinFunction::Match => builtin_match(vm, args),
        BuiltinFunction::Split => builtin_split(vm, args),
        BuiltinFunction::Sub => builtin_sub(vm, PlacingFunction::Sub.into(), args),
        BuiltinFunction::Gsub => builtin_sub(vm, PlacingFunction::Gsub.into(), args),
        BuiltinFunction::Toupper => Ok(map_string(require_args(args, 1, 1)?, |b| {
            b.to_ascii_uppercase()
        })),
        BuiltinFunction::Tolower => Ok(map_string(require_args(args, 1, 1)?, |b| {
            b.to_ascii_lowercase()
        })),
        BuiltinFunction::And => bitwise_variadic(args, |a, b| a & b),
        BuiltinFunction::Or => bitwise_variadic(args, |a, b| a | b),
        BuiltinFunction::Xor => bitwise_variadic(args, |a, b| a ^ b),
        BuiltinFunction::Compl => {
            let n = to_bits(&require_args(args, 1, 1)?[0])?;
            Ok(Value::new_num((BIT_MASK ^ n) as f64))
        }
        BuiltinFunction::Lshift => shift(args, true),
        BuiltinFunction::Rshift => shift(args, false),
        BuiltinFunction::Strtonum => Ok(Value::new_num(strtonum(&require_args(args, 1, 1)?[0]))),
        BuiltinFunction::Typeof => Ok(require_args(args, 1, 1)?[0].type_of()),
        BuiltinFunction::Isarray => {
            let v = &require_args(args, 1, 1)?[0];
            Ok(Value::new_int(v.is_array() as i32))
        }
        // Placeholders — call glue and dispatch exist; bodies come later.
        BuiltinFunction::Sprintf
        | BuiltinFunction::Gensub
        | BuiltinFunction::Patsplit
        | BuiltinFunction::Close
        | BuiltinFunction::Fflush
        | BuiltinFunction::System
        | BuiltinFunction::Rand
        | BuiltinFunction::Srand
        | BuiltinFunction::Systime
        | BuiltinFunction::Mktime
        | BuiltinFunction::Strftime
        | BuiltinFunction::Asort
        | BuiltinFunction::Asorti => todo!("built-in {fun}"),
    }
}

fn builtin_length<'a>(record: &Record, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    match args {
        [] => {
            // `length()` — length of `$0`. Unassigned/`$0` before input → 0.
            Ok(Value::new_num(
                value_length(&Value::new_str(record.raw())) as f64
            ))
        }
        [v] => Ok(Value::new_num(value_length(v) as f64)),
        _ => Err(BuiltinError::Arity { expected: 1, given: args.len() as u8 }),
    }
}

fn builtin_match<'a>(vm: &mut VmState<'a>, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    let max_args = if let ExecMode::Posix = vm.settings.mode {
        2
    } else {
        3
    };
    let args = require_args(args, 2, max_args)?;
    let (subject, pattern) = (&args[0], &args[1]);
    if subject.is_array() || pattern.is_array() {
        return Err(BuiltinError::ArrayAsScalar);
    }

    let pattern = vm.regexes.resolve(pattern, vm.settings.mode);
    let regex = pattern.automaton(vm.settings)?;
    let subject = subject.to_bytes();
    let found = if let Some(array) = args.get(2) {
        let mut array = array.array_mut().ok_or(BuiltinError::ScalarAsArray)?;
        let groups = regex.captures(&subject)?.unwrap_or_default();
        array.reset(3 * groups.len());
        store_groups(&mut array, &vm.symbols.subsep, &subject, &groups);
        groups.first().copied().flatten()
    } else {
        regex.find(&subject)?
    };
    let (start, length) = found.map_or((0., -1.), |m| {
        ((m.start + 1) as f64, (m.end - m.start) as f64)
    });

    vm.symbols.rstart = Value::new_num(start);
    vm.symbols.rlength = Value::new_num(length);
    Ok(Value::new_num(start))
}

fn store_groups(array: &mut ArrayMap, subsep: &Value, subject: &[u8], groups: &[Option<Match>]) {
    let mut key = SmallVec::<[u8; 32]>::new();
    for (i, group) in groups.iter().enumerate() {
        let Some((start, text)) = group.and_then(|g| Some((g.start, subject.get(g.start..g.end)?)))
        else {
            continue;
        };
        key.clear();
        key.extend_from_slice(itoa::Buffer::new().format(i).as_bytes());
        array.insert(key.to_vec(), Value::new_input_string(text.into()));

        subsep.write_string(&mut key);
        let prefix = key.len();
        for (name, n) in [(&b"start"[..], start + 1), (b"length", text.len())] {
            key.truncate(prefix);
            key.extend_from_slice(name);
            array.insert(key.to_vec(), Value::new_num(n as f64));
        }
    }
}

fn builtin_split<'a>(vm: &mut VmState<'a>, args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    let max_args = if let ExecMode::Posix = vm.settings.mode {
        3
    } else {
        4
    };
    let args = require_args(args, 2, max_args)?;
    let (text, array, separator, seps) = (&args[0], &args[1], args.get(2), args.get(3));
    if text.is_array() || separator.is_some_and(Value::is_array) {
        return Err(BuiltinError::ArrayAsScalar);
    }
    if seps.is_some_and(|seps| array.contains_array(seps) || seps.contains_array(array)) {
        return Err(BuiltinError::OverlappingArrays);
    }
    let mut array = array.array_mut().ok_or(BuiltinError::ScalarAsArray)?;
    let seps = seps
        .map(|seps| seps.array_mut().ok_or(BuiltinError::ScalarAsArray))
        .transpose()?;

    let text = &*text.to_bytes();
    let mut pieces = StdVec::new();
    if !text.is_empty() {
        let split_mode = match separator {
            Some(separator) => {
                SplitMode::from_separator(separator, &mut vm.regexes, vm.settings.mode)
            }
            None => SplitMode::from_fs(&vm.symbols.fs, &mut vm.regexes, vm.settings.mode),
        };
        split_mode.split(text, &mut pieces, vm.settings)?;
    }

    let elements = pieces.iter().map(|piece| &text[piece.ix()]);
    fill(&mut array, pieces.len(), (1..).zip(elements));
    if let Some(mut seps) = seps {
        let gaps = (0..=pieces.len()).filter_map(|i| {
            let start = i.checked_sub(1).map_or(0, |prev| pieces[prev].ix().end);
            let end = pieces.get(i).map_or(text.len(), |next| next.ix().start);
            let is_inner = 0 < i && i < pieces.len();
            (is_inner || start < end).then(|| (i, &text[start..end]))
        });
        fill(&mut seps, pieces.len() + 1, gaps);
    }
    Ok(Value::new_num(pieces.len() as f64))
}

fn fill<'t>(array: &mut ArrayMap, len: usize, items: impl Iterator<Item = (usize, &'t [u8])>) {
    array.reset(len);
    for (i, item) in items {
        let key = itoa::Buffer::new().format(i).into();
        array.insert(key, Value::new_input_string(item.into()));
    }
}

fn builtin_sub<'a>(
    vm: &mut VmState<'a>,
    which: Which,
    args: &[Value<'a>],
) -> Result<Value<'a>, BuiltinError> {
    if let Some(target) = args.get(2) {
        let count = substitute_value(vm, which, &args[..2], target)?.map_or(0, |(n, _)| n.get());
        return Ok(Value::new_num(count as f64));
    }

    let mut out = take(&mut vm.subst_buf);
    out.clear();
    let count = sub_into(vm, which, args, None, &mut out)?;
    if count > 0 {
        vm.record.swap_raw(&mut out);
    }
    vm.subst_buf = out;
    Ok(Value::new_num(count as f64))
}

/// Gives the number of matches and the new value, or `None` if nothing matches.
pub(crate) fn substitute_value<'a>(
    vm: &mut VmState<'a>,
    which: Which,
    args: &[Value<'a>],
    target: &Value<'a>,
) -> Result<Option<(NonZeroUsize, Value<'a>)>, BuiltinError> {
    if target.is_array() {
        return Err(BuiltinError::ArrayAsScalar);
    }

    let mut out = Vec::new();
    let count = sub_into(vm, which, args, Some(&target.to_bytes()), &mut out)?;
    let Some(count) = NonZeroUsize::new(count) else {
        return Ok(None);
    };
    if !target.is_regex() {
        return Ok(Some((count, Value::new_string(out))));
    }
    let new = Value::new_regex(out);
    // An invalid regex is an error even if it is never used.
    vm.regexes
        .resolve(&new, vm.settings.mode)
        .automaton(vm.settings)?;
    Ok(Some((count, new)))
}

/// Leaves `out` empty if nothing matches.
fn sub_into<'a>(
    vm: &mut VmState<'a>,
    which: Which,
    args: &[Value<'a>],
    subject: Option<&[u8]>,
    out: &mut impl VecAdaptor<u8>,
) -> Result<usize, BuiltinError> {
    if args.iter().any(Value::is_array) {
        return Err(BuiltinError::ArrayAsScalar);
    }
    let escapes = if let ExecMode::Posix = vm.settings.mode {
        Escapes::Posix
    } else {
        Escapes::Sub
    };
    let replacement = args[1].to_bytes();
    let replacement = Replacement::parse(&replacement, escapes);

    let pattern = vm.regexes.resolve(&args[0], vm.settings.mode);
    let regex = pattern.automaton(vm.settings)?;
    let subject = subject.unwrap_or_else(|| vm.record.raw());
    Ok(subst::substitute(regex, &replacement, which, subject, out)?)
}

const fn require_args<'a, 'b>(
    args: &'b [Value<'a>],
    min: u8,
    max: u8,
) -> Result<&'b [Value<'a>], BuiltinError> {
    let given = args.len() as u8;
    if given < min || given > max {
        let expected = if given > max { max } else { min };
        return Err(BuiltinError::Arity { expected, given });
    }
    Ok(args)
}

fn value_length(v: &Value) -> usize {
    if let Some(len) = v.array_len() {
        len
    } else {
        let mut buf = Vec::new();
        v.write_string(&mut buf);
        buf.len()
    }
}

fn index<'a>(args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, 2)?;
    let hay = value_bytes(&args[0]);
    let needle = value_bytes(&args[1]);
    if needle.is_empty() {
        return Ok(Value::new_num(1.));
    }
    let pos = hay
        .windows(needle.len())
        .position(|w| w == needle.as_slice())
        .map_or(0, |i| i + 1);
    Ok(Value::new_num(pos as f64))
}

fn substr<'a>(args: &[Value<'a>]) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, 3)?;
    let s = value_bytes(&args[0]);
    let start = args[1].to_int();
    // gawk/POSIX: start < 1 is treated as 1.
    let start_idx = if start <= 0 {
        0
    } else {
        (start as usize).saturating_sub(1)
    };
    if start_idx >= s.len() {
        return Ok(Value::new_str(b""));
    }
    let end = if let Some(n) = args.get(2) {
        let n = n.to_int();
        if n <= 0 {
            start_idx
        } else {
            (start_idx + n as usize).min(s.len())
        }
    } else {
        s.len()
    };
    Ok(Value::new_string(s[start_idx..end].into()))
}

fn map_string<'a>(args: &[Value<'a>], map: impl Fn(u8) -> u8) -> Value<'a> {
    let mut buf = value_bytes(&args[0]);
    for b in &mut buf {
        *b = map(*b);
    }
    Value::new_string(buf)
}

fn bitwise_variadic<'a>(
    args: &[Value<'a>],
    op: impl Fn(u64, u64) -> u64,
) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, u8::MAX)?;
    let mut acc = to_bits(&args[0])?;
    for arg in &args[1..] {
        acc = op(acc, to_bits(arg)?) & BIT_MASK;
    }
    Ok(Value::new_num(acc as f64))
}

fn shift<'a>(args: &[Value<'a>], left: bool) -> Result<Value<'a>, BuiltinError> {
    let args = require_args(args, 2, 2)?;
    let n = to_bits(&args[0])?;
    let count = args[1].to_num();
    if count < 0. {
        return Err(BuiltinError::NegativeOperand(count.trunc()));
    }
    let shift = args[1].to_int() as u32;
    let result = if shift >= 64 {
        0
    } else if left {
        (n << shift) & BIT_MASK
    } else {
        n >> shift
    };
    Ok(Value::new_num(result as f64))
}

fn to_bits(v: &Value) -> Result<u64, BuiltinError> {
    let n = v.to_num();
    if n < 0. {
        return Err(BuiltinError::NegativeOperand(n.trunc()));
    }
    if !n.is_finite() {
        return Ok(0);
    }
    Ok((n.trunc() as u64) & BIT_MASK)
}

fn strtonum(v: &Value) -> f64 {
    let bytes = value_bytes(v);
    // As in gawk, a hex or octal prefix only counts at the very start; an 8,
    // 9, `.` or exponent after the leading 0 makes it a decimal number.
    match bytes.as_slice() {
        [b'0', b'x' | b'X', rest @ ..] => rest
            .iter()
            .map_while(|&b| char::from(b).to_digit(16))
            .fold(0., |n, d| n * 16. + f64::from(d)),
        [b'0', rest @ ..] => {
            let octal = rest
                .iter()
                .take_while(|b| (b'0'..=b'7').contains(*b))
                .count();
            match rest.get(octal) {
                Some(b'8' | b'9' | b'.' | b'e' | b'E') => str_to_num(&bytes),
                _ => rest[..octal]
                    .iter()
                    .fold(0., |n, &d| n * 8. + f64::from(d - b'0')),
            }
        }
        _ => str_to_num(&bytes),
    }
}

fn value_bytes(v: &Value) -> Vec<u8> {
    let mut buf = Vec::with_capacity(v.string_size_hint());
    v.write_string(&mut buf);
    buf
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use bumpalo::Bump;
    use parser::{MetadataStore, Span};

    use super::*;
    use crate::{ExecMode, ir::lower::CodeGen, vm::types::Value};

    fn with_intrp(f: impl FnOnce(&mut Interpreter)) {
        let arena = Bump::new();
        let cg = CodeGen::new(&arena);
        let mut intrp = Interpreter::new(ExecMode::Uu, cg, MetadataStore::new());
        f(&mut intrp);
    }

    #[test]
    fn int_truncates_toward_zero() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(3.7)])
                    .unwrap()
                    .to_num(),
                3.
            );
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(-3.7)])
                    .unwrap()
                    .to_num(),
                -3.
            );
            // Values beyond the i32 range, and NaN, are kept as they are.
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(3e9 + 0.5)])
                    .unwrap()
                    .to_num(),
                3e9
            );
            assert!(
                intrp
                    .call_builtin(BuiltinFunction::Int, &[Value::new_num(f64::NAN)])
                    .unwrap()
                    .to_num()
                    .is_nan()
            );
        });
    }

    #[test]
    fn length_of_string_and_empty_record() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Length,
                        &[Value::new_string(b"abc".as_slice().into())]
                    )
                    .unwrap()
                    .to_num(),
                3.
            );
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Length, &[])
                    .unwrap()
                    .to_num(),
                0.
            );
        });
    }

    #[test]
    fn index_and_substr() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Index,
                        &[
                            Value::new_string(b"foobar".as_slice().into()),
                            Value::new_string(b"bar".as_slice().into())
                        ],
                    )
                    .unwrap()
                    .to_num(),
                4.
            );
            let s = intrp
                .call_builtin(
                    BuiltinFunction::Substr,
                    &[
                        Value::new_string(b"abcdef".as_slice().into()),
                        Value::new_int(2),
                        Value::new_int(3),
                    ],
                )
                .unwrap();
            let mut buf = Vec::new();
            s.write_string(&mut buf);
            assert_eq!(buf, b"bcd");
        });
    }

    #[test]
    fn bitwise_and_or_xor_compl() {
        with_intrp(|intrp| {
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::And,
                        &[Value::new_int(7), Value::new_int(3)]
                    )
                    .unwrap()
                    .to_num(),
                3.
            );
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Or,
                        &[Value::new_int(1), Value::new_int(2), Value::new_int(4)],
                    )
                    .unwrap()
                    .to_num(),
                7.
            );
            assert_eq!(
                intrp
                    .call_builtin(
                        BuiltinFunction::Xor,
                        &[Value::new_int(7), Value::new_int(3)]
                    )
                    .unwrap()
                    .to_num(),
                4.
            );
            assert_eq!(
                intrp
                    .call_builtin(BuiltinFunction::Compl, &[Value::new_int(0)])
                    .unwrap()
                    .to_num(),
                BIT_MASK as f64
            );
        });
    }

    #[test]
    fn arity_mismatch_is_reported() {
        with_intrp(|intrp| {
            let err = intrp
                .call_builtin(BuiltinFunction::And, &[Value::new_int(1)])
                .unwrap_err();
            assert!(matches!(err, BuiltinError::Arity { expected: 2, given: 1 }));
        });
    }

    #[test]
    fn builtin_error_converts_with_span() {
        let err = BuiltinError::Arity { expected: 2, given: 1 };
        let span = AriadneSpan(parser::FileCache::Cli(0), Span::new(0, 1));
        assert!(matches!(
            err.into_interpreter_error(span),
            InterpreterError::ArityMismatch(_, 2, 1)
        ));
    }

    #[test]
    fn negative_shift_is_fatal() {
        with_intrp(|intrp| {
            let err = intrp.call_builtin(
                BuiltinFunction::Lshift,
                &[Value::new_int(1), Value::new_int(-1)],
            );
            assert!(
                err.is_err(),
                "expected fatal for negative shift, got {err:?}"
            );
        });
    }

    #[test]
    fn negative_bitwise_operand_is_fatal() {
        with_intrp(|intrp| {
            let err = intrp.call_builtin(
                BuiltinFunction::And,
                &[Value::new_int(-1), Value::new_int(1)],
            );
            assert!(
                err.is_err(),
                "expected fatal for negative bitwise operand, got {err:?}"
            );
        });
    }
}
