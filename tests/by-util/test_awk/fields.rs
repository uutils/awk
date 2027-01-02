// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

// #[test]
// fn print_first_field() {
//     ucmd().args(&["{ print $1 }"]).succeeds();
// }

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

/// POSIX `FS = ""`: the whole record is `$1` (not per-character fields).
#[test]
fn posix_empty_fs_is_whole_record_field() {
    ucmd()
        .args(&["-P", r#"BEGIN { FS = ""; $0 = "abc"; print NF, $1 }"#])
        .succeeds()
        .stdout_is("1 abc\n");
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

#[test]
fn escaped_bar_in_field_separator_option() {
    ucmd()
        .args(&["-F", "\\\\|", "{ print NF }"])
        .pipe_in("a|b\n")
        .succeeds()
        .stdout_only("2\n");
}
