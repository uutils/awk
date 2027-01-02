// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn do_while_single_statement_body() {
    ucmd()
        .arg("BEGIN { i = 0; do i++; while (i < 3); print i }")
        .succeeds()
        .stdout_only("3\n");
}

#[test]
fn do_while_newline_before_while() {
    ucmd()
        .arg("BEGIN {\n    do {\n        i++\n    }\n    while (i < 3)\n    print i\n}\n")
        .succeeds()
        .stdout_only("3\n");
}

#[test]
fn do_while_single_statement_on_own_line() {
    ucmd()
        .arg("BEGIN {\n    do\n        i++\n    while (i < 3)\n    print i\n}\n")
        .succeeds()
        .stdout_only("3\n");
}

#[test]
fn do_while_body_runs_once() {
    ucmd()
        .arg("BEGIN { do print \"once\"; while (0) }")
        .succeeds()
        .stdout_only("once\n");
}

// Like gawk, a body that is not ended by `;` or a newline is a syntax error.
#[test]
fn do_while_unterminated_body_fails() {
    ucmd()
        .arg("BEGIN { do i++ while (i < 3); print i }")
        .fails()
        .no_stdout();
}

#[test]
fn switch_default_in_middle_fallthrough() {
    ucmd()
        .arg("BEGIN { x = 1; switch (x) { case 1: print 1; default: print 2; case 3: print 3 } }")
        .succeeds()
        .stdout_only("1\n2\n3\n");
    ucmd()
        .arg("BEGIN { x = 2; switch (x) { case 1: print 1; default: print 2; case 3: print 3 } }")
        .succeeds()
        .stdout_only("2\n3\n");
}

#[test]
fn switch_matches_integer_case_with_fallthrough() {
    ucmd()
        .arg("BEGIN { x = 1; switch (x) { case 1: print \"one\"; default: print \"def\" } }")
        .succeeds()
        .stdout_only("one\ndef\n");
}

#[test]
fn switch_falls_through_to_default() {
    ucmd()
        .arg("BEGIN { x = 9; switch (x) { case 1: print 1; default: print 2 } }")
        .succeeds()
        .stdout_only("2\n");
}

#[test]
fn switch_default_first_still_tests_later_cases() {
    ucmd()
        .arg("BEGIN { x = 3; switch (x) { default: print 2; case 3: print 3 } }")
        .succeeds()
        .stdout_only("3\n");
    ucmd()
        .arg("BEGIN { x = 4; switch (x) { default: print 2; case 3: print 3 } }")
        .succeeds()
        .stdout_only("2\n3\n");
}

#[test]
fn switch_string_case_match_with_fallthrough() {
    ucmd()
        .arg("BEGIN { x = \"a\"; switch (x) { case \"a\": print \"match\"; default: print \"no\" } }")
        .succeeds()
        .stdout_only("match\nno\n");
}

#[test]
fn switch_regex_case_match() {
    ucmd()
        .arg("BEGIN { x = \"abc\"; switch (x) { case /bc/: print \"match\" } }")
        .succeeds()
        .stdout_only("match\n");
}

#[test]
fn switch_no_match_without_default_continues() {
    ucmd()
        .arg("BEGIN { x = 2; switch (x) { case 1: print 1 }; print \"done\" }")
        .succeeds()
        .stdout_only("done\n");
}

#[test]
fn short_circuit_and_or_truth_values() {
    ucmd()
        .arg("BEGIN { print (0 && 1); print (1 && 2); print (1 || 0); print (0 || 5) }")
        .succeeds()
        .stdout_only("0\n1\n1\n1\n");
}

#[test]
fn short_circuit_and_in_if_condition() {
    ucmd()
        .arg("BEGIN { if (1 && 0) print 1; else print 0 }")
        .succeeds()
        .stdout_only("0\n");
}

#[test]
fn short_circuit_or_in_if_condition() {
    ucmd()
        .arg("BEGIN { if (1 || 0) print 1; else print 0 }")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn short_circuit_chained_and() {
    ucmd()
        .arg("BEGIN { a=1; b=1; c=3; print (a && b && c == 3) }")
        .succeeds()
        .stdout_only("1\n");
    ucmd()
        .arg("BEGIN { a=1; b=0; c=3; print (a && b && c == 3) }")
        .succeeds()
        .stdout_only("0\n");
}

#[test]
fn short_circuit_and_skips_rhs_side_effects() {
    ucmd()
        .arg("BEGIN { i=0; print (0 && ++i); print i }")
        .succeeds()
        .stdout_only("0\n0\n");
}

#[test]
fn short_circuit_or_skips_rhs_side_effects() {
    ucmd()
        .arg("BEGIN { i=0; print (1 || ++i); print i }")
        .succeeds()
        .stdout_only("1\n0\n");
}

#[test]
fn break_in_while_exits_loop() {
    ucmd()
        .arg("BEGIN { i=0; while (i<5) { i++; if (i==3) break; print i } }")
        .succeeds()
        .stdout_only("1\n2\n");
}

#[test]
fn break_in_for_exits_loop() {
    ucmd()
        .arg("BEGIN { for (i=0; i<=5; i++) { if (i==3) break; print i } }")
        .succeeds()
        .stdout_only("0\n1\n2\n");
}

#[test]
fn break_in_do_while_exits_loop() {
    ucmd()
        .arg("BEGIN { i=0; do { i++; if (i==3) break; print i } while (i<5) }")
        .succeeds()
        .stdout_only("1\n2\n");
}

#[test]
fn break_targets_innermost_loop() {
    ucmd()
        .arg(
            "BEGIN { for (i=0; i<3; i++) { for (j=0; j<3; j++) { if (j==1) break; print i, j } } }",
        )
        .succeeds()
        .stdout_only("0 0\n1 0\n2 0\n");
}

#[test]
fn break_in_switch_stops_fallthrough() {
    ucmd()
        .arg("BEGIN { x=1; switch (x) { case 1: print 1; break; case 2: print 2; default: print 3 } }")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn break_in_switch_inside_loop_only_leaves_switch() {
    ucmd()
        .arg(
            "BEGIN { for (i=0; i<2; i++) { switch (i) { case 0: print \"a\"; break; case 1: print \"b\" }; print \"x\" } }",
        )
        .succeeds()
        .stdout_only("a\nx\nb\nx\n");
}

#[test]
fn continue_in_while_skips_rest_of_body() {
    ucmd()
        .arg("BEGIN { i=0; while (i<5) { i++; if (i==3) continue; print i } }")
        .succeeds()
        .stdout_only("1\n2\n4\n5\n");
}

#[test]
fn continue_in_for_runs_update_clause() {
    ucmd()
        .arg("BEGIN { for (i=0; i<=5; i++) { if (i==3) continue; print i } }")
        .succeeds()
        .stdout_only("0\n1\n2\n4\n5\n");
}

#[test]
fn continue_in_do_while_skips_rest_of_body() {
    ucmd()
        .arg("BEGIN { i=0; do { i++; if (i==2) continue; print i } while (i<4) }")
        .succeeds()
        .stdout_only("1\n3\n4\n");
}

#[test]
fn continue_targets_innermost_loop() {
    ucmd()
        .arg(
            "BEGIN { for (i=0; i<3; i++) { for (j=0; j<3; j++) { if (j==1) continue; print i, j } } }",
        )
        .succeeds()
        .stdout_only("0 0\n0 2\n1 0\n1 2\n2 0\n2 2\n");
}
