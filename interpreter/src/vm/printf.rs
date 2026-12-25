// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! `printf` with awk's argument rules; uucore formats the numbers.

use std::{
    io::{self, Write},
    iter,
    num::{NonZeroU64, NonZeroUsize},
};

use bigdecimal::RoundingMode;
use uucore::{
    extendedbigdecimal::ExtendedBigDecimal,
    format::num_format::{
        Case, Float, FloatVariant, ForceDecimal, Formatter, NumberAlignment, PositiveSign, Prefix,
        SignedInt, UnsignedInt, UnsignedIntVariant,
    },
};

use super::{ExecMode, types::Value};

const MIN_I64: f64 = i64::MIN as f64;
const EXP2_63: f64 = (1u128 << 63) as f64;
const EXP2_64: f64 = (1u128 << 64) as f64;

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("`printf` needs a format string!")]
    NoFormat,
    #[error("Not enough arguments to satisfy the `printf` format string!")]
    NotEnoughArgs,
    #[error("`printf` cannot mix `N$` positions with plain conversions in one format!")]
    MixedPositional,
    #[error("`printf` argument positions start at 1, so `0$` is not valid!")]
    ZeroPosition,
    #[error("A number after `*` in a `printf` format must be a position, like `*2$`!")]
    StarDigitsWithoutDollar,
    #[error("`printf` positions like `1$` are not available with `--posix` or `--traditional`!")]
    PosixPosition,
    #[error("A `printf` width or precision is larger than 2147483647!")]
    TooLarge,
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Default, Clone, Copy)]
struct Spec {
    minus: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    prec: Option<usize>,
}

struct Args<'v, 'a> {
    values: &'v [Value<'a>],
    next: usize,
    seen_position: bool,
    mode: ExecMode,
}

impl<'v, 'a> Args<'v, 'a> {
    fn at(&self, position: NonZeroUsize) -> Result<&'v Value<'a>, FormatError> {
        self.values
            .get(position.get() - 1)
            .ok_or(FormatError::NotEnoughArgs)
    }

    /// Returns `selected` by a position, or else the next argument.
    fn take(&mut self, selected: Option<&'v Value<'a>>) -> Result<&'v Value<'a>, FormatError> {
        let mixed = if selected.is_some() {
            self.next > 0
        } else {
            self.seen_position
        };
        if mixed {
            return Err(FormatError::MixedPositional);
        }
        if let Some(arg) = selected {
            return Ok(arg);
        }
        self.next += 1;
        self.values
            .get(self.next - 1)
            .ok_or(FormatError::NotEnoughArgs)
    }

    /// The argument for a `*`: positional only as `*N$`.
    fn star(&mut self, fmt: &[u8], i: &mut usize) -> Result<i64, FormatError> {
        if self.mode == ExecMode::Posix {
            return Ok(self.take(None)?.to_num() as i64);
        }
        // BUG(gawk): `*0$` reads the format string itself as the argument.
        let arg = match read_position(fmt, i, self.mode)? {
            Some(n) => self.at(n)?,
            None if fmt.get(*i).is_some_and(u8::is_ascii_digit) => {
                return Err(FormatError::StarDigitsWithoutDollar);
            }
            None => self.take(None)?,
        };
        Ok(arg.to_num() as i64)
    }
}

/// Formats `fmt` with `args`, appending to `out`.
pub(crate) fn format(
    fmt: &[u8],
    args: &[Value<'_>],
    mode: ExecMode,
    out: &mut Vec<u8>,
) -> Result<(), FormatError> {
    let mut args = Args { values: args, next: 0, seen_position: false, mode };
    let mut i = 0;
    while let Some(off) = memchr::memchr(b'%', &fmt[i..]) {
        out.extend_from_slice(&fmt[i..i + off]);
        let start = i + off;
        i = start + 1;

        let mut arg = None;
        let mut spec = Spec::default();
        while let Some(&flag) = fmt.get(i) {
            if !fmt[i - 1].is_ascii_digit()
                && let Some(n) = read_position(fmt, &mut i, mode)?
            {
                arg = Some(args.at(n)?);
                args.seen_position = true;
                continue;
            }
            match flag {
                b'-' => spec.minus = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alt = true,
                b'0' => spec.zero = true,
                b'\'' => {}
                b'*' => {
                    i += 1;
                    let width = args.star(fmt, &mut i)?;
                    spec.minus |= width < 0;
                    spec.width = usize::try_from(width.unsigned_abs()).unwrap_or(usize::MAX);
                    continue;
                }
                b'1'..=b'9' => {
                    spec.width = read_number(fmt, &mut i);
                    continue;
                }
                _ => break,
            }
            i += 1;
        }
        if fmt.get(i) == Some(&b'.') {
            i += 1;
            spec.prec = if fmt.get(i) == Some(&b'*') {
                i += 1;
                let prec = args.star(fmt, &mut i)?;
                (prec >= 0).then(|| usize::try_from(prec).unwrap_or(usize::MAX))
            } else {
                Some(read_number(fmt, &mut i))
            };
        }
        let modifiers = i;
        while let Some(m @ (b'h' | b'l' | b'L' | b'j' | b'z' | b't')) = fmt.get(i)
            && !fmt[modifiers..i].contains(m)
        {
            i += 1;
        }

        let Some(&conv) = fmt.get(i) else {
            out.extend_from_slice(&fmt[start..]);
            return Ok(());
        };
        i += 1;
        match conv {
            b'%' => out.push(b'%'),
            b'c' | b's' | b'd' | b'i' | b'o' | b'x' | b'X' | b'u' | b'e' | b'E' | b'f' | b'F'
            | b'g' | b'G' | b'a' | b'A' => {
                // C's printf takes the width and precision as an `int`.
                if spec.width.max(spec.prec.unwrap_or(0)) > i32::MAX as usize {
                    return Err(FormatError::TooLarge);
                }
                convert(conv, spec, args.take(arg)?, out)?;
            }
            _ => out.extend_from_slice(&fmt[start..i]),
        }
    }
    out.extend_from_slice(&fmt[i..]);
    Ok(())
}

/// Reads `N$` at `i`, leaving `i` unchanged when there is none.
fn read_position(
    fmt: &[u8],
    i: &mut usize,
    mode: ExecMode,
) -> Result<Option<NonZeroUsize>, FormatError> {
    let mut end = *i;
    let n = read_number(fmt, &mut end);
    if fmt.get(end) != Some(&b'$') {
        return Ok(None);
    }
    if mode == ExecMode::Posix {
        return Err(FormatError::PosixPosition);
    }
    *i = end + 1;
    NonZeroUsize::new(n)
        .map(Some)
        .ok_or(FormatError::ZeroPosition)
}

fn read_number(fmt: &[u8], i: &mut usize) -> usize {
    let mut n = 0usize;
    while let Some(d) = fmt.get(*i).filter(|b| b.is_ascii_digit()) {
        n = n.saturating_mul(10).saturating_add(usize::from(d - b'0'));
        *i += 1;
    }
    n
}

fn convert(conv: u8, spec: Spec, arg: &Value<'_>, out: &mut Vec<u8>) -> Result<(), FormatError> {
    let start = out.len();
    match conv {
        b's' => match (spec.prec, arg.as_str()) {
            (Some(prec), Some(text)) => out.extend_from_slice(char_prefix(text, prec)),
            (Some(prec), None) => {
                arg.write_string(out);
                let len = char_prefix(&out[start..], prec).len();
                out.truncate(start + len);
            }
            (None, _) => arg.write_string(out),
        },
        b'c' if arg.is_textual() => match char_prefix(arg.as_str().unwrap_or_default(), 1) {
            b"" => out.push(0),
            first => out.extend_from_slice(first),
        },
        // BUG(gawk): it pads this one by bytes instead of characters.
        b'c' => push_codepoint(out, arg.to_num()),
        _ => {
            let n = arg.to_num();
            if n.is_finite() {
                convert_number(conv, spec, n, out)?;
                let zero = spec.zero && (spec.prec.is_none() || b"aAeEfFgG".contains(&conv));
                return pad(out, start, spec, zero);
            }
            out.push(if n.is_sign_negative() { b'-' } else { b'+' });
            let word: &[u8] = if n.is_nan() { b"nan" } else { b"inf" };
            if conv.is_ascii_uppercase() {
                out.extend(word.iter().map(u8::to_ascii_uppercase));
            } else {
                out.extend_from_slice(word);
            }
        }
    }
    pad(out, start, spec, false)
}

fn convert_number(conv: u8, spec: Spec, n: f64, out: &mut Vec<u8>) -> Result<(), FormatError> {
    let positive_sign = if spec.plus {
        PositiveSign::Plus
    } else if spec.space {
        PositiveSign::Space
    } else {
        PositiveSign::None
    };
    let float_case = if matches!(conv, b'E' | b'G') {
        Case::Uppercase
    } else {
        Case::Lowercase
    };
    let prefix = if spec.alt { Prefix::Yes } else { Prefix::No };
    let float = |variant, precision| Float {
        variant,
        case: float_case,
        force_decimal: if spec.alt && conv != b'u' {
            ForceDecimal::Yes
        } else {
            ForceDecimal::No
        },
        width: 0,
        positive_sign,
        alignment: NumberAlignment::RightSpace,
        precision,
    };
    // gawk only treats an exact zero as zero here, not 0.1.
    let truncates_to_zero = n != 0. && n.trunc() == 0.;
    let int_prec = if truncates_to_zero {
        spec.prec.map(|prec| prec.max(1))
    } else {
        spec.prec
    };
    if truncates_to_zero && spec.alt && matches!(conv, b'x' | b'X') {
        out.extend_from_slice(&[b'0', conv]);
    }
    match conv {
        b'd' | b'i' if (MIN_I64..EXP2_63).contains(&n) => SignedInt {
            width: 0,
            precision: int_prec,
            positive_sign,
            alignment: NumberAlignment::RightSpace,
        }
        .fmt(out, n as i64),
        b'd' | b'i' => {
            let start = out.len();
            Float {
                force_decimal: ForceDecimal::No,
                ..float(FloatVariant::Decimal, Some(0))
            }
            .fmt(&mut *out, &n.into())?;
            let sign = usize::from(!out[start].is_ascii_digit());
            let width = sign + spec.prec.unwrap_or(0);
            return pad(out, start, Spec { width, ..Spec::default() }, true);
        }
        b'o' | b'x' | b'X' | b'u' if (MIN_I64..EXP2_64).contains(&n) => UnsignedInt {
            variant: match conv {
                b'o' => UnsignedIntVariant::Octal(prefix),
                b'u' => UnsignedIntVariant::Decimal,
                b'X' => UnsignedIntVariant::Hexadecimal(Case::Uppercase, prefix),
                _ => UnsignedIntVariant::Hexadecimal(Case::Lowercase, prefix),
            },
            width: 0,
            precision: int_prec,
            alignment: NumberAlignment::RightSpace,
        }
        .fmt(out, if n < 0.0 { n as i64 as u64 } else { n as u64 }),
        b'a' | b'A' => return push_hex_float(conv, spec, n, out),
        b'f' | b'F' => float(FloatVariant::Decimal, spec.prec).fmt(out, &n.into()),
        b'e' | b'E' => {
            let n = round_half_even(n, spec.prec.unwrap_or(6).saturating_add(1));
            float(FloatVariant::Scientific, spec.prec).fmt(out, &n)
        }
        // `%g`, and the unsigned conversions of a number that does not fit in 64 bits.
        _ => {
            let n = round_half_even(n, spec.prec.unwrap_or(6).max(1));
            float(FloatVariant::Shortest, spec.prec).fmt(out, &n)
        }
    }?;
    Ok(())
}

// uucore's `%a` follows the x86 `long double`, so it prints 1 as `0x8p-3`.
fn push_hex_float(conv: u8, spec: Spec, n: f64, out: &mut Vec<u8>) -> Result<(), FormatError> {
    const FRACTION_BITS: u32 = f64::MANTISSA_DIGITS - 1;
    const FRACTION_DIGITS: usize = FRACTION_BITS as usize / 4;

    let start = out.len();
    if n.is_sign_negative() {
        out.push(b'-');
    } else if spec.plus {
        out.push(b'+');
    } else if spec.space {
        out.push(b' ');
    }

    let bits = n.abs().to_bits();
    let biased = (bits >> FRACTION_BITS) as i32;
    let implicit = u64::from(biased != 0) << FRACTION_BITS;
    let mantissa = (bits & ((1 << FRACTION_BITS) - 1)) | implicit;
    let exponent = if bits == 0 {
        0
    } else {
        biased.max(1) - (f64::MAX_EXP - 1)
    };

    let shortest = FRACTION_DIGITS.saturating_sub(mantissa.trailing_zeros() as usize / 4);
    let digits = spec.prec.unwrap_or(shortest);
    let kept = digits.min(FRACTION_DIGITS);
    let dropped_bits = 4 * (FRACTION_DIGITS - kept);
    let mut rounded = mantissa >> dropped_bits;
    let dropped = mantissa - (rounded << dropped_bits);
    let half = (1u64 << dropped_bits) / 2;
    if dropped > half || (dropped == half && half != 0 && rounded % 2 == 1) {
        rounded += 1;
    }

    write!(out, "0x{}", rounded >> (4 * kept))?;
    if digits > 0 || spec.alt {
        out.push(b'.');
    }
    if kept > 0 {
        write!(out, "{:0kept$x}", rounded & ((1 << (4 * kept)) - 1))?;
    }
    out.resize(out.len() + digits - kept, b'0');
    write!(out, "p{exponent:+}")?;
    if conv == b'A' {
        out[start..].make_ascii_uppercase();
    }
    Ok(())
}

/// uucore rounds `%e` and `%g` ties away from zero; C rounds them to even.
fn round_half_even(n: f64, digits: usize) -> ExtendedBigDecimal {
    match ExtendedBigDecimal::from(n) {
        ExtendedBigDecimal::BigDecimal(bd) if (digits as u64) < bd.digits() => {
            let digits = NonZeroU64::new(digits as u64).unwrap_or(NonZeroU64::MIN);
            ExtendedBigDecimal::BigDecimal(bd.with_precision_round(digits, RoundingMode::HalfEven))
        }
        n => n,
    }
}

/// Pads `out[start..]` to a width in characters; zeros go after a sign or `0x`.
fn pad(out: &mut Vec<u8>, start: usize, spec: Spec, zero: bool) -> Result<(), FormatError> {
    if spec.width == 0 {
        return Ok(());
    }
    let fill = spec
        .width
        .saturating_sub(char_lengths(&out[start..]).count());
    if fill == 0 {
        return Ok(());
    }
    out.try_reserve(fill)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    if spec.minus {
        out.resize(out.len() + fill, b' ');
    } else if zero {
        let mut at = start + usize::from(matches!(out.get(start), Some(b'+' | b'-' | b' ')));
        if matches!(out.get(at..at + 2), Some(b"0x" | b"0X")) {
            at += 2;
        }
        out.splice(at..at, iter::repeat_n(b'0', fill));
    } else {
        out.splice(start..start, iter::repeat_n(b' ', fill));
    }
    Ok(())
}

/// The first `n` characters of `bytes`.
fn char_prefix(bytes: &[u8], n: usize) -> &[u8] {
    // A character is at most 4 bytes, so the rest need not be decoded.
    let head = &bytes[..bytes.len().min(n.saturating_mul(4))];
    &bytes[..char_lengths(head).take(n).sum()]
}

/// Byte length of each character; each byte of invalid UTF-8 is one character.
fn char_lengths(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    bytes.utf8_chunks().flat_map(|chunk| {
        let valid = chunk.valid().chars().map(char::len_utf8);
        valid.chain(iter::repeat_n(1, chunk.invalid().len()))
    })
}

/// `%c` of a number: its low 32 bits as a code point, or else its low byte.
fn push_codepoint(out: &mut Vec<u8>, n: f64) {
    let cp = (n as u64) as u32;
    match char::from_u32(cp) {
        Some(c) => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        None => out.push(cp as u8),
    }
}
