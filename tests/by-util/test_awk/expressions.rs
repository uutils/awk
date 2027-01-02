// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn inc_dec_fast_path() {
    ucmd()
        .arg("BEGIN { print x++, ++x, --x, x-- }")
        .succeeds()
        .stdout_only("0 2 1 1\n");
}

#[test]
fn inc_dec_slow_path() {
    ucmd()
        .arg("BEGIN { print $1++, ++$1, --$1, $1-- }")
        .succeeds()
        .stdout_only("0 2 1 1\n");
}

#[test]
fn inc_dec_binds_to_innermost_field() {
    for (program, output) in [
        (
            r#"BEGIN { $0 = "2 5 b"; r = $$1++; print r; print }"#,
            "5\n3 5 b\n",
        ),
        (
            r#"BEGIN { $0 = "2 5 b"; r = $$1--; print r; print }"#,
            "5\n1 5 b\n",
        ),
        (
            r#"BEGIN { $0 = "2 3 4 b"; r = $$$1++; print r; print }"#,
            "4\n3 3 4 b\n",
        ),
        (
            r#"BEGIN { $0 = "2 5 b"; r = $$0++--; print r; print }"#,
            "0\n3 -1\n",
        ),
        (
            r#"BEGIN { $0 = "2 5 b"; F = 1; r = $F++; print r, F; print }"#,
            "2 1\n3 5 b\n",
        ),
    ] {
        ucmd().arg(program).succeeds().stdout_only(output);
    }
}

#[test]
fn place_opts_side_effects() {
    ucmd()
        .arg(
            "function f(x) { print 1; return 1 } \
             BEGIN { $f(x) = 1; $f(x)++; $f(x) += 1; a[f(x)] = 1; --a[f(x)]; a[f(x)] *= 1; }",
        )
        .succeeds()
        .stdout_only("1\n1\n1\n1\n1\n1\n");
}

#[test]
fn return_stmnt_sets_typedness_eagerly() {
    ucmd()
        .arg("function f(x) { return a } BEGIN { a[f(a)] = 1; }")
        .fails_with_code(2);
}

#[test]
fn stmnt_conditions_set_typedness_eagerly() {
    ucmd()
        .arg("BEGIN { a[1] = 1; if(a) print; }")
        .fails_with_code(2);

    ucmd()
        .arg("BEGIN { a[1] = 1; while(a) break; }")
        .fails_with_code(2);
}

#[test]
fn integral_numbers_print_as_integers() {
    ucmd()
        .arg("BEGIN { print 2^64, 1e16, -1e16, -0; x = 1e16 \"\"; print x }")
        .succeeds()
        .stdout_only(
            "18446744073709551616 10000000000000000 -10000000000000000 0\n10000000000000000\n",
        );
    ucmd()
        .arg("{ print $1 * 1 }")
        .pipe_in("5e20\n")
        .succeeds()
        .stdout_only("500000000000000000000\n");
}

#[test]
fn uninitialized_value_compares_as_zero_with_a_number() {
    // An uninitialized value is both "" and 0, so it compares numerically with a number.
    ucmd()
        .arg(r#"BEGIN { print (x == 0), (0 == x), (x < 1), (x > -1), (x >= 0), (x != 0), ("" == x), (a["k"] == 0) }"#)
        .succeeds()
        .stdout_only("1 1 1 1 1 0 1 1\n");
}

#[test]
fn string_to_number_uses_leading_numeric_prefix() {
    ucmd()
        .arg(
            r#"BEGIN {
                print "3x" + 0, " 12 " + 1, "1e5x" + 0, "-.5" + 0, "1.2.3" + 0
                print "x" + 0, "1e" + 0, "1e+" + 0, "inf" + 0, "0x1A" + 0
                print ("+inf" + 0 > 1e308), ("-INF" + 0 < -1e308), ("\v\f\r 7" + 0)
            }"#,
        )
        .succeeds()
        .stdout_only("3 13 100000 -0.5 1.2\n0 1 1 0 0\n1 1 7\n");
}

#[test]
fn fields_with_blanks_around_numbers_sum() {
    ucmd()
        .arg(r#"BEGIN { FS = "," } { s += $2 } END { print s }"#)
        .pipe_in("a, 12 \nb,  4\nc,10abc\n")
        .succeeds()
        .stdout_only("26\n");
}

#[test]
fn variables_not_clobbered_by_side_effects() {
    ucmd()
        .arg("BEGIN { x = 1; print x + f() } function f() { x = 10; return 1 }")
        .succeeds()
        .stdout_is("2\n");
    ucmd()
        .arg("BEGIN { x = 1; print (x < f()) } function f() { x = 10; return 5 }")
        .succeeds()
        .stdout_is("1\n");
    ucmd()
        .arg(r#"BEGIN { x = "a"; print x g() } function g() { x = "z"; return "b" }"#)
        .succeeds()
        .stdout_is("ab\n");
    ucmd()
        .arg("BEGIN { x = 1; print x + (x = 5) }")
        .succeeds()
        .stdout_is("6\n");
}

#[test]
fn in_binds_looser_than_arithmetic_and_concatenation() {
    for (program, expected) in [
        (r#"BEGIN { $0 = "q"; n["q"]; print $1 in n }"#, "1\n"),
        ("BEGIN { n[-1]; print -1 in n }", "1\n"),
        ("BEGIN { n[12]; print 1 2 in n }", "1\n"),
        ("BEGIN { n[7]; print 1 + 2 * 3 in n }", "1\n"),
        ("BEGIN { n[0]; print 1 == 2 in n }", "1\n"),
        ("BEGIN { n[1]; print 0 && 5 in n, 1 in n in n }", "0 1\n"),
    ] {
        ucmd().arg(program).succeeds().stdout_only(expected);
    }
}

#[test]
fn whole_numbers_keep_every_digit_as_strings() {
    for (number, expected) in [
        ("-0", "0"),
        ("-7", "-7"),
        ("2^53 + 2", "9007199254740994"),
        ("2^63 - 1024", "9223372036854774784"),
        ("2^63", "9223372036854775808"),
        ("-2^63", "-9223372036854775808"),
        ("-2^63 - 2048", "-9223372036854777856"),
        ("2^64", "18446744073709551616"),
        ("1e30", "1000000000000000019884624838656"),
    ] {
        ucmd()
            .arg(format!(
                r#"BEGIN {{ n = {number}; print n; print n ""; a[n]; for (k in a) print k }}"#
            ))
            .succeeds()
            .stdout_only(format!("{expected}\n{expected}\n{expected}\n"));
    }
}
