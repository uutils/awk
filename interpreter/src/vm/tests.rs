// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Tests for the VM: the suspend/resume contract with its driver, and which
//! strings are numeric strings.

use std::{io, mem::take};

use bumpalo::Bump;
use parser::{FileCache, Parser};

use crate::{
    Bytecode, CodeGen, ExecMode, Interpreter, InterpreterError, Signal, Task,
    io::{FlushBehavior, Stream},
    vm::{
        io::{IoRequest, IoResponse},
        types::numeric_string_value,
    },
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

#[allow(clippy::unnecessary_wraps)]
fn done(req: IoRequest) -> io::Result<IoResponse> {
    let IoRequest::Write { .. } = req else {
        unreachable!()
    };
    Ok(IoResponse::Empty)
}

fn expect_terminal(res: crate::vm::Result<Signal>) {
    assert!(
        matches!(res, Ok(Signal::Terminal(_))),
        "expected the task to finish, got {res:?}"
    );
}

const PROGRAM: &str = r#"
function f(n) { return n ? n + f(n - 1) : 0 }
BEGIN { print "x"; print f(3) }
END { print "y"; print f(4) }
"#;

#[test]
fn interleaved_tasks_do_not_share_registers() {
    with_vm(PROGRAM, |intrp, bc| {
        let mut a = intrp.spawn(bc.begin_code());
        let mut b = intrp.spawn(bc.end_code());

        let (ra, text) = expect_write(intrp.poll(&mut a, bc, None));
        assert_eq!(text, "x\n");
        let (rb, text) = expect_write(intrp.poll(&mut b, bc, None));
        assert_eq!(text, "y\n");
        assert!(a.is_suspended() && b.is_suspended());

        // Resume in the opposite order. Each task then makes a recursive
        // call, which grows and uses its own register file.
        let (rb, text) = expect_write(intrp.poll(&mut b, bc, Some(done(rb))));
        assert_eq!(text, "10\n");
        let (ra, text) = expect_write(intrp.poll(&mut a, bc, Some(done(ra))));
        assert_eq!(text, "6\n");

        expect_terminal(intrp.poll(&mut a, bc, Some(done(ra))));
        expect_terminal(intrp.poll(&mut b, bc, Some(done(rb))));
        assert!(!a.is_suspended() && !b.is_suspended());
    });
}

#[test]
fn failed_write_is_an_error_with_a_span() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let mut t = intrp.spawn(bc.begin_code());
        expect_write(intrp.poll(&mut t, bc, None));
        let failed = Err(io::Error::from(io::ErrorKind::BrokenPipe));
        match intrp.poll(&mut t, bc, Some(failed)) {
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
        let mut t = intrp.spawn(bc.begin_code());
        for _ in 0..3 {
            t.recycle(bc.begin_code());
            let (req, text) = expect_write(intrp.poll(&mut t, bc, None));
            assert_eq!(text, "x\n");
            expect_terminal(intrp.poll(&mut t, bc, Some(done(req))));
        }
    });
}

#[test]
#[should_panic]
fn suspended_task_needs_its_completion() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let mut t = intrp.spawn(bc.begin_code());
        let _ = expect_write(intrp.poll(&mut t, bc, None));
        let _ = intrp.poll(&mut t, bc, None);
    });
}

#[test]
#[should_panic]
fn completion_for_a_running_task_is_rejected() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let mut t: Task = intrp.spawn(bc.begin_code());
        let stray = Ok(IoResponse::Empty);
        let _ = intrp.poll(&mut t, bc, Some(stray));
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
        let mut t = intrp.spawn(bc.begin_code());
        expect_terminal(intrp.poll(&mut t, bc, None));
        let Some(IoRequest::Write { buf, .. }) = intrp.flush_one() else {
            panic!("expected buffered output");
        };
        assert_eq!(buf, b"x\ny\n");
        assert!(intrp.flush_one().is_none());
    });
}

#[test]
fn numeric_string_is_a_number_with_only_blanks_around_it() {
    assert_eq!(numeric_string_value(b" 12 "), Some(12.));
    assert_eq!(numeric_string_value(b"1e2"), Some(100.));
    assert_eq!(numeric_string_value(b"\t.5\n"), Some(0.5));
    assert_eq!(numeric_string_value(b"5."), Some(5.));
    assert_eq!(numeric_string_value(b"+inf"), Some(f64::INFINITY));
    assert_eq!(numeric_string_value(b"-INF "), Some(f64::NEG_INFINITY));
    assert!(numeric_string_value(b"+nan").is_some_and(f64::is_nan));
}

#[test]
fn numeric_string_rejects_text_that_is_not_only_a_number() {
    // A number followed by text, nothing at all, a lone dot, and an
    // exponent with no digits are not numbers, though `str_to_num`
    // still reads a leading number from some of them.
    for s in [
        &b"3x"[..],
        b"",
        b" ",
        b".",
        b"1e",
        b"1e+",
        b"1 2",
        b"inf",
        b"0x1A",
    ] {
        assert_eq!(numeric_string_value(s), None, "{:?}", str::from_utf8(s));
    }
}
