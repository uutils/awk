// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(test)]
mod tests;

mod blob;
mod locale_encoding;

use core::str;
use std::{borrow::Cow, ops::Range, range::Range as NewRange, slice::SliceIndex};

pub use blob::{BlobId, IdentId, StaticInterner};
pub use locale_encoding::LocaleEncoding;
pub use logos::SpannedIter;
use logos::{Logos, Skip};
use memchr::{memchr, memchr3, memmem};
use thiserror::Error;

pub type Lexer<'a> = logos::Lexer<'a, Token>;
pub type Result<T, E = LexingError> = std::result::Result<T, E>;

#[derive(Logos, Clone, Copy, Debug, PartialEq)]
#[logos(utf8 = false)]
#[logos(skip(r"(?&ignore)"))]
#[logos(skip("#", skip_comment))]
#[logos(extras = Extra)]
#[logos(subpattern identifier = r"[a-zA-Z_][a-zA-Z0-9_]*")]
#[logos(subpattern ignore = r"(?:[ \t\r]|(\\\r?\n))+")]
#[logos(subpattern order = r"([eE][+-]?\d+)")]
#[logos(error(LexingError, callback = |lex| LexingError::unexpected(lex)))]
pub enum Token {
    #[regex(r"\d+", parse_num, priority = 9)]
    Numeric,
    // Not emitted by Logos directly.
    Integer(i32),
    #[regex(r"\d+(\.\d*)?(?&order)?", parse_float, priority = 8)]
    #[regex(r"\.\d+(?&order)?", parse_float)]
    Number(BlobId),
    #[token("\"", parse_string)]
    String(BlobId),
    #[token("BEGIN", accept_expression)]
    BeginPattern,
    #[token("END", accept_expression)]
    EndPattern,
    #[token("BEGINFILE", |lex| parse_non_posix_keyword(lex, Token::BeginFilePattern))]
    BeginFilePattern,
    #[token("ENDFILE", |lex| parse_non_posix_keyword(lex, Token::EndFilePattern))]
    EndFilePattern,
    #[token("@load")]
    LoadDirective,
    #[token("@include")]
    IncludeDirective,
    #[token("@nsinclude", parse_non_posix_operator)]
    NsIncludeDirective,
    #[regex("@namespace", parse_non_posix_operator)]
    NamespaceDirective,
    #[token("@concurrent", parse_non_gnu_directive)]
    Concurrent,
    #[token("join", |lex| parse_uu_keyword(lex, Token::Join))]
    Join,
    #[token("yield", |lex| parse_uu_keyword(lex, Token::Yield))]
    Yield,
    #[token("if", accept_expression)]
    If,
    #[token("else", accept_expression)]
    Else,
    #[token("switch", accept_expression)]
    Switch,
    #[token("case", accept_expression)]
    Case,
    #[token("default", accept_expression)]
    Default,
    #[token("do", accept_expression)]
    Do,
    #[token("while", accept_expression)]
    While,
    #[token("for", accept_expression)]
    For,
    #[token("in", accept_expression)]
    In,
    #[token("print", accept_expression)]
    Print,
    #[token("printf", accept_expression)]
    Printf,
    #[token("getline", accept_expression)]
    Getline,
    #[token("next", accept_expression)]
    Next,
    #[token("nextfile", accept_expression)]
    NextFile,
    #[token("exit", accept_expression)]
    Exit,
    #[token("break", accept_expression)]
    Break,
    #[token("continue", accept_expression)]
    Continue,
    #[token("return", accept_expression)]
    Return,
    #[token("delete", accept_expression)]
    Delete,
    #[token("function", accept_expression)]
    #[token("func", |lex| parse_non_posix_keyword(lex, Token::Function))]
    Function,
    #[token("length", accept_operator)]
    Length,
    #[token("substr", accept_expression)]
    Substr,
    #[token("split", accept_expression)]
    Split,
    #[token("sub", accept_expression)]
    Sub,
    #[token("gsub", accept_expression)]
    Gsub,
    #[token("match", accept_expression)]
    MatchFn,
    #[token("index", accept_expression)]
    Index,
    #[token("sprintf", accept_expression)]
    Sprintf,
    #[token("toupper", accept_expression)]
    Toupper,
    #[token("tolower", accept_expression)]
    Tolower,
    #[token("gensub", |lex| parse_non_posix_keyword(lex, Token::Gensub))]
    Gensub,
    #[token("patsplit", |lex| parse_non_posix_keyword(lex, Token::Patsplit))]
    Patsplit,
    #[token("strtonum", |lex| parse_non_posix_keyword(lex, Token::Strtonum))]
    Strtonum,
    #[token("close", accept_expression)]
    Close,
    #[token("fflush", accept_expression)]
    Fflush,
    #[token("system", accept_expression)]
    System,
    #[token("int", accept_expression)]
    Int,
    #[token("sqrt", accept_expression)]
    Sqrt,
    #[token("exp", accept_expression)]
    Exp,
    #[token("log", accept_expression)]
    Log,
    #[token("sin", accept_expression)]
    Sin,
    #[token("cos", accept_expression)]
    Cos,
    #[token("atan2", accept_expression)]
    Atan2,
    #[token("rand", accept_expression)]
    Rand,
    #[token("srand", accept_expression)]
    Srand,
    #[token("systime", |lex| parse_non_posix_keyword(lex, Token::Systime))]
    Systime,
    #[token("mktime", |lex| parse_non_posix_keyword(lex, Token::Mktime))]
    Mktime,
    #[token("strftime", |lex| parse_non_posix_keyword(lex, Token::Strftime))]
    Strftime,
    #[token("typeof", |lex| parse_non_posix_keyword(lex, Token::Typeof))]
    Typeof,
    #[token("isarray", |lex| parse_non_posix_keyword(lex, Token::Isarray))]
    Isarray,
    #[token("asort", |lex| parse_non_posix_keyword(lex, Token::Asort))]
    Asort,
    #[token("asorti", |lex| parse_non_posix_keyword(lex, Token::Asorti))]
    Asorti,
    #[token("and", |lex| parse_non_posix_keyword(lex, Token::And))]
    And,
    #[token("or", |lex| parse_non_posix_keyword(lex, Token::Or))]
    Or,
    #[token("xor", |lex| parse_non_posix_keyword(lex, Token::Xor))]
    Xor,
    #[token("compl", |lex| parse_non_posix_keyword(lex, Token::Compl))]
    Compl,
    #[token("lshift", |lex| parse_non_posix_keyword(lex, Token::Lshift))]
    Lshift,
    #[token("rshift", |lex| parse_non_posix_keyword(lex, Token::Rshift))]
    Rshift,
    #[regex("(awk::)?NR", accept_operator)]
    NrVariable,
    #[regex("(awk::)?NF", accept_operator)]
    NfVariable,
    #[regex("(awk::)?FS", accept_operator)]
    FsVariable,
    #[regex("(awk::)?FPAT", accept_operator)]
    FpatVariable,
    #[regex("(awk::)?FIELDWIDTHS", accept_operator)]
    FieldwidthsVariable,
    #[regex("(awk::)?RS", accept_operator)]
    RsVariable,
    #[regex("(awk::)?RT", accept_operator)]
    RtVariable,
    #[regex("(awk::)?OFS", accept_operator)]
    OfsVariable,
    #[regex("(awk::)?ORS", accept_operator)]
    OrsVariable,
    #[regex("(awk::)?FILENAME", accept_operator)]
    FilenameVariable,
    #[regex("(awk::)?ARGC", accept_operator)]
    ArgcVariable,
    #[regex("(awk::)?ARGV", accept_operator)]
    ArgvVariable,
    #[regex("(awk::)?SUBSEP", accept_operator)]
    SubsepVariable,
    #[regex("(awk::)?FNR", accept_operator)]
    FnrVariable,
    #[regex("(awk::)?ARGIND", accept_operator)]
    ArgindVariable,
    #[regex("(awk::)?OFMT", accept_operator)]
    OfmtVariable,
    #[regex("(awk::)?RSTART", accept_operator)]
    RstartVariable,
    #[regex("(awk::)?RLENGTH", accept_operator)]
    RlengthVariable,
    #[regex("(awk::)?IGNORECASE", |lex| {
        parse_extension_variable(lex, "IGNORECASE", Token::IgnorecaseVariable)
    })]
    IgnorecaseVariable,
    #[regex("(awk::)?ENVIRON", accept_operator)]
    EnvironVariable,
    #[regex("(awk::)?PROCINFO", accept_operator)]
    ProcinfoVariable,
    #[regex("(awk::)?SYMTAB", accept_operator)]
    SymtabVariable,
    #[regex("(awk::)?FUNCTAB", accept_operator)]
    FunctabVariable,
    #[regex("(?&identifier)", |lex| parse_ident(lex, ..))]
    Identifier(IdentId),
    #[regex("@(?&identifier)", parse_indirect_call)]
    IndirectCall(IdentId),
    #[token("::")]
    PathSpec,
    #[token("+", accept_expression)]
    Plus,
    #[token("-", accept_expression)]
    Minus,
    #[token("*", accept_expression)]
    Star,
    #[token("/", parse_regex_or_op)]
    Slash,
    /// Not generated by Logos directly.
    Regex(BlobId),
    #[token("@/", |lex| { accept_operator(lex); parse_content::<true, '/'>(lex) })]
    TypedRegex(BlobId),
    #[token("%", accept_expression)]
    Percent,
    #[token("^", accept_expression)]
    #[token("**", parse_non_posix_operator)]
    Circumflex,
    #[token("++", accept_operator)]
    Increment,
    #[token("--", accept_operator)]
    Decrement,
    #[token("=", accept_expression)]
    Assignment,
    #[token("+=", accept_expression)]
    PlusAssign,
    #[token("-=", accept_expression)]
    MinusAssign,
    #[token("*=", accept_expression)]
    StarAssign,
    /// Not generated by Logos directly.
    SlashAssign,
    #[token("%=", accept_expression)]
    PercentAssign,
    #[token("^=", accept_expression)]
    #[token("**=", parse_non_posix_operator)]
    CaretAssign,
    #[token("==", accept_expression)]
    EqualTo,
    #[token("!=", accept_expression)]
    NotEqualTo,
    #[token("<", accept_expression)]
    LesserThan,
    #[token("<=", accept_expression)]
    LesserOrEqualThan,
    #[token(">", accept_expression)]
    GreaterThan,
    #[token(">=", accept_expression)]
    GreaterOrEqualThan,
    #[token("&&", accept_expression)]
    BooleanAnd,
    #[token("||", accept_expression)]
    BooleanOr,
    #[token("!", accept_expression)]
    Negation,
    #[token("~", accept_expression)]
    Matching,
    #[token("!~", accept_expression)]
    NotMatching,
    #[token("|", accept_expression)]
    Pipe,
    #[token("|&", parse_non_posix_operator)]
    DoublePipe,
    #[token(">>", accept_expression)]
    AppendPipe,
    #[token("?", parse_ternary_part)]
    QuestionMark,
    #[token(":", parse_ternary_part)]
    Colon,
    #[token("{", accept_expression)]
    OpenBrace,
    #[token("}", accept_expression)]
    ClosedBrace,
    #[token("(", accept_expression)]
    OpenParent,
    #[token(")", accept_operator)]
    ClosedParent,
    #[token("[", accept_expression)]
    OpenBracket,
    #[token("]", accept_operator)]
    ClosedBracket,
    #[token(",", accept_expression)]
    Comma,
    #[token("$", accept_expression)]
    Record,
    #[regex(r"\n+", accept_expression)]
    Newline,
    #[regex(";", accept_expression)]
    Semicolon,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Extra {
    ctx: Context,
    posix_strict: bool,
    gnu_strict: bool,
    traditional: bool,
    encoding: LocaleEncoding,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Context {
    #[default]
    AcceptExpression,
    AcceptOperator,
}

#[derive(Debug, Default, Error, Clone, PartialEq, Eq)]
pub enum LexingError {
    #[default]
    #[error("Unknown error")]
    Unknown,
    #[error("Unexpected token at {:?}: {:?}", .0, .1)]
    Unexpected(Span, String),
    #[error("Unterminated string at {:?}", .0)]
    UnterminatedString(Span),
    #[error("Unterminated regex at {:?}", .0)]
    UnterminatedRegex(Span),
    #[error("Unexpected End of File!")]
    UnexpectedEof,
    #[error("Unknown token: {:?}.", .1)]
    UnavailableOnPosix(Span, String),
    #[error("Unknown token: {:?}.", .1)]
    UnavailableOnGnu(Span, String),
}

impl Token {
    pub fn lex(
        source: &[u8],
        posix_strict: bool,
        gnu_strict: bool,
        traditional: bool,
    ) -> Lexer<'_> {
        assert!(source.len() < u32::MAX as usize - 1);
        Self::lex_with_encoding(
            source,
            posix_strict,
            gnu_strict,
            traditional,
            LocaleEncoding::detect(),
        )
    }

    pub fn lex_with_encoding(
        source: &[u8],
        posix_strict: bool,
        gnu_strict: bool,
        traditional: bool,
        encoding: LocaleEncoding,
    ) -> Lexer<'_> {
        Lexer::with_extras(
            source,
            Extra {
                ctx: Context::AcceptExpression,
                posix_strict,
                gnu_strict,
                traditional,
                encoding,
            },
        )
    }
}

impl LexingError {
    fn to_utf8(lex: &mut Lexer) -> String {
        String::from_utf8_lossy(lex.slice()).to_string()
    }

    #[cold]
    fn unexpected(lex: &mut Lexer) -> Self {
        Self::Unexpected(lex.span().into(), Self::to_utf8(lex))
    }

    #[cold]
    fn non_posix(lex: &mut Lexer) -> Self {
        Self::UnavailableOnPosix(lex.span().into(), Self::to_utf8(lex))
    }

    #[cold]
    #[allow(dead_code)] // Remove if we add extensions that require it.
    fn non_uu(lex: &mut Lexer) -> Self {
        Self::UnavailableOnGnu(lex.span().into(), Self::to_utf8(lex))
    }
}

/// Skips a comment. A comment alone on its line also takes its newline, so
/// that comment-only lines are ignored wherever newlines are significant.
fn skip_comment(lex: &mut Lexer) -> Skip {
    let prev = &lex.source()[..lex.span().start];
    let is_line_comment = prev
        .iter()
        .rfind(|b| !matches!(b, b' ' | b'\t' | b'\r'))
        .is_none_or(|&b| b == b'\n');

    lex.bump(memchr(b'\n', lex.remainder()).unwrap_or(lex.remainder().len()));
    if is_line_comment && let [b'\n', ..] = lex.remainder() {
        lex.bump(1);
    }

    logos::skip(lex)
}

/// `?` and `:` of a conditional expression. POSIX does not allow a newline
/// after them.
fn parse_ternary_part(lex: &mut Lexer) -> Result<()> {
    if lex.extras.posix_strict {
        let mut rest = lex.remainder();
        loop {
            rest = match rest {
                [b' ' | b'\t' | b'\r', tail @ ..]
                | [b'\\', b'\n', tail @ ..]
                | [b'\\', b'\r', b'\n', tail @ ..] => tail,
                _ => break,
            };
        }
        if let [b'\n' | b'#', ..] = rest {
            return Err(LexingError::non_posix(lex));
        }
    }
    accept_expression(lex);
    Ok(())
}

fn parse_string(lex: &mut Lexer) -> Result<BlobId> {
    accept_operator(lex);
    parse_content::<false, '"'>(lex)
}

fn parse_regex_or_op(lex: &mut Lexer) -> Result<Token> {
    match lex.extras.ctx {
        Context::AcceptExpression => {
            accept_operator(lex);
            parse_content::<true, '/'>(lex).map(Token::Regex)
        }
        Context::AcceptOperator => {
            accept_expression(lex);
            if lex.remainder().first() == Some(&b'=') {
                lex.bump(1);
                Ok(Token::SlashAssign)
            } else {
                Ok(Token::Slash)
            }
        }
    }
}

fn parse_content<const REGEX: bool, const DELIMITER: char>(lex: &mut Lexer) -> Result<BlobId> {
    let rest = lex.remainder();
    // `start` is the first byte not yet copied to `out`, `pos` is where to
    // look for the next byte of interest.
    let mut start = 0;
    let mut pos = 0;
    // In a regex, a delimiter inside a bracket expression such as `[/]` is an
    // ordinary character.
    let mut in_bracket = false;
    let mut lists = ListScanner::default();
    let mut out = Cow::<'_, [u8]>::Borrowed(&[]);

    while let Some(rel_i) = if REGEX {
        rest[pos..]
            .iter()
            .position(|&b| matches!(b, b'\n' | b'\\' | b'[' | b']') || b == DELIMITER as u8)
    } else {
        memchr3(b'\n', b'\\', DELIMITER as u8, &rest[pos..])
    } {
        let i = pos + rel_i;
        pos = i + 1;

        match rest[i] {
            b'[' if REGEX => {
                if in_bracket {
                    // A character class such as `[:alpha:]`. Like gawk, only
                    // `[:` nests; `[.` and `[=` do not. The class ends on the
                    // same line: a newline ends the regex first.
                    if rest.get(i + 1) == Some(&b':')
                        && let Some(end) = rest[i + 2..]
                            .split(|&b| b == b'\n')
                            .next()
                            .and_then(|line| line.windows(2).position(|w| w == b":]"))
                    {
                        pos = i + 2 + end + 2;
                    }
                } else {
                    in_bracket = true;
                    // A `]` right after `[` or `[^` is part of the list.
                    match rest.get(pos..) {
                        Some([b'^', b']', ..]) => pos += 2,
                        Some([b']', ..]) => pos += 1,
                        _ => {}
                    }
                }
            }
            b']' if REGEX => in_bracket = false,
            d if d == DELIMITER as u8 && in_bracket => {}
            d if d == DELIMITER as u8 => {
                // push remaining segment
                lex.bump(i + 1);
                if start == 0 {
                    out = Cow::Borrowed(&rest[..i]);
                } else {
                    out.to_mut().extend_from_slice(&rest[start..i]);
                }
                return Ok(StaticInterner::intern(&out));
            }
            b'\\' => {
                out.to_mut().extend_from_slice(&rest[start..i]);
                let consumed = parse_escape::<REGEX>(
                    &rest[i..],
                    out.to_mut(),
                    lex.extras.posix_strict,
                    lex.extras.encoding,
                    &mut lists,
                )?;
                start = i + consumed;
                pos = start;
            }
            _ => break,
        }
    }
    if REGEX {
        Err(LexingError::UnterminatedRegex(lex.span().into()))
    } else {
        Err(LexingError::UnterminatedString(lex.span().into()))
    }
}

/// Decodes the escape sequences in `bytes` as in a string literal, for values
/// given on the command line such as `-F '\t'`. A trailing lone backslash is
/// kept as is.
pub fn unescape(bytes: &[u8], posix_strict: bool) -> Vec<u8> {
    unescape_with::<false>(bytes, posix_strict)
}

/// Decodes the escape sequences of a regex that comes from a string value
/// (such as `FS = "\\t"`, whose value is the two bytes `\t`) the way the lexer
/// does for a regex literal. `\\` and the escapes of regex operators are kept
/// for the regex engine; a trailing lone backslash is kept as is.
pub fn unescape_regex(bytes: &[u8], posix_strict: bool) -> Cow<'_, [u8]> {
    if memchr(b'\\', bytes).is_none() {
        Cow::Borrowed(bytes)
    } else {
        Cow::Owned(unescape_with::<true>(bytes, posix_strict))
    }
}

fn unescape_with<const REGEX: bool>(bytes: &[u8], posix_strict: bool) -> Vec<u8> {
    let encoding = LocaleEncoding::detect();
    let mut out = Vec::with_capacity(bytes.len());
    let mut lists = ListScanner::default();
    let mut start = 0;
    // Most values are a single escape such as `\t`.
    if bytes.first() == Some(&b'\\') {
        match parse_escape::<REGEX>(bytes, &mut out, posix_strict, encoding, &mut lists) {
            Ok(consumed) if consumed == bytes.len() => return out,
            Ok(consumed) => start = consumed,
            Err(_) => {
                out.push(b'\\');
                start = 1;
            }
        }
    }
    while let Some(rel_i) = memchr(b'\\', &bytes[start..]) {
        let i = start + rel_i;
        out.extend_from_slice(&bytes[start..i]);
        if let Ok(consumed) =
            parse_escape::<REGEX>(&bytes[i..], &mut out, posix_strict, encoding, &mut lists)
        {
            start = i + consumed;
        } else {
            out.push(b'\\');
            start = i + 1;
        }
    }
    out.extend_from_slice(&bytes[start..]);
    out
}

/// And you might ask, why do we do this, _especially_ on regexes, where our
/// engine probably would support this? Conformance, unsurprisingly. This is
/// tricky to get right; GNU is very specific about this behavior and their
/// choices have changed over time. We also get full regex operator filtering
/// as the unknown escape pass-through gives us that for free.
fn parse_escape<const REGEX: bool>(
    slice: &[u8],
    out: &mut Vec<u8>,
    posix_strict: bool,
    encoding: LocaleEncoding,
    lists: &mut ListScanner,
) -> Result<usize> {
    let mut count = 2;
    let is_oct = |x: char| ('0'..'8').contains(&x);
    let is_hex = |i: usize| {
        slice
            .get(i)
            .is_some_and(|&x| (x as char).is_ascii_hexdigit())
    };
    let is_slice_oct = |i| slice.get(i).map(|&x| x as char).is_some_and(is_oct);
    let is_regex_operator = |c: char| {
        matches!(
            c,
            '[' | ']'
                | '{'
                | '}'
                | '('
                | ')'
                | '*'
                | '+'
                | '^'
                | '$'
                | '.'
                | '?'
                | '|'
                | '-'
                | '\\'
        )
    };
    let is_gnu_regex_op = |c: char| {
        matches!(
            c,
            's' | 'S' | 'w' | 'W' | '<' | '>' | 'y' | 'B' | '`' | '\''
        )
    };

    let Some(to_escape) = slice.get(1).map(|x| *x as char) else {
        return Err(LexingError::UnexpectedEof);
    };

    if to_escape == '\n' {
        return Ok(count);
    }
    let escaped = match to_escape {
        c @ ('\\' | '"') if !REGEX => c,
        c if REGEX && (is_regex_operator(c) || (!posix_strict && is_gnu_regex_op(c))) => {
            out.push(b'\\');
            c
        }
        'a' => 7 as char,
        'b' => 8 as char,
        'f' => 12 as char,
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => 11 as char,
        n if is_oct(n) => {
            count += is_slice_oct(2) as usize + (is_slice_oct(2) && is_slice_oct(3)) as usize;
            slice[1..]
                .iter()
                .take(count - 1)
                .fold(0, |acc, digit| acc * 8 + digit - b'0') as char
        }
        'x' if !posix_strict => {
            let num_digits = is_hex(2) as usize + (is_hex(2) && is_hex(3)) as usize;

            if num_digits == 0 {
                'x'
            } else {
                count += num_digits;

                let value = parse_hex_digits(&slice[2..2 + num_digits]) as u8;
                value as char
            }
        }
        'u' if !posix_strict => {
            let num_digits = (2..=9).take_while(|&i| is_hex(i)).count();

            if num_digits == 0 {
                'u'
            } else {
                count += num_digits;

                let codepoint = parse_hex_digits(&slice[2..2 + num_digits]);
                if codepoint == u32::from(b'\\') {
                    '\\'
                } else {
                    encoding.encode_unicode_escape(codepoint, out);

                    return Ok(count);
                }
            }
        }
        // Unspecified by POSIX; we ditto GNU.
        c => c, // TODO: Output warning
    };
    out.push(escaped as u8);
    if REGEX && escaped == '\\' {
        let rest = &slice[count..];
        // gawk treats the backslash from \134 as escaping the next character; we keep it literal.
        // Skip \[, \], and \- because their existing behavior already matches gawk.
        if count > 2
            && lists.is_in_list(&out[..out.len() - 1])
            && !matches!(rest, [b'\\', b'[' | b']' | b'-', ..])
        {
            out.push(b'\\');
        }
        count += drop_backslash_before_y(rest, out);
    }
    Ok(count)
}

/// Follows a regex while it is being built.
#[derive(Default)]
struct ListScanner {
    pos: usize,
    in_list: bool,
    /// Where the search for the end of an open `[:name:]` goes on, or 0.
    unclosed: usize,
}

impl ListScanner {
    /// Goes on from the previous call, whose regex this one must extend.
    fn is_in_list(&mut self, regex: &[u8]) -> bool {
        if self.unclosed > 0 && !regex[self.unclosed..].contains(&b']') {
            self.unclosed = regex.len();
            return self.in_list;
        }
        self.unclosed = 0;
        while let [byte, tail @ ..] = &regex[self.pos..] {
            self.pos += match byte {
                b'\\' if tail.is_empty() => break,
                b'\\' => 2,
                b'[' if self.in_list => match tail {
                    [kind @ (b':' | b'.' | b'='), name @ ..] => {
                        match memmem::find(name, &[*kind, b']']) {
                            Some(end) => end + 4,
                            None if name.contains(&b']') => 1,
                            None => {
                                self.unclosed = regex.len();
                                break;
                            }
                        }
                    }
                    _ => 1,
                },
                b'[' => {
                    self.in_list = true;
                    let list = tail.strip_prefix(b"^").unwrap_or(tail);
                    let list = list.strip_prefix(b"]").unwrap_or(list);
                    1 + tail.len() - list.len()
                }
                b']' => {
                    self.in_list = false;
                    1
                }
                _ => 1,
            };
        }
        self.in_list
    }
}

/// Keeps the literal backslash in `\134y` from making the operator `\y`.
fn drop_backslash_before_y(rest: &[u8], out: &mut Vec<u8>) -> usize {
    if rest.first() != Some(&b'y') {
        return 0;
    }
    let backslashes = out.iter().rev().take_while(|&&b| b == b'\\').count();
    if backslashes % 2 == 0 {
        return 0;
    }
    out.pop();
    out.push(b'y');
    1
}

fn parse_hex_digits(slice: &[u8]) -> u32 {
    slice.iter().fold(0u32, |acc, &digit| {
        acc * 16
            + match digit {
                b'0'..=b'9' => (digit - b'0') as u32,
                b'a'..=b'f' => (digit - b'a' + 10) as u32,
                b'A'..=b'F' => (digit - b'A' + 10) as u32,
                _ => unreachable!(),
            }
    })
}

fn parse_ident(lex: &mut Lexer, index: impl SliceIndex<[u8], Output = [u8]>) -> IdentId {
    accept_operator(lex);
    // SAFETY: The regex matching ensures it is ASCII.
    let ident = unsafe { str::from_utf8_unchecked(lex.slice().get_unchecked(index)) };
    StaticInterner::intern_ident(ident)
}

fn parse_float(lex: &mut Lexer) -> BlobId {
    accept_operator(lex);
    // SAFETY: The regex matching ensures it is ASCII.
    let ident = unsafe { str::from_utf8_unchecked(lex.slice()) };
    let float = ident.parse::<f64>().unwrap_or(0.).to_ne_bytes();
    StaticInterner::intern(&float)
}

fn parse_num(lex: &mut Lexer) -> Token {
    accept_operator(lex);
    // SAFETY: The regex matching ensures it is ASCII.
    let ident = unsafe { str::from_utf8_unchecked(lex.slice()) };
    if let Ok(num) = ident.parse() {
        Token::Integer(num)
    } else {
        Token::Number(parse_float(lex))
    }
}

fn parse_non_posix_keyword(lex: &mut Lexer, other: Token) -> Token {
    if lex.extras.posix_strict {
        Token::Identifier(parse_ident(lex, ..))
    } else {
        accept_expression(lex);
        other
    }
}

fn parse_uu_keyword(lex: &mut Lexer, other: Token) -> Token {
    if lex.extras.gnu_strict || lex.extras.posix_strict {
        accept_operator(lex);
        Token::Identifier(parse_ident(lex, ..))
    } else {
        accept_expression(lex);
        other
    }
}

fn parse_extension_variable(lex: &mut Lexer, name: &str, variable: Token) -> Token {
    accept_operator(lex);
    if lex.extras.posix_strict || lex.extras.traditional {
        Token::Identifier(StaticInterner::intern_ident(name))
    } else {
        variable
    }
}

fn parse_non_posix_operator(lex: &mut Lexer) -> Result<()> {
    if lex.extras.posix_strict {
        Err(LexingError::non_posix(lex))
    } else {
        accept_expression(lex);
        Ok(())
    }
}

fn parse_non_gnu_directive(lex: &mut Lexer) -> Result<Token> {
    accept_expression(lex);
    if lex.extras.posix_strict {
        Err(LexingError::non_posix(lex))
    } else if lex.extras.gnu_strict {
        Ok(Token::IndirectCall(parse_ident(lex, 1..)))
    } else {
        Ok(Token::Concurrent)
    }
}

fn parse_indirect_call(lex: &mut Lexer) -> Result<IdentId> {
    if lex.extras.posix_strict {
        Err(LexingError::non_posix(lex))
    } else {
        Ok(parse_ident(lex, 1..))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    pub const fn ix(self) -> Range<usize> {
        Range { start: self.start as usize, end: self.end as usize }
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

impl From<Range<usize>> for Span {
    fn from(value: Range<usize>) -> Self {
        Self { start: value.start as u32, end: value.end as u32 }
    }
}

impl From<NewRange<usize>> for Span {
    fn from(value: NewRange<usize>) -> Self {
        Self { start: value.start as u32, end: value.end as u32 }
    }
}

impl From<Range<u32>> for Span {
    fn from(value: Range<u32>) -> Self {
        Self { start: value.start, end: value.end }
    }
}

impl From<NewRange<u32>> for Span {
    fn from(value: NewRange<u32>) -> Self {
        Self { start: value.start, end: value.end }
    }
}

impl From<Span> for Range<usize> {
    fn from(value: Span) -> Self {
        value.ix()
    }
}

const fn accept_expression(lex: &mut Lexer) {
    lex.extras.ctx = Context::AcceptExpression;
}

const fn accept_operator(lex: &mut Lexer) {
    lex.extras.ctx = Context::AcceptOperator;
}
