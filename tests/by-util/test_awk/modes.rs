// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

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
