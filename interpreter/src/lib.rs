// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

mod builtins;
pub(crate) mod ir;
mod vm;

use std::borrow::Cow;

pub use ir::{
    Instruction,
    lower::{Bytecode, CodeGen},
};
use minrx::RegexError;
use parser::{AriadneSpan, Diagnostic, DiagnosticStore, PlainForm, Span};
use vm::FormatError;
pub use vm::{CodeRange, CtrlSig, ExecMode, Interpreter, Signal, TaskId, io};

/// Compile-time name-space errors found while lowering (not parse syntax).
/// The source span comes from expression/statement metadata, not from the error.
#[derive(Debug, thiserror::Error)]
pub enum LoweringError {
    #[error(
        "function `{}' called with space between name and `(',\nor used as a variable or an array",
        .0
    )]
    FunctionUsedAsVariable(String),
    #[error("attempt to use non-function `{}' in function call", .0)]
    NonFunctionCall(String),
}

impl Diagnostic for LoweringError {
    fn span(&self) -> Option<Span> {
        None
    }

    fn help(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn is_unrecoverable(&self) -> bool {
        true
    }

    fn plain_form(&self) -> PlainForm {
        PlainForm::Caret
    }
}

/// Errors in a `-v name=value` assignment, made before the program runs.
#[derive(Debug, thiserror::Error)]
pub enum AssignError {
    #[error("function name `{0}' previously defined")]
    Function(String),
    #[error("attempt to use array `{0}' in a scalar context")]
    Array(String),
    #[error("{0}")]
    Invalid(InterpreterError),
}

#[derive(Debug, thiserror::Error)]
pub enum InterpreterError {
    #[error("Call to an undefined function!")]
    UnknownFunction(AriadneSpan),
    #[error("Call with too many arguments!")]
    ArityMismatch(AriadneSpan, u8, u8),
    #[error("Maximum recursion/stack depth reached here!")]
    RecursionDepth(AriadneSpan),
    #[error("Indirect call to an undefined function!")]
    UnknownIndFunction(AriadneSpan, String),
    #[error("Attempted to divide `{}` by zero here!", quacks_like_a_float(.1))]
    DivByZeroAttempted(AriadneSpan, String),
    #[error("Attempted to use an array as a scalar value!")]
    ScalarUseOfArrary(AriadneSpan),
    #[error("Attempted to use a scalar as an array value!")]
    ArrayUseOfScalar(AriadneSpan),
    #[error("Invalid FIELDWIDTHS value!")]
    InvalidFieldwidths(AriadneSpan),
    #[error("NF set to negative value `{1}`!")]
    NegativeNf(AriadneSpan, i32),
    #[error("Attempted to access negative field `{1}`!")]
    NegativeField(AriadneSpan, i32),
    #[error("Attempted to use negative value `{1}` in a bitwise operation!")]
    NegativeBitwiseOperand(AriadneSpan, String),
    #[error("{1}")]
    Printf(AriadneSpan, FormatError),
    #[error("{1}")]
    Regex(Option<AriadneSpan>, RegexError),
    #[error("I/O error: {1}")]
    Io(Option<AriadneSpan>, std::io::Error),
    #[error("Attempted to join a task from within itself!")]
    SelfJoin(AriadneSpan),
    #[error("Attempted to join an invalid or already joined task!")]
    InvalidTask(AriadneSpan),
}

impl InterpreterError {
    pub fn emit_diagnostic(&self, store: &mut DiagnosticStore) -> bool {
        match self {
            Self::Regex(Some(span), _)
            | Self::Io(Some(span), _)
            | Self::Printf(span, _)
            | Self::SelfJoin(span)
            | Self::InvalidTask(span)
            | Self::ArrayUseOfScalar(span)
            | Self::ScalarUseOfArrary(span)
            | Self::DivByZeroAttempted(span, _)
            | Self::UnknownIndFunction(span, _)
            | Self::RecursionDepth(span)
            | Self::ArityMismatch(span, _, _)
            | Self::UnknownFunction(span)
            | Self::InvalidFieldwidths(span)
            | Self::NegativeNf(span, _)
            | Self::NegativeField(span, _)
            | Self::NegativeBitwiseOperand(span, _) => {
                self.add_diagnostic_cached(store, span.clone());
                true
            }
            Self::Regex(None, _) | Self::Io(None, _) => false,
        }
    }
}

impl Diagnostic for InterpreterError {
    fn span(&self) -> Option<Span> {
        match self {
            &Self::Regex(Some(AriadneSpan(_, span)), _)
            | &Self::Io(Some(AriadneSpan(_, span)), _)
            | &Self::Printf(AriadneSpan(_, span), _)
            | &Self::SelfJoin(AriadneSpan(_, span))
            | &Self::InvalidTask(AriadneSpan(_, span))
            | &Self::ArrayUseOfScalar(AriadneSpan(_, span))
            | &Self::ScalarUseOfArrary(AriadneSpan(_, span))
            | &Self::DivByZeroAttempted(AriadneSpan(_, span), _)
            | &Self::UnknownIndFunction(AriadneSpan(_, span), _)
            | &Self::RecursionDepth(AriadneSpan(_, span))
            | &Self::ArityMismatch(AriadneSpan(_, span), _, _)
            | &Self::UnknownFunction(AriadneSpan(_, span))
            | &Self::InvalidFieldwidths(AriadneSpan(_, span))
            | &Self::NegativeNf(AriadneSpan(_, span), _)
            | &Self::NegativeField(AriadneSpan(_, span), _)
            | &Self::NegativeBitwiseOperand(AriadneSpan(_, span), _) => Some(span),
            Self::Regex(None, _) | Self::Io(None, _) => None,
        }
    }
    fn help(&self) -> Option<Cow<'static, str>> {
        let note = match self {
            Self::UnknownFunction(_) => {
                "This code called an undefined function. Although functions are statically \
                defined,\nthis error is emitted at runtime and may only occur on rarely executed \
                code paths."
            }
            &Self::ArityMismatch(_, expected, given) => {
                return Some(Cow::Owned(format!(
                    "This function accepts up to {expected} arguments, but {given} were provided."
                )));
            }
            Self::RecursionDepth(_) => {
                "The maximum stack depth is 4096. If you find this too limiting, please open an \
                issue so we can help!\nCurrently, GNU AWK does not provide an user-configurable \
                limit, but we are considering supporting this."
            }
            Self::UnknownIndFunction(_, name) => {
                return Some(Cow::Owned(format!(
                    "This code tried to call the unknown function `{name}` indirectly. Likely, this \
                means one of\ntwo things: either the function was undefined, or you probably \
                forgot to include its\nnamespace if it was not defied in the \"awk\" default one. \
                It is a foot-gun that indirect\ncalls ignore the current namespace, always using \
                the default one if not present."
                )));
            }
            Self::DivByZeroAttempted(_, _) => {
                "Division and modular arithmetic by zero is always fatal in AWK. To avoid this, \
                you can use an\nif statement or a ternary expression. You may optionally introduce \
                IEEE 754 not-a-number values:\n                          \
                `a / b` --> `(+b != 0) ? (a / b) : +\"+nan\"`.\nNote the importance of the `+` \
                operator, which forces values into numbers. Otherwise, some\nvalues of `b`, like \
                an empty string, would still trigger this error. It also parses the \"+nan\"."
            }
            Self::InvalidFieldwidths(_) => {
                "FIELDWIDTHS must be a blank-separated list of positive widths, optional \
                `skip:width` pairs, and at most one trailing `*` / `skip:*`.\nZero, negative, \
                non-integer, or misplaced `*` values are rejected (matching gawk)."
            }
            Self::NegativeNf(_, _) => {
                "NF is the number of fields in the current record, so it cannot be negative. \
                Assigning a smaller\nnon-negative value truncates the record, and assigning 0 \
                empties it (matching gawk)."
            }
            Self::NegativeField(_, _) => {
                "Record fields are numbered with positive integers starting at one, with `$0` \
                being the whole record.\nThe built-in variable `NF` holds the number of fields, \
                so the range of existing fields is `$1` to `$NF`.\nIf subtracting from a field \
                index, compare against `NF` first to avoid negative field reads;\ne.g., by \
                checking `NF > 2` before reading `$(NF - 2)`."
            }
            Self::NegativeBitwiseOperand(_, _) => {
                "`and`, `or`, `xor`, `compl`, `lshift` and `rshift` operate on non-negative \
                integers, so a negative operand or shift count is always fatal.\nUse a \
                non-negative value, e.g. `and(x, 255)` instead of `and(-1, 255)`."
            }
            Self::SelfJoin(_) => {
                "A concurrent task cannot wait on its own completion because it would deadlock \
                immediately."
            }
            Self::InvalidTask(_) => {
                "The argument to `join()` must be a task handle returned by `@concurrent`, and \
                each task can only be joined once (by a single waiter)."
            }
            _ => return None,
        };
        Some(Cow::Borrowed(note))
    }
    fn is_unrecoverable(&self) -> bool {
        true
    }
    fn plain_form(&self) -> PlainForm {
        PlainForm::Fatal
    }
}

fn quacks_like_a_float(val: &str) -> Cow<'_, str> {
    if val.parse::<f64>().is_ok() {
        val.into()
    } else {
        format!("{val:?}").into()
    }
}

/// optimized routine for matching a string to a `[char; 1]`.
fn exactly_one_char(slice: &[u8]) -> Option<char> {
    match slice {
        [0x00..=0x7F] | [0xC0..=0xDF, _] | [0xE0..=0xEF, _, _] | [0xF0..=0xF7, _, _, _] => {
            str::from_utf8(slice).ok()?.chars().next()
        }
        _ => None,
    }
}

/// optimized routine for the first character of a string.
fn first_char(slice: &[u8]) -> Option<char> {
    match slice {
        [0x00..=0x7F, ..]
        | [0xC0..=0xDF, _, ..]
        | [0xE0..=0xEF, _, _, ..]
        | [0xF0..=0xF7, _, _, _, ..] => str::from_utf8(slice).ok()?.chars().next(),
        _ => None,
    }
}

/// Something suspicious that does not stop the program.
#[derive(Debug, thiserror::Error)]
pub enum InterpreterWarning {
    #[error("bad `OFMT' specification `{}'", .1)]
    BadOfmt(AriadneSpan, String),
}

impl InterpreterWarning {
    pub fn emit_diagnostic(&self, store: &mut DiagnosticStore) {
        let Self::BadOfmt(span, _) = self;
        self.add_diagnostic_cached(store, span.clone());
    }
}

impl Diagnostic for InterpreterWarning {
    fn span(&self) -> Option<Span> {
        let &Self::BadOfmt(AriadneSpan(_, span), _) = self;
        Some(span)
    }

    fn help(&self) -> Option<Cow<'static, str>> {
        Some(Cow::Borrowed(
            "`OFMT` is how `print` writes numbers that are not integers. It must be a single \
            `%e`, `%f` or `%g`\nconversion, like the default `%.6g`, with no text around it.",
        ))
    }

    fn is_unrecoverable(&self) -> bool {
        false
    }

    fn plain_form(&self) -> PlainForm {
        PlainForm::Warning
    }
}
