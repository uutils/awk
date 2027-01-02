// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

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
