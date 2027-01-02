// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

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
