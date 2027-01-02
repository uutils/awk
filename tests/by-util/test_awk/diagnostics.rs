// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use rstest::rstest;

use crate::ucmd;

// Chaining non-associative operators must report this help text.
#[test]
fn chained_comparison_reports_help_text() {
    ucmd()
        .arg("BEGIN { p < q < r }")
        .env("UUTILS_DIAG", "always")
        .run()
        .stderr_contains("Some operators cannot be chained");
}

// The report must name the enclosing function, not repeat the argument.
#[test]
fn duplicated_parameter_names_the_function() {
    ucmd()
        .arg("function shuffle(seed, seed) { } BEGIN { shuffle(1, 2) }")
        .env("UUTILS_DIAG", "always")
        .run()
        .stderr_contains("Duplicated argument `awk::seed` to function `awk::shuffle`.");
}

#[test]
fn incomplete_ternary_reports_help_text() {
    ucmd()
        .arg("BEGIN { v = 1 ? 2 }")
        .env("UUTILS_DIAG", "always")
        .run()
        .stderr_contains("Ternaries select between two expressions");
}

#[test]
fn spaced_function_call_reports_the_space() {
    ucmd()
        .arg("function foo(x, y) { return x + y } BEGIN { scale (2, 2) }")
        .env("UUTILS_DIAG", "always")
        .run()
        .stderr_contains("must not have a space between the name and the parenthesis");
}

// Captured stderr is not a terminal: syntax errors echo the line with a caret.
#[test]
fn syntax_error_is_plain_when_not_at_a_terminal() {
    ucmd()
        .arg("BEGIN { k = 1 }\nEND { w = (k }")
        .fails_with_code(1)
        .no_stdout()
        .stderr_is(
            "awk: cmd. line:2: END { w = (k }\n\
             awk: cmd. line:2:           ^ Missing closing parenthesis `(` in expression.\n",
        );
}

#[test]
fn syntax_error_caret_keeps_tabs() {
    ucmd()
        .arg("END {\n\tw =\t(k }")
        .fails_with_code(1)
        .no_stdout()
        .stderr_is(
            "awk: cmd. line:2: \tw =\t(k }\n\
             awk: cmd. line:2: \t   \t^ Missing closing parenthesis `(` in expression.\n",
        );
}

#[test]
fn unexpected_end_of_a_program_text_is_reported_at_its_end() {
    ucmd()
        .args(&["-e", "BEGIN { k = 1 }\nEND {\n  w = ("])
        .fails_with_code(1)
        .no_stdout()
        .stderr_is(
            "awk: cmd. line:3:   w = (\n\
             awk: cmd. line:3:        ^ Unexpected End of File!\n",
        );
}

// A final newline must not move the error to an empty line past the last one.
#[rstest]
#[case::no_newline("BEGIN { k = 1 }\nEND { while (k)")]
#[case::newline("BEGIN { k = 1 }\nEND { while (k)\n")]
#[case::crlf("BEGIN { k = 1 }\r\nEND { while (k)\r\n")]
#[case::blank_lines("BEGIN { k = 1 }\nEND { while (k)\n\n \n")]
fn unexpected_end_of_a_file_is_reported_on_its_last_written_line(#[case] program: &str) {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("cut.awk", program);
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "cut.awk"])
        .fails_with_code(1)
        .no_stdout()
        .stderr_contains("awk: cut.awk:2:                ^ Unexpected End of File!\n")
        .stderr_contains("awk: cut.awk:2: END { while (k)");
}

// The drawn report marks the part at fault, and says what is wrong with it.
#[rstest]
#[case::space_before("BEGIN { ns ::v = 1 }", "1:11", "Unexpected space.")]
#[case::space_after("BEGIN { ns:: v = 1 }", "1:13", "Unexpected space.")]
#[case::extra_arguments("BEGIN { print(1, 2), 3 }", "1:20", "Unexpected additional arguments.")]
#[case::target(
    "BEGIN { sub(/a/, \"b\", -x) }",
    "1:23",
    "Third parameter is not a changeable object."
)]
fn drawn_report_labels_the_part_at_fault(
    #[case] program: &str,
    #[case] position: &str,
    #[case] label: &str,
) {
    ucmd()
        .arg(program)
        .env("UUTILS_DIAG", "always")
        .fails_with_code(1)
        .no_stdout()
        .stderr_contains(format!("cmd. line:{position} ]"))
        .stderr_contains(label);
}

// Only the first line of a span over two lines is drawn, marked up to its end.
#[test]
fn drawn_report_cuts_a_span_at_the_end_of_its_first_line() {
    ucmd()
        .arg("BEGIN { print(1, 2), 3,\n  456 }")
        .env("UUTILS_DIAG", "always")
        .fails_with_code(1)
        .no_stdout()
        .stderr_contains("cmd. line:1:20 ]")
        .stderr_contains(" 1 │ BEGIN { print(1, 2), 3,\n   │                    ──┬─")
        .stderr_does_not_contain("456");
}

#[test]
fn drawn_report_points_past_invalid_utf8() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures
        .write_bytes("latin1.awk", b"END { w = \"\xe8\xe0\"; p < q < r }\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "latin1.awk"])
        .env("UUTILS_DIAG", "always")
        .fails_with_code(1)
        .stderr_contains("latin1.awk:1:23 ]")
        .stderr_contains(" 1 │ END { w = \"??\"; p < q < r }\n   │                       ─");
}

#[test]
fn runtime_error_is_a_plain_fatal_line() {
    ucmd()
        .arg("BEGIN { q = 9 % 0 }")
        .fails_with_code(2)
        .no_stdout()
        .stderr_is("awk: cmd. line:1: fatal: Attempted to divide `9` by zero here!\n");
}

#[rstest]
#[case::empty("")]
#[case::never("never")]
#[case::never_uppercase("NEVER")]
#[case::unknown("sometimes")]
fn diag_mode_keeps_the_plain_form(#[case] mode: &str) {
    ucmd()
        .arg("BEGIN { q = 9 % 0 }")
        .env("UUTILS_DIAG", mode)
        .fails_with_code(2)
        .stderr_is("awk: cmd. line:1: fatal: Attempted to divide `9` by zero here!\n");
}

#[rstest]
#[case::lowercase("always")]
#[case::mixed_case("Always")]
fn diag_mode_always_draws_the_report(#[case] mode: &str) {
    let result = ucmd()
        .arg("BEGIN { q = 9 % 0 }")
        .env("UUTILS_DIAG", mode)
        .fails_with_code(2);
    let report = result.stderr_str();
    assert!(report.starts_with("awk: cmd. line:1: fatal: Attempted to divide `9` by zero here!\n"));
    assert!(report.contains(" 1 │ BEGIN { q = 9 % 0 }"));
    assert!(report.contains("Division and modular arithmetic by zero"));
    // Not a terminal, so no colors.
    assert!(!report.contains('\u{1b}'));
}

#[test]
fn runtime_errors_exit_with_two() {
    // Fatal errors raised while running the program exit with 2, like gawk.
    // (program, stderr)
    let cases = [
        ("BEGIN { print 1 / 0 }", "divide"),
        ("BEGIN { print 1 % 0 }", "divide"),
        ("BEGIN { x[1] = 1; print x }", "array as a scalar"),
        ("BEGIN { x = 1; x[1] = 2 }", "scalar as an array"),
        ("BEGIN { f() }", "undefined function"),
        (
            "function f(a) { return a } BEGIN { f(1, 2) }",
            "too many arguments",
        ),
    ];
    for (program, stderr) in cases {
        ucmd()
            .arg(program)
            .fails_with_code(2)
            .stderr_contains(stderr);
    }
}

#[test]
fn runtime_error_in_a_rule_exits_with_two() {
    ucmd()
        .arg("{ print $1 / 0 }")
        .pipe_in("1\n")
        .fails_with_code(2)
        .stdout_is("")
        .stderr_contains("divide");
}

#[test]
fn syntax_error_exits_one() {
    for program in [
        "BEGIN { x = ( }",
        "BEGIN { print ( }",
        "BEGIN {",
        "{ print $ }",
    ] {
        ucmd()
            .arg(program)
            .fails_with_code(1)
            .no_stdout()
            .stderr_contains("awk: cmd. line:1: ");
    }
}

#[test]
fn syntax_error_in_a_program_file_exits_one() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("bad.awk", "BEGIN { x = ( }\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "bad.awk"])
        .fails_with_code(1)
        .no_stdout()
        .stderr_contains("awk: bad.awk:1: BEGIN { x = ( }\n");
}

#[test]
fn syntax_error_does_not_run_the_program() {
    // The program must not start, so nothing is printed.
    ucmd()
        .arg(r#"BEGIN { print "started" } END { x = ( }"#)
        .fails_with_code(1)
        .no_stdout();
}
