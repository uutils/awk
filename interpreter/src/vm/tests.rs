// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Tests for the suspend/resume contract between the VM and its driver.

use std::{io, mem::take};

use bumpalo::Bump;
use parser::{FileCache, Parser};

use crate::{
    Bytecode, CodeGen, ExecMode, Interpreter, InterpreterError, Signal, TaskId,
    io::{FlushBehavior, Stream},
    vm::io::{IoRequest, IoResponse},
};

fn with_vm(source: &str, f: impl FnOnce(&mut Interpreter, &Bytecode)) {
    let arena = Bump::new();
    let mut parser = Parser::new(&arena, false);
    let ast = parser
        .parse(FileCache::Cli(0), source.as_bytes())
        .expect("parse");
    let mut cg = CodeGen::new(&arena);
    cg.lower_ast(ast).expect("lower");
    let metadata = take(&mut ast.loc_metadata);
    let bc = cg.bytecode();
    let mut intrp = Interpreter::new(ExecMode::Uu, cg, metadata);
    f(&mut intrp, &bc);
}

/// Polls `task` and expects it to suspend on a stdout write. Returns the
/// request and what it would write.
fn expect_write(res: crate::vm::Result<Signal>) -> (IoRequest, String) {
    let Ok(Signal::Suspend(req)) = res else {
        panic!("expected the task to suspend, got {res:?}");
    };
    let IoRequest::Write { ref buf, .. } = req else {
        panic!("expected a write, got {req:?}");
    };
    let text = String::from_utf8(buf.clone()).unwrap();
    (req, text)
}

/// Polls `task` and expects it to hand a new task to the driver.
fn expect_spawn(res: crate::vm::Result<Signal>) -> TaskId {
    let Ok(Signal::Spawn(child)) = res else {
        panic!("expected a spawn, got {res:?}");
    };
    child
}

#[allow(clippy::unnecessary_wraps)]
fn done(req: IoRequest) -> io::Result<IoResponse> {
    let IoRequest::Write { .. } = req else {
        unreachable!()
    };
    Ok(IoResponse::Empty)
}

fn expect_yield(res: crate::vm::Result<Signal>) {
    assert!(
        matches!(res, Ok(Signal::Yield)),
        "expected the task to yield, got {res:?}"
    );
}

fn expect_terminal(res: crate::vm::Result<Signal>) {
    assert!(
        matches!(res, Ok(Signal::Terminal(_))),
        "expected the task to finish, got {res:?}"
    );
}

const PROGRAM: &str = r"
function f(n) { return n ? n + f(n - 1) : 0 }
BEGIN { yield(); print f(3) }
END { yield(); print f(4) }
";

#[test]
fn interleaved_tasks_do_not_share_registers() {
    with_vm(PROGRAM, |intrp, bc| {
        let a = intrp.spawn(bc.begin_code());
        let b = intrp.spawn(bc.end_code());

        expect_yield(intrp.poll(a, bc, None));
        expect_yield(intrp.poll(b, bc, None));

        // Resume in the opposite order. Each task then makes a recursive
        // call, which grows and uses its own register file.
        let (rb, text) = expect_write(intrp.poll(b, bc, None));
        assert_eq!(text, "10\n");
        let (ra, text) = expect_write(intrp.poll(a, bc, None));
        assert_eq!(text, "6\n");
        assert!(a.is_suspended(intrp) && b.is_suspended(intrp));

        expect_terminal(intrp.poll(a, bc, Some(done(ra))));
        expect_terminal(intrp.poll(b, bc, Some(done(rb))));
        assert!(!a.is_suspended(intrp) && !b.is_suspended(intrp));
    });
}

#[test]
fn failed_write_is_an_error_with_a_span() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        expect_write(intrp.poll(t, bc, None));
        let failed = Err(io::Error::from(io::ErrorKind::BrokenPipe));
        match intrp.poll(t, bc, Some(failed)) {
            Err(InterpreterError::Io(_, err)) => {
                assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
            }
            other => panic!("expected an I/O error, got {other:?}"),
        }
    });
}

#[test]
fn restart_reuses_a_finished_task() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        for _ in 0..3 {
            t.recycle(intrp, bc.begin_code());
            let (req, text) = expect_write(intrp.poll(t, bc, None));
            assert_eq!(text, "x\n");
            expect_terminal(intrp.poll(t, bc, Some(done(req))));
        }
    });
}

#[test]
#[should_panic]
fn suspended_task_needs_its_completion() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        let _ = expect_write(intrp.poll(t, bc, None));
        let _ = intrp.poll(t, bc, None);
    });
}

#[test]
#[should_panic]
fn completion_for_a_running_task_is_rejected() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        let stray = Ok(IoResponse::Empty);
        let _ = intrp.poll(t, bc, Some(stray));
    });
}

fn push(s: &mut Stream, bytes: &[u8]) -> Option<String> {
    s.fill_with(|buf| buf.extend_from_slice(bytes))
        .map(|b| String::from_utf8(b).unwrap())
}

#[test]
fn line_flushes_through_the_last_newline_and_keeps_the_tail() {
    let mut s = Stream::new(FlushBehavior::Line);
    assert_eq!(push(&mut s, b"a"), None);
    assert_eq!(push(&mut s, b"b\nc"), Some("ab\n".into()));
    assert_eq!(push(&mut s, b"d\n"), Some("cd\n".into()));
    assert_eq!(s.take(), None);
}

#[test]
fn block_flushes_at_exactly_the_block_size() {
    let mut s = Stream::new(FlushBehavior::Block(4));
    assert_eq!(push(&mut s, b"abc"), None);
    assert_eq!(push(&mut s, b"d"), Some("abcd".into()));
    assert_eq!(s.take(), None);
}

#[test]
fn unbuffered_flushes_every_print() {
    let mut s = Stream::new(FlushBehavior::Unbuffered);
    assert_eq!(push(&mut s, b"x"), Some("x".into()));
}

#[test]
fn block_prints_do_not_suspend_until_flushed() {
    with_vm(r#"BEGIN { print "x"; print "y" }"#, |intrp, bc| {
        intrp.set_stdout_tty(false);
        let t = intrp.spawn(bc.begin_code());
        expect_terminal(intrp.poll(t, bc, None));
        let Some(IoRequest::Write { buf, .. }) = intrp.flush_one() else {
            panic!("expected buffered output");
        };
        assert_eq!(buf, b"x\ny\n");
        assert!(intrp.flush_one().is_none());
    });
}

#[test]
fn finished_task_keeps_its_return_value() {
    let source = r"
        function f(x) { return x * 2 }
        BEGIN { @concurrent f(21); @concurrent f(1) }
    ";
    with_vm(source, |intrp, bc| {
        let parent = intrp.spawn(bc.begin_code());
        let first = expect_spawn(intrp.poll(parent, bc, None));
        expect_terminal(intrp.poll(first, bc, None));
        // Running other tasks must not disturb the value a join will read.
        let second = expect_spawn(intrp.poll(parent, bc, None));
        expect_terminal(intrp.poll(second, bc, None));
        assert_eq!(intrp.tasks[first.0].registers.0[0].to_int(), 42);
    });
}
