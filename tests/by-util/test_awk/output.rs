// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use rstest::rstest;

use crate::ucmd;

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
    let output = Command::new(crate::TESTS_BINARY)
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

#[rstest]
#[case::string("%s")]
#[case::integer("%d")]
#[case::hexadecimal_float("%a")]
#[case::length_modifier("%lg")]
#[case::dynamic_width("%*g")]
#[case::two_precisions("%.2.3f")]
#[case::text_before("n=%g")]
#[case::text_after("%.2f ")]
#[case::two_conversions("%g%g")]
#[case::lone_percent("%")]
#[case::no_conversion("7")]
#[case::empty("")]
fn bad_ofmt_is_warned_about(#[case] format: &str) {
    ucmd()
        .arg(format!("BEGIN {{\n OFMT = \"{format}\" }}"))
        .succeeds()
        .no_stdout()
        .stderr_is(format!(
            "awk: cmd. line:2: warning: bad `OFMT' specification `{format}'\n"
        ));
}

#[test]
fn valid_ofmt_is_not_warned_about() {
    for format in ["%g", "%.3f", "%.e", "%F", "%+-# 012.4G", "%'8.1E"] {
        ucmd()
            .arg(format!("BEGIN {{ OFMT = \"{format}\" }}"))
            .succeeds()
            .no_output();
    }
}

// The same value is only warned about once, even if another one was set since.
#[test]
fn bad_ofmt_is_warned_about_once_per_value() {
    ucmd()
        .arg(
            "BEGIN { while (k++ < 3) {\n\
             OFMT = \"%s\"\n\
             OFMT = \"%.2f\"\n\
             OFMT = \"%x\" } }",
        )
        .succeeds()
        .no_stdout()
        .stderr_is(
            "awk: cmd. line:2: warning: bad `OFMT' specification `%s'\n\
             awk: cmd. line:4: warning: bad `OFMT' specification `%x'\n",
        );
}

#[test]
fn bad_ofmt_from_any_kind_of_assignment_is_warned_about() {
    for (program, value) in [
        ("BEGIN { OFMT++ }", "1"),
        ("BEGIN { sub(/g/, \"s\", OFMT) }", "%.6s"),
        ("function f() { OFMT = \"%i\" } BEGIN { f() }", "%i"),
    ] {
        ucmd()
            .arg(program)
            .succeeds()
            .no_stdout()
            .stderr_is(format!(
                "awk: cmd. line:1: warning: bad `OFMT' specification `{value}'\n"
            ));
    }
}

// There is no place in the program to point at.
#[test]
fn bad_ofmt_from_the_command_line_is_warned_about_without_a_location() {
    ucmd()
        .args(&["-v", "OFMT=%s", "BEGIN { OFMT = \"%s\"; print \"k\" }"])
        .succeeds()
        .stdout_is("k\n")
        .stderr_is("awk: warning: bad `OFMT' specification `%s'\n");
}

#[test]
fn bad_ofmt_warning_keeps_the_order_of_the_output() {
    for prefix in ["", "@concurrent "] {
        ucmd()
            .arg(format!(
                "function f() {{ print \"before\"; OFMT = \"%s\"; print \"after\" }}\n\
                 BEGIN {{ {prefix}f() }}"
            ))
            .stderr_to_stdout()
            .succeeds()
            .stdout_is("before\nawk: cmd. line:1: warning: bad `OFMT' specification `%s'\nafter\n");
    }
}
