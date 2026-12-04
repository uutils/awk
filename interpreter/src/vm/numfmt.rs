// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Number-to-string conversion for `OFMT` / `CONVFMT`.
//!
//! POSIX awk uses a printf-style format (default `%.6g`) when converting
//! non-integer numbers to strings. Integer-valued numbers are always written
//! with a plain decimal integer form, regardless of the format string.

use super::types::VecAdaptor;

/// Default value of both `OFMT` and `CONVFMT`.
pub const DEFAULT_NUM_FMT: &[u8] = b"%.6g";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conversion {
    /// `%f` / `%F`
    F { upper: bool },
    /// `%e` / `%E`
    E { upper: bool },
    /// `%g` / `%G`
    G { upper: bool },
    /// `%d` / `%i` / `%u` / `%o` / `%x` / `%X` — truncate toward zero.
    Int { kind: IntKind },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntKind {
    Decimal,
    Unsigned,
    Octal,
    Hex { upper: bool },
}

#[derive(Clone, Copy, Debug)]
struct Spec {
    /// `+` force sign; ` ` space before positive; `#` alternate form; `0` zero-pad.
    flags: u8,
    width: usize,
    /// `None` means the conversion default (6 for `e`/`f`/`g`).
    precision: Option<usize>,
    conversion: Conversion,
}

const FLAG_PLUS: u8 = 1 << 0;
const FLAG_SPACE: u8 = 1 << 1;
const FLAG_ALT: u8 = 1 << 2;
const FLAG_ZERO: u8 = 1 << 3;
const FLAG_LEFT: u8 = 1 << 4;

/// Write `n` using `fmt` (an `OFMT`/`CONVFMT`-style printf format).
pub fn write_number(n: f64, fmt: &[u8], out: &mut impl VecAdaptor<u8>) {
    // Finite integer values ignore the format and print as `%d`.
    if n.is_finite() && n.fract() == 0.0 {
        let n = if n == 0.0 { 0.0 } else { n };
        out.extend_from_slice(format!("{n:.0}").as_bytes());
        return;
    }

    match parse_fmt(fmt) {
        Parsed::Literal(bytes) => expand_percents(bytes, out),
        Parsed::Formatted { prefix, spec, suffix } => {
            expand_percents(prefix, out);
            write_formatted(n, spec, out);
            expand_percents(suffix, out);
        }
        Parsed::Invalid => write_formatted(n, Spec::default_g(), out),
    }
}

enum Parsed<'a> {
    Literal(&'a [u8]),
    Formatted { prefix: &'a [u8], spec: Spec, suffix: &'a [u8] },
    Invalid,
}

fn parse_fmt(fmt: &[u8]) -> Parsed<'_> {
    let mut i = 0;
    while i < fmt.len() {
        if fmt[i] != b'%' {
            i += 1;
            continue;
        }
        if fmt.get(i + 1) == Some(&b'%') {
            i += 2;
            continue;
        }
        let prefix = &fmt[..i];
        i += 1; // skip '%'

        let mut flags = 0u8;
        while let Some(&b) = fmt.get(i) {
            match b {
                b'+' => flags |= FLAG_PLUS,
                b' ' => flags |= FLAG_SPACE,
                b'#' => flags |= FLAG_ALT,
                b'0' => flags |= FLAG_ZERO,
                b'-' => flags |= FLAG_LEFT,
                _ => break,
            }
            i += 1;
        }

        let mut width = 0usize;
        let mut saw_width = false;
        while let Some(&b) = fmt.get(i)
            && b.is_ascii_digit()
        {
            saw_width = true;
            width = width.saturating_mul(10).saturating_add((b - b'0') as usize);
            i += 1;
        }
        let width = if saw_width { width } else { 0 };

        let precision = if fmt.get(i) == Some(&b'.') {
            i += 1;
            let mut p = 0usize;
            while let Some(&b) = fmt.get(i)
                && b.is_ascii_digit()
            {
                p = p.saturating_mul(10).saturating_add((b - b'0') as usize);
                i += 1;
            }
            Some(p)
        } else {
            None
        };

        let Some(&conv) = fmt.get(i) else {
            return Parsed::Invalid;
        };
        i += 1;

        let conversion = match conv {
            b'f' => Conversion::F { upper: false },
            b'F' => Conversion::F { upper: true },
            b'e' => Conversion::E { upper: false },
            b'E' => Conversion::E { upper: true },
            b'g' => Conversion::G { upper: false },
            b'G' => Conversion::G { upper: true },
            b'd' | b'i' => Conversion::Int { kind: IntKind::Decimal },
            b'u' => Conversion::Int { kind: IntKind::Unsigned },
            b'o' => Conversion::Int { kind: IntKind::Octal },
            b'x' => Conversion::Int { kind: IntKind::Hex { upper: false } },
            b'X' => Conversion::Int { kind: IntKind::Hex { upper: true } },
            _ => return Parsed::Invalid,
        };

        // A second conversion specifier is not supported for OFMT/CONVFMT.
        let mut j = i;
        while j < fmt.len() {
            if fmt[j] != b'%' {
                j += 1;
                continue;
            }
            if fmt.get(j + 1) == Some(&b'%') {
                j += 2;
                continue;
            }
            return Parsed::Invalid;
        }

        // Expand `%%` in prefix/suffix to a single `%`.
        return Parsed::Formatted {
            prefix,
            spec: Spec { flags, width, precision, conversion },
            suffix: &fmt[i..],
        };
    }

    // No conversion: gawk treats the whole string as a literal.
    Parsed::Literal(fmt)
}

impl Spec {
    const fn default_g() -> Self {
        Self {
            flags: 0,
            width: 0,
            precision: Some(6),
            conversion: Conversion::G { upper: false },
        }
    }
}

fn write_formatted(n: f64, spec: Spec, out: &mut impl VecAdaptor<u8>) {
    let body = match spec.conversion {
        Conversion::F { upper } => {
            let prec = spec.precision.unwrap_or(6);
            let mut s = format!("{n:.prec$}");
            if upper {
                s = s.to_ascii_uppercase();
            }
            apply_alt_f(&mut s, spec.flags);
            s
        }
        Conversion::E { upper } => {
            let prec = spec.precision.unwrap_or(6);
            format_e(n, prec, upper, spec.flags)
        }
        Conversion::G { upper } => {
            let prec = spec.precision.unwrap_or(6);
            format_g(n, prec, upper, spec.flags)
        }
        Conversion::Int { kind } => format_int(n, kind, spec.flags),
    };

    write_padded(&body, spec.width, spec.flags, out);
}

fn apply_alt_f(s: &mut String, flags: u8) {
    if flags & FLAG_ALT != 0 && !s.contains('.') {
        s.push('.');
    }
}

fn format_e(n: f64, prec: usize, upper: bool, flags: u8) -> String {
    if !n.is_finite() {
        return format_nonfinite(n, upper);
    }
    let mut s = format!("{n:.prec$e}");
    normalize_exponent(&mut s, upper);
    // `%#e` keeps a decimal point even when precision is 0.
    if flags & FLAG_ALT != 0
        && prec == 0
        && !s.contains('.')
        && let Some(pos) = s.bytes().position(|b| b == b'e' || b == b'E')
    {
        s.insert(pos, '.');
    }
    apply_sign_flags(&mut s, flags);
    s
}

fn format_g(n: f64, prec: usize, upper: bool, flags: u8) -> String {
    if !n.is_finite() {
        return format_nonfinite(n, upper);
    }
    let prec = if prec == 0 { 1 } else { prec };
    if n == 0.0 {
        let mut s = if flags & FLAG_ALT != 0 {
            let p = prec.saturating_sub(1);
            let mut t = String::from("0.");
            t.extend(std::iter::repeat_n('0', p));
            t
        } else {
            String::from("0")
        };
        apply_sign_flags(&mut s, flags);
        return s;
    }

    // POSIX/C `%g`: choose `%e` vs `%f` from the exponent of the *rounded*
    // value (e.g. `999999.5` with `%.6g` → `1e+06`, not `1000000`).
    let abs = n.abs();
    let exp = abs.log10().floor() as i32;
    let scale = 10f64.powi(prec as i32 - 1 - exp);
    let rounded = (n * scale).round() / scale;
    let abs_r = rounded.abs();
    let exp_r = if abs_r == 0.0 {
        0
    } else {
        abs_r.log10().floor() as i32
    };
    let use_scientific = exp_r < -4 || exp_r >= prec as i32;

    let mut s = if use_scientific {
        let mut t = format!("{rounded:.0$e}", prec - 1);
        normalize_exponent(&mut t, upper);
        if flags & FLAG_ALT == 0 {
            strip_trailing_zeros_in_mantissa(&mut t);
        }
        t
    } else {
        let digits_after = (prec as i32 - exp_r - 1).max(0) as usize;
        let mut t = format!("{rounded:.digits_after$}");
        if flags & FLAG_ALT == 0 {
            strip_trailing_frac_zeros(&mut t);
        } else if !t.contains('.') {
            t.push('.');
        }
        t
    };

    apply_sign_flags(&mut s, flags);
    s
}

fn format_int(n: f64, kind: IntKind, flags: u8) -> String {
    // Truncate toward zero, matching snprintf with a floating argument cast.
    let trunc = n.trunc();
    let mut s = match kind {
        IntKind::Decimal => format!("{}", trunc as i64),
        IntKind::Unsigned => format!("{}", trunc as u64),
        IntKind::Octal => format!("{:o}", trunc as u64),
        IntKind::Hex { upper: false } => format!("{:x}", trunc as u64),
        IntKind::Hex { upper: true } => format!("{:X}", trunc as u64),
    };
    if flags & FLAG_ALT != 0 {
        match kind {
            IntKind::Octal if !s.starts_with('0') => s.insert(0, '0'),
            IntKind::Hex { upper: false } => s.insert_str(0, "0x"),
            IntKind::Hex { upper: true } => s.insert_str(0, "0X"),
            _ => {}
        }
    }
    apply_sign_flags(&mut s, flags);
    s
}

fn format_nonfinite(n: f64, upper: bool) -> String {
    let s = if n.is_nan() {
        if upper { "NAN" } else { "nan" }
    } else if n.is_sign_negative() {
        if upper { "-INF" } else { "-inf" }
    } else if upper {
        "INF"
    } else {
        "inf"
    };
    s.to_string()
}

fn normalize_exponent(s: &mut String, upper: bool) {
    let Some(e_pos) = s.bytes().position(|b| b == b'e' || b == b'E') else {
        return;
    };
    let mut exp = s[e_pos + 1..].to_string();
    // Rust may emit `e7` or `e-7`; C uses at least two exponent digits and a sign.
    if !exp.starts_with('+') && !exp.starts_with('-') {
        exp.insert(0, '+');
    }
    let sign = exp.chars().next().unwrap();
    let digits: String = exp.chars().skip(1).collect();
    let num: i32 = digits.parse().unwrap_or(0);
    let marker = if upper { 'E' } else { 'e' };
    s.truncate(e_pos);
    s.push(marker);
    s.push(sign);
    s.push_str(&format!("{num:02}"));
}

fn strip_trailing_frac_zeros(s: &mut String) {
    if !s.contains('.') {
        return;
    }
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
}

fn strip_trailing_zeros_in_mantissa(s: &mut String) {
    let Some(e_pos) = s.bytes().position(|b| b == b'e' || b == b'E') else {
        strip_trailing_frac_zeros(s);
        return;
    };
    let exp = s[e_pos..].to_string();
    s.truncate(e_pos);
    strip_trailing_frac_zeros(s);
    s.push_str(&exp);
}

fn apply_sign_flags(s: &mut String, flags: u8) {
    if s.starts_with('-') || s.eq_ignore_ascii_case("nan") {
        return;
    }
    if flags & FLAG_PLUS != 0 {
        s.insert(0, '+');
    } else if flags & FLAG_SPACE != 0 {
        s.insert(0, ' ');
    }
}

fn write_padded(body: &str, width: usize, flags: u8, out: &mut impl VecAdaptor<u8>) {
    let body = body.as_bytes();
    if width <= body.len() {
        out.extend_from_slice(body);
        return;
    }
    let pad = width - body.len();
    if flags & FLAG_LEFT != 0 {
        out.extend_from_slice(body);
        for _ in 0..pad {
            out.push(b' ');
        }
        return;
    }
    if flags & FLAG_ZERO != 0 {
        // Keep sign / 0x prefix before zero padding.
        let mut i = if body
            .first()
            .is_some_and(|b| matches!(b, b'+' | b'-' | b' '))
        {
            out.push(body[0]);
            1
        } else {
            0
        };
        if body
            .get(i..)
            .is_some_and(|b| b.starts_with(b"0x") || b.starts_with(b"0X"))
        {
            out.extend_from_slice(&body[i..i + 2]);
            i += 2;
        }
        for _ in 0..pad {
            out.push(b'0');
        }
        out.extend_from_slice(&body[i..]);
        return;
    }
    for _ in 0..pad {
        out.push(b' ');
    }
    out.extend_from_slice(body);
}

fn expand_percents(bytes: &[u8], out: &mut impl VecAdaptor<u8>) {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && bytes.get(i + 1) == Some(&b'%') {
            out.push(b'%');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(n: f64, format: &[u8]) -> String {
        let mut buf = Vec::new();
        write_number(n, format, &mut buf);
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn default_g_matches_posix_examples() {
        assert_eq!(fmt(2.0 / 7.0, b"%.6g"), "0.285714");
        assert_eq!(fmt(1.0 / 3.0, b"%.6g"), "0.333333");
        assert_eq!(fmt(314_159.0 / 100_000.0, b"%.2f"), "3.14");
        assert_eq!(fmt(2.0 / 7.0, b"%.3f"), "0.286");
    }

    #[test]
    fn integers_ignore_format() {
        assert_eq!(fmt(3.0, b"%.2f"), "3");
        assert_eq!(fmt(1e20, b"%.2f"), "100000000000000000000");
        assert_eq!(fmt(3.0, b"hello"), "3");
    }

    #[test]
    fn literal_format_without_conversion() {
        assert_eq!(fmt(2.0 / 7.0, b"hello"), "hello");
        assert_eq!(fmt(2.0 / 7.0, b"%%"), "%");
    }

    #[test]
    fn scientific_and_prefix_suffix() {
        assert_eq!(fmt(1e-7, b"%.6g"), "1e-07");
        assert_eq!(fmt(1_234_567.89, b"%.6g"), "1.23457e+06");
        assert_eq!(fmt(2.0 / 7.0, b"num=%.2f!"), "num=0.29!");
        assert_eq!(fmt(9.999_999, b"%.6g"), "10");
        // Exponent is taken after rounding (matches C / gawk).
        assert_eq!(fmt(999_999.5, b"%.6g"), "1e+06");
        assert_eq!(fmt(999_999.4, b"%.6g"), "999999");
    }

    #[test]
    fn invalid_falls_back_to_default_g() {
        assert_eq!(fmt(1.5, b"%s"), "1.5");
        assert_eq!(fmt(2.0 / 7.0, b"%s"), "0.285714");
    }
}
