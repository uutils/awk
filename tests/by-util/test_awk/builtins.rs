// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn builtin_numeric_and_string_functions() {
    ucmd()
        .arg(
            r#"BEGIN {
                print int(3.7)
                print int(-3.7)
                print sqrt(4)
                print length("abc")
                print length()
                print toupper("ab")
                print tolower("AB")
                print index("foobar", "bar")
                print substr("abcdef", 2, 3)
                print substr("orange", 2)
                print and(7, 3)
                print or(1, 2, 4)
                print xor(7, 3)
                print compl(0)
                print lshift(1, 3)
                print rshift(8, 2)
                print strtonum("0x10")
                print strtonum("010")
                print typeof(1)
                print typeof("")
            }"#,
        )
        .succeeds()
        .stdout_only(
            "3\n\
            -3\n\
            2\n\
            3\n\
            0\n\
            AB\n\
            ab\n\
            4\n\
            bcd\n\
            range\n\
            3\n\
            7\n\
            4\n\
            9007199254740991\n\
            8\n\
            2\n\
            16\n\
            8\n\
            number\n\
            string\n\
            ",
        );
}

#[test]
fn builtin_math_trig_basics() {
    ucmd()
        .arg("BEGIN { print exp(0); print log(1); print sin(0); print cos(0); print atan2(0, 1) }")
        .succeeds()
        .stdout_only("1\n0\n0\n1\n0\n");
}

#[test]
fn builtin_isarray_with_array_variable() {
    ucmd()
        .arg("BEGIN { a[1] = 1; print isarray(a); print length(a) }")
        .succeeds()
        .stdout_only("1\n1\n");
}

#[test]
fn typeof_basic_usage() {
    let tests = [
        ("BEGIN { print typeof(a) }", "untyped\n"),
        (
            "BEGIN { print typeof(a+1); print typeof(a) }",
            "number\nunassigned\n",
        ),
        ("BEGIN { print typeof(\"foo\") }", "string\n"),
        (
            "BEGIN { print typeof(a[1]); print typeof(a) }",
            "untyped\narray\n",
        ),
    ];
    for (test, expected) in tests {
        ucmd().arg(test).succeeds().stdout_only(expected);
    }
}

#[test]
fn length_without_parentheses_is_length_of_record() {
    ucmd()
        .arg("length > 2 { print length, length / 2 } BEGIN { print length }")
        .pipe_in("ab\nabcd\nxyz\n")
        .succeeds()
        .stdout_only("0\n4 2\n3 1.5\n");
    ucmd()
        .arg("{ print length(/b/), length $1 }")
        .pipe_in("abc def\nxyz\n")
        .succeeds()
        .stdout_only("1 7abc\n1 3xyz\n");
}

#[test]
fn strtonum_reads_the_leading_number() {
    ucmd()
        .arg(
            r#"BEGIN {
                print strtonum("3x"), strtonum(" 12 "), strtonum("-3x"), strtonum(".5x"), strtonum("1e3x")
                print strtonum("0x1Fz"), strtonum("0X1g"), strtonum("0x"), strtonum(" 0x10"), strtonum("+0x10")
                print strtonum("017x"), strtonum("0778"), strtonum("0189"), strtonum("01.5"), strtonum("017e1")
                print strtonum("x"), strtonum(""), strtonum("0"), strtonum("00"), strtonum("0xFFFFFFFF")
            }"#,
        )
        .succeeds()
        .stdout_only("3 12 -3 0.5 1000\n31 1 0 0 0\n15 778 189 1.5 170\n0 0 0 0 4294967295\n");
}

#[test]
fn builtin_argument_counts_are_checked_before_running() {
    for (call, stderr) in [
        ("sub(/a/)", "1 is invalid as number of arguments for sub"),
        (
            "substr(1, 2, 3, 4)",
            "4 is invalid as number of arguments for substr",
        ),
    ] {
        ucmd()
            .arg(format!("BEGIN {{ print \"ran\"; if (0) {call} }}"))
            .fails_with_code(1)
            .no_stdout()
            .stderr_contains(stderr);
    }
}

#[test]
fn int_keeps_values_beyond_i32() {
    ucmd()
        .arg("BEGIN { print int(3000000000.7), int(-3000000000.7), int(2^31) + 1 }")
        .succeeds()
        .stdout_is("3000000000 -3000000000 2147483649\n");
}

#[test]
fn negative_bitwise_operand_is_fatal() {
    for program in [
        "BEGIN { print lshift(1, -1) }",
        "BEGIN { print rshift(8, -1) }",
        "BEGIN { print lshift(-1, 1) }",
        "BEGIN { print and(-1, 3) }",
        "BEGIN { print or(1, -2) }",
        "BEGIN { print xor(1, 2, -3) }",
        "BEGIN { print compl(-1) }",
    ] {
        ucmd()
            .arg(program)
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains("Attempted to use negative value")
            .stderr_does_not_contain("panicked");
    }
}

#[test]
fn non_negative_bitwise_operands_still_work() {
    ucmd()
        .arg("BEGIN { print and(12, 10), or(12, 10), xor(12, 10), lshift(1, 4), rshift(16, 2) }")
        .succeeds()
        .stdout_is("8 14 6 16 4\n");
}
