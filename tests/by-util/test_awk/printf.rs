// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn printf_formats_its_arguments() {
    ucmd()
        .arg(r#"BEGIN { printf "%5.2f|%-4d|%x|%c|%s|%%\n", 3.14159, 7, 255, 65, "ok" }"#)
        .succeeds()
        .stdout_only(" 3.14|7   |ff|A|ok|%\n");
    ucmd()
        .arg(r#"BEGIN { printf("%d-%*d|%.2e\n", 1, 3, 2, 12345) }"#)
        .succeeds()
        .stdout_only("1-  2|1.23e+04\n");
    ucmd()
        .arg(r#"BEGIN { printf "%d %x %o %g\n", -1, -1, -8, 0.0001 }"#)
        .succeeds()
        .stdout_only("-1 ffffffffffffffff 1777777777777777777770 0.0001\n");
}

#[test]
fn printf_without_newline_and_with_extra_arguments() {
    ucmd()
        .arg(r#"BEGIN { printf "no newline"; printf "abc\n", 1, 2 }"#)
        .succeeds()
        .stdout_only("no newlineabc\n");
}

#[test]
fn printf_shares_stdout_with_print() {
    ucmd()
        .arg(r#"BEGIN { print "a"; printf "%s", "b"; print "c" }"#)
        .succeeds()
        .stdout_only("a\nbc\n");
}

#[test]
fn printf_missing_argument_is_fatal_after_earlier_output() {
    ucmd()
        .arg(r#"BEGIN { print "before"; printf "%s %s\n", "a" }"#)
        .fails_with_code(2)
        .stdout_is("before\n")
        .stderr_contains("Not enough arguments");
}

#[test]
fn printf_huge_precision_is_written_out_not_a_panic() {
    ucmd()
        .arg(r#"BEGIN { printf "%.70000f\n", 1 }"#)
        .succeeds()
        .stdout_str_check(|s| s.len() == 70_003 && s.starts_with("1.0"));
    ucmd()
        .arg(r#"BEGIN { printf "%.70000d|", 1 }"#)
        .succeeds()
        .stdout_str_check(|s| s.len() == 70_001 && s.ends_with("1|"));
}

#[test]
fn printf_width_above_the_limit_is_fatal() {
    ucmd()
        .arg(r#"BEGIN { printf "%999999999999d|\n", 1 }"#)
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("larger than");
}

#[test]
fn printf_counts_width_and_precision_in_characters() {
    ucmd()
        .arg(r#"BEGIN { printf "%.1s|%3s|%3c|\n", "éa", "é", "é" }"#)
        .succeeds()
        .stdout_only("é|  é|  é|\n");
}

#[test]
fn printf_positional_arguments_and_mixing() {
    ucmd()
        .arg(r#"BEGIN { printf "%2$s%1$s|%1$s\n", "a", "b" }"#)
        .succeeds()
        .stdout_only("ba|a\n");
    ucmd()
        .arg(r#"BEGIN { printf "%s %1$s\n", "a" }"#)
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("mix");
}

#[test]
fn printf_negative_nan_and_alternate_g() {
    ucmd()
        .arg(r#"BEGIN { printf "%f|%#.3g|%#g\n", "-nan", 123, 100000 }"#)
        .succeeds()
        .stdout_only("-nan|123.|100000.\n");
}

#[test]
fn printf_without_a_format_is_fatal() {
    ucmd()
        .arg("BEGIN { printf }")
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("format string");
}

#[test]
fn printf_invalid_utf8_counts_one_character_per_byte() {
    ucmd()
        .arg(r#"BEGIN { printf "[%.0s][%.1s][%3s]\n", "\200", "\2435", "\200" }"#)
        .succeeds()
        .stdout_is_bytes(b"[][\xa3][  \x80]\n");
}

#[test]
fn printf_character_of_an_invalid_lead_is_one_byte() {
    ucmd()
        .arg(r#"BEGIN { printf "%c|%c|", "\xe9ab", "\xffabc" }"#)
        .succeeds()
        .stdout_is_bytes(b"\xe9|\xff|");
}

#[test]
fn printf_infinity_and_nan_case_follows_the_conversion() {
    // The sign of log(-1) depends on the C library, so the NaNs come from strings.
    ucmd()
        .arg(
            r#"BEGIN { printf "%X|%x|%G|%d|%G|%d\n", -log(0), -log(0), "+nan", "+nan", "-nan", "-nan" }"#,
        )
        .succeeds()
        .stdout_only("+INF|+inf|+NAN|+nan|-NAN|-nan\n");
}

#[test]
fn printf_plain_star_cannot_mix_with_positional_conversions() {
    ucmd()
        .arg(r#"BEGIN { printf "%1$s %*d\n", "a", 3 }"#)
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("mix");
}

#[test]
fn printf_huge_position_is_a_missing_argument() {
    ucmd()
        .arg(r#"BEGIN { printf "%99999999999999999999$s|\n", "a" }"#)
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("Not enough arguments");
}

#[test]
fn printf_length_modifiers_are_ignored_once_each() {
    ucmd()
        .arg(r#"BEGIN { printf "%jd|%zu|%tx|%hd|%Lf|%jzthlLd|", 1, 2, 255, 3, 4, 5 }"#)
        .succeeds()
        .stdout_only("1|2|ff|3|4.000000|5|");
    ucmd()
        .arg(r#"BEGIN { printf "%jjd|%zzd|%d|", 42 }"#)
        .succeeds()
        .stdout_only("%jjd|%zzd|42|");
}

#[test]
fn printf_hexadecimal_floats() {
    ucmd()
        .arg(
            r#"BEGIN { printf "%a|%A|%.2a|%020a|%-10a|%+a|%#a\n", 1, 255.5, 3.14159, 1, 1, 1, 1 }"#,
        )
        .succeeds()
        .stdout_only(
            "0x1p+0|0X1.FFP+7|0x1.92p+1|0x000000000000001p+0|0x1p+0    |+0x1p+0|0x1.p+0\n",
        );
}

#[test]
fn printf_position_zero_is_fatal() {
    for format in ["%0$s", "%00$s", "%1$s|%0$s", "%0$z", "%0$%", "%0$"] {
        ucmd()
            .arg(format!(r#"BEGIN {{ printf "{format}", "a" }}"#))
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains("positions start at 1");
    }
}

#[test]
fn printf_star_followed_by_digits_needs_a_dollar() {
    for format in ["%*5d", "%.*5d", "%*05d", "%*5%", "%*5", "%1$*5d"] {
        ucmd()
            .arg(format!(r#"BEGIN {{ printf "{format}", 3, 42 }}"#))
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains("must be a position");
    }
}

#[test]
fn printf_positions_are_fatal_in_posix_mode() {
    for mode in ["--posix", "--traditional"] {
        for format in ["%1$s", "%0$s", "%*1$d", "%5$", "%1$%"] {
            ucmd()
                .args(&[mode, &format!(r#"BEGIN {{ printf "{format}", "a" }}"#)])
                .fails_with_code(2)
                .no_stdout()
                .stderr_contains("not available with");
        }
    }
}

#[test]
fn printf_digits_after_a_star_in_posix_mode() {
    for mode in ["--posix", "--traditional"] {
        ucmd()
            .args(&[
                mode,
                r#"BEGIN { printf "%*5d|%*05d|%.*5d|", 3, 42, 3, 42, 3, 42 }"#,
            ])
            .succeeds()
            .stdout_only("   42|00042|%.*5d|");
    }
}
