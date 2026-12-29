// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use rstest::rstest;

use crate::ucmd;

#[test]
fn empty_program_succeeds() {
    ucmd().arg("").succeeds();
}

// #[test]
// fn print_first_field() {
//     ucmd().args(&["{ print $1 }"]).succeeds();
// }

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
fn field_separator_option() {
    for (fs, input, expected) in [
        (":", "a:b:c\n", "b\n"),
        (",", "a,b\n", "b\n"),
        ("|", "a|b\n", "b\n"),
        (".", "a.b\n", "b\n"),
        ("\\t", "a b\tc\n", "c\n"),
        ("[0-9]", "a1b2c\n", "b\n"),
    ] {
        ucmd()
            .args(&["-F", fs, "{ print $2 }"])
            .pipe_in(input)
            .succeeds()
            .stdout_only(expected);
    }
    // Attached to the option, and overridden by an assignment in BEGIN.
    ucmd()
        .args(&["-F:", "{ print $2 }"])
        .pipe_in("a:b\n")
        .succeeds()
        .stdout_only("b\n");
    ucmd()
        .args(&["-F:", "BEGIN { FS = \",\" } { print $2 }"])
        .pipe_in("a:b,c\n")
        .succeeds()
        .stdout_only("c\n");
    ucmd()
        .args(&["-F:", "BEGIN { print FS }"])
        .succeeds()
        .stdout_only(":\n");
    // A lone backslash is kept as is and splits on backslashes.
    ucmd()
        .args(&["-F", "\\", "{ print NF \":\" $2 }"])
        .pipe_in("a\\b c\n")
        .succeeds()
        .stdout_only("2:b c\n");
    // An empty FS gives one field per character, but the whole record is one
    // field with --posix, as in gawk.
    ucmd()
        .args(&["-F", "", "{ print NF \":\" $2 }"])
        .pipe_in("abc\n")
        .succeeds()
        .stdout_only("3:b\n");
    ucmd()
        .args(&["--posix", "-F", "", "{ print NF \":\" $2 }"])
        .pipe_in("abc\n")
        .succeeds()
        .stdout_only("1:\n");
    // gawk decodes `\x` escapes with --traditional too, only --posix
    // keeps them literal.
    ucmd()
        .args(&["--traditional", "-F", "\\x41", "{ print $2 }"])
        .pipe_in("xAy\n")
        .succeeds()
        .stdout_only("y\n");
}

#[test]
fn assign_option_sets_variable_before_begin() {
    ucmd()
        .args(&["-v", "n=1", "BEGIN { print n }"])
        .succeeds()
        .stdout_only("1\n");
    // Several -v options apply in order, so the last one wins.
    ucmd()
        .args(&["-v", "a=1", "-v", "a=2", "BEGIN { print a }"])
        .succeeds()
        .stdout_only("2\n");
    // A variable the program never uses is assigned without a crash.
    ucmd()
        .args(&["-v", "unused=1", "BEGIN { print \"ok\" }"])
        .succeeds()
        .stdout_only("ok\n");
}

#[test]
fn assign_option_decodes_escapes() {
    ucmd()
        .args(&["-v", "x=a\\tb", "BEGIN { print x }"])
        .succeeds()
        .stdout_only("a\tb\n");
}

#[test]
fn assign_option_value_that_looks_numeric_is_a_strnum() {
    // Compares as a number against a number, as a string against a string.
    ucmd()
        .args(&["-v", "n=010", "BEGIN { print (n == 10), (n == \"010\") }"])
        .succeeds()
        .stdout_only("1 1\n");
    ucmd()
        .args(&["-v", "n=10", "BEGIN { print (n < 9), (n < \"9\") }"])
        .succeeds()
        .stdout_only("0 1\n");
    // Truth follows the number, not the text: "0.0" is false, "1" is true.
    ucmd()
        .args(&["-v", "n=0.0", "BEGIN { print (n ? \"t\" : \"f\") }"])
        .succeeds()
        .stdout_only("f\n");
    ucmd()
        .args(&["-v", "n=1", "BEGIN { print (n ? \"t\" : \"f\") }"])
        .succeeds()
        .stdout_only("t\n");
    // Not numeric, so it is a string, which is 0 as a number.
    ucmd()
        .args(&["-v", "n=abc", "BEGIN { print n + 0 }"])
        .succeeds()
        .stdout_only("0\n");
}

#[test]
fn assign_option_strnum_compares_as_a_number_against_uninitialized() {
    // An uninitialized variable is both 0 and "", so a numeric string
    // compares with it as a number; a plain string compares as a string.
    ucmd()
        .args(&[
            "-v",
            "x=0",
            "-v",
            "y=-1",
            "-v",
            "z=abc",
            "BEGIN { print (x == u), (u == x), (y < u), (u > y), (z == u), (z > u) }",
        ])
        .succeeds()
        .stdout_only("1 1 1 1 0 1\n");
}

#[test]
fn assign_option_scalar_used_as_array_is_fatal() {
    // A -v variable is a scalar, so indexing it is an error, not a crash.
    for program in ["BEGIN { a[1] = 2 }", "BEGIN { print a[1] }", "{ a[$1]++ }"] {
        ucmd()
            .args(&["-v", "a=1", program])
            .pipe_in("x\n")
            .ignore_stdin_write_error()
            .fails_with_code(2)
            .stderr_contains("Attempted to use a scalar as an array value!")
            .stderr_does_not_contain("panicked")
            .no_stdout();
    }
}

#[test]
fn assign_option_to_built_in_variable_has_its_side_effects() {
    ucmd()
        .args(&["-v", "FS=:", "{ print $2 }"])
        .pipe_in("a:b\n")
        .succeeds()
        .stdout_only("b\n");
    ucmd()
        .args(&["-v", "OFS=-", "{ $1 = $1; print }"])
        .pipe_in("a b\n")
        .succeeds()
        .stdout_only("a-b\n");
}

#[test]
fn field_separator_and_assign_option_later_one_wins() {
    ucmd()
        .args(&["-F:", "-v", "FS=x", "{ print $2 }"])
        .pipe_in("a:b\n")
        .succeeds()
        .stdout_only("\n");
    ucmd()
        .args(&["-v", "FS=x", "-F:", "{ print $2 }"])
        .pipe_in("a:b\n")
        .succeeds()
        .stdout_only("b\n");
}

#[test]
fn assign_option_to_function_name_fails() {
    ucmd()
        .args(&["-v", "foo=1", "function foo() { } BEGIN { print 1 }"])
        .fails_with_code(1)
        .stderr_contains("function name `foo' previously defined")
        .no_stdout();
}

#[test]
fn assign_option_to_array_built_in_is_fatal() {
    ucmd()
        .args(&["-v", "ARGV=1", "BEGIN { print 1 }"])
        .fails_with_code(2)
        .stderr_contains("fatal: attempt to use array `ARGV' in a scalar context")
        .no_stdout();
}

#[test]
fn assign_option_invalid_built_in_value_is_fatal() {
    ucmd()
        .args(&["-v", "FIELDWIDTHS=x", "BEGIN { print 1 }"])
        .fails_with_code(2)
        .stderr_contains("Invalid FIELDWIDTHS value")
        .no_stdout();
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
fn else_on_next_line() {
    for program in [
        "BEGIN { if (0) {\n  print \"a\"\n}\nelse {\n  print \"b\"\n} }",
        "BEGIN { if (0) { print \"a\" }\nelse print \"b\" }",
        "BEGIN { if (0) print \"a\";\nelse print \"b\" }",
        "BEGIN { if (0) print \"a\"\nelse print \"b\" }",
        "BEGIN { if (0) { print \"a\" }\n\n\nelse print \"b\" }",
        "BEGIN { if (0) { print \"a\" }\n# comment\nelse print \"b\" }",
        "BEGIN { if (0) print \"a\"; else print \"b\" }",
    ] {
        ucmd().arg(program).succeeds().stdout_only("b\n");
    }
    // Without an `else`, the newline still ends the `if`.
    ucmd()
        .arg("BEGIN { if (0) { print \"a\" }\nprint \"b\" }")
        .succeeds()
        .stdout_only("b\n");
    ucmd()
        .arg("BEGIN { if (1) if (0) print \"a\";\nelse print \"b\" }")
        .succeeds()
        .stdout_only("b\n");
}

#[test]
fn comment_line_between_statements() {
    ucmd()
        .arg("BEGIN {\n    x = 1;\n    # set y\n    y = 2\n    print x, y\n}\n")
        .succeeds()
        .stdout_only("1 2\n");
}

#[test]
fn consecutive_comment_lines() {
    ucmd()
        .arg("BEGIN {\n# first comment line\n# second comment line\nprint 1 }\n")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn comment_line_after_if_condition() {
    ucmd()
        .arg("BEGIN { if (1)\n    # comment\n    print 2 }\n")
        .succeeds()
        .stdout_only("2\n");
}

#[test]
fn comment_line_between_arguments() {
    ucmd()
        .arg("BEGIN { print substr(\"abc\",\n    # comment\n    2) }\n")
        .succeeds()
        .stdout_only("bc\n");
}

#[test]
fn comment_after_and_operator() {
    ucmd()
        .arg("BEGIN { x = 1 && # comment\n 1; print x }\n")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn comment_line_between_blank_lines() {
    ucmd()
        .arg("BEGIN { x = 1\n\n  # comment\n\n  print x }\n")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn comment_lines_between_rules() {
    ucmd()
        .arg("# top\nBEGIN { print 1 }\n# c\n# d\nEND { print 2 }\n")
        .succeeds()
        .stdout_only("1\n2\n");
}

#[test]
fn newlines_after_tokens_that_continue_a_statement() {
    // `?`, `:`, `||`, `&&`, `,`, `else` and `{` may end a line.
    ucmd()
        .arg("BEGIN {\n x = 1 ?\n 2 :\n 3\n if (x ||\n 0 &&\n 1)\n  print x,\n  \"y\"\n else\n  print \"no\"\n}\n")
        .succeeds()
        .stdout_only("2 y\n");
}

#[test]
fn comment_line_between_blank_lines_after_if_condition() {
    ucmd()
        .arg("BEGIN { if (1)\n\n # c\n\n print \"a\"\n}")
        .succeeds()
        .stdout_only("a\n");
}

#[test]
fn hash_in_string_is_not_a_comment() {
    ucmd()
        .arg("BEGIN { print \"#not a comment\" } # comment\n")
        .succeeds()
        .stdout_only("#not a comment\n");
}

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
fn crlf_program() {
    ucmd()
        .arg("BEGIN {\r\n  print \"crlf\"\r\n}\r\n")
        .succeeds()
        .stdout_only("crlf\n");
}

#[test]
fn bare_carriage_return_is_white_space() {
    ucmd()
        .arg("BEGIN {\r\n  print \"foo\"\r\" bar\"}\r\n")
        .succeeds()
        .stdout_only("foo bar\n");
}

#[test]
fn escaped_newline_with_carriage_return() {
    ucmd()
        .arg("BEGIN {\r\n  print \"foo\"\\\r\n\" bar\"}\r\n")
        .succeeds()
        .stdout_only("foo bar\n");
}

#[test]
fn no_args_fails_code_one() {
    ucmd().fails_with_code(1);
}

#[test]
fn missing_program_file_is_fatal() {
    ucmd()
        .args(&["-f", "no-such-prog.awk"])
        .fails_with_code(2)
        .stderr_contains(
            "awk: fatal: cannot open source file `no-such-prog.awk' for reading: No such file or directory",
        )
        .stderr_does_not_contain("panicked")
        .no_stdout();
}

#[test]
fn program_file_takes_the_first_operand_as_input() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("prog.awk", "{ print FILENAME, $0 }\n");
    ts.fixtures.write("in.txt", "one\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "prog.awk", "in.txt"])
        .succeeds()
        .stdout_only("in.txt one\n");
}

#[test]
fn source_option_is_the_program() {
    ucmd()
        .args(&["--source", "BEGIN { print \"via --source\" }"])
        .succeeds()
        .stdout_only("via --source\n");
}

#[test]
fn source_texts_end_with_a_newline() {
    ucmd()
        .args(&["-e", "NR == 1", "-e", "{ print \"every\" }"])
        .pipe_in("first\nsecond\n")
        .succeeds()
        .stdout_only("first\nevery\nevery\n");
}

#[test]
fn source_texts_are_parsed_one_by_one() {
    // gawk rejects a rule split across two -e texts too.
    ucmd()
        .args(&["-e", "BEGIN {", "-e", "print \"spanned\" }"])
        .fails_with_code(1)
        .stderr_contains("awk: cmd. line:1: BEGIN {\n")
        .no_stdout();
}

#[test]
fn source_text_errors_count_lines_from_their_own_text() {
    ucmd()
        .args(&["-e", "BEGIN { print 1 }", "-e", "BEGIN { x = }"])
        .fails_with_code(1)
        .stderr_contains("awk: cmd. line:1: BEGIN { x = }\nawk: cmd. line:1:             ^ ")
        .no_stdout();
}

#[test]
fn each_source_text_starts_in_the_awk_namespace() {
    ucmd()
        .args(&[
            "-e",
            "@namespace \"foo\"\nfunction g() { return \"foo\" }",
            "-e",
            "function g() { return \"awk\" }\nBEGIN { print g(), foo::g() }",
        ])
        .succeeds()
        .stdout_only("awk foo\n");
}

#[test]
fn program_files_and_source_texts_run_in_command_line_order() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures
        .write("prog.awk", "BEGIN { print \"from -f\" }\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            "--source",
            "BEGIN { print \"from --source\" }",
            "-f",
            "prog.awk",
        ])
        .succeeds()
        .stdout_only("from --source\nfrom -f\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            "-f",
            "prog.awk",
            "--source",
            "BEGIN { print \"from --source\" }",
        ])
        .succeeds()
        .stdout_only("from -f\nfrom --source\n");
}

#[test]
fn unreadable_include_is_reported_without_a_panic() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures
        .write("prog.awk", "@include \"no-such-include.awk\"\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "prog.awk"])
        .fails_with_code(1)
        .stderr_contains(
            "cannot open source file `no-such-include.awk' for reading: No such file or directory",
        )
        .stderr_does_not_contain("panicked")
        .no_stdout();
}

#[test]
fn source_option_takes_the_first_operand_as_input() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("in.txt", "one\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["--source", "{ print FILENAME, $0 }", "in.txt"])
        .succeeds()
        .stdout_only("in.txt one\n");
}

#[test]
fn argv_and_argc_are_set() {
    ucmd()
        .args(&["BEGIN { print ARGC, ARGV[1], ARGV[2] }", "first", "x=1"])
        .succeeds()
        .stdout_only("3 first x=1\n");
}

#[test]
fn argv_zero_is_the_program_name() {
    ucmd()
        .arg("BEGIN { print ARGC, ARGV[0] }")
        .succeeds()
        .stdout_only("1 awk\n");
}

#[test]
fn argv_leaves_out_options_and_the_program_text() {
    ucmd()
        .args(&[
            "-F",
            ":",
            "--",
            "BEGIN { print ARGC, ARGV[1], ARGV[2], ARGV[3] }",
            "in.txt",
            "-",
            "n=2",
        ])
        .succeeds()
        .stdout_only("4 in.txt - n=2\n");
}

#[test]
fn argv_starts_after_options_with_attached_values() {
    for option in ["-F:", "--field-separator=:", "-bF:"] {
        ucmd()
            .args(&[option, "BEGIN { print ARGC, ARGV[1], FS }", "x"])
            .succeeds()
            .stdout_only("2 x :\n");
    }
}

#[test]
fn argv_starts_at_the_first_operand_with_a_program_file() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures
        .write("args.awk", "BEGIN { print ARGC, ARGV[1], ARGV[2] }\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "args.awk", "data", "more"])
        .succeeds()
        .stdout_only("3 data more\n");
}

#[test]
fn argv_keeps_a_double_dash_after_the_program_text() {
    ucmd()
        .args(&["BEGIN { print ARGC, ARGV[1], ARGV[2] }", "--", "x"])
        .succeeds()
        .stdout_only("3 -- x\n");
}

#[test]
fn argv_keeps_options_after_the_program_text() {
    ucmd()
        .args(&["BEGIN { print ARGC, ARGV[1], ARGV[2] }", "-v", "x=1"])
        .succeeds()
        .stdout_only("3 -v x=1\n");
}

#[test]
fn argv_keeps_a_double_dash_after_the_first_operand_with_a_program_file() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write(
        "args.awk",
        "BEGIN { print ARGC, ARGV[1], ARGV[2], ARGV[3] }\n",
    );
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "args.awk", "data", "--", "-v"])
        .succeeds()
        .stdout_only("4 data -- -v\n");
}

#[test]
fn argv_drops_a_double_dash_before_the_first_operand_with_a_program_file() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures
        .write("args.awk", "BEGIN { print ARGC, ARGV[1] }\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["--file", "args.awk", "--", "data"])
        .succeeds()
        .stdout_only("2 data\n");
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

// Regression test for issue #5: writing to /dev/full must not panic.
#[cfg(target_os = "linux")]
#[test]
fn write_to_dev_full_does_not_panic() {
    use std::{
        fs::OpenOptions,
        process::{Command, Stdio},
    };

    let Ok(dev_full) = OpenOptions::new().write(true).open("/dev/full") else {
        return; // /dev/full not available; skip.
    };
    let output = Command::new(super::TESTS_BINARY)
        .arg("BEGIN { print 1 }")
        .stdout(Stdio::from(dev_full))
        .stderr(Stdio::piped())
        .output()
        .expect("failed to spawn awk");
    // The write error must be reported rather than silently dropped.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "awk panicked on write to /dev/full: stderr={stderr}"
    );
    assert_eq!(output.status.code(), Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("warning: error writing standard output: No space left on device"),
        "write error was not reported: stderr={stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn failed_final_flush_keeps_the_exit_status() {
    for (program, code) in [
        ("BEGIN { print 1 } END { }", 1),
        ("BEGIN { print 1; exit 3 }", 3),
        ("BEGIN { print 1; exit 3 } END { exit }", 3),
        ("BEGIN { print 1; exit 3 } END { exit 0 }", 0),
        ("BEGIN { print 1; exit 0 }", 0),
        ("BEGIN { print 1; exit }", 0),
        ("{ print 1 } END { exit }", 0),
    ] {
        let dev_full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        ucmd()
            .arg(program)
            .pipe_in("x\n")
            .set_stdout(dev_full)
            .ignore_stdin_write_error()
            .run()
            .code_is(code)
            .stderr_contains("warning: error writing standard output: No space left on device");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn syntax_error_exits_one_when_stderr_is_full() {
    let dev_full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    ucmd()
        .arg("BEGIN {")
        .set_stderr(dev_full)
        .fails_with_code(1);
}

// Unlike a failed final flush, a write that fails while the program runs is fatal.
#[cfg(target_os = "linux")]
#[test]
fn failed_write_while_running_is_fatal() {
    let dev_full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    ucmd()
        .arg("BEGIN { for (i = 0; i < 200000; i++) print i; exit 0 }")
        .set_stdout(dev_full)
        .fails_with_code(2)
        .stderr_contains("No space left on device");
}

#[cfg(target_os = "linux")]
#[test]
fn failed_write_of_a_dead_task_is_fatal() {
    // More yields let the failure reach the writer before it is killed.
    for yields in [0, 1, 1000] {
        for program in [
            "function kill() { pause(); nextfile }
             { @concurrent kill(); fill() }",
            "function kill() { pause(); exit 0 }
             { @concurrent kill(); fill() }",
            "BEGIN { @concurrent fill(); pause(); exit 0 }",
            "END { @concurrent fill(); pause(); exit }",
        ] {
            let dev_full = std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap();
            ucmd()
                .arg(format!(
                    "function fill(i) {{ for (i = 0; i < 3000; i++) print i }}
                     function pause(i) {{ yield(); for (i = 0; i < {yields}; i++) yield() }}
                     {program}"
                ))
                .pipe_in("x\n")
                .set_stdout(dev_full)
                .ignore_stdin_write_error()
                .fails_with_code(2)
                .stderr_contains("No space left on device");
        }
    }
}

// gawk dies from SIGPIPE when stdout breaks, even if its parent ignored the signal.
#[cfg(unix)]
#[test]
fn broken_stdout_kills_awk_with_sigpipe() {
    for parent in ["", "trap '' PIPE; "] {
        for program in [
            "BEGIN { print 1 }",
            "BEGIN { print 1; exit 3 }",
            "BEGIN { for (i = 0; i < 200000; i++) print i }",
            "function f(i) { for (i = 0; i < 200000; i++) print i } BEGIN { @concurrent f() }",
        ] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            uutests::util::TestScenario::new("awk")
                .cmd("sh")
                .arg("-c")
                .arg(format!("{parent}exec \"$0\" \"$1\""))
                .args(&[crate::TESTS_BINARY, program])
                .set_stdout(writer)
                .run()
                .signal_name_is("PIPE")
                .no_stderr();
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "needs output pipes"]
fn broken_output_pipe_is_fatal() {
    ucmd()
        .arg(r#"BEGIN { for (i = 0; i < 200000; i++) print i | "true"; print "after" } END { print "end" }"#)
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains(r#"fatal: print to "true" failed: Broken pipe"#);
}

#[cfg(unix)]
#[test]
#[ignore = "needs output pipes and PROCINFO nonfatal I/O"]
fn broken_nonfatal_output_pipe_does_not_stop_awk() {
    for key in [r#""NONFATAL""#, r#""true", "NONFATAL""#] {
        ucmd()
            .arg(format!(
                r#"BEGIN {{ PROCINFO[{key}] = 1; for (i = 0; i < 200000; i++) print i | "true"; print "after" }}"#
            ))
            .succeeds()
            .stdout_only("after\n");
    }
}

// `NONFATAL` does not apply to stdout.
#[cfg(unix)]
#[test]
#[ignore = "needs PROCINFO nonfatal I/O"]
fn broken_stdout_kills_awk_despite_nonfatal() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    ucmd()
        .arg(r#"BEGIN { PROCINFO["NONFATAL"] = 1; for (i = 0; i < 200000; i++) print i }"#)
        .set_stdout(writer)
        .run()
        .signal_name_is("PIPE")
        .no_stderr();
}

// Buffered output must still come out before a fatal runtime error.
#[test]
fn output_before_a_fatal_error_is_kept() {
    ucmd()
        .arg("BEGIN { print \"before\"; x = 1 / 0; print \"after\" }")
        .fails()
        .code_is(2)
        .stdout_is("before\n");
}

// Reading NF splits the record, so an invalid FS or FPAT regex must be a
// fatal error there too, not a panic (which also exits with 2).
#[test]
fn nf_with_an_invalid_split_regex_is_a_fatal_error() {
    for args in [
        &["BEGIN { FS = \"a(\" } { print NF }"][..],
        &["BEGIN { FPAT = \"a(\" } { print NF }"],
        &["BEGIN { FS = \"a(\" } { NF++ }"],
        &["-F", "a(", "{ x = NF }"],
        &["BEGIN { FS = \"a(\" } { NF = 2 }"],
    ] {
        ucmd()
            .args(args)
            .pipe_in("xaxbx\n")
            .fails_with_code(2)
            .stderr_does_not_contain("panicked")
            .stderr_contains("unbalanced (");
    }
}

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
fn function_name_as_variable_is_an_error() {
    ucmd()
        .arg("BEGIN { g[1] = 1 } function g() { }")
        .fails_with_code(1)
        .stderr_contains("function `g' called with space between name and `(',")
        .stderr_contains("used as a variable or an array");
    ucmd()
        .arg("function h(h) { } BEGIN { }")
        .fails_with_code(1)
        .stderr_contains("function `h': cannot use function name as parameter name");
    ucmd()
        .arg("function f() { return 1 } BEGIN { f = 2; print f }")
        .fails_with_code(1)
        .stderr_contains("function `f'")
        .stderr_contains("used as a variable or an array");
    ucmd()
        .arg("function f(a) { a() } BEGIN { f(1) }")
        .fails_with_code(1)
        .stderr_contains("attempt to use non-function `a' in function call");
}

/// A parameter may shadow another function's name when used as a value (gawk
/// accepts this); calling that parameter as a function is still an error.
#[test]
fn parameter_may_shadow_another_function_name() {
    ucmd()
        .arg("function f() { return 1 } function g(f) { return f + 1 } BEGIN { print g(2) }")
        .succeeds()
        .stdout_only("3\n");
    ucmd()
        .arg("function abc() { return 1 } function X(abc) { print abc } BEGIN { X(2) }")
        .succeeds()
        .stdout_only("2\n");
    ucmd()
        .arg("function abc() { return 1 } function X(abc) { abc() } BEGIN { X(2) }")
        .fails_with_code(1)
        .stderr_contains("attempt to use non-function `abc' in function call");
}

#[test]
fn array_single_index_get_set() {
    ucmd()
        .arg("BEGIN { a[1] = 42; print a[1] }")
        .succeeds()
        .stdout_only("42\n");
}

#[test]
fn array_string_index() {
    ucmd()
        .arg(r#"BEGIN { a["foo"] = "bar"; print a["foo"] }"#)
        .succeeds()
        .stdout_only("bar\n");
}

#[test]
fn array_unset_element_prints_empty() {
    ucmd()
        .arg("BEGIN { print a[1]; print \"x\" }")
        .succeeds()
        .stdout_only("\nx\n");
}

#[test]
fn array_prefix_increment() {
    ucmd()
        .arg("BEGIN { ++a[1]; print a[1] }")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn array_add_assign() {
    ucmd()
        .arg("BEGIN { a[1] = 10; a[1] += 5; print a[1] }")
        .succeeds()
        .stdout_only("15\n");
}

#[test]
fn array_multi_index_uses_subsep() {
    // Multidimensional `a[i,j]` is stored under key i SUBSEP j (default SUBSEP = "\034").
    ucmd()
        .arg("BEGIN { a[1, 2] = 9; print a[1, 2] }")
        .succeeds()
        .stdout_only("9\n");
}

#[test]
fn array_independent_keys() {
    ucmd()
        .arg("BEGIN { a[1] = 1; a[2] = 2; print a[1], a[2] }")
        .succeeds()
        .stdout_only("1 2\n");
}

#[test]
fn array_overwrite_element() {
    ucmd()
        .arg("BEGIN { a[1] = 1; a[1] = 2; print a[1] }")
        .succeeds()
        .stdout_only("2\n");
}

#[test]
fn user_functions_fib() {
    ucmd()
        .arg(
            "function fib(n) { if (n <= 1) return n; return fib(n - 1) + fib(n - 2) } \
             BEGIN { for (i = 0; i < 10; i++) print fib(i) }",
        )
        .succeeds()
        .stdout_only("0\n1\n1\n2\n3\n5\n8\n13\n21\n34\n");
}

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
fn array_fn_passing() {
    ucmd().arg(
        "function f(x, y) { print isarray(x); x[2]++ } BEGIN { a[2] = 1; f(a); f(a); print a[2]; }",
    ).succeeds().stdout_only("1\n1\n3\n");
}

#[test]
fn mdim_array_basic() {
    ucmd()
        .arg(r#"BEGIN { print a[1,4][1,"foo"][2,2,1] = 1; print a[1,4][1,"foo"][2,2,1] }"#)
        .succeeds()
        .stdout_only("1\n1\n");
}

#[test]
fn mdim_array_passing() {
    ucmd()
        .arg(
            r#"function f(x, y) { print isarray(x); x[1,4][1,"foo"][2,2,1]++; }
               BEGIN { print a[1,4][1,"foo"][2,2,1] = 1; f(a); print a[1,4][1,"foo"][2,2,1] }"#,
        )
        .succeeds()
        .stdout_only("1\n1\n2\n");
}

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
fn function_parameter_simple_assignment_persists() {
    ucmd()
        .arg("function f(a) { a = 5; return a } BEGIN { print f(1) }")
        .succeeds()
        .stdout_is("5\n");
}

#[test]
fn function_parameter_compound_assignment_persists() {
    ucmd()
        .arg("function f(a) { a += 5; return a } BEGIN { print f(10) }")
        .succeeds()
        .stdout_is("15\n");
}

#[test]
fn chained_assignment_through_a_parameter_propagates_value() {
    ucmd()
        .arg("function f(   a, b) { b = (a = 5); return a + b } BEGIN { print f() }")
        .succeeds()
        .stdout_is("10\n");
}

#[test]
fn function_parameter_array_assignment_persists() {
    ucmd()
        .arg("function f(a) { a[1][2] = 5; return a[1][2] } BEGIN { print f(x) }")
        .succeeds()
        .stdout_is("5\n");
}

#[test]
fn function_parameter_compound_array_assignment_persists() {
    ucmd()
        .arg("function f(a) { a[1][2] += 5; return a[1][2] } BEGIN { print f(x) }")
        .succeeds()
        .stdout_is("5\n");
}

#[test]
fn chained_array_assignment_through_a_parameter_propagates_value() {
    ucmd()
        .arg(
            "function f(   a, b) { b[1][2] = (a[1][2] = 5); return a[1][2] + b[1][2] } \
             BEGIN { print f() }",
        )
        .succeeds()
        .stdout_is("10\n");
}

#[test]
fn whitespace_field_split() {
    ucmd()
        .arg(r#"BEGIN { $0 = "foo\n bar \n \t baz qux"; print $1 " " $2 " " $3 " " $4 }"#)
        .succeeds()
        .stdout_is("foo bar baz qux\n");
}

#[test]
fn ere_regex_field_split() {
    ucmd()
        .arg(r#"BEGIN { FS = ";+"; $0 = "foo;;;bar;baz;;"; print $1, $2, $3 }"#)
        .succeeds()
        .stdout_is("foo bar baz\n");
}

#[test]
fn null_match_regex_field_split() {
    ucmd()
        .arg(
            r#"function test(x) { $0 = x; print "$1 = `" $1 "`"; print "$2 = `" $2 "`" }
               BEGIN { FS = "ab|()"; test("abc def"); test("12 34") }"#,
        )
        .succeeds()
        .stdout_is("$1 = ``\n$2 = `c def`\n$1 = `12 34`\n$2 = ``\n");
}

#[test]
fn regex_field_split_without_gawk_bugs() {
    for (fs, record, expected) in [(r"a|\<b", "xaby", "2 x|by\n"), ("^x*", "ab", "1 ab|\n")] {
        ucmd()
            .args(&["-F", fs, r#"{ print NF, $1 "|" $2 }"#])
            .pipe_in(format!("{record}\n"))
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn empty_fs_field_split() {
    ucmd()
        .arg(r#"BEGIN { FS = ""; $0 = "foo bar baz"; print $1 $2 $3, NF }"#)
        .succeeds()
        .stdout_is("foo 11\n");
}

#[test]
fn unicode_char_fs_field_split() {
    ucmd()
        .arg(r#"BEGIN { FS = "🤪"; $0 = "foo🤪🤪bar🤪baz"; print $1, $2, $3, $4 }"#)
        .succeeds()
        .stdout_is("foo  bar baz\n");
}

#[test]
fn ascii_char_fs_field_split() {
    ucmd()
        .arg(r#"BEGIN { FS = ";"; $0 = "foo;;bar;baz"; print $1, $2, $3, $4 }"#)
        .succeeds()
        .stdout_is("foo  bar baz\n");
}

/// gawk `rscompat`: under `--traditional`, multi-character `RS` uses only the
/// first character (not a regexp). Requires `ExecMode::Posix` from `-c`.
#[test]
fn traditional_rs_uses_first_character_only() {
    ucmd()
        .args(&["-c", r#"BEGIN { RS = "bar" } { print $1, $2 }"#])
        .pipe_in("0foobar0faz\n1foobar1faz")
        .succeeds()
        .stdout_is("0foo \nar0faz 1foo\nar1faz \n");
}

#[test]
fn posix_rs_uses_first_character_only() {
    ucmd()
        .args(&["-P", r#"BEGIN { RS = "bar" } { print $1, $2 }"#])
        .pipe_in("0foobar0faz\n1foobar1faz")
        .succeeds()
        .stdout_is("0foo \nar0faz 1foo\nar1faz \n");
}

/// POSIX `FS = ""`: the whole record is `$1` (not per-character fields).
#[test]
fn posix_empty_fs_is_whole_record_field() {
    ucmd()
        .args(&["-P", r#"BEGIN { FS = ""; $0 = "abc"; print NF, $1 }"#])
        .succeeds()
        .stdout_is("1 abc\n");
}

/// gawk manual "Record Splitting with Standard awk": `RS = "u"`.
#[test]
fn rs_single_char_splits_and_sets_rt() {
    ucmd()
        .arg(r#"BEGIN { RS = "u" } { print "[" $0 "] RT=[" RT "]" }"#)
        .pipe_in("AmeliauAnthonyuBill")
        .succeeds()
        .stdout_is("[Amelia] RT=[u]\n[Anthony] RT=[u]\n[Bill] RT=[]\n");
}

#[test]
fn rt_is_set_again_after_the_program_assigns_it() {
    ucmd()
        .arg(r#"BEGIN { RS = ";" } { print "[" RT "]"; RT = "x" }"#)
        .pipe_in("a;b;c")
        .succeeds()
        .stdout_is("[;]\n[;]\n[]\n");
}

#[test]
fn nr_counts_past_i32_max() {
    ucmd()
        .arg("BEGIN { NR = 2147483645 } { print NR, FNR }")
        .pipe_in("a\nb\nc\n")
        .succeeds()
        .stdout_is("2147483646 1\n2147483647 2\n2147483648 3\n");
}

/// gawk manual "Record Splitting with gawk": regexp `RS` and `RT`.
#[test]
fn rs_regex_manual_example_sets_rt() {
    ucmd()
        .arg(r#"BEGIN { RS = "\n|( *[[:upper:]]+ *)" } { print "Record =", $0,"and RT = [" RT "]" }"#)
        .pipe_in("record 1 AAAA record 2 BBBB record 3\n")
        .succeeds()
        .stdout_is(
            "Record = record 1 and RT = [ AAAA ]\n\
             Record = record 2 and RT = [ BBBB ]\n\
             Record = record 3 and RT = [\n\
             ]\n",
        );
}

/// gawk manual "Multiple-Line Records" / empty `RS`: blank-line separated addresses.
#[test]
fn rs_empty_blank_line_records_manual_example() {
    ucmd()
        .arg(r#"BEGIN { RS = "" ; FS = "\n" } { print "Name is:", $1; print "Address is:", $2; print "City and State are:", $3; print "" }"#)
        .pipe_in(
            "Jane Doe\n\
             123 Main Street\n\
             Anywhere, SE 12345-6789\n\
             \n\
             John Smith\n\
             456 Tree-lined Avenue\n\
             Smallville, MW 98765-4321\n",
        )
        .succeeds()
        .stdout_is(
            "Name is: Jane Doe\n\
             Address is: 123 Main Street\n\
             City and State are: Anywhere, SE 12345-6789\n\
             \n\
             Name is: John Smith\n\
             Address is: 456 Tree-lined Avenue\n\
             City and State are: Smallville, MW 98765-4321\n\
             \n",
        );
}

#[test]
fn rs_empty_match_does_not_split_characters() {
    ucmd()
        .arg(r#"BEGIN { RS = "()" } { print "[" $0 "] RT=[" RT "]" }"#)
        .pipe_in("abc")
        .succeeds()
        .stdout_is("[abc] RT=[]\n");
}

/// Mid-file switch from regexp `RS` to a single-char `RS` must still consume
/// bytes left in `rs_leftover` (not re-read past them from the stream).
#[test]
fn rs_switch_to_char_consumes_leftover() {
    ucmd()
        .arg(
            r#"BEGIN { RS = "XY" }
               NR == 1 { print "[" $0 "]"; RS = "\n"; next }
               { print "[" $0 "]" }"#,
        )
        .pipe_in("fooXYbar\nbaz\n")
        .succeeds()
        .stdout_is("[foo]\n[bar]\n[baz]\n");
}

/// `RS = "\n+"` with a separator that straddles the default `BufReader` buffer
/// (8 KiB) must not emit an extra empty record.
#[test]
fn rs_regex_match_at_buffer_end_extends_before_split() {
    let mut input = vec![b'x'; 8191];
    input.extend_from_slice(b"\n\ny\n");
    ucmd()
        .arg(r#"BEGIN { RS = "\n+" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in(input)
        .succeeds()
        .stdout_is(format!("[{}] RTL=2\n[y] RTL=1\n", "x".repeat(8191)));
}

/// `RS = ""`: leading newlines are skipped; RT captures separator / trailing runs.
#[test]
fn rs_empty_rt_leading_several_and_trailing_newlines() {
    ucmd()
        .arg(r#"BEGIN { RS = "" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in("\n\na\n\n\nb\n")
        .succeeds()
        .stdout_is("[a] RTL=3\n[b] RTL=1\n");

    ucmd()
        .arg(r#"BEGIN { RS = "" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in("a\n\n\nb\n\n\nc\n")
        .succeeds()
        .stdout_is("[a] RTL=3\n[b] RTL=3\n[c] RTL=1\n");

    ucmd()
        .arg(r#"BEGIN { RS = "" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in("a\n\n\n")
        .succeeds()
        .stdout_is("[a] RTL=3\n");
}

/// gawk dark corner: `RS = ""` is not the same as `RS = "\n\n+"`.
///
/// Empty `RS` skips leading newlines and treats a final lone newline as `RT`.
/// Regexp `RS = "\n\n+"` yields an empty first record for a leading blank run,
/// and keeps a trailing newline inside the last record (`RT` empty).
#[test]
fn rs_empty_vs_regexp_newline_run_dark_corner() {
    ucmd()
        .arg(r#"BEGIN { RS = "" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in("\n\na\n\nb\n")
        .succeeds()
        .stdout_is("[a] RTL=2\n[b] RTL=1\n");

    ucmd()
        .arg(r#"BEGIN { RS = "\n\n+" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in("\n\na\n\nb\n")
        .succeeds()
        .stdout_is("[] RTL=2\n[a] RTL=2\n[b\n] RTL=0\n");

    ucmd()
        .arg(r#"BEGIN { RS = "\n\n+" } { print "[" $0 "] RTL=" length(RT) }"#)
        .pipe_in("a\n\nb\n")
        .succeeds()
        .stdout_is("[a] RTL=2\n[b\n] RTL=0\n");
}

#[test]
fn fieldwidths_basic_split() {
    ucmd()
        .arg(r#"BEGIN { FIELDWIDTHS = "2 3 4"; $0 = "aabbbcccc"; print NF, $1, $2, $3 }"#)
        .succeeds()
        .stdout_is("3 aa bbb cccc\n");
}

#[test]
fn fieldwidths_partial_and_short_records() {
    ucmd()
        .arg(
            r#"BEGIN {
                FIELDWIDTHS = "2 3 4"
                $0 = "aabbb"; print NF, $1, $2
                $0 = "aab"; print NF, $1, $2
                $0 = "aabbbccccddd"; print NF, $1, $2, $3
            }"#,
        )
        .succeeds()
        .stdout_is("2 aa bbb\n2 aa b\n3 aa bbb cccc\n");
}

#[test]
fn fieldwidths_trailing_star() {
    ucmd()
        .arg(
            r#"BEGIN {
                FIELDWIDTHS = "2 3 4 *"
                $0 = "aabbbccccddd"; print NF, $1, $2, $3, $4
                $0 = "aabbbcccc"; print NF, $1, $2, $3
            }"#,
        )
        .succeeds()
        .stdout_is("4 aa bbb cccc ddd\n3 aa bbb cccc\n");
}

/// gawk manual "Allowing trailing data": `FIELDWIDTHS = "2 2 *"`.
#[test]
fn fieldwidths_manual_trailing_star_example() {
    ucmd()
        .arg(r#"BEGIN { FIELDWIDTHS = "2 2 *"; $0 = "1234abcdefghi"; print NF, $1, $2, $3 }"#)
        .succeeds()
        .stdout_is("3 12 34 abcdefghi\n");
}

#[test]
fn fieldwidths_skip_and_star() {
    ucmd()
        .arg(
            r#"BEGIN {
                FIELDWIDTHS = "3:2 1:2 *"
                $0 = "1234567890"
                print NF, $1, $2, $3
            }"#,
        )
        .succeeds()
        .stdout_is("3 45 78 90\n");
}

/// gawk manual "Skipping intervening": multi-field `skip:width` list.
#[test]
fn fieldwidths_manual_skip_intervening_example() {
    ucmd()
        .arg(
            r#"BEGIN {
                FIELDWIDTHS = "8 1:5 4:7 6 1:6 1:6 2:33"
                $0 = "hzang    ttyV3     6:37pm    50                -csh"
                print $1, $2, $4
                $0 = "eklye    ttyV5     9:53pm            7      1  em thes.tex"
                print $1, $2, $4
            }"#,
        )
        .succeeds()
        .stdout_is("hzang    ttyV3     50\neklye    ttyV5       \n");
}

/// gawk manual "Processing Fixed-Width Data": `FIELDWIDTHS = "9 6 10 6 7 7 35"`.
/// Prints fields only (idle conversion uses `sub()`, which is not implemented yet).
#[test]
fn fieldwidths_manual_fixed_width_columns_example() {
    ucmd()
        .arg(
            r#"BEGIN {
                FIELDWIDTHS = "9 6 10 6 7 7 35"
                $0 = "hzang    ttyV3     6:37pm    50                -csh"
                print "[" $1 "]", "[" $2 "]", "[" $4 "]"
                $0 = "eklye    ttyV5     9:53pm            7      1  em thes.tex"
                print "[" $1 "]", "[" $2 "]", "[" $4 "]"
            }"#,
        )
        .succeeds()
        .stdout_is("[hzang    ] [ttyV3 ] [    50]\n[eklye    ] [ttyV5 ] [      ]\n");
}

#[test]
fn fieldwidths_skip_past_end_yields_empty_field() {
    ucmd()
        .arg(r#"BEGIN { FIELDWIDTHS = "5:2"; $0 = "ab"; print NF; print "[" $1 "]" }"#)
        .succeeds()
        .stdout_is("1\n[]\n");
}

/// gawk: a skip past EOF with trailing `*` still yields one empty field.
#[test]
fn fieldwidths_skip_star_past_end_yields_empty_field() {
    ucmd()
        .arg(r#"BEGIN { FIELDWIDTHS = "5:*"; $0 = "ab"; print NF; print "[" $1 "]" }"#)
        .succeeds()
        .stdout_is("1\n[]\n");
}

#[test]
fn fieldwidths_invalid_spec_is_fatal() {
    ucmd()
        .arg(r#"BEGIN { FIELDWIDTHS = "2 -1"; print "alive" }"#)
        .fails_with_code(2)
        .stderr_contains("Invalid FIELDWIDTHS value");
}

#[test]
fn fieldwidths_empty_disables_fs_fields() {
    ucmd()
        .arg(r#"BEGIN { FIELDWIDTHS = ""; $0 = "a b c"; print NF }"#)
        .succeeds()
        .stdout_is("0\n");
}

#[test]
fn fieldwidths_overridden_by_fs() {
    ucmd()
        .arg(
            r#"BEGIN {
                FIELDWIDTHS = "1 1 1"
                FS = ":"
                $0 = "a:b:c"
                print NF, $1, $2, $3
            }"#,
        )
        .succeeds()
        .stdout_is("3 a b c\n");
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
fn default_fs_ignores_leading_and_trailing_blanks() {
    ucmd()
        .arg(
            r#"BEGIN {
                $0 = " \t foo  bar \n"
                print NF, $1, $2
                $1 = $1
                print "[" $0 "]"
            }"#,
        )
        .succeeds()
        .stdout_is("2 foo bar\n[foo bar]\n");
}

#[test]
fn empty_record_has_no_fields() {
    ucmd()
        .arg(
            r#"BEGIN {
                $0 = ""; print NF
                FS = ","; $0 = ""; print NF
                FS = "[,;]"; $0 = ""; print NF
                FS = " "; $0 = "   "; print NF
            }"#,
        )
        .succeeds()
        .stdout_is("0\n0\n0\n0\n");
}

#[test]
fn empty_input_line_has_no_fields() {
    ucmd()
        .arg(r#"BEGIN { FS = "," } { print NF }"#)
        .pipe_in("a,b\n\n")
        .succeeds()
        .stdout_is("2\n0\n");
}

#[test]
fn nf_assign_truncates() {
    ucmd()
        .arg(r#"BEGIN { $0 = "foo bar baz"; NF = 1; print }"#)
        .succeeds()
        .stdout_is("foo\n");
}

#[test]
fn nf_assign_extends_ofs() {
    ucmd()
        .arg(r#"BEGIN { $0 = "foo bar baz"; OFS = ";"; NF = 6; print }"#)
        .succeeds()
        .stdout_is("foo;bar;baz;;;\n");
}

#[test]
fn nf_is_consistent() {
    ucmd()
        .arg(r#"BEGIN { $0 = "foo bar baz"; print NF; OFS = ";"; NF = 2; print NF, $NF }"#)
        .succeeds()
        .stdout_is("3\n2;bar\n");
}

#[test]
fn nf_inc_works() {
    ucmd()
        .arg(r#"BEGIN { $0 = "foo bar baz"; NF++; print NF, $NF }"#)
        .succeeds()
        .stdout_is("4 \n");
}

#[test]
fn fs_empty_non_utf8_split() {
    ucmd()
        .arg(r#"BEGIN { FS = ""; $0 = "foo\xFF b🤪ar"; print $1, $2, $3, $4, $5, $6, $7, $8, $9 }"#)
        .succeeds()
        .stdout_is_bytes(b"f o o \xFF   b \xF0\x9F\xA4\xAA a r\n");
}

#[test]
fn mdim_in_array() {
    ucmd()
        .arg(
            r#"BEGIN { a[1, 2][2 + 1, "4"][5, 6][7] = 3; print (1, 2) in a, (3, "4") in a[1, 2], \
                            (5, 6) in a[1, 2][3, 4], 7 in a[1, 2][3, 4][5, 6], 2 in a[1, 2] }"#,
        )
        .succeeds()
        .stdout_is("1 1 1 1 0\n");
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
fn slash_after_special_variable_divides() {
    ucmd()
        .arg("{ print NR / 2, NF/NR } END { RSTART = 8; print RSTART / 2 / 2; NR = 6; NR /= 2; print NR }")
        .pipe_in("a b\nc d\n")
        .succeeds()
        .stdout_only("0.5 2\n1 1\n2\n3\n");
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
fn missing_input_file_is_fatal() {
    ucmd()
        .args(&["END { print \"after\" }", "absent-input.txt"])
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains(
            "fatal: cannot open file `absent-input.txt' for reading: No such file or directory",
        );
}

#[test]
fn missing_input_file_stops_after_earlier_files() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("present.txt", "one\ntwo\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            "{ print } END { print \"after\" }",
            "present.txt",
            "absent-input.txt",
        ])
        .fails_with_code(2)
        .stdout_is("one\ntwo\n");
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
fn end_after_missing_trailing_newline() {
    ucmd()
        .arg(r#"END { print NR, FNR, "[" $0 "]", NF }"#)
        .pipe_in("p\nq r")
        .succeeds()
        .stdout_is("2 2 [q r] 2\n");
}

#[test]
fn nr_counts_across_files() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("a", "x\ny\n");
    ts.fixtures.write("b", "z\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["{ print NR, FNR }", "a", "b"])
        .succeeds()
        .stdout_is("1 1\n2 2\n3 1\n");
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
fn test_referencing_an_element_creates_it() {
    // POSIX: a reference to a nonexistent element creates it.
    ucmd()
        .arg(r#"BEGIN { x[1]; y = a["k"] a["j"]; print length(x), (1 in x), length(a), ("z" in a) }"#)
        .succeeds()
        .stdout_only("1 1 2 0\n");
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
fn assigning_a_scalar_to_an_array_is_fatal() {
    for program in [
        r#"BEGIN { x[1] = 1; x = 2; print "alive" }"#,
        r#"BEGIN { x["a"]; x = "s"; print "alive" }"#,
    ] {
        ucmd()
            .arg(program)
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains("Attempted to use an array as a scalar value!");
    }
}

#[test]
fn negative_nf_is_fatal() {
    // (program, input, reported value)
    let cases = [
        ("{ NF -= 4 }", "x y\n", "-2"),
        (r#"{ NF = -1; print "alive" }"#, "a b c\n", "-1"),
        ("BEGIN { NF = -3 }", "", "-3"),
        (r#"{ NF = "-5" }"#, "a\n", "-5"),
    ];
    for (program, input, value) in cases {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains(format!("NF set to negative value `{value}`"));
    }
}

#[test]
fn zero_and_fractional_nf_are_not_negative() {
    ucmd()
        .arg(r#"{ NF = -0.5; print NF "[" $0 "]"; $0 = "a b"; NF = 0; print NF "[" $0 "]" }"#)
        .pipe_in("a b c\n")
        .succeeds()
        .stdout_is("0[]\n0[]\n");
}

#[test]
fn smaller_nf_still_truncates() {
    ucmd()
        .arg("{ NF = 2; print; print NF }")
        .pipe_in("a b c\n")
        .succeeds()
        .stdout_is("a b\n2\n");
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
fn bracket_range_ending_in_dash() {
    ucmd()
        .arg(r#"BEGIN { print ("-" ~ /[!---]/) }"#)
        .succeeds()
        .stdout_only("1\n");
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

#[test]
fn debug_with_program_file_does_not_panic() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("prog.awk", "BEGIN { y = 2 }\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["--debug", "-f", "prog.awk"])
        .succeeds()
        .stdout_contains("y = 2")
        .stderr_does_not_contain("panicked");
    // Longer program: previously panicked slicing CLI text with file spans.
    ts.fixtures.write(
        "long.awk",
        "BEGIN {\n  a = 1\n  b = 2\n  c = 3\n  print a + b + c\n}\n",
    );
    ts.fixtures.write("input.txt", "x\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-D", "-f", "long.awk", "input.txt"])
        .succeeds()
        .stdout_contains("a = 1")
        .stdout_contains("print a + b + c")
        .stderr_does_not_contain("panicked");
}

#[test]
fn int_keeps_values_beyond_i32() {
    ucmd()
        .arg("BEGIN { print int(3000000000.7), int(-3000000000.7), int(2^31) + 1 }")
        .succeeds()
        .stdout_is("3000000000 -3000000000 2147483649\n");
}

#[test]
fn negative_field_index_is_fatal() {
    // (program, input)
    let cases = [
        ("{ print $-1 }", "a b\n"),
        ("{ print $(NF - 5) }", "a b\n"),
        (r#"{ $-2 = "x"; print "alive" }"#, "a b\n"),
    ];
    for (program, input) in cases {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains("Attempted to access negative field")
            .stderr_does_not_contain("panicked");
    }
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

#[test]
fn fs_assignment_applies_to_the_next_record() {
    // The record already read keeps the FS it was read with.
    ucmd()
        .arg(r#"{ FS = ":"; print $1 }"#)
        .pipe_in("a:b c\nd:e f\n")
        .succeeds()
        .stdout_is("a:b\nd\n");
    ucmd()
        .arg(r#"BEGIN { $0 = "a:b"; FS = ":"; print $1; $0 = "c:d"; print $1 }"#)
        .succeeds()
        .stdout_is("a:b\nc\n");
    // Assigning $0 again re-splits with the new FS.
    ucmd()
        .arg(r#"{ FS = ":"; $0 = $0; print $1 }"#)
        .pipe_in("a:b c\nd:e f\n")
        .succeeds()
        .stdout_is("a\nd\n");
}

#[test]
fn fpat_and_fieldwidths_assignment_apply_to_the_next_record() {
    // Like FS, a new FPAT or FIELDWIDTHS only applies from the next record on.
    // (program, input, expected stdout)
    let cases = [
        (
            r#"{ FPAT = "[^:]+"; print $1 }"#,
            "a:b c\nd:e f\n",
            "a:b\nd\n",
        ),
        (
            r#"{ FIELDWIDTHS = "2 2"; print $1 }"#,
            "a:b c\nd:e f\n",
            "a:b\nd:\n",
        ),
        (
            r#"BEGIN { FPAT = "[^:]+" } { print $1; FPAT = "[^ ]+"; print $1 }"#,
            "a:b c\n",
            "a\na\n",
        ),
        (
            r#"BEGIN { FIELDWIDTHS = "1 1" } { print $1; FIELDWIDTHS = "3 1"; print $1 }"#,
            "a:b c\n",
            "a\na\n",
        ),
        // Assigning $0 again re-splits with the new setting.
        (r#"{ FPAT = "[^:]+"; $0 = $0; print $1 }"#, "a:b c\n", "a\n"),
    ];
    for (program, input, expected) in cases {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .succeeds()
            .stdout_is(expected);
    }
}

#[test]
fn separator_mode_switch_applies_to_the_next_record() {
    // Going from one splitting mode to another keeps the current record's fields.
    // (program, input, expected stdout)
    let cases = [
        (
            r#"{ FS = ":"; print $1; FPAT = "[^ ]+"; print $1 }"#,
            "a:b c\n",
            "a:b\na:b\n",
        ),
        (
            r#"BEGIN { FPAT = "[^:]+" } { print $1; FS = ":"; print $1 }"#,
            "a:b c\n",
            "a\na\n",
        ),
        (
            r#"BEGIN { FIELDWIDTHS = "1 1" } { print $1; FS = ":"; print $1 }"#,
            "a:b c\n",
            "a\na\n",
        ),
        (
            r#"{ FIELDWIDTHS = "3 1"; print $1; FS = ":"; print $1 }"#,
            "a:b c\n",
            "a:b\na:b\n",
        ),
        (
            r#"BEGIN { FS = ":" } { FIELDWIDTHS = "3 1"; print $1 }"#,
            "a:b c\n",
            "a\n",
        ),
        (
            r#"{ FS = ":"; FPAT = "[^ ]+"; print $1 }"#,
            "a:b c\nd:e f\n",
            "a:b\nd:e\n",
        ),
    ];
    for (program, input, expected) in cases {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .succeeds()
            .stdout_is(expected);
    }
}

#[test]
fn regex_separator_changes_between_records() {
    // (program, expected stdout)
    let cases = [
        (
            r#"{ print $2; FS = (NR % 2) ? "[;]+" : "[,]+" }"#,
            "\n1\nb;;1\n1\n",
        ),
        (
            r#"{ print $1; FPAT = (NR % 2) ? "[0-9]+" : "[a-z]+" }"#,
            "a,,b;;1\n1\na\n1\n",
        ),
        (
            r#"BEGIN { FS = "[,]+" } { print $2; if (NR == 1) FPAT = "[0-9]+"; if (NR == 2) FS = "[;]+" }"#,
            "b;;1\n\n1\n1\n",
        ),
        // The same separator over several records, some of them not ASCII.
        (
            r#"BEGIN { FS = "[,;]+" } { if (NR == 3) $0 = "é,ñ;x"; print $2, NF }"#,
            "b 3\nb 3\nñ 3\nb 3\n",
        ),
    ];
    for (program, expected) in cases {
        ucmd()
            .arg(program)
            .pipe_in("a,,b;;1\n".repeat(4))
            .succeeds()
            .stdout_is(expected);
    }
}

#[test]
fn regex_record_separator_changes_between_records() {
    let programs = [
        r#"BEGIN { RS = "[0-9]+" } { print $0 "|" RT; RS = (NR % 2) ? "[;]+" : "[0-9]+" }"#,
        r#"BEGIN { RS = @/[0-9]+/ } { print $0 "|" RT; if (NR % 2) RS = @/[;]+/; else RS = @/[0-9]+/ }"#,
    ];
    for program in programs {
        ucmd()
            .arg(program)
            .pipe_in("a1b22c333d;;e;f1g;;h")
            .succeeds()
            .stdout_is("a|1\nb22c333d|;;\ne;f|1\ng|;;\nh|\n");
    }
}

#[test]
fn regex_field_separator_skips_null_matches() {
    // A match of the empty string never separates fields, but the search
    // goes on after it.
    // (FS, record, expected NF and fields)
    let cases = [
        ("a*", "baac", "2 b c\n"),
        ("b*", "abbc", "2 a c\n"),
        ("ab|()", "xxab12", "2 xx 12\n"),
        ("ab|()", "abc def", "2  c def\n"),
        ("ab|()", "12 34", "1 12 34 \n"),
    ];
    for (fs, record, expected) in cases {
        ucmd()
            .arg(format!(
                r#"BEGIN {{ FS = "{fs}"; $0 = "{record}"; print NF, $1, $2 }}"#
            ))
            .succeeds()
            .stdout_is(expected);
    }
}

#[test]
fn ofs_assignment_keeps_the_fields_of_the_record() {
    // Changing OFS must not split the record again from its rebuilt text.
    ucmd()
        .arg(r#"BEGIN { $0 = "a b"; OFS = "-"; $1 = $1; OFS = ":"; print NF, $2; $1 = $1; print }"#)
        .succeeds()
        .stdout_is("2:b\na:b\n");
    ucmd()
        .arg(r#"{ OFS = "-"; $1 = $1; print; OFS = ":"; $2 = $2; print }"#)
        .pipe_in("a b\n")
        .succeeds()
        .stdout_is("a-b\na:b\n");
}

#[test]
fn paragraph_mode_newline_separates_fields() {
    // With RS = "", a newline also separates fields when FS is one character.
    // (FS, input, expected NF per record)
    for (fs, input, expected) in [
        (":", "a:b\nc:d\n\n\ne\n", "4\n1\n"),
        ("|", "a|b\nc|d\n\ne\n", "4\n1\n"),
        ("\\t", "a\tb\nc\n\nd\n", "3\n1\n"),
    ] {
        ucmd()
            .args(&["-F", fs, r#"BEGIN { RS = "" } { print NF }"#])
            .pipe_in(input)
            .succeeds()
            .stdout_is(expected);
    }
    ucmd()
        .arg(r#"BEGIN { RS = ""; FS = ":" } { print $3 }"#)
        .pipe_in("a:b\nc:d\n")
        .succeeds()
        .stdout_is("c\n");
}

#[test]
fn paragraph_mode_follows_rs_changes_from_the_next_record() {
    // (program, input, expected stdout)
    let cases = [
        // The record already read keeps the RS it was read with...
        (
            r#"BEGIN { FS = ":"; RS = "" } { RS = "\n"; print NF; $0 = $0; print NF }"#,
            "a:b\nc:d\n\n\ne:f\ng\n",
            "4\n3\n2\n2\n1\n1\n",
        ),
        // ...and leaving or entering paragraph mode is picked up on the way.
        (
            r#"BEGIN { FS = ":" } { RS = ""; print NF; $0 = $0; print NF }"#,
            "a:b\nc:d\ne\n",
            "2\n2\n3\n3\n",
        ),
        (
            r#"BEGIN { RS = "" } { FS = ":"; print NF; $0 = $0; print NF }"#,
            "a:b\nc:d\n\ne:f\ng\n",
            "2\n4\n3\n3\n",
        ),
        // A regexp or multibyte FS is used as is.
        (
            r#"BEGIN { RS = ""; FS = "::" } { print NF }"#,
            "a::b\nc::d\n\ne\n",
            "3\n1\n",
        ),
        (
            r#"BEGIN { RS = ""; FS = "é" } { print NF }"#,
            "aéb\ncéd\n",
            "4\n",
        ),
        // Only whole codepoints match: the trailing byte of `©` is not `é`,
        // and a newline doesn't separate fields.
        (
            r#"BEGIN { RS = ""; FS = "é" } { print NF; print $1 "|" $2 }"#,
            "a©béc\nd\n\néé\n",
            "3\na©b|c\n3\n|\n",
        ),
    ];
    for (program, input, expected) in cases {
        ucmd()
            .arg(program)
            .pipe_in(input)
            .succeeds()
            .stdout_is(expected);
    }
}

#[test]
fn for_in_visits_each_key_once() {
    ucmd()
        .arg(r#"BEGIN { a["x"] = 1; a[2] = 2; for (k in a) n++; print n }"#)
        .succeeds()
        .stdout_only("2\n");
    ucmd()
        .arg(r"BEGIN { a[1] = 5; a[2] = 6; for (k in a) s += a[k]; print s }")
        .succeeds()
        .stdout_only("11\n");
}

#[test]
fn for_in_in_a_rule_visits_each_key_whatever_the_record() {
    ucmd()
        .arg(r"{ a[1]; a[2]; a[3]; for (k in a) n++; print n }")
        .pipe_in("2\n")
        .succeeds()
        .stdout_only("3\n");
}

#[test]
fn for_in_over_an_array_never_assigned_runs_zero_times() {
    ucmd()
        .arg(r#"BEGIN { for (k in a) print "never"; print length(a) }"#)
        .succeeds()
        .stdout_only("0\n");
}

#[test]
fn for_in_key_is_a_string() {
    ucmd()
        .arg(r#"BEGIN { a["x"] = 1; for (k in a) print (k == "x"), (k == 1), typeof(k) }"#)
        .succeeds()
        .stdout_only("1 0 string\n");
}

#[test]
fn for_in_walks_a_snapshot_of_the_keys() {
    // Deleting or adding elements in the body does not change the keys visited.
    ucmd()
        .arg(r"BEGIN { a[1] = 1; a[2] = 2; for (k in a) { delete a[2]; n++ } print n }")
        .succeeds()
        .stdout_only("2\n");
    ucmd()
        .arg(r"BEGIN { a[1] = 1; for (k in a) { a[k + 1] = 1; n++ } print n, length(a) }")
        .succeeds()
        .stdout_only("1 2\n");
}

#[test]
fn for_in_supports_break_and_continue() {
    ucmd()
        .arg(r"BEGIN { a[1]; a[2]; a[3]; for (k in a) { if (k == 2) continue; n++; break } print n }")
        .succeeds()
        .stdout_only("1\n");
    ucmd()
        .arg(r"BEGIN { for (i = 1; i <= 4; i++) a[i]; for (k in a) { if (k % 2) continue; s += k } print s }")
        .succeeds()
        .stdout_only("6\n");
}

#[test]
fn nested_for_in_loops_over_the_same_array() {
    ucmd()
        .arg(r"BEGIN { a[1]; a[2]; for (k in a) for (j in a) n++; print n }")
        .succeeds()
        .stdout_only("4\n");
}

#[test]
fn for_in_over_an_array_parameter_and_a_subscripted_array() {
    ucmd()
        .arg(r#"function f(arr, t) { for (k in arr) t = t k; return t } BEGIN { b[7]; print f(b, "x") }"#)
        .succeeds()
        .stdout_only("x7\n");
    ucmd()
        .arg(r#"BEGIN { a[1][2] = 3; for (k in a[1]) print "k=" k }"#)
        .succeeds()
        .stdout_only("k=2\n");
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
fn for_in_over_a_scalar_is_fatal() {
    ucmd()
        .arg("BEGIN { a = 1; for (k in a) print k }")
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("scalar");
}

#[test]
fn attached_field_separator_keeps_leading_equals() {
    // `-F=` is FS `=`, not an empty FS: clap used to drop the leading `=`.
    // Also when -F ends a cluster or follows other options.
    for (fs_args, input, expected) in [
        (&["-F="][..], "a=b:c\n", "b:c\n"),
        (&["-F=="], "a==b\n", "b\n"),
        (&["-F=:"], "a=:b\n", "b\n"),
        (&["-cF="], "a=b:c\n", "b:c\n"),
        (&["-c", "-F="], "a=b:c\n", "b:c\n"),
        (&["-cb", "-F="], "a=b:c\n", "b:c\n"),
        (&["-cbF=="], "a==b\n", "b\n"),
    ] {
        ucmd()
            .args(fs_args)
            .arg("{ print $2 }")
            .pipe_in(input)
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn escape_in_regex_field_separator_string() {
    // The string "\\t" is the two bytes `\t`: a regex escape for a tab, not
    // the letter `t`.
    for (fs, input, expected) in [
        ("\\\\t", "a\tb\n", "2\n"),
        ("\\\\t", "atb\n", "1\n"),
        ("\\\\n", "a\nb\n", "3\n"),
        ("\\\\.", "a.b\n", "2\n"),
        ("\\\\\\\\", "a\\b\n", "2\n"),
        ("\\\\|", "a|b\n", "2\n"),
    ] {
        ucmd()
            .arg(format!(
                "BEGIN {{ RS = \"x\"; FS = \"{fs}\" }} {{ print NF }}"
            ))
            .pipe_in(input)
            .succeeds()
            .stdout_only(expected);
    }
    // The separate form was already correct and still is.
    ucmd()
        .args(&["-F", "=", "{ print $2 }"])
        .pipe_in("a=b:c\n")
        .succeeds()
        .stdout_only("b:c\n");
}

// gawk writes the program and stops: it never runs it with --pretty-print.
#[test]
fn pretty_print_does_not_run_the_program() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("in.txt", "line\n");
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            "--pretty-print=prog.out",
            r#"BEGIN { print "ran" } { print "main" } END { print "end" }"#,
            "in.txt",
        ])
        .succeeds()
        .no_output();
    assert!(ts.fixtures.read("prog.out").contains(r#"print "ran""#));
}

#[test]
fn help_and_version_succeed() {
    for flag in ["--help", "--version", "-V"] {
        ucmd().arg(flag).succeeds().stdout_contains("uutils");
    }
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
fn escaped_bar_in_field_separator_option() {
    ucmd()
        .args(&["-F", "\\\\|", "{ print NF }"])
        .pipe_in("a|b\n")
        .succeeds()
        .stdout_only("2\n");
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
fn posix_mode_has_no_gawk_syntax() {
    for (program, expected) in [
        ("BEGINFILE { print 1 } { print }", "2\n"),
        (
            "BEGIN { gensub = 1; func = 2; print gensub, func }",
            "1 2\n",
        ),
        (r#"BEGIN { print "\x41", "ay" ~ /a\x79/ }"#, "x41 0\n"),
    ] {
        ucmd()
            .args(&["--posix", program])
            .pipe_in("2\n")
            .ignore_stdin_write_error()
            .succeeds()
            .stdout_only(expected);
    }
    for program in [
        "func f() { return 3 } BEGIN { print f() }",
        "BEGIN { print 2 ** 3 }",
        r#"function f() { return 4 } BEGIN { x = "f"; print @x() }"#,
    ] {
        ucmd().args(&["--posix", program]).fails_with_code(1);
    }
}

#[test]
fn strict_modes_have_no_uutils_keywords() {
    for mode in ["--posix", "--traditional"] {
        ucmd()
            .args(&[
                mode,
                "function yield() { return 5 } BEGIN { join = 3; print join, yield() }",
            ])
            .succeeds()
            .stdout_only("3 5\n");
    }
    ucmd()
        .args(&[
            "--traditional",
            r#"func f() { return "\x41" 2 ** 3 } BEGIN { print f() }"#,
        ])
        .succeeds()
        .stdout_only("A8\n");
}

#[test]
fn assignment_names_depend_on_the_mode() {
    for args in [["-v", "gensub=1", "--posix"], ["--posix", "-v", "gensub=1"]] {
        ucmd()
            .args(&args)
            .arg("BEGIN { print gensub }")
            .succeeds()
            .stdout_only("1\n");
    }
    ucmd()
        .args(&["-v", "gensub=1", "BEGIN { print 1 }"])
        .fails()
        .no_stdout();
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
fn concurrent_eof_drains_tasks_before_end() {
    ucmd()
        .arg(
            r"
            function agg(v) { yield(); yield(); sum += v }
            { @concurrent agg($1) }
            END { print sum }
            ",
        )
        .pipe_in("10\n20\n30\n")
        .succeeds()
        .stdout_only("60\n");

    ucmd()
        .arg(
            r#"
            function bg() { yield(); print "done" }
            BEGIN { @concurrent bg() }
            "#,
        )
        .succeeds()
        .stdout_only("done\n");
}

#[test]
fn concurrent_records_across_read_blocks_are_intact() {
    let short = "alpha beta\n".repeat(20_000);
    let input = format!("{short}{} end\n{short}", "x".repeat(200_000));
    ucmd()
        .arg(
            r"
            function f(len, nf) { bytes += len; fields += nf }
            { @concurrent f(length($0), NF) }
            END { print NR, bytes, fields }
            ",
        )
        .pipe_in(input)
        .succeeds()
        .stdout_only("40001 600004 80002\n");
}

#[test]
fn concurrent_end_drains_spawned_tasks_before_exit() {
    ucmd()
        .arg(
            r#"
            function finish_up() { yield(); print "from_end_task" }
            END { @concurrent finish_up(); print "end_main" }
            "#,
        )
        .pipe_in("")
        .succeeds()
        .stdout_only("end_main\nfrom_end_task\n");
}

#[test]
fn concurrent_bare_exit_aborts_tasks_before_end() {
    ucmd()
        .arg(
            r#"
            function bg() { x = "ran"; print "bg" }
            BEGIN { @concurrent bg(); exit }
            END { yield(); print "end:" x }
            "#,
        )
        .succeeds()
        .stdout_only("end:\n");
}

#[test]
fn concurrent_exit_in_end_aborts_end_tasks() {
    ucmd()
        .arg(
            r#"
            function bg() { print "bg" }
            END { @concurrent bg(); exit 3 }
            "#,
        )
        .pipe_in("")
        .fails_with_code(3)
        .stdout_is("");

    ucmd()
        .arg(
            r#"
            function bg() { print "bg" }
            BEGIN { exit 4 }
            END { @concurrent bg(); exit }
            "#,
        )
        .fails_with_code(4)
        .stdout_is("");
}

#[test]
fn concurrent_eof_join_cycle_deadlocks() {
    ucmd()
        .arg(
            r"
            function a() { return join(tb) }
            function b() { return join(ta) }
            BEGIN { ta = @concurrent a(); tb = @concurrent b() }
            ",
        )
        .fails_with_code(2)
        .stderr_contains("fatal: all tasks are blocked");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_tasks_progress_while_input_blocks() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    let prog = r#"
        function worker(x) {
            printf "w1:%s%8200s\n", x, ""
            printf "w2:%s%8200s\n", x, ""
        }
        { @concurrent worker($0) }
    "#;

    let mut child = Command::new(crate::TESTS_BINARY)
        .arg(prog)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut child_in = child.stdin.take().unwrap();
    let child_out = child.stdout.take().unwrap();

    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut lines = BufReader::new(child_out).lines();
        while let Some(Ok(line)) = lines.next() {
            let tag = line.trim_end().to_string();
            if tx.send(tag).is_err() {
                break;
            }
        }
    });

    child_in.write_all(b"rec1\n").unwrap();
    child_in.flush().unwrap();

    let first = rx.recv_timeout(Duration::from_secs(2));
    let second = rx.recv_timeout(Duration::from_secs(2));
    if first.is_err() || second.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "background task stalled while stdin was blocked: first={first:?}, second={second:?}"
        );
    }
    assert_eq!(first.unwrap(), "w1:rec1");
    assert_eq!(second.unwrap(), "w2:rec1");

    child_in.write_all(b"rec2\n").unwrap();
    drop(child_in);

    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "w1:rec2");
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "w2:rec2");
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_exit_while_input_blocks_does_not_hang() {
    use std::{
        io::Write,
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    let prog = r#"
        function stopper() { yield(); print "stopping"; exit 0 }
        { @concurrent stopper() }
    "#;

    let mut child = Command::new(crate::TESTS_BINARY)
        .arg(prog)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut child_in = child.stdin.take().unwrap();
    child_in.write_all(b"trigger\n").unwrap();
    child_in.flush().unwrap();

    let (tx, rx) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let out = child.wait_with_output().unwrap();
        let _ = tx.send(out);
    });

    let Ok(out) = rx.recv_timeout(Duration::from_secs(2)) else {
        panic!("child hung waiting on open stdin after concurrent exit");
    };
    drop(child_in);
    waiter.join().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"stopping\n");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_end_deadlock_while_input_blocks_does_not_hang() {
    use std::{
        io::Write,
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    let prog = r"
        function stop() { yield(); exit 0 }
        function a() { return join(tb) }
        function b() { return join(ta) }
        { @concurrent stop() }
        END {
            ta = @concurrent a()
            tb = @concurrent b()
        }
    ";

    let mut child = Command::new(crate::TESTS_BINARY)
        .arg(prog)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut child_in = child.stdin.take().unwrap();
    child_in.write_all(b"trigger\n").unwrap();
    child_in.flush().unwrap();

    let (tx, rx) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let out = child.wait_with_output().unwrap();
        let _ = tx.send(out);
    });

    let Ok(out) = rx.recv_timeout(Duration::from_secs(2)) else {
        drop(child_in);
        let _ = waiter.join();
        panic!("child hung on END join cycle while abandoned stdin read was blocked");
    };
    drop(child_in);
    waiter.join().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("fatal: all tasks are blocked"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn repeated_stdin_operand_is_eof_after_first() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("mid.txt", "1\n2\n");
    let mut stdin_data = String::from("a\n");
    stdin_data.push_str(&"x\n".repeat(5000));
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            r#"NR == 1 { print "first:", $0; nextfile } { print FILENAME, NR, FNR, $0 }"#,
            "-",
            "mid.txt",
            "-",
        ])
        .pipe_in(stdin_data)
        .succeeds()
        .stdout_only("first: a\nmid.txt 2 1 1\nmid.txt 3 2 2\n");
}

#[test]
fn rs_empty_newline_only_input_keeps_nr_and_rt() {
    ucmd()
        .arg(r#"BEGIN { RS = "" } END { print NR, FNR, "[" $0 "]", length(RT) }"#)
        .pipe_in("\n\n\n")
        .succeeds()
        .stdout_only("0 0 [] 0\n");

    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("f1.txt", "a\n\n\n");
    ts.fixtures.write("f2.txt", "");
    ts.cmd(crate::TESTS_BINARY)
        .args(&[
            r#"BEGIN { RS = "" } END { print NR, FNR, "[" $0 "]", length(RT) }"#,
            "f1.txt",
            "f2.txt",
        ])
        .succeeds()
        .stdout_only("1 0 [a] 3\n");
}

/// An empty `@//` is paragraph mode, like `RS = ""`.
#[test]
fn rs_empty_strong_regex_is_paragraph_mode() {
    ucmd()
        .arg(r#"BEGIN { RS = @// } { printf "%d[%s]", NR, $0 }"#)
        .pipe_in("a\nb\n\nc\n")
        .succeeds()
        .stdout_only("1[a\nb]2[c]");
}

#[test]
fn read_record_error_reports_without_synthetic_span() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("prog.awk", "{}");
    ts.cmd(crate::TESTS_BINARY)
        .args(&["-f", "prog.awk", "-v", "RS=[["])
        .pipe_in("hello\n")
        .fails_with_code(2)
        .stderr_contains("unbalanced [")
        .stderr_does_not_contain("Internal error while preparing diagnostics");

    ucmd()
        .args(&["-v", "RS=[[", "BEGIN { x = 1 } {}"])
        .pipe_in("hello\n")
        .fails_with_code(2)
        .stderr_contains("unbalanced [")
        .stderr_does_not_contain("BEGIN { x = 1 }");
}

fn check_begin(options: &[&str], cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        ucmd()
            .args(options)
            .arg(format!("BEGIN {{ {body} }}"))
            .succeeds()
            .stdout_only(format!("{expected}\n"));
    }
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

#[test]
fn match_sets_rstart_and_rlength() {
    check_begin(
        &[],
        &[
            (r#"print match("foobar", "o+"), RSTART, RLENGTH"#, "2 2 2"),
            (r#"print match("foobar", /o+/), RSTART, RLENGTH"#, "2 2 2"),
            (r#"print match("foobar", /z/), RSTART, RLENGTH"#, "0 0 -1"),
            (r#"print match("foobar", ""), RSTART, RLENGTH"#, "1 1 0"),
            (r#"print match("", ""), RSTART, RLENGTH"#, "1 1 0"),
            (r#"print match("", "a"), RSTART, RLENGTH"#, "0 0 -1"),
            (r#"print match("abc", /$/), RSTART, RLENGTH"#, "4 4 0"),
            (r#"print match("abc", /x*$/), RSTART, RLENGTH"#, "4 4 0"),
            (
                r#"print match("xabcab", /ab|abc/), RSTART, RLENGTH"#,
                "2 2 3",
            ),
            (
                r#"print match("a\nb", /^b/), match("a\nb", /a$/), match("a\nb", /a.b/)"#,
                "0 0 1",
            ),
            (r#"print match("a\0b", "\0"), RSTART, RLENGTH"#, "2 2 1"),
            (
                r#"match("a", "a"); print typeof(RSTART), typeof(RLENGTH), typeof(match("a", "a"))"#,
                "number number number",
            ),
        ],
    );
}

#[test]
fn match_takes_the_value_of_its_arguments() {
    check_begin(
        &[],
        &[
            (r"print match(12345, 34), RSTART, RLENGTH", "3 3 2"),
            (r"x = 1e6; print match(x, /0+/), RLENGTH", "2 6"),
            (r#"print match("abc", u), RSTART, RLENGTH"#, "1 1 0"),
            (r"print match(u, /^$/), RSTART, RLENGTH", "1 1 0"),
            (r#"x = "aab"; print match(x, x = "b"), RSTART"#, "3 3"),
            (r#"r = "b"; print match("abb", r r), RLENGTH"#, "2 2"),
            (r#"NF = 3; print match(NF, 3), match("abc", NF)"#, "1 0"),
            (r#"r = @/o+/; print match("foo", r), RLENGTH"#, "2 2"),
            (r#"print match("foo", @/o/)"#, "2"),
            (r#"print match("a.b", "\\."), match("a.b", /\./)"#, "2 2"),
            (
                r#"print match("ab\\cd", /\\/), match("ab\\cd", "\\\\")"#,
                "3 3",
            ),
            (r#"print match("a/b", /\//), match("a/b", "/")"#, "2 2"),
        ],
    );
}

#[test]
fn match_regex_literal_is_only_the_pattern_on_its_own() {
    for (program, expected) in [
        ("{ print match(\"abar\", /bar/) }", "2\n"),
        ("{ print match(\"a1\", (/bar/)) }", "2\n"),
        ("{ print match(\"a1\", 1 ? /bar/ : 0) }", "2\n"),
        ("{ print match(\"a0\", !/bar/) }", "2\n"),
    ] {
        ucmd()
            .arg(program)
            .pipe_in("foo bar\n")
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn match_side_effects_follow_evaluation_order() {
    check_begin(
        &[],
        &[
            (
                r#"RSTART = match("xxab", "ab"); print RSTART, RLENGTH"#,
                "3 2",
            ),
            (r#"print match("ab", "b") RSTART"#, "22"),
            (
                r#"RSTART = 7; print RSTART match("ab", "a"); print RSTART, match("ab", "b"), RSTART"#,
                "71\n1 2 2",
            ),
            (
                r#"RLENGTH = 5; print RLENGTH - match("zz", "b"), RLENGTH"#,
                "5 -1",
            ),
            (
                r#"while (match(s = s "x", /^x{1,3}$/)) n++; print n, RSTART, RLENGTH"#,
                "3 0 -1",
            ),
        ],
    );
}

#[test]
fn match_works_with_the_record_and_substr() {
    for (program, expected) in [
        (
            "match($0, /b.r/) { print substr($0, RSTART, RLENGTH) }",
            "bar\n",
        ),
        ("{ $3 = \"abc\"; print match($0, $3), RSTART }", "9 9\n"),
        ("END { print match($0, \"bar\"), RLENGTH }", "5 3\n"),
    ] {
        ucmd()
            .arg(program)
            .pipe_in("foo bar 10\n")
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn invalid_match_calls_fail() {
    let array_as_scalar = "Attempted to use an array as a scalar value!";
    for (body, stderr) in [
        (
            r#"match("abc", "b", a)"#,
            "accepts up to 2 arguments, but 3 were provided",
        ),
        (r#"a[1]; match(a, "b")"#, array_as_scalar),
        (r#"a[1]; match("b", a)"#, array_as_scalar),
        (r#"a[1][1]; match(a[1], "b")"#, array_as_scalar),
        (r#"a[1][1]; match("b", a[1])"#, array_as_scalar),
        (r#"match("b", "(")"#, "unbalanced ("),
        (r#"match("b", "[")"#, "unbalanced ["),
    ] {
        ucmd()
            .arg(format!("BEGIN {{ {body}; print \"not reached\" }}"))
            .env("UUTILS_DIAG", "always")
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains(stderr)
            .stderr_does_not_contain("panicked");
    }
}

#[test]
fn match_honors_ignorecase() {
    check_begin(
        &[],
        &[
            (
                r#"IGNORECASE = 1; print match("fOO", /oo/), match("fOO", "oo"), RLENGTH"#,
                "2 2 2",
            ),
            (
                r#"for (i = 0; i < 4; i++) { IGNORECASE = i % 2; printf "%d", match("xA", "a") } print """#,
                "0202",
            ),
        ],
    );
}

#[cfg(unix)]
#[test]
fn process_locale_is_initialized_from_environment() {
    // A UTF-8 locale makes regex matching code-point aware.
    ucmd()
        .env("LC_ALL", "C.UTF-8")
        .arg(r#"BEGIN { exit !("é" ~ /^.$/) }"#)
        .succeeds();
    // The C locale keeps byte-level matching, where "é" is two bytes.
    ucmd()
        .env("LC_ALL", "C")
        .arg(r#"BEGIN { exit !("é" ~ /^..$/) }"#)
        .succeeds();
    ucmd()
        .env("LC_ALL", "C")
        .arg(r#"BEGIN { exit !("é" !~ /^.$/) }"#)
        .succeeds();
}

#[test]
fn sub_and_gsub_replace_matches() {
    check_begin(
        &[],
        &[
            (r#"s = "aaa"; print sub(/a/, "b", s), s"#, "1 baa"),
            (
                r#"s = "banana"; print gsub(/an/, "<&>", s), s"#,
                "2 b<an><an>a",
            ),
            (r#"s = "abc"; print gsub(/z/, "y", s), s"#, "0 abc"),
            (r#"s = "aaa"; print gsub(/^a/, "-", s), s"#, "1 -aa"),
            (r#"s = "a.a"; print gsub("\\.", "b", s), s"#, "1 aba"),
            (r#"s = "a.a"; r = @/a/; print gsub(r, "", s), s"#, "2 ."),
            (r#"s = "a1a"; print gsub(1, 2.5, s), s"#, "1 a2.5a"),
            (r#"s = "a\0b\0"; print gsub(/\0/, "-", s), s"#, "2 a-b-"),
            (r#"s = "aaa"; print gsub((/a/), "b", s), s"#, "0 aaa"),
            (r#"s = "aba"; print gsub(/a/, /b/, s), s"#, "2 0b0"),
        ],
    );
}

#[test]
fn gsub_replaces_empty_matches() {
    check_begin(
        &[],
        &[
            (r#"s = "abc"; print gsub(/x*/, "-", s), s"#, "4 -a-b-c-"),
            (r#"s = "xabxxc"; print gsub(/x*/, "-", s), s"#, "4 -a-b-c-"),
            (r#"s = "abc"; print gsub(/b*/, "X", s), s"#, "3 XaXcX"),
            (r#"s = ""; print gsub(/x*/, "-", s), s"#, "1 -"),
            (r#"s = "abc"; print gsub(//, "-", s), s"#, "4 -a-b-c-"),
            (r#"s = "abc"; print gsub(/$/, "-", s), s"#, "1 abc-"),
            (r#"s = "abab"; print gsub(/b|$/, "-", s), s"#, "2 a-a-"),
            (
                r#"s = "hello world"; print gsub(/\</, "-", s), s"#,
                "2 -hello -world",
            ),
            (
                r#"s = "hello world"; print gsub(/\B/, "-", s), s"#,
                "8 h-e-l-l-o w-o-r-l-d",
            ),
            // BUG(gawk): it misses the match at the end, which gensub(/b|\B/, "-", 3, s) finds.
            (r#"s = "b  "; print gsub(/b|\B/, "-", s), s"#, "3 - - -"),
        ],
    );
}

#[test]
fn sub_replacement_backslashes() {
    for (repl, default, posix) in [
        (r"&&", "aXXb", "aXXb"),
        (r"\&", "a&b", "a&b"),
        (r"\\&", r"a\Xb", r"a\Xb"),
        (r"\\\&", r"a\&b", r"a\&b"),
        (r"\\\\&", r"a\\Xb", r"a\\Xb"),
        (r"\q", r"a\qb", r"a\qb"),
        (r"\\q", r"a\\qb", r"a\qb"),
        (r"\1", r"a\1b", r"a\1b"),
        (r"x\", r"ax\b", r"ax\b"),
        (r"\\", r"a\\b", r"a\b"),
        (r"\\\", r"a\\\b", r"a\\b"),
        (r"\\\\", r"a\\b", r"a\\b"),
        (r"\\\\\q", r"a\\\qb", r"a\\\qb"),
        (r"\\\\\\\", r"a\\\\\b", r"a\\\\b"),
        (r"\\\\\\\\&&", r"a\\\\XXb", r"a\\\\XXb"),
        (r"\\\\1\\\\&", r"a\\1\\Xb", r"a\\1\\Xb"),
    ] {
        let literal = repl.replace('\\', r"\\");
        let body = format!(r#"s = "aXb"; sub(/X/, "{literal}", s); print s"#);
        check_begin(&[], &[(&body, default)]);
        check_begin(&["--posix"], &[(&body, posix)]);
    }
}

#[test]
fn sub_and_gsub_store_into_their_target() {
    check_begin(
        &[],
        &[
            (r#"$0 = "a b c"; print gsub(/ /, ":"), $0, NF"#, "2 a:b:c 1"),
            (
                r#"$0 = "a b c"; print sub(/b/, "x y", $0), $3, NF"#,
                "1 y 4",
            ),
            (r#"$0 = "a"; r = "b"; print sub(/a/, r), $0, r"#, "1 b b"),
            (r#"$0 = "a b"; print sub(/a/, $2), $0"#, "1 b b"),
            (
                r#"OFS = "-"; $0 = "a b c"; print gsub(/z/, "", $2), $0; print gsub(/b/, "b", $2), $0"#,
                "0-a b c\n1-a-b-c",
            ),
            (
                r#"$0 = "a b c"; print sub(/b/, "", $2), $0, NF"#,
                "1 a  c 3",
            ),
            (r#"$0 = "a b c"; print sub(/3/, "1", NF), $0"#, "1 a"),
            (r#"print sub(/^/, "q"), $0, NF"#, "1 q 1"),
            (
                r#"OFS = "-"; $0 = "a b c"; $2 = "x"; OFS = ":"; print gsub(/-/, "+"), $0 "," NF"#,
                "2:a+x+c,1",
            ),
            (
                r#"$0 = "a b c"; NF = 2; print gsub(/$/, "!", $0), $0, $2"#,
                "1 a b! b!",
            ),
            (
                r#"$0 = "a b"; $1 = "b"; i = 0; print gsub(/b/, "c", $i), $0"#,
                "2 c c",
            ),
            (
                r#"a["k"] = "xx"; print gsub(/x/, "y", a["k"]), a["k"]"#,
                "2 yy",
            ),
            (
                r#"a[1][2] = "x"; sub(/x/, "y", a[1][2]); print a[1][2]"#,
                "y",
            ),
            (r#"print sub(/z/, "", a[1]), length(a)"#, "0 1"),
            (
                r#"i = 1; a[1] = a[2] = "x"; sub(/x/, i++, a[i]); print a[1], a[2]"#,
                "x 1",
            ),
            (r#"s = "a"; print sub(/a/, s = "b", s), s"#, "0 b"),
            (r#"s = "a"; print sub(s, "&&", s), s"#, "1 aa"),
            (r#"s = "a"; s = sub(/a/, "b", s); print s"#, "1"),
            (r#"print sub(/a/, "b", "abc")"#, "1"),
        ],
    );
    ucmd()
        .arg(
            r#"function f(p) { sub(/a/, "b", p); return p }
               function g(p) { p = "aa"; p = gsub(/a/, "b", p); return p }
               BEGIN { x = "a"; print f(x), x, g() }"#,
        )
        .succeeds()
        .stdout_only("b a 2\n");
    ucmd()
        .arg("{ n += gsub(/o/, \"0\") } 1; END { print n }")
        .pipe_in("foo\nbar\nboo o\n")
        .succeeds()
        .stdout_only("f00\nbar\nb00 0\n5\n");
    ucmd()
        .arg(r#"{ sub(/1/, "2"); print typeof($0), ($0 < 9) }"#)
        .pipe_in("10\n")
        .succeeds()
        .stdout_only("string 1\n");
}

#[test]
fn sub_and_gsub_create_a_missing_target() {
    for fun in ["sub", "gsub"] {
        for (target, rest, expected) in [
            ("$5", r#"print NF, "[" $0 "]""#, "5 [a b]"),
            ("$5", r#"$1 = $1; print NF, "[" $0 "]""#, "5 [a b   ]"),
            ("$(NF + 2)", "print NF", "4"),
            ("$2", "print NF", "2"),
            ("$5", "$0 = $0; print NF", "2"),
            ("x[3]", "print length(x), (3 in x), NF", "1 1 2"),
        ] {
            ucmd()
                .arg(format!(r#"{{ {fun}(/z/, "", {target}); {rest} }}"#))
                .pipe_in("a b\n")
                .succeeds()
                .stdout_only(format!("{expected}\n"));
        }
    }
}

#[test]
fn sub_only_changes_the_type_of_a_target_it_modifies() {
    check_begin(
        &[],
        &[
            ("x = 5; sub(/z/, \"\", x); print typeof(x)", "number"),
            ("x = 5; sub(/5/, 6, x); print typeof(x), x + 1", "string 7"),
            ("sub(/z/, \"\", x); print typeof(x)", "unassigned"),
            ("sub(/^/, \"\", x); print typeof(x)", "string"),
            (
                "x = @/ab/; sub(/a/, \"q\", x); print typeof(x), x",
                "regexp qb",
            ),
            (
                "x = @/ab/; sub(/z/, \"(\", x); print typeof(x), x",
                "regexp ab",
            ),
        ],
    );
}

#[test]
fn sub_and_gsub_honor_ignorecase() {
    check_begin(
        &[],
        &[
            (
                r#"IGNORECASE = 1; s = "aAa"; print gsub(/a/, "b", s), s"#,
                "3 bbb",
            ),
            (
                r#"IGNORECASE = 1; s = "aAa"; print gsub("A", "b", s), s"#,
                "3 bbb",
            ),
        ],
    );
}

#[test]
fn sub_and_gsub_only_take_a_place_or_a_literal_as_target() {
    for fun in ["sub", "gsub"] {
        for target in [
            "x y",
            "(x)",
            "($1)",
            "((x[1]))",
            "x++",
            "--x",
            // BUG(gawk): it aborts on these two when they run.
            "$1++",
            "$NF--",
            "$1 == \"a\"",
            "x = 1",
            "-x",
            "x ? y : z",
            "length(x)",
            "/a/",
            "@/a/",
            "(\"a\")",
        ] {
            ucmd()
                .arg(format!(
                    r#"BEGIN {{ print "ran"; {fun}(/a/, "b", {target}) }}"#
                ))
                .env("UUTILS_DIAG", "always")
                .fails_with_code(1)
                .no_stdout()
                .stderr_contains(format!("Invalid arguments for `{fun}` call"))
                .stderr_contains("Third parameter is not a changeable object");
        }
        for (target, expected) in [("\"a\"", "1\n"), ("5", "0\n"), ("1.5", "0\n")] {
            ucmd()
                .arg(format!(r#"BEGIN {{ print {fun}(/a/, "b", {target}) }}"#))
                .succeeds()
                .stdout_only(expected);
        }
    }
}

#[test]
fn getline_creates_its_target_field_even_without_a_record() {
    for (program, expected) in [
        (
            "{ r = getline $5 < \"/dev/null\"; print r, NF, $0 }",
            "0 5 a b\n",
        ),
        (
            "{ r = getline $5 < \"/no/such/file\"; print r, NF, $0 }",
            "-1 5 a b\n",
        ),
        (
            "{ r = \"exit\" | getline $5; print r, NF, $0 }",
            "0 5 a b\n",
        ),
        ("END { r = getline $5; print r, NF, $0 }", "0 5 a b\n"),
        // Rebuilding $0 shows the new fields.
        (
            "{ getline $4 < \"/dev/null\"; OFS = \"-\"; $1 = $1; print }",
            "a-b--\n",
        ),
        // Existing fields and $0 itself add nothing.
        (
            "{ r = getline $1 < \"/dev/null\"; print r, NF, $0 }",
            "0 2 a b\n",
        ),
        (
            "{ r = getline $0 < \"/dev/null\"; print r, NF, $0 }",
            "0 2 a b\n",
        ),
    ] {
        ucmd()
            .arg(program)
            .pipe_in("a b\n")
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn getline_into_a_negative_field_is_fatal_even_without_a_record() {
    ucmd()
        .arg("{ getline $(-1) < \"/dev/null\"; print }")
        .pipe_in("a b\n")
        .fails_with_code(2)
        .stderr_contains("Attempted to access negative field `-1`!")
        .no_stdout();
}

#[test]
fn invalid_sub_calls_fail() {
    let array_as_scalar = "Attempted to use an array as a scalar value!";
    for (body, stderr) in [
        (r#"sub("(", "b")"#, "unbalanced ("),
        (r#"a[1]; sub(/a/, "b", a)"#, array_as_scalar),
        (r#"a[1][1]; sub(a[1], "b")"#, array_as_scalar),
        ("a[1][1]; gsub(/a/, a[1])", array_as_scalar),
        (r#"a[1][1]; sub(a[1], "b", x)"#, array_as_scalar),
        ("a[1][1]; gsub(/a/, a[1], x)", array_as_scalar),
        (r#"a[1][1]; sub(/a/, "b", a[1])"#, array_as_scalar),
        (r#"x = @/a/; gsub(/a/, "(", x)"#, "unbalanced ("),
        (r#"x[1] = @/a/; sub(/a/, "[", x[1])"#, "unbalanced ["),
    ] {
        ucmd()
            .arg(format!("BEGIN {{ {body} }}"))
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains(stderr);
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

fn getline_ucmd(program: &str, operands: &[&str]) -> uutests::util::UCommand {
    let ts = uutests::util::TestScenario::new("awk");
    for (name, contents) in [
        ("a", "a1 x\na2 y\na3 z\n"),
        ("b", "b1 p\nb2 q\n"),
        ("two", "2\n"),
        ("empty", ""),
        ("nonl", "no newline"),
        ("newlines", "\n\n\n"),
    ] {
        ts.fixtures.write(name, contents);
    }
    let mut cmd = ts.cmd(crate::TESTS_BINARY);
    cmd.arg(program).args(operands);
    cmd
}

/// Added to a program to run it with the concurrent driver.
const CONCURRENT: &str = "\nfunction idle() {} BEGIN { @concurrent idle() }";

fn check_getline(program: &str, operands: &[&str], expected: &str) {
    for suffix in ["", CONCURRENT] {
        getline_ucmd(&format!("{program}{suffix}"), operands)
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn getline_from_file_sets_the_record() {
    check_getline(
        r#"BEGIN { while ((r = getline < "a") > 0) print r, NR, FNR, NF, $2, RT; print r, $0; print getline < "a" }"#,
        &[],
        "1 0 0 2 x \n\n1 0 0 2 y \n\n1 0 0 2 z \n\n0 a3 z\n0\n",
    );
}

#[test]
fn getline_var_from_file_leaves_the_record_alone() {
    check_getline(
        r#"BEGIN { $0 = "q w e"; while ((getline l < "a") > 0) print NR, NF, $0, l; print l }"#,
        &[],
        "0 3 q w e a1 x\n0 3 q w e a2 y\n0 3 q w e a3 z\na3 z\n",
    );
    check_getline(
        r"NR == 2 { while ((getline l < FILENAME) > 0) n++; print n, NR, FNR, $0 }",
        &["a"],
        "3 2 2 a2 y\n",
    );
}

#[test]
fn getline_from_unreadable_file_returns_minus_one() {
    check_getline(
        r#"BEGIN { l = "k"; $0 = "z"; print getline l < "nofile"; print getline < "nofile"; print l, $0 }"#,
        &[],
        "-1\n-1\nk z\n",
    );
    check_getline(
        r#"BEGIN { print getline l < "."; print getline l < "." }"#,
        &[],
        "-1\n-1\n",
    );
}

#[test]
fn getline_from_empty_file_name_is_fatal() {
    for name in [r#""""#, "unset"] {
        getline_ucmd(&format!("BEGIN {{ print getline l < {name} }}"), &[])
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains("invalid input parameter");
    }
}

#[test]
fn getline_targets_any_place() {
    check_getline(
        r#"BEGIN { $0 = "p q r"; print getline $2 < "b"; print; print getline $5 < "b"; print $0 "|" NF }"#,
        &[],
        "1\np b1 p r\n1\np b1 p r  b2 q|5\n",
    );
    check_getline(
        r#"BEGIN { $0 = "p q r"; getline NF < "two"; print $0 "|" NF }"#,
        &[],
        "p q|2\n",
    );
    check_getline(r#"BEGIN { getline RT < "a"; print RT }"#, &[], "a1 x\n");
    check_getline(
        r#"function f(v) { getline v < "a"; return v } BEGIN { print f() }"#,
        &[],
        "a1 x\n",
    );
    getline_ucmd(r#"BEGIN { x[1]; getline x < "a" }"#, &[])
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("scalar");
}

#[test]
fn getline_steps_a_field_target() {
    for (call, record, expected) in [
        (r#"getline $1++ < "two""#, "a b", "1 1 b 1\n"),
        (r#"getline $1-- < "two""#, "a b", "1 -1 b 1\n"),
        (r#"getline $(i++)++ < "empty""#, "7 b", "0 8 b 2\n"),
        (r#"getline $i-- < "nofile""#, "7 b", "-1 6 b 1\n"),
        // BUG(gawk): it aborts on this one.
        (r#"getline $1++ < "two""#, "7 b", "1 8 b 1\n"),
    ] {
        check_getline(
            &format!(r#"BEGIN {{ i = 1; $0 = "{record}"; r = {call}; print r, $0, i }}"#),
            &[],
            expected,
        );
    }
}

#[test]
fn getline_evaluates_the_place_even_at_end_of_file() {
    check_getline(
        r#"BEGIN { while ((getline a[++c] < "a") > 0) {} print c }"#,
        &[],
        "4\n",
    );
}

#[test]
fn getline_creates_the_element_even_without_a_record() {
    for (program, expected) in [
        (
            r#"BEGIN { while ((getline a[n++] < "a") > 0) {} print n, length(a) }"#,
            "4 4\n",
        ),
        (
            r#"BEGIN { print getline a["k"] < "nosuch", length(a) }"#,
            "-1 1\n",
        ),
        (
            r#"BEGIN { print getline a["x"]["y"] < "empty", length(a["x"]) }"#,
            "0 1\n",
        ),
        (
            r#"BEGIN { a["k"] = 5; getline a["k"] < "empty"; print a["k"] }"#,
            "5\n",
        ),
    ] {
        check_getline(program, &[], expected);
    }
}

#[test]
fn getline_evaluates_the_file_before_the_place() {
    check_getline(
        r#"function f(s) { printf "%s ", s; return s == "F" ? "a" : 1 }
           BEGIN { getline z[f("P")] < f("F"); print z[1] }"#,
        &[],
        "F P a1 x\n",
    );
    check_getline(
        r#"BEGIN { f = "a"; getline z[f = "b"] < f; print z["b"] }"#,
        &[],
        "a1 x\n",
    );
}

#[test]
fn getline_result_may_overwrite_a_local_used_by_the_place() {
    check_getline(
        r#"function f(  r, z) {
             r = 1; r = (getline z[r] < "a"); print r, z[1]
             r = 1; r = (getline z[r = 7] < "a"); print r, z[7]
             r = (getline r < "a"); print r
           }
           BEGIN { f() }"#,
        &[],
        "1 a1 x\n1 a2 y\n1\n",
    );
}

#[test]
fn getline_var_is_a_numeric_string() {
    check_getline(
        r#"BEGIN { getline x < "two"; print x < 10, typeof(x); getline x < "a"; print typeof(x) }"#,
        &[],
        "1 strnum\nstring\n",
    );
}

#[test]
fn getline_follows_rs_changes_mid_file() {
    check_getline(
        r#"BEGIN { getline x < "a"; RS = " "; getline y < "a"; print x "|" y "|" RT "|"
                   RS = "[0-9]"; getline y < "a"; print y "|" RT "|"
                   RS = ""; getline y < "a"; print y "|" RT "|" }"#,
        &[],
        "a1 x|a2| |\ny\na|3|\n z|\n|\n",
    );
}

#[test]
fn getline_updates_rt_only_with_a_record() {
    check_getline(
        r#"BEGIN { getline x < "nonl"; print x "[" RT "]"; getline x < "a"
                   print getline y < "empty", "[" RT "]"; print getline y < "nofile", "[" RT "]"
                   RS = ""; print getline y < "newlines", "[" RT "]" }"#,
        &[],
        "no newline[]\n0 [\n]\n-1 [\n]\n0 []\n",
    );
}

#[test]
fn getline_reads_each_stream_independently() {
    check_getline(
        r#"BEGIN { while ((getline x < "a") > 0 && (getline y < "b") > 0) print x, y; print x, y }"#,
        &[],
        "a1 x b1 p\na2 y b2 q\na3 z b2 q\n",
    );
    check_getline(
        r#"function f(n,  x) { if (n) { getline x < "a"; f(n - 1); print x } } BEGIN { f(3) }"#,
        &[],
        "a3 z\na2 y\na1 x\n",
    );
}

#[test]
fn getline_reads_records_longer_than_one_read() {
    let ts = uutests::util::TestScenario::new("awk");
    let long = "x".repeat(300_000);
    ts.fixtures
        .write("long", &format!("{long}\nshort\n{long}y"));
    ts.cmd(crate::TESTS_BINARY)
        .arg(r#"BEGIN { while ((getline x < "long") > 0) print length(x), length(RT) }"#)
        .succeeds()
        .stdout_only("300000 1\n5 1\n300001 0\n");
}

#[test]
fn getline_reads_standard_input_by_name() {
    for name in ["-", "/dev/stdin", "/dev/fd/0"] {
        getline_ucmd(
            &format!(r#"BEGIN {{ while ((getline l < "{name}") > 0) print "<" l ">" }}"#),
            &[],
        )
        .pipe_in("s1\ns2\n")
        .succeeds()
        .stdout_only("<s1>\n<s2>\n");
    }
}

#[test]
#[cfg(unix)]
fn getline_reads_inherited_file_descriptors() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("a", "a1 x\n");
    let script = format!(
        r#"{} 'BEGIN {{ print getline l < "/dev/fd/3", l; print getline l < "/dev/fd/99" }}' 3< a"#,
        crate::TESTS_BINARY
    );
    ts.cmd_shell(script).succeeds().stdout_only("1 a1 x\n-1\n");
}

#[test]
fn getline_file_binds_tighter_than_concatenation() {
    for (program, expected) in [
        (r#"BEGIN { print getline < "two" "x"; print }"#, "1x\n2\n"),
        (
            r#"BEGIN { f = "two"; print getline l < f 1; print l }"#,
            "11\n2\n",
        ),
        (
            r#"BEGIN { f[1] = "two"; print getline < f[1] "x"; print }"#,
            "1x\n2\n",
        ),
        (
            r#"BEGIN { print getline < "two" ++x, x; print }"#,
            "11 1\n2\n",
        ),
        (r#"BEGIN { print getline < ("t" "wo"); print }"#, "1\n2\n"),
        (
            "BEGIN { print getline < 1 + 2; print getline < 2 ^ 2 }",
            "-1\n-1\n",
        ),
        (
            r#"BEGIN { while (getline l < "b" > 0) print l }"#,
            "b1 p\nb2 q\n",
        ),
    ] {
        check_getline(program, &[], expected);
    }
}

#[test]
fn sandbox_forbids_redirected_getline() {
    for getline in [
        r#"getline x < "a""#,
        r#"getline x < "-""#,
        r#""echo run >&2" | getline x"#,
        r#""echo run >&2" |& getline x"#,
    ] {
        let program = format!(r#"BEGIN {{ print "before"; {getline}; print "after" }}"#);
        getline_ucmd("--sandbox", &[&program])
            .fails_with_code(2)
            .stdout_is("before\n")
            .stderr_does_not_contain("run\n")
            .stderr_contains("permission denied");
    }
}

#[test]
fn concurrent_tasks_share_a_getline_stream() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("lines", &"1\n".repeat(20_000));
    ts.cmd(crate::TESTS_BINARY)
        .arg(
            r#"function sum(  l, s) { while ((getline l < "lines") > 0) s += l; return s }
               BEGIN { a = @concurrent sum(); b = @concurrent sum(); print sum() + join(a) + join(b) }"#,
        )
        .timeout(std::time::Duration::from_secs(10))
        .succeeds()
        .stdout_only("20000\n");
}

#[test]
#[cfg(unix)]
fn getline_may_read_more_files_than_can_be_open() {
    let ts = uutests::util::TestScenario::new("awk");
    for i in 0..100 {
        ts.fixtures.write(format!("f{i}"), "x\n");
    }
    for suffix in ["", CONCURRENT] {
        let program = format!(
            r#"BEGIN {{ for (i = 0; i < 100; i++) while ((getline l < ("f" i)) > 0) n++; print n }}{suffix}"#
        );
        ts.cmd("/bin/sh")
            .args(&["-c", r#"ulimit -n 40; exec "$0" "$1""#])
            .args(&[crate::TESTS_BINARY, &program])
            .succeeds()
            .stdout_only("100\n");
    }
}

#[test]
fn getline_into_an_element_after_an_array_was_passed() {
    check_getline(
        r#"function f(x, y, z) {} BEGIN { a[1]; f(0, 0, a); getline b["k"] < "a"; print b["k"] }"#,
        &[],
        "a1 x\n",
    );
    check_getline(
        r#"BEGIN { a[1][1]; print 1, 2, length(a[1]); getline $2 < "a"; print }"#,
        &[],
        "1 2 1\n a1 x\n",
    );
}

#[test]
#[cfg(unix)]
fn beginfile_may_skip_standard_input_before_a_file() {
    check_getline(
        r#"BEGINFILE { if (FILENAME == "-") nextfile } { print $1 }"#,
        &["-", "a"],
        "a1\na2\na3\n",
    );
}

#[test]
#[cfg(unix)]
fn getline_from_a_pipe_does_not_block_other_tasks() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.mkfifo("fifo");
    ts.cmd(crate::TESTS_BINARY)
        .arg(
            r#"function reader(  l) { while ((getline l < "fifo") > 0) print "got " l }
               BEGIN { @concurrent reader(); print "main"; exit }"#,
        )
        .timeout(std::time::Duration::from_secs(10))
        .succeeds()
        .stdout_only("main\n");
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_from_command_leaves_nr_alone() {
    check_getline(
        r#"BEGIN { while (("cat a" | getline) > 0) print NR, FNR, NF, $1; print NR, $0 }"#,
        &[],
        "0 0 2 a1\n0 0 2 a2\n0 0 2 a3\n0 a3 z\n",
    );
    check_getline(
        r#"{ "cat b" | getline x; print NR, FNR, x, $0 }"#,
        &["a"],
        "1 1 b1 p a1 x\n2 2 b2 q a2 y\n3 3 b2 q a3 z\n",
    );
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_from_command_runs_it_in_a_shell() {
    check_getline(
        r#"BEGIN { "echo \"a  b\" $((1 + 2))" | getline x; print x; "echo " "10" | getline y; print (y > 9) }"#,
        &[],
        "a  b 3\n1\n",
    );
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_ignores_the_status_of_the_command() {
    check_getline(
        r#"BEGIN { cmd = "echo hi; exit 3"; r = (cmd | getline x); print r, x; r = (cmd | getline x); print r, x }"#,
        &[],
        "1 hi\n0 hi\n",
    );
    check_getline(
        r#"BEGIN { r = ("kill -9 $$" | getline); print r }"#,
        &[],
        "0\n",
    );
}

#[test]
fn getline_from_empty_command_is_fatal() {
    for op in ["|", "|&"] {
        getline_ucmd(
            &format!(r#"BEGIN {{ r = ("" {op} getline); print r }}"#),
            &[],
        )
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("invalid input parameter");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_from_command_shares_standard_input() {
    getline_ucmd(r#"BEGIN { "cat" | getline x; print x }"#, &[])
        .pipe_in("in\n")
        .succeeds()
        .stdout_only("in\n");
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_from_coprocess_reads_its_output() {
    check_getline(
        r#"BEGIN { while ((r = "cat a" |& getline) > 0) print r, NR, NF, $1; print r, $0; "echo v" |& getline x; print x }"#,
        &[],
        "1 0 2 a1\n1 0 2 a2\n1 0 2 a3\n0 a3 z\nv\n",
    );
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_keeps_a_coprocess_input_open_until_exit() {
    for suffix in ["", CONCURRENT] {
        let program = format!(r#"BEGIN {{ "echo q; cat" |& getline x; print x }}{suffix}"#);
        getline_ucmd(&program, &[])
            .pipe_in("not for the coprocess\n")
            .ignore_stdin_write_error()
            .succeeds()
            .stdout_only("q\n");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_streams_of_different_kinds_may_share_a_name() {
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.write("echo cmd", "file\n");
    ts.cmd(crate::TESTS_BINARY)
        .arg(r#"BEGIN { c = "echo cmd"; getline x < c; c | getline y; c |& getline z; print x, y, z }"#)
        .succeeds()
        .stdout_only("file cmd cmd\n");
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn getline_closes_the_pipe_of_an_unfinished_command_at_exit() {
    for (op, suffix) in [("|", ""), ("|&", ""), ("|", CONCURRENT), ("|&", CONCURRENT)] {
        let program = format!(r#"BEGIN {{ "yes; echo $? >&2" {op} getline x; print x }}{suffix}"#);
        getline_ucmd(&program, &[])
            .succeeds()
            .stdout_is("y\n")
            .stderr_is("141\n");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn commands_are_waited_for_at_exit() {
    for suffix in ["", CONCURRENT] {
        let program = format!(
            r#"BEGIN {{ "echo x; exec >&-; sleep 0.3; echo late >&2" | getline x; print x }}
               BEGIN {{ exit 4 }}{suffix}"#
        );
        getline_ucmd(&program, &[])
            .fails_with_code(4)
            .stdout_is("x\n")
            .stderr_is("late\n");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn output_is_flushed_after_the_commands_end() {
    for suffix in ["", CONCURRENT] {
        let program = format!(
            r#"BEGIN {{ "echo x; exec >&-; sleep 0.3; echo late >&2" | getline x; print x }}{suffix}"#
        );
        getline_ucmd(&program, &[])
            .stderr_to_stdout()
            .succeeds()
            .stdout_is("late\nx\n");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn finished_commands_do_not_stay_as_zombies() {
    for suffix in ["", CONCURRENT] {
        let program = format!(
            r#"BEGIN {{ for (i = 0; i < 50; i++) {{ c = "echo " i; while ((c | getline x) > 0); }}
                       "sleep 0.3; ps -A -o stat= -o ppid= | grep Z | grep -cw $PPID" | getline n
                       print (n < 10) }}{suffix}"#
        );
        getline_ucmd(&program, &[]).succeeds().stdout_only("1\n");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn commands_are_not_waited_for_after_a_fatal_error() {
    for suffix in ["", CONCURRENT] {
        let program = format!(
            r#"BEGIN {{ x[1]; "echo x; exec >&- 2>&-; exec sleep 20" | getline y; print y; print x }}{suffix}"#
        );
        getline_ucmd(&program, &[])
            .timeout(std::time::Duration::from_secs(10))
            .fails_with_code(2)
            .stdout_is("x\n")
            .stderr_contains("scalar");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_reads_large_output_from_commands() {
    for op in ["|", "|&"] {
        let program = format!(
            r#"BEGIN {{ c = "yes 0123456789 | head -n 200000"
                        while ((c {op} getline l) > 0) n += length(l) + 1; print n }}"#
        );
        check_getline(&program, &[], "2200000\n");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn output_shows_up_on_a_terminal_before_a_command_runs() {
    let ts = uutests::util::TestScenario::new("awk");
    for suffix in ["", CONCURRENT] {
        let program = format!(r#"BEGIN {{ printf "A "; "echo B >&2" | getline }}{suffix}"#);
        let run = |terminal| {
            ts.cmd_shell(format!("{} '{program}' 2>&1", crate::TESTS_BINARY))
                .terminal_simulation(terminal)
                .succeeds()
                .stdout_move_str()
        };
        assert_eq!(run(true), "A B\r\n");
        assert_eq!(run(false), "B\nA ");
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
fn getline_target_after_a_command_is_only_the_variable() {
    for (program, expected) in [
        (
            r#"BEGIN { r = "echo a" | getline x "b"; print r, x }"#,
            "1b a\n",
        ),
        (
            r#"BEGIN { r = "echo a" | getline x + 1; print r, x }"#,
            "2 a\n",
        ),
        (
            r#"BEGIN { r = "echo a" | getline n[1] n[2]; print r, n[1] }"#,
            "1 a\n",
        ),
        (
            r#"BEGIN { r = "echo a" |& getline x + 1; print r, x }"#,
            "2 a\n",
        ),
    ] {
        check_getline(program, &[], expected);
    }
}

#[uutests::wasi_ignore(NoSubprocessSpawning)]
#[test]
#[cfg(unix)]
fn concurrent_tasks_wait_for_their_own_commands() {
    // Each command waits for the next one, so none may block the others.
    let ts = uutests::util::TestScenario::new("awk");
    ts.fixtures.mkfifo("one");
    ts.fixtures.mkfifo("two");
    ts.cmd(crate::TESTS_BINARY)
        .arg(
            r#"function get(cmd,  l) { cmd | getline l; return l }
               BEGIN {
                   a = @concurrent get("cat one")
                   b = @concurrent get("cat two; echo 1 > one")
                   c = @concurrent get("echo 3; echo 2 > two")
                   print join(a), join(b), join(c)
               }"#,
        )
        .timeout(std::time::Duration::from_secs(10))
        .succeeds()
        .stdout_only("1 2 3\n");
}

#[test]
fn plain_getline_reads_the_next_record() {
    check_getline(
        r"BEGIN { while ((getline) > 0) print NR, FNR, NF, $1, FILENAME; print $0, NR, FNR, NF; print getline }",
        &["a", "b"],
        "1 1 2 a1 a\n2 2 2 a2 a\n3 3 2 a3 a\n4 1 2 b1 b\n5 2 2 b2 b\nb2 q 5 2 2\n0\n",
    );
    check_getline(
        r"{ r = getline; print r, $0, NR } END { r = getline; print r, $0, NR }",
        &["a", "b"],
        "1 a2 y 2\n1 b1 p 4\n0 b2 q 5\n0 b2 q 5\n",
    );
}

#[test]
fn plain_getline_var_leaves_the_record_alone() {
    check_getline(
        r#"BEGIN { $0 = "keep me now"; while ((getline l) > 0) print NR, FNR, NF, $1, l; print l }"#,
        &["a", "b"],
        "1 1 3 keep a1 x\n2 2 3 keep a2 y\n3 3 3 keep a3 z\n4 1 3 keep b1 p\n5 2 3 keep b2 q\nb2 q\n",
    );
    check_getline(
        r#"END { x = "old"; r = (getline x); print r, x, $0, NR }"#,
        &["a"],
        "0 old a3 z 3\n",
    );
    check_getline(
        r"{ r = getline $2; print r, $0, NF, NR }",
        &["a"],
        "1 a1 a2 y 2 2\n0 a3 z 2 3\n",
    );
}

#[test]
fn plain_getline_counts_the_record_before_storing_it() {
    check_getline(
        r"BEGIN { getline NR; print NR; getline; print NR }",
        &["two", "a"],
        "2\n3\n",
    );
    check_getline(
        r"BEGIN { NR = 10; FNR = 20; getline; print NR, FNR; getline x; print NR, FNR }",
        &["a"],
        "11 1\n12 2\n",
    );
}

#[test]
fn plain_getline_shares_its_position_with_the_rules() {
    check_getline(
        r#"BEGIN { getline; print "B", $0 } { print "M", $0, NR, FNR }"#,
        &["a", "b"],
        "B a1 x\nM a2 y 2 2\nM a3 z 3 3\nM b1 p 4 1\nM b2 q 5 2\n",
    );
    getline_ucmd(
        r"BEGIN { getline; print; getline x; print x; r = getline; print r } END { print $0, NR }",
        &[],
    )
    .pipe_in("s1\ns2\n")
    .succeeds()
    .stdout_only("s1\ns2\n0\ns1 2\n");
    check_getline(
        r"NR == 1 { exit } END { r = getline; print r, $0, NR }",
        &["a"],
        "1 a2 y 2\n",
    );
    check_getline(
        r"BEGIN { exit } END { r = getline; print r, $0, FILENAME }",
        &["a"],
        "1 a1 x a\n",
    );
}

#[test]
fn plain_getline_runs_beginfile_and_endfile() {
    check_getline(
        r#"BEGINFILE { print "BF", FILENAME, FNR, NR, "[" $0 "]" }
           ENDFILE { print "EF", FILENAME, FNR, "[" $0 "]" }
           { print "R", $0; r = (getline x); print "got", r, x, "[" $0 "]", FNR, NR, FILENAME }"#,
        &["a", "b"],
        "BF a 0 0 []\nR a1 x\ngot 1 a2 y [a1 x] 2 2 a\nR a3 z\nEF a 3 [a3 z]\nBF b 0 3 []\ngot 1 b1 p [] 1 4 b\nR b2 q\nEF b 2 [b2 q]\ngot 0 b1 p [b2 q] 2 5 b\n",
    );
    check_getline(
        r#"BEGINFILE { if (FILENAME == "b") nextfile } { while ((r = getline) > 0) print r, $0 }"#,
        &["a", "b", "a"],
        "1 a2 y\n1 a3 z\n1 a1 x\n1 a2 y\n1 a3 z\n",
    );
}

#[test]
fn nextfile_skips_the_file_plain_getline_moved_to() {
    check_getline(
        r#"FNR == 3 { getline; print "x", $0, FILENAME; nextfile } { print }"#,
        &["a", "b", "a"],
        "a1 x\na2 y\nx b1 p b\na1 x\na2 y\nx a3 z a\n",
    );
}

#[test]
fn plain_getline_is_fatal_in_beginfile_and_endfile() {
    for program in [
        "function f() { getline } BEGINFILE { f() } { print }",
        "function f() { getline x } ENDFILE { f() } 0",
        "function f() { getline } ENDFILE { f() } { nextfile }",
    ] {
        getline_ucmd(program, &["a"])
            .fails_with_code(2)
            .stderr_does_not_contain("panicked");
    }
    check_getline(
        r#"BEGINFILE { getline < "b"; print } ENDFILE { while ((getline l < FILENAME) > 0) print "again", l } 0"#,
        &["b"],
        "b1 p\nagain b2 q\n",
    );
}

#[test]
fn exit_in_a_file_rule_run_by_plain_getline() {
    for (program, code, expected) in [
        (
            r#"{ while ((getline) > 0) {} print "no" } ENDFILE { exit 4 } END { print "END" }"#,
            4,
            "END\n",
        ),
        (
            r#"BEGIN { exit } END { while ((getline) > 0) print; print "no" } ENDFILE { print "EF"; exit 3 }"#,
            3,
            "a1 x\na2 y\na3 z\nEF\n",
        ),
        (
            r#"BEGIN { exit } END { print "E"; getline; print "no" } BEGINFILE { print "BF"; exit 3 }"#,
            3,
            "E\nBF\n",
        ),
        (
            r#"{ exit 5 } ENDFILE { exit } END { while ((getline) > 0) {} print "no" }"#,
            5,
            "",
        ),
    ] {
        getline_ucmd(program, &["a"])
            .fails_with_code(code)
            .stdout_only(expected);
    }
}

#[test]
fn plain_getline_in_end_resumes_after_an_exit_in_a_file_rule() {
    for (program, expected) in [
        (
            r"{ while ((getline) > 0) {} } ENDFILE { exit 4 } END { getline; print $0, FILENAME }",
            "b1 p b\n",
        ),
        (
            r"BEGINFILE { exit 4 } END { getline; print $0, FILENAME, NR }",
            "a1 x a 1\n",
        ),
        (
            r"{ nextfile } ENDFILE { exit 4 } END { getline; print $0, FILENAME }",
            "b1 p b\n",
        ),
    ] {
        getline_ucmd(program, &["a", "b"])
            .fails_with_code(4)
            .stdout_only(expected);
    }
}

#[test]
fn plain_getline_from_a_missing_file_is_fatal() {
    getline_ucmd(
        r#"BEGIN { while ((getline) > 0) print; print "no" }"#,
        &["a", "nofile", "b"],
    )
    .fails_with_code(2)
    .stdout_is("a1 x\na2 y\na3 z\n")
    .stderr_does_not_contain("panicked");
}

#[test]
fn plain_getline_without_records_returns_zero() {
    check_getline(
        r"BEGIN { r = getline; print r, FILENAME, NR }",
        &["empty", "empty"],
        "0 empty 0\n",
    );
}

#[test]
fn plain_getline_follows_rs() {
    check_getline(
        r#"BEGIN { RS = "[0-9]" } { getline x; print $0 "|" x "|" RT }"#,
        &["a"],
        "a| x\na|2\n y\na| z\n|\n",
    );
}

#[test]
fn getline_target_is_only_the_variable() {
    for (program, expected) in [
        (r#"BEGIN { print getline x "b"; print x }"#, "1b\n2\n"),
        ("BEGIN { print getline x + 1; print x }", "2\n2\n"),
        ("BEGIN { print getline x ^ 2; print x }", "1\n2\n"),
        ("BEGIN { print getline x y; print x }", "1\n2\n"),
        ("BEGIN { print getline x ++y; print x, y }", "11\n2 1\n"),
        ("BEGIN { print getline n[1] n[2]; print n[1] }", "1\n2\n"),
        (
            r#"BEGIN { print getline n[1][2] "b"; print n[1][2] }"#,
            "1b\n2\n",
        ),
        (r#"BEGIN { print getline $1 "b"; print }"#, "1b\n2\n"),
        ("BEGIN { i = 1; print getline $i - 1; print }", "0\n2\n"),
        (r#"BEGIN { print getline $++i "b"; print }"#, "1b\n2\n"),
    ] {
        check_getline(program, &["two"], expected);
    }
}

#[test]
fn getline_before_a_call_is_a_concatenation() {
    let program = r#"function f(a) { return a "f" } BEGIN { print getline f(1) "b"; print getline f(1) + 1 }"#;
    check_getline(program, &["b"], "11fb\n12\n");
}

#[test]
fn sandbox_allows_plain_getline() {
    getline_ucmd("--sandbox", &["BEGIN { getline; print }", "two"])
        .succeeds()
        .stdout_only("2\n");
}

#[test]
fn plain_getline_goes_past_a_directory() {
    check_getline(
        r"BEGIN { while ((r = getline l) != 0) if (r > 0) print l }",
        &[".", "a"],
        "a1 x\na2 y\na3 z\n",
    );
}

#[test]
fn plain_getline_reads_every_operand_of_standard_input() {
    for suffix in ["", CONCURRENT] {
        getline_ucmd(
            &format!(r#"BEGIN {{ while ((getline l) > 0) print l }} BEGINFILE {{ print "BF" }} ENDFILE {{ print "EF" }}{suffix}"#),
            &["-", "-"],
        )
        .pipe_in("s1\ns2\n")
        .succeeds()
        .stdout_only("BF\ns1\ns2\nEF\nBF\nEF\n");
    }
}

#[test]
fn tasks_share_the_main_input() {
    getline_ucmd(
        r"function count() { while ((getline l) > 0) { n++; yield() } return 1 }
           BEGINFILE { print FILENAME; yield() } ENDFILE { print FNR; yield() }
           BEGIN { t = @concurrent count(); u = @concurrent count(); print join(t) + join(u), n, NR }",
        &["a", "b", "empty", "a"],
    )
    .succeeds()
    .stdout_only("a\n3\nb\n2\nempty\n0\na\n3\n2 8 8\n");
}

#[test]
fn task_reading_the_main_input_waits_for_beginfile() {
    getline_ucmd(
        r#"function read() { getline l; print "read", l }
           BEGINFILE { t = @concurrent read(); yield(); print "BF" }
           { print; join(t) }"#,
        &["two"],
    )
    .succeeds()
    .stdout_only("BF\n2\nread \n");
}

#[test]
fn file_rule_waiting_for_a_plain_getline_does_not_hang() {
    getline_ucmd(
        "function read() { getline } BEGINFILE { join(@concurrent read()) } 0",
        &["a"],
    )
    .fails_with_code(2)
    .stderr_does_not_contain("panicked");
}

#[uutests::wasi_ignore(ErrnoMessageMismatch)]
#[test]
fn errno_describes_why_getline_failed() {
    check_getline(
        r#"BEGIN { print "[" ERRNO "]"; getline l < "nofile"; print ERRNO, ERRNO + 0, typeof(ERRNO)
                   print getline l < "a", ERRNO; getline l < "."; print ERRNO; getline; print "[" ERRNO "]" }"#,
        &["b"],
        "[]\nNo such file or directory 0 string\n1 No such file or directory\nIs a directory\n[]\n",
    );
}

#[uutests::wasi_ignore(ErrnoMessageMismatch)]
#[test]
fn errno_describes_why_a_file_did_not_open_in_beginfile() {
    check_getline(
        r#"BEGINFILE { if (ERRNO) { print "skip", ERRNO; nextfile } } { print }"#,
        &["nofile", "two"],
        "skip No such file or directory\n2\n",
    );
}

#[test]
fn errno_can_be_assigned() {
    check_getline(r#"BEGIN { ERRNO = "x"; print ERRNO }"#, &[], "x\n");
}

#[test]
fn errno_is_an_ordinary_variable_in_posix_and_traditional_modes() {
    for mode in ["--posix", "--traditional"] {
        for (program, expected) in [
            (
                r#"BEGIN { ERRNO["a"] = 1; for (k in ERRNO) print k, ERRNO[k] }"#,
                "a 1\n",
            ),
            (
                "function f(ERRNO) { return ERRNO + 1 } BEGIN { print f(4) }",
                "5\n",
            ),
            (
                "function ERRNO() { return 7 } BEGIN { print ERRNO() }",
                "7\n",
            ),
            (
                r#"BEGIN { ERRNO = "x"; r = (getline l < "nofile"); print r, ERRNO }"#,
                "-1 x\n",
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
                "ERRNO=5",
                "BEGIN { print ERRNO; ERRNO++; print ERRNO }",
            ])
            .succeeds()
            .stdout_only("5\n6\n");
    }
}
