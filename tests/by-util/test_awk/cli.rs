// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn empty_program_succeeds() {
    ucmd().arg("").succeeds();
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
