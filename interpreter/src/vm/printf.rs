// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! `printf` with awk's argument rules; uucore formats the numbers.

use std::io;
use std::num::NonZeroU64;

use bigdecimal::RoundingMode;
use uucore::extendedbigdecimal::ExtendedBigDecimal;
use uucore::format::num_format::{
    Case, Float, FloatVariant, ForceDecimal, Formatter, NumberAlignment, PositiveSign, Prefix,
    SignedInt, UnsignedInt, UnsignedIntVariant,
};

use super::types::Value;

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("`printf` needs a format string!")]
    NoFormat,
    #[error("Not enough arguments to satisfy the `printf` format string!")]
    NotEnoughArgs,
    #[error("`printf` cannot mix `N$` positions with plain conversions in one format!")]
    MixedPositional,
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
    positional: Option<bool>,
}

impl<'v, 'a> Args<'v, 'a> {
    fn take(&mut self, position: Option<usize>) -> Result<&'v Value<'a>, FormatError> {
        let is_positional = position.is_some();
        if *self.positional.get_or_insert(is_positional) != is_positional {
            return Err(FormatError::MixedPositional);
        }
        let index = position.map_or_else(
            || {
                self.next += 1;
                Some(self.next - 1)
            },
            |n| n.checked_sub(1),
        );
        index
            .and_then(|i| self.values.get(i))
            .ok_or(FormatError::NotEnoughArgs)
    }

    /// The argument for a `*`: positional only as `*N$`.
    fn star(&mut self, fmt: &[u8], i: &mut usize) -> Result<i64, FormatError> {
        let arg = match read_position(fmt, i) {
            Some(n) => n
                .checked_sub(1)
                .and_then(|n| self.values.get(n))
                .ok_or(FormatError::NotEnoughArgs)?,
            None => self.take(None)?,
        };
        Ok(arg.to_num() as i64)
    }
}

/// Formats `fmt` with `args`, appending to `out`.
pub(crate) fn format(fmt: &[u8], args: &[Value<'_>], out: &mut Vec<u8>) -> Result<(), FormatError> {
    let mut args = Args { values: args, next: 0, positional: None };
    let mut i = 0;
    while let Some(off) = memchr::memchr(b'%', &fmt[i..]) {
        out.extend_from_slice(&fmt[i..i + off]);
        let start = i + off;
        i = start + 1;

        let position = read_position(fmt, &mut i);
        let mut spec = Spec::default();
        while let Some(&flag) = fmt.get(i) {
            match flag {
                b'-' => spec.minus = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alt = true,
                b'0' => spec.zero = true,
                b'\'' => {}
                _ => break,
            }
            i += 1;
        }

        if fmt.get(i) == Some(&b'*') {
            i += 1;
            let width = args.star(fmt, &mut i)?;
            spec.minus |= width < 0;
            spec.width = usize::try_from(width.unsigned_abs()).unwrap_or(usize::MAX);
        } else {
            spec.width = read_number(fmt, &mut i);
        }
        if fmt.get(i) == Some(&b'.') {
            i += 1;
            spec.prec = if fmt.get(i) == Some(&b'*') {
                i += 1;
                usize::try_from(args.star(fmt, &mut i)?).ok()
            } else {
                Some(read_number(fmt, &mut i))
            };
        }
        if matches!(fmt.get(i), Some(b'h' | b'l' | b'L')) {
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
            | b'g' | b'G' => {
                // C's printf takes the width and precision as an `int`.
                if spec.width.max(spec.prec.unwrap_or(0)) > i32::MAX as usize {
                    return Err(FormatError::TooLarge);
                }
                convert(conv, spec, args.take(position)?, out)?;
            }
            _ => out.extend_from_slice(&fmt[start..i]),
        }
    }
    out.extend_from_slice(&fmt[i..]);
    Ok(())
}

/// Reads `N$` at `i`, leaving `i` unchanged when there is none.
fn read_position(fmt: &[u8], i: &mut usize) -> Option<usize> {
    let mut j = *i;
    let n = read_number(fmt, &mut j);
    (j > *i && fmt.get(j) == Some(&b'$')).then(|| {
        *i = j + 1;
        n
    })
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
        b's' => {
            arg.write_string(out);
            if let Some(prec) = spec.prec {
                let end: usize = char_lengths(&out[start..]).take(prec).sum();
                out.truncate(start + end);
            }
        }
        b'c' if arg.is_textual() => {
            let text = arg.as_str().unwrap_or_default();
            match char_lengths(text).next() {
                Some(len) => out.extend_from_slice(&text[..len]),
                None => out.push(0),
            }
        }
        b'c' => push_codepoint(out, arg.to_num()),
        _ => {
            let n = arg.to_num();
            if n.is_finite() {
                convert_number(conv, spec, n, out)?;
                let zero = spec.zero && (spec.prec.is_none() || b"eEfFgG".contains(&conv));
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

fn convert_number(conv: u8, spec: Spec, n: f64, out: &mut Vec<u8>) -> io::Result<()> {
    let positive_sign = if spec.plus {
        PositiveSign::Plus
    } else if spec.space {
        PositiveSign::Space
    } else {
        PositiveSign::None
    };
    let case = if conv.is_ascii_uppercase() {
        Case::Uppercase
    } else {
        Case::Lowercase
    };
    let prefix = if spec.alt { Prefix::Yes } else { Prefix::No };
    let float = |variant, precision| Float {
        variant,
        case,
        force_decimal: if spec.alt {
            ForceDecimal::Yes
        } else {
            ForceDecimal::No
        },
        width: 0,
        positive_sign,
        alignment: NumberAlignment::RightSpace,
        precision,
    };
    match conv {
        b'd' | b'i' if n.abs() < 9_223_372_036_854_775_808.0 => SignedInt {
            width: 0,
            precision: spec.prec,
            positive_sign,
            alignment: NumberAlignment::RightSpace,
        }
        .fmt(out, n as i64),
        b'd' | b'i' => float(FloatVariant::Decimal, Some(0)).fmt(out, &n.into()),
        b'o' | b'x' | b'X' | b'u' if n < 18_446_744_073_709_551_616.0 => UnsignedInt {
            variant: match conv {
                b'o' => UnsignedIntVariant::Octal(prefix),
                b'u' => UnsignedIntVariant::Decimal,
                _ => UnsignedIntVariant::Hexadecimal(case, prefix),
            },
            width: 0,
            precision: spec.prec,
            alignment: NumberAlignment::RightSpace,
        }
        .fmt(out, if n < 0.0 { n as i64 as u64 } else { n as u64 }),
        b'o' | b'x' | b'X' | b'u' => Float {
            case: Case::Lowercase,
            ..float(FloatVariant::Shortest, None)
        }
        .fmt(out, &round_half_even(n, 6)),
        b'f' | b'F' => float(FloatVariant::Decimal, spec.prec).fmt(out, &n.into()),
        b'e' | b'E' => {
            let n = round_half_even(n, spec.prec.unwrap_or(6).saturating_add(1));
            float(FloatVariant::Scientific, spec.prec).fmt(out, &n)
        }
        _ => {
            let n = round_half_even(n, spec.prec.unwrap_or(6).max(1));
            float(FloatVariant::Shortest, spec.prec).fmt(out, &n)
        }
    }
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

/// Pads `out[start..]` to the width, counted in characters. Zeros go after a sign or `0x`.
fn pad(out: &mut Vec<u8>, start: usize, spec: Spec, zero: bool) -> Result<(), FormatError> {
    let fill = spec
        .width
        .saturating_sub(char_lengths(&out[start..]).count());
    out.try_reserve(fill)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    if spec.minus {
        out.resize(out.len() + fill, b' ');
    } else if zero {
        let mut at = start + usize::from(matches!(out.get(start), Some(b'+' | b'-' | b' ')));
        if matches!(out.get(at..at + 2), Some(b"0x" | b"0X")) {
            at += 2;
        }
        out.splice(at..at, std::iter::repeat_n(b'0', fill));
    } else {
        out.splice(start..start, std::iter::repeat_n(b' ', fill));
    }
    Ok(())
}

/// Byte length of each character; each byte of invalid UTF-8 is one character.
fn char_lengths(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    bytes.utf8_chunks().flat_map(|chunk| {
        let valid = chunk.valid().chars().map(char::len_utf8);
        valid.chain(std::iter::repeat_n(1, chunk.invalid().len()))
    })
}

/// `%c` of a number: the low 32 bits as a code point, or the low byte if not one.
fn push_codepoint(out: &mut Vec<u8>, n: f64) {
    let cp = (n as u64) as u32;
    match char::from_u32(cp) {
        Some(c) => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        None => out.push(cp as u8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Formats with the given arguments, returning the output.
    fn fmt(f: &[u8], args: &[Value<'_>]) -> Result<String, FormatError> {
        let mut out = Vec::new();
        format(f, args, &mut out)?;
        Ok(String::from_utf8(out).expect("UTF-8 output"))
    }

    /// Like [`fmt`], for output that may contain bytes that are not UTF-8.
    fn fmt_bytes(f: &[u8], args: &[Value<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        format(f, args, &mut out).expect("format");
        out
    }

    fn num(n: f64) -> Value<'static> {
        Value::new_num(n)
    }

    fn text(s: &'static [u8]) -> Value<'static> {
        Value::new_str(s)
    }

    #[test]
    fn integer_conversions_match_gawk() {
        assert_eq!(fmt(b"%d|%i", &[num(-7.9), num(3.9)]).unwrap(), "-7|3");
        assert_eq!(
            fmt(b"%5d|%-5d|%05d", &[num(42.), num(7.), num(42.)]).unwrap(),
            "   42|7    |00042"
        );
        assert_eq!(fmt(b"%+d|% d", &[num(5.), num(5.)]).unwrap(), "+5| 5");
        assert_eq!(
            fmt(b"%.3d|%+5.3d", &[num(5.), num(7.)]).unwrap(),
            "005| +007"
        );
        assert_eq!(fmt(b"[%.0d]", &[num(0.)]).unwrap(), "[]");
        assert_eq!(fmt(b"%d", &[num(1e20)]).unwrap(), "100000000000000000000");
        assert_eq!(
            fmt(b"%d", &[num(-9_223_372_036_854_775_808.0)]).unwrap(),
            "-9223372036854775808"
        );
        assert_eq!(fmt(b"%+.0d|", &[num(0.)]).unwrap(), "+|");
    }

    #[test]
    fn unsigned_conversions_match_gawk() {
        assert_eq!(
            fmt(b"%x|%X|%o", &[num(-1.), num(255.), num(8.)]).unwrap(),
            "ffffffffffffffff|FF|10"
        );
        assert_eq!(fmt(b"%u", &[num(-1.)]).unwrap(), "18446744073709551615");
        assert_eq!(fmt(b"%o", &[num(-8.)]).unwrap(), "1777777777777777777770");
        assert_eq!(
            fmt(b"%#x|%#o|%#x", &[num(255.), num(8.), num(0.)]).unwrap(),
            "0xff|010|0"
        );
        assert_eq!(fmt(b"%#.3o|", &[num(8.)]).unwrap(), "010|");
        assert_eq!(
            fmt(b"%+x|%08x", &[num(10.), num(255.)]).unwrap(),
            "a|000000ff"
        );
    }

    #[test]
    fn unsigned_at_and_above_2_64_match_gawk() {
        // 2^64 is outside the 64-bit range: gawk on x86-64 prints it as %g. gawk on
        // arm64 prints all ones here (a platform-dependent cast), so %g is used on both.
        assert_eq!(
            fmt(b"%x", &[num(18_446_744_073_709_551_616.0)]).unwrap(),
            "1.84467e+19"
        );
        assert_eq!(
            fmt(b"%x", &[num(18_446_744_073_709_555_712.0)]).unwrap(),
            "1.84467e+19"
        );
        assert_eq!(fmt(b"%o", &[num(1e30)]).unwrap(), "1e+30");
        assert_eq!(fmt(b"%X", &[num(1e20)]).unwrap(), "1e+20");
    }

    #[test]
    fn float_conversions_match_gawk() {
        assert_eq!(
            fmt(b"%5.2f|%f", &[num(1.23456), num(1e15)]).unwrap(),
            " 1.23|1000000000000000.000000"
        );
        assert_eq!(
            fmt(
                b"%e|%.2e|%E",
                &[num(123_456_789.), num(0.000_123), num(1e100)]
            )
            .unwrap(),
            "1.234568e+08|1.23e-04|1.000000E+100"
        );
        assert_eq!(
            fmt(b"%.15e", &[num(1. / 3.)]).unwrap(),
            "3.333333333333333e-01"
        );
        assert_eq!(
            fmt(
                b"%g|%g|%g|%g|%g",
                &[
                    num(100_000.),
                    num(1_000_000.),
                    num(0.0001),
                    num(0.00001),
                    num(123.456)
                ]
            )
            .unwrap(),
            "100000|1e+06|0.0001|1e-05|123.456"
        );
        assert_eq!(
            fmt(b"%.10g|%.17g", &[num(1. / 3.), num(0.1)]).unwrap(),
            "0.3333333333|0.10000000000000001"
        );
        assert_eq!(
            fmt(b"%#.3g|%#g|%g", &[num(1.), num(1.), num(0.5)]).unwrap(),
            "1.00|1.00000|0.5"
        );
        assert_eq!(
            fmt(b"%-8.3e|%+g|%05.1f", &[num(1234.5), num(2.), num(2.25)]).unwrap(),
            "1.234e+03|+2|002.2"
        );
        assert_eq!(fmt(b"%g|%g", &[num(-0.0), num(0.)]).unwrap(), "-0|0");
        assert_eq!(
            fmt(b"%.0e|%#.0f", &[num(15.), num(3.)]).unwrap(),
            "2e+01|3."
        );
    }

    #[test]
    fn alternate_form_keeps_the_point_for_g() {
        // gawk: `%#g` always has a decimal point, even with no fraction digits.
        assert_eq!(
            fmt(b"%#.3g|%#g", &[num(123.), num(100_000.)]).unwrap(),
            "123.|100000."
        );
    }

    #[test]
    fn non_finite_values_match_gawk() {
        assert_eq!(
            fmt(b"%f|%E", &[num(f64::INFINITY), num(f64::INFINITY)]).unwrap(),
            "+inf|+INF"
        );
        assert_eq!(
            fmt(
                b"%5.2f|%-6e|%f",
                &[
                    num(f64::NEG_INFINITY),
                    num(f64::NEG_INFINITY),
                    num(f64::NAN)
                ]
            )
            .unwrap(),
            " -inf|-inf  |+nan"
        );
        assert_eq!(fmt(b"%08f", &[num(f64::NAN)]).unwrap(), "    +nan");
        assert_eq!(fmt(b"%d", &[num(f64::INFINITY)]).unwrap(), "+inf");
    }

    #[test]
    fn negative_nan_prints_with_its_sign_bit() {
        // `"-nan"` converts to a NaN with the sign bit set, which gawk prints as -nan.
        let negative_nan = f64::from_bits(0xfff8_0000_0000_0000);
        assert!(negative_nan.is_nan() && negative_nan.is_sign_negative());
        assert_eq!(
            fmt(
                b"%f|%08.2f|%E",
                &[num(negative_nan), num(negative_nan), num(negative_nan)]
            )
            .unwrap(),
            "-nan|    -nan|-NAN"
        );
    }

    #[test]
    fn string_conversions_match_gawk() {
        assert_eq!(
            fmt(
                b"%.3s|%10s|%-10s|%.0s|",
                &[text(b"abcdef"), text(b"hi"), text(b"hi"), text(b"xyz")]
            )
            .unwrap(),
            "abc|        hi|hi        ||"
        );
        assert_eq!(fmt(b"%05s", &[text(b"ab")]).unwrap(), "   ab");
        assert_eq!(fmt(b"%c%c", &[num(65.), text(b"hello")]).unwrap(), "Ah");
        assert_eq!(
            fmt(b"%5c|%-3c|", &[text(b"x"), num(66.)]).unwrap(),
            "    x|B  |"
        );
        assert_eq!(
            fmt(b"[%c][%2c]", &[text(b""), text(b"")]).unwrap(),
            "[\0][ \0]"
        );
    }

    #[test]
    fn string_width_and_precision_count_characters() {
        // gawk in a UTF-8 locale: `é` is one character, two bytes.
        assert_eq!(
            fmt(
                "%.1s|%3s|%3c|".as_bytes(),
                &[
                    text("éa".as_bytes()),
                    text("é".as_bytes()),
                    text("é".as_bytes())
                ]
            )
            .unwrap(),
            "é|  é|  é|"
        );
        // Truncation never splits a character.
        assert_eq!(
            fmt_bytes("%.1s".as_bytes(), &[text("éa".as_bytes())]),
            "é".as_bytes()
        );
    }

    #[test]
    fn grouping_flag_is_accepted_and_ignored() {
        assert_eq!(
            fmt(b"%'d|%'.2f|", &[num(1234.), num(1234.5)]).unwrap(),
            "1234|1234.50|"
        );
    }

    #[test]
    fn star_takes_width_and_precision_from_arguments() {
        assert_eq!(fmt(b"%*d|", &[num(5.), num(42.)]).unwrap(), "   42|");
        assert_eq!(fmt(b"%-*d|", &[num(-4.), num(7.)]).unwrap(), "7   |");
        assert_eq!(fmt(b"%.*f|", &[num(2.), num(1.23456)]).unwrap(), "1.23|");
        assert_eq!(
            fmt(b"%*.*d|", &[num(6.), num(3.), num(5.)]).unwrap(),
            "   005|"
        );
        assert_eq!(
            fmt(b"%.*s|", &[num(-2.), text(b"abcdef")]).unwrap(),
            "abcdef|"
        );
    }

    #[test]
    fn positional_arguments_select_by_number() {
        assert_eq!(fmt(b"%2$s%1$s|", &[text(b"a"), text(b"b")]).unwrap(), "ba|");
        assert_eq!(fmt(b"%1$s %1$s|", &[text(b"a")]).unwrap(), "a a|");
        assert_eq!(fmt(b"%1$s|", &[text(b"a"), text(b"b")]).unwrap(), "a|");
    }

    #[test]
    fn positional_and_plain_conversions_cannot_mix() {
        assert!(matches!(
            fmt(b"%s %1$s|", &[text(b"a")]),
            Err(FormatError::MixedPositional)
        ));
        assert!(matches!(
            fmt(b"%1$s %s|", &[text(b"a"), text(b"b")]),
            Err(FormatError::MixedPositional)
        ));
        assert!(matches!(
            fmt(b"%2$s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
        assert!(matches!(
            fmt(b"%0$s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
    }

    #[test]
    fn positional_star_takes_its_argument() {
        assert_eq!(fmt(b"%*1$d|", &[num(5.), num(3.)]).unwrap(), "    5|");
        assert_eq!(fmt(b"%*2$d|%d", &[num(5.), num(3.)]).unwrap(), "  5|3");
        assert_eq!(fmt(b"%1$*2$d|", &[num(5.), num(3.)]).unwrap(), "  5|");
        assert!(matches!(
            fmt(b"%1$*d|", &[num(5.), num(3.)]),
            Err(FormatError::MixedPositional)
        ));
    }

    #[test]
    fn width_or_precision_above_int_is_an_error() {
        assert!(matches!(
            fmt(b"%999999999999d|", &[num(1.)]),
            Err(FormatError::TooLarge)
        ));
        assert!(matches!(
            fmt(b"%.*s|", &[num(1e15), text(b"a")]),
            Err(FormatError::TooLarge)
        ));
        assert!(matches!(
            fmt(b"%*s|", &[num(-3e9), text(b"a")]),
            Err(FormatError::TooLarge)
        ));
        assert_eq!(fmt(b"%999999999999%|", &[]).unwrap(), "%|");
    }

    #[test]
    fn wide_numbers_are_not_limited() {
        let out = fmt(b"%1000001d|%-1000001x|", &[num(1.), num(255.)]).unwrap();
        assert_eq!(out.len(), 2_000_004);
        let (right, left) = out.split_at(1_000_002);
        assert!(right.starts_with(' ') && right.ends_with("1|"));
        assert!(left.starts_with("ff ") && left.ends_with(" |"));
    }

    #[test]
    fn zero_fill_goes_after_the_sign_and_prefix() {
        assert_eq!(
            fmt(
                b"%+06d|% 06d|%#08x|%011.2e",
                &[num(-5.), num(5.), num(255.), num(-1.5)]
            )
            .unwrap(),
            "-00005| 00005|0x0000ff|-001.50e+00"
        );
    }

    #[test]
    fn percent_and_unknown_conversions_match_gawk() {
        assert_eq!(fmt(b"%%|%5%|", &[]).unwrap(), "%|%|");
        assert_eq!(fmt(b"%z|", &[num(3.)]).unwrap(), "%z|");
        assert_eq!(
            fmt(b"%ld|%hd|%lld", &[num(1.), num(2.)]).unwrap(),
            "1|2|%lld"
        );
        assert_eq!(fmt(b"%", &[]).unwrap(), "%");
        assert_eq!(fmt(b"%5", &[]).unwrap(), "%5");
    }

    #[test]
    fn extra_arguments_are_ignored() {
        assert_eq!(fmt(b"abc\n", &[num(1.), num(2.)]).unwrap(), "abc\n");
    }

    #[test]
    fn missing_arguments_are_an_error() {
        assert!(matches!(
            fmt(b"%s %s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
        assert!(matches!(
            fmt(b"%*d", &[num(3.)]),
            Err(FormatError::NotEnoughArgs)
        ));
        assert!(matches!(fmt(b"%d", &[]), Err(FormatError::NotEnoughArgs)));
    }

    #[test]
    fn huge_precision_is_exact_and_does_not_panic() {
        // 1 followed by 70000 fractional zeros, as gawk prints it.
        let out = fmt(b"%.70000f", &[num(1.)]).unwrap();
        assert_eq!(out.len(), 70_002);
        assert!(out.starts_with("1.") && out[2..].bytes().all(|b| b == b'0'));
        let out = fmt(b"%.*e", &[num(70_000.), num(1.)]).unwrap();
        assert!(out.starts_with("1.") && out.ends_with("e+00"));
        assert_eq!(out.len(), 70_002 + 4);
        assert_eq!(fmt(b"%.70000d", &[num(1.)]).unwrap().len(), 70_000);
        assert_eq!(fmt(b"%.70000g", &[num(1.)]).unwrap(), "1");
    }

    #[test]
    fn character_from_a_negative_number_is_nul() {
        // Rust's saturating cast gives 0 for a negative value, as gawk on arm64 does.
        assert_eq!(fmt_bytes(b"%c", &[num(-1.)]), vec![0]);
        assert_eq!(fmt_bytes(b"%c", &[num(-65.)]), vec![0]);
        // 2^63 has zero low 32 bits, and 2^64 + 4096 saturates to all ones.
        assert_eq!(
            fmt_bytes(b"%c", &[num(9_223_372_036_854_775_808.)]),
            vec![0]
        );
        assert_eq!(
            fmt_bytes(b"%c", &[num(18_446_744_073_709_555_712.)]),
            vec![0xff]
        );
    }

    #[test]
    fn numeric_character_is_the_low_bits_of_the_value() {
        // 2^32 + 65 keeps its low 32 bits, `A`: gawk agrees on both platforms.
        assert_eq!(fmt_bytes(b"%c", &[num(4_294_967_361.)]), b"A");
        assert_eq!(fmt_bytes(b"%c", &[num(256.)]), "\u{100}".as_bytes());
        // 1e10 has no code point in its low 32 bits, so its low byte: NUL.
        assert_eq!(fmt_bytes(b"%c", &[num(1e10)]), vec![0]);
    }

    #[test]
    fn invalid_utf8_counts_one_character_per_byte() {
        // Before any valid character, each invalid byte is one character (gawk).
        assert_eq!(fmt_bytes(b"[%.0s]", &[text(b"\x80")]), b"[]");
        assert_eq!(fmt_bytes(b"[%.1s]", &[text(b"\xa35")]), b"[\xa3]");
        assert_eq!(fmt_bytes(b"[%3s]", &[text(b"\x80")]), b"[  \x80]");
        assert_eq!(fmt_bytes(b"[%3s]", &[text(b"\x80\x80")]), b"[ \x80\x80]");
        assert_eq!(fmt_bytes(b"[%.1s]", &[text(b"\xe3\x81")]), b"[\xe3]");
        assert_eq!(fmt_bytes(b"[%.2s]", &[text(b"\xe3\x81")]), b"[\xe3\x81]");
        assert_eq!(fmt_bytes(b"[%.2s]", &[text(b"\x80a")]), b"[\x80a]");
    }

    #[test]
    fn character_from_an_invalid_lead_is_one_byte() {
        assert_eq!(fmt_bytes(b"%c", &[text(b"\xe9ab")]), b"\xe9");
        assert_eq!(fmt_bytes(b"%c", &[text(b"\xffabc")]), b"\xff");
        // An encoded surrogate is not a character: its first byte alone.
        assert_eq!(fmt_bytes(b"%c", &[text(b"\xed\xa0\x80")]), b"\xed");
        assert_eq!(
            fmt_bytes(b"%c", &[text("\u{3042}x".as_bytes())]),
            "\u{3042}".as_bytes()
        );
        assert_eq!(fmt_bytes(b"%3c|", &[text(b"\xe9")]), b"  \xe9|");
    }

    #[test]
    fn infinity_and_nan_follow_the_case_of_the_conversion() {
        // gawk: %X, %E, %F and %G print upper case; %x, %o, %u, %d and %i lower case.
        assert_eq!(
            fmt(
                b"%X|%x|%F|%d|",
                &[
                    num(f64::INFINITY),
                    num(f64::INFINITY),
                    num(f64::INFINITY),
                    num(f64::INFINITY)
                ]
            )
            .unwrap(),
            "+INF|+inf|+INF|+inf|"
        );
        assert_eq!(
            fmt(
                b"%X|%x|%F|%d|",
                &[num(f64::NAN), num(f64::NAN), num(f64::NAN), num(f64::NAN)]
            )
            .unwrap(),
            "+NAN|+nan|+NAN|+nan|"
        );
    }

    #[test]
    fn plain_star_and_positional_conversions_cannot_mix() {
        assert!(matches!(
            fmt(b"%1$s %*d|", &[text(b"a"), num(3.)]),
            Err(FormatError::MixedPositional)
        ));
        assert!(matches!(
            fmt(b"%*d %1$s|", &[num(3.), text(b"a")]),
            Err(FormatError::MixedPositional)
        ));
    }

    #[test]
    fn position_too_large_for_any_argument_is_missing() {
        assert!(matches!(
            fmt(b"%99999999999999999999$s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
    }
}
