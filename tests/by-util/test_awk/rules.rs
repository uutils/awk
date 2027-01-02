// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn bare_exit_in_end_keeps_status() {
    ucmd()
        .arg("{ exit 5 } END { exit }")
        .pipe_in("line\n")
        .fails_with_code(5);
    ucmd()
        .arg("BEGIN { exit 3 } END { exit }")
        .fails_with_code(3);
    ucmd()
        .arg("BEGIN { exit 3 } END { exit 4 }")
        .fails_with_code(4);
    ucmd().arg("BEGIN { exit } END { exit }").succeeds();
}

#[test]
fn range_pattern_runs_from_start_through_end() {
    // The range covers each record from one matching `start` through the next
    // matching `end`, both included. `end` also ends a range opened on the same
    // record, and `start` is only tested while the range is closed.
    ucmd()
        .arg("/b/,/c/")
        .pipe_in("a\nb\nc\nd\n")
        .succeeds()
        .stdout_only("b\nc\n");
    ucmd()
        .arg("/x/,/x/")
        .pipe_in("a\nx\nb\nx\nc\n")
        .succeeds()
        .stdout_only("x\nx\n");
    ucmd()
        .arg("NR==2,/nomatch/")
        .pipe_in("a\nb\nc\n")
        .succeeds()
        .stdout_only("b\nc\n");
    ucmd()
        .arg("/x/,/y/ { print NR \": \" $0 }")
        .pipe_in("x\na\ny\nx\nb\ny\nz\n")
        .succeeds()
        .stdout_only("1: x\n2: a\n3: y\n4: x\n5: b\n6: y\n");
    // Each range keeps its own state, and a range may stay open to the end.
    ucmd()
        .arg("/a/,/b/ { print \"1:\" $0 } /c/,/nomatch/ { print \"2:\" $0 }")
        .pipe_in("a\nb\nc\nd\n")
        .succeeds()
        .stdout_only("1:a\n1:b\n2:c\n2:d\n");
    // `next` inside a range's action still leaves the rule for that record only.
    ucmd()
        .arg("NR==2,NR==4 { if ($0 == 3) next; print \"p\" $0 } END { print \"end\" NR }")
        .pipe_in("1\n2\n3\n4\n5\n")
        .succeeds()
        .stdout_only("p2\np4\nend5\n");
}

#[test]
fn range_start_is_only_evaluated_while_closed() {
    // `start` has a side effect, so it must run only on records where the
    // range is closed. The `end` record must not bump the counter.
    ucmd()
        .arg("(++s) > 0, /end/ { print $0, s }")
        .pipe_in("x\nend\ny\n")
        .succeeds()
        .stdout_only("x 1\nend 1\ny 2\n");
}

#[test]
fn bare_regex_pattern_matches_record() {
    ucmd()
        .args(&["/b/ { print NR \": \" $0 } !/a/ { print \"no a\" }"])
        .pipe_in("a b\nc\nab\n")
        .succeeds()
        .stdout_is("1: a b\nno a\n3: ab\n");
}

#[test]
fn bare_regex_in_expression_matches_record() {
    ucmd()
        .arg(r#"{ n += /x/; if (/^y/) print "y", NR } END { print n }"#)
        .pipe_in("x\ny\nxx\n")
        .succeeds()
        .stdout_is("y 2\n2\n");
}

#[test]
fn end_sees_last_record() {
    ucmd()
        .arg(r"{ s += $2 } END { print NR, FNR, $0, s / NR }")
        .pipe_in("a 1\nb 2\nc 6\n")
        .succeeds()
        .stdout_is("3 3 c 6 3\n");
}

#[test]
fn end_only_program_reads_input() {
    ucmd()
        .arg("END { print NR, $1 }")
        .pipe_in("a\nb\n")
        .succeeds()
        .stdout_is("2 b\n");
}

#[test]
fn end_after_empty_file() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("a", "x y\nlast z\n");
    ts.fixtures.write("empty", "");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["END { print NR, FNR, \"[\" $0 \"]\", NF }", "empty"])
        .succeeds()
        .stdout_is("0 0 [] 0\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["END { print NR, FNR, \"[\" $0 \"]\", NF }", "a", "empty"])
        .succeeds()
        .stdout_is("2 0 [last z] 2\n");
}

#[test]
fn beginfile_does_not_see_previous_record() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("a", "x y\nlast z\n");
    ts.fixtures.write("b", "w\n");
    ts.fixtures.write("empty", "");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["BEGINFILE { print FILENAME, \"[\" $0 \"]\", NF }", "a", "b"])
        .succeeds()
        .stdout_is("a [] 0\nb [] 0\n");
    // gawk clears $0 for BEGINFILE, so END after an empty last file sees it empty
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            "BEGINFILE { n++ } END { print n, \"[\" $0 \"]\", NF }",
            "a",
            "empty",
        ])
        .succeeds()
        .stdout_is("2 [] 0\n");
}

#[test]
fn beginfile_nextfile_skips_missing_input_file() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("present.txt", "one\ntwo\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            "BEGINFILE { if (FILENAME == \"absent-input.txt\") nextfile } END { print NR }",
            "absent-input.txt",
            "present.txt",
        ])
        .succeeds()
        .stdout_is("2\n");
}

#[test]
fn next_and_nextfile_from_a_function_in_a_special_rule_are_fatal() {
    // (rule, statement)
    let cases = [
        ("BEGIN", "next"),
        ("BEGIN", "nextfile"),
        ("END", "next"),
        ("END", "nextfile"),
        ("BEGINFILE", "next"),
        ("ENDFILE", "next"),
        ("ENDFILE", "nextfile"),
    ];
    for (rule, stmt) in cases {
        ucmd()
            .arg(format!("function g() {{ {stmt} }} {rule} {{ g() }}"))
            .pipe_in("x\n")
            .ignore_stdin_write_error()
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains(format!("`{stmt}' cannot be called from a `{rule}' rule"))
            .stderr_does_not_contain("panicked");
    }
}

#[test]
fn nextfile_from_a_function_in_beginfile_skips_the_file() {
    ucmd()
        .arg("function g() { nextfile } BEGINFILE { g() } { print \"record\" } END { print NR }")
        .pipe_in("x\n")
        .ignore_stdin_write_error()
        .succeeds()
        .stdout_is("0\n");
}

#[test]
fn next_from_a_function_in_a_rule_skips_the_record() {
    ucmd()
        .arg("function g() { next } { g(); print \"after\" } END { print NR }")
        .pipe_in("x\ny\n")
        .ignore_stdin_write_error()
        .succeeds()
        .stdout_is("2\n");
}

#[test]
fn fatal_error_skips_end() {
    ucmd()
        .arg("BEGIN { v[0] = 0; print v } END { print \"not reached\" }")
        .fails_with_code(2)
        .no_stdout();
}
