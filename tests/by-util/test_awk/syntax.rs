// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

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
fn slash_after_special_variable_divides() {
    ucmd()
        .arg("{ print NR / 2, NF/NR } END { RSTART = 8; print RSTART / 2 / 2; NR = 6; NR /= 2; print NR }")
        .pipe_in("a b\nc d\n")
        .succeeds()
        .stdout_only("0.5 2\n1 1\n2\n3\n");
}
