// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use super::check_begin;
use crate::ucmd;

#[test]
fn regex_literal_escaped_pipe_and_backslash_are_literal() {
    ucmd()
        .arg(r#"/a\|b/ { print "pipe" } /a\\b/ { print "bs" }"#)
        .pipe_in("a|b\na\\b\na\n")
        .succeeds()
        .stdout_only("pipe\nbs\n");
    ucmd()
        .arg(r"{ print ($0 ~ /\\/), ($0 ~ /x\\.y/), ($0 ~ /a\|b/) }")
        .pipe_in("a\\b\nx\\zy\nab\n")
        .succeeds()
        .stdout_only("1 0 0\n1 1 0\n0 0 0\n");
}

#[test]
fn slash_in_regex_bracket() {
    for (program, expected) in [
        (r#"BEGIN { print ("a/b" ~ /^a[/]b$/) }"#, "1\n"),
        (r#"BEGIN { print ("a/b" ~ /^a[^/]b$/) }"#, "0\n"),
        (r#"BEGIN { print ("a]/b" ~ /^a[]/]+b$/) }"#, "1\n"),
        (r#"BEGIN { print ("a/b" ~ /^a[[:alpha:]/]b$/) }"#, "1\n"),
        (r#"BEGIN { print ("a/b" ~ /^a[\/]b$/) }"#, "1\n"),
        (r#"BEGIN { print ("a/b" ~ /^a\/b$/) }"#, "1\n"),
    ] {
        ucmd().arg(program).succeeds().stdout_only(expected);
    }
    ucmd()
        .arg("$0 ~ /[/]/")
        .pipe_in("usr/share\nusr\n")
        .succeeds()
        .stdout_only("usr/share\n");
    // The `/` inside an unclosed `[` does not end the regex either, so these
    // are unterminated, as gawk reports them.
    for program in [
        r#"BEGIN { if ("q" ~ /[q/) print 1 }"#,
        r#"BEGIN { print "q" !~ /[q/ }"#,
    ] {
        ucmd()
            .arg(program)
            .fails_with_code(1)
            .no_stdout()
            .stderr_contains("Unterminated regex");
    }
}

#[test]
fn regex_class_name_ends_at_newline() {
    // The `:]` on the second line does not close the `[:` of `/[[:x/`: the
    // newline ends the regex first, and gawk reports it as unterminated.
    ucmd()
        .arg("/[[:x/ { print 1 }\n/:]]/ { print 2 }")
        .fails_with_code(1)
        .no_stdout()
        .stderr_contains("Unterminated regex");
}

#[test]
fn invalid_regex_literal_is_fatal() {
    // (program, input, stderr)
    let cases = [
        (r#"BEGIN { print "a" ~ /(/ }"#, "", "unbalanced ("),
        ("/(/ { print }", "a\n", "unbalanced ("),
    ];
    for (program, input, stderr) in cases {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains(stderr)
            .stderr_does_not_contain("panicked");
    }
}

#[test]
fn bracket_range_ending_in_dash() {
    ucmd()
        .arg(r#"BEGIN { print ("-" ~ /[!---]/) }"#)
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn escaped_bar_in_regex_literal_is_not_alternation() {
    ucmd()
        .args(&["$0 ~ /\\|/"])
        .pipe_in("a|b\nxyz\n")
        .succeeds()
        .stdout_only("a|b\n");
}

#[test]
fn string_regex_escapes_in_rs_and_fpat() {
    ucmd()
        .arg(r#"BEGIN { RS = "\\t+" } { print "[" $0 "]" }"#)
        .pipe_in("atb\tc")
        .succeeds()
        .stdout_only("[atb]\n[c]\n");
    ucmd()
        .arg(r#"BEGIN { FPAT = "[^\\t]+" } { print NF }"#)
        .pipe_in("a\t\tb\n")
        .succeeds()
        .stdout_only("2\n");
}

#[test]
fn typed_regex_separators_are_regexes() {
    ucmd()
        .arg("BEGIN { FS = @/./ } { print NF }")
        .pipe_in("a.bc\n")
        .succeeds()
        .stdout_only("5\n");
    ucmd()
        .arg("BEGIN { RS = @/./ } END { print NR }")
        .pipe_in("a.bc")
        .succeeds()
        .stdout_only("4\n");
}

#[test]
fn string_pattern_is_a_dynamic_regex() {
    for (program, input, expected) in [
        (r#"$0 ~ "a""#, "abc\n", "abc\n"),
        (r#"{ if ($0 ~ "b+") print "y" }"#, "abc\n", "y\n"),
        (r#"$0 ~ "a\\+b""#, "a+b\n", "a+b\n"),
        (r#"$0 ~ "\\.""#, "a.b\naxb\n", "a.b\n"),
        (r#"$0 ~ "a\\tb""#, "a\tb\natb\n", "a\tb\n"),
        (r#"$0 !~ "z""#, "abc\n", "abc\n"),
        (r#"$0 !~ "b""#, "abc\n", ""),
        (r#"{ x = "^a"; if ($0 ~ x) print "m" }"#, "abc\n", "m\n"),
        (
            r#"$0 ~ "[0-9]$" { print "n:" $0 }"#,
            "a1\nb2\nc\n",
            "n:a1\nn:b2\n",
        ),
        (r"{ print ($0 ~ 1), ($0 !~ 1) }", "a1\n", "1 0\n"),
    ] {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .succeeds()
            .stdout_is(expected);
    }
}

#[test]
fn dynamic_regex_cache_keeps_results_past_its_limit() {
    ucmd()
        .arg(r#"BEGIN { for (i = 0; i < 600; i++) if (("x" i) ~ ("^x" i "$")) n++; print n }"#)
        .succeeds()
        .stdout_is("600\n");
}

#[test]
fn invalid_dynamic_regex_fails() {
    ucmd()
        .arg(r#"BEGIN { print ("a" ~ "(") }"#)
        .fails_with_code(2)
        .stdout_is("")
        .stderr_contains("unbalanced (")
        .stderr_does_not_contain("panicked");
}

#[test]
fn ignorecase_applies_to_regex_matching() {
    check_begin(
        &[],
        &[
            (
                r#"IGNORECASE = 1; print "ABC" ~ /b/, "ABC" ~ "b", "ABC" !~ /b/"#,
                "1 1 0",
            ),
            (
                r#"for (i = 0; i < 4; i++) { IGNORECASE = i % 2; printf "%d", "A" ~ /a/ } print """#,
                "0101",
            ),
            (
                r#"IGNORECASE = "0"; print "A" ~ /a/; IGNORECASE = ""; print "A" ~ /a/"#,
                "1\n0",
            ),
        ],
    );
    check_begin(
        &["-v", "IGNORECASE=0"],
        &[(r#"print "A" ~ /a/, IGNORECASE"#, "0 0")],
    );
    check_begin(
        &["--traditional"],
        &[(r#"IGNORECASE = 1; print "A" ~ /a/"#, "0")],
    );
}

#[test]
fn ignorecase_applies_to_regex_separators() {
    for (program, input, expected) in [
        (
            r#"BEGIN { IGNORECASE = 1; FS = "x+" } { print NF, $2 }"#,
            "aXbxc\n",
            "3 b\n",
        ),
        (
            r#"BEGIN { IGNORECASE = 1; FS = "[x]" } { print NF, $2 }"#,
            "aXbxc\n",
            "3 b\n",
        ),
        (
            r#"BEGIN { IGNORECASE = 1; FPAT = "x" } { print NF, $1 }"#,
            "aXbxc\n",
            "2 X\n",
        ),
        (
            // gawk prints `1 x`.
            r#"BEGIN { FPAT = "x"; IGNORECASE = 1 } { print NF, $1 }"#,
            "aXbxc\n",
            "2 X\n",
        ),
        (
            r#"BEGIN { IGNORECASE = 1; RS = "x+" } { print $1 RT }"#,
            "aXbxc\n",
            "aX\nbx\nc\n",
        ),
        (
            r#"BEGIN { RS = "x+" } { IGNORECASE = NR == 1; print $1 }"#,
            "axbXcXd\n",
            "a\nb\ncXd\n",
        ),
    ] {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn ignorecase_does_not_apply_to_single_character_separators() {
    for (program, expected) in [
        (
            r#"BEGIN { IGNORECASE = 1; FS = "x" } { print NF, $1 }"#,
            "2 aXb\n",
        ),
        (
            r#"BEGIN { IGNORECASE = 1; FS = "x"; RS = "" } { print NF, $1 }"#,
            "2 aXb\n",
        ),
        (
            r#"BEGIN { IGNORECASE = 1; RS = "x" } { print $1 }"#,
            "aXb\nc\n",
        ),
    ] {
        ucmd()
            .arg(program)
            .pipe_in("aXbxc\n")
            .succeeds()
            .stdout_only(expected);
    }
    ucmd()
        .arg(r#"BEGIN { IGNORECASE = 1; FS = "é" } { print NF, $1 }"#)
        .pipe_in("aÉbéc\n")
        .succeeds()
        .stdout_only("2 aÉb\n");
}

#[test]
fn assigning_ignorecase_splits_the_current_record_first() {
    ucmd()
        .arg(
            r#"BEGIN { FS = "x+" }
            { IGNORECASE = 1; print NF; $0 = "cXd"; print NF; IGNORECASE = 0; print NF; $0 = $0; print NF }"#,
        )
        .pipe_in("aXb\n")
        .succeeds()
        .stdout_only("1\n2\n2\n1\n");
}

#[test]
fn ignorecase_is_an_ordinary_variable_in_posix_and_traditional_modes() {
    for mode in ["--posix", "--traditional"] {
        for (program, expected) in [
            (
                r#"BEGIN { IGNORECASE["a"] = 1; for (k in IGNORECASE) print k, IGNORECASE[k] }"#,
                "a 1\n",
            ),
            (
                "function f(IGNORECASE) { return IGNORECASE + 1 } BEGIN { print f(4) }",
                "5\n",
            ),
            (
                "function IGNORECASE() { return 7 } BEGIN { print IGNORECASE() }",
                "7\n",
            ),
            (
                "BEGIN { print length(IGNORECASE), IGNORECASE + 0 }",
                "0 0\n",
            ),
            (
                r#"BEGIN { IGNORECASE = 1; print "A" ~ /a/, IGNORECASE }"#,
                "0 1\n",
            ),
        ] {
            ucmd()
                .args(&[mode, program])
                .succeeds()
                .stdout_only(expected);
        }
        ucmd()
            .args(&[
                mode,
                "-v",
                "IGNORECASE=5",
                r#"BEGIN { print IGNORECASE, "A" ~ /a/; IGNORECASE++; print IGNORECASE }"#,
            ])
            .succeeds()
            .stdout_only("5 0\n6\n");
    }
}

#[test]
fn ignorecase_is_a_valid_namespace() {
    ucmd()
        .arg(r#"@namespace "IGNORECASE"; BEGIN { x = 1; print x }"#)
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn ignorecase_is_a_special_variable_by_default() {
    for (program, code, message) in [
        (
            r#"BEGIN { IGNORECASE["a"] = 1 }"#,
            2,
            "Attempted to use a scalar as an array value!",
        ),
        (
            "function f(IGNORECASE) { return 1 } BEGIN { print f(4) }",
            1,
            "Expected to be a valid identifier.",
        ),
        (
            "function IGNORECASE() { return 7 } BEGIN { print 1 }",
            1,
            "Expected to be a valid identifier.",
        ),
    ] {
        ucmd()
            .arg(program)
            .fails_with_code(code)
            .no_stdout()
            .stderr_contains(message);
    }
}
