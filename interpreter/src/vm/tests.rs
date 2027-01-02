// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Tests for the VM: the suspend/resume contract with its driver, which
//! strings are numeric strings, and `printf`.

use std::{convert::Infallible, io, mem::take};

use bumpalo::Bump;
use parser::{FileCache, Parser};

use crate::{
    Bytecode, CodeGen, CtrlSig, ExecMode, Interpreter, InterpreterError, Signal, TaskId,
    io::{FlushBehavior, Stream, StreamId, StreamKind},
    vm::{io::IoRequest, types::numeric_string_value},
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

fn finish_write(intrp: &mut Interpreter, task: TaskId, req: IoRequest) {
    let IoRequest::Write { id, buf } = req else {
        unreachable!()
    };
    assert_eq!(
        intrp.complete_write(Some(task), id, Ok(buf)).unwrap(),
        Some(task)
    );
}

fn expect_yield(res: crate::vm::Result<Signal>) {
    assert!(
        matches!(res, Ok(Signal::Yield)),
        "expected the task to yield, got {res:?}"
    );
}

fn expect_terminal(res: crate::vm::Result<Signal>) {
    assert!(
        matches!(res, Ok(Signal::Terminal(_, _))),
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

        expect_yield(intrp.poll(a, bc));
        expect_yield(intrp.poll(b, bc));

        // Resume in the opposite order. Each task then makes a recursive
        // call, which grows and uses its own register file.
        let (rb, text) = expect_write(intrp.poll(b, bc));
        assert_eq!(text, "10\n");
        let (ra, text) = expect_write(intrp.poll(a, bc));
        assert_eq!(text, "6\n");

        finish_write(intrp, a, ra);
        finish_write(intrp, b, rb);
        expect_terminal(intrp.poll(a, bc));
        expect_terminal(intrp.poll(b, bc));
    });
}

#[test]
fn failed_write_is_an_error_with_a_span() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        let (IoRequest::Write { id, .. }, _) = expect_write(intrp.poll(t, bc)) else {
            unreachable!()
        };
        let failed = Err(io::Error::from(io::ErrorKind::BrokenPipe));
        assert_eq!(intrp.complete_write(Some(t), id, failed).unwrap(), Some(t));
        match intrp.poll(t, bc) {
            Err(InterpreterError::Io(Some(_), err)) => {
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
            t.recycle(intrp, bc.begin_code()).unwrap();
            let (req, text) = expect_write(intrp.poll(t, bc));
            assert_eq!(text, "x\n");
            finish_write(intrp, t, req);
            expect_terminal(intrp.poll(t, bc));
        }
    });
}

#[test]
#[should_panic]
fn suspended_task_needs_its_completion() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        let _ = expect_write(intrp.poll(t, bc));
        let _ = intrp.poll(t, bc);
    });
}

#[test]
fn completion_for_a_running_task_is_ignored() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        let stdout = intrp.stdout_stream();
        assert_eq!(
            intrp
                .complete_write(Some(t), stdout, Ok(Vec::new()))
                .unwrap(),
            None
        );
    });
}

fn push_raw(s: &mut Stream, bytes: &[u8]) -> Option<Vec<u8>> {
    s.fill_with(|buf| {
        buf.extend_from_slice(bytes);
        Ok::<_, Infallible>(())
    })
    .unwrap()
}

fn push(s: &mut Stream, bytes: &[u8]) -> Option<String> {
    push_raw(s, bytes).map(|b| String::from_utf8(b).unwrap())
}

#[test]
fn line_flushes_through_the_last_newline_and_keeps_the_tail() {
    let mut s = Stream::new(StreamKind::File, FlushBehavior::Line);
    assert_eq!(push(&mut s, b"a"), None);
    assert_eq!(push(&mut s, b"b\nc"), Some("ab\n".into()));
    assert_eq!(push(&mut s, b"d\n"), Some("cd\n".into()));
    assert_eq!(s.take(), None);
}

#[test]
fn block_flushes_at_exactly_the_block_size() {
    let mut s = Stream::new(StreamKind::File, FlushBehavior::Block(4));
    assert_eq!(push(&mut s, b"abc"), None);
    assert_eq!(push(&mut s, b"d"), Some("abcd".into()));
    assert_eq!(s.take(), None);
}

#[test]
fn unbuffered_flushes_every_print() {
    let mut s = Stream::new(StreamKind::File, FlushBehavior::Unbuffered);
    assert_eq!(push(&mut s, b"x"), Some("x".into()));
}

#[test]
fn failed_write_leaves_the_buffered_output() {
    let mut s = Stream::new(StreamKind::File, FlushBehavior::Block(4));
    assert_eq!(push(&mut s, b"ab"), None);
    let failed = s.fill_with(|buf| {
        buf.extend_from_slice(b"cdef");
        Err("no")
    });
    assert_eq!(failed, Err("no"));
    assert_eq!(s.take(), Some(b"ab".to_vec()));
}

#[test]
fn block_prints_do_not_suspend_until_flushed() {
    with_vm(r#"BEGIN { print "x"; print "y" }"#, |intrp, bc| {
        intrp.set_stdout_tty(false);
        let t = intrp.spawn(bc.begin_code());
        expect_terminal(intrp.poll(t, bc));
        let Some(IoRequest::Write { buf, .. }) = intrp.flush_one() else {
            panic!("expected buffered output");
        };
        assert_eq!(buf, b"x\ny\n");
        assert!(intrp.flush_one().is_none());
    });
}

#[test]
fn flushed_writes_reuse_returned_buffer() {
    let long = "a".repeat(300);
    let src = format!(r#"BEGIN {{ print "{long}"; print "b"; print "c" }}"#);
    with_vm(&src, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());

        let (req1, text1) = expect_write(intrp.poll(t, bc));
        assert_eq!(text1, format!("{long}\n"));
        let IoRequest::Write { ref buf, .. } = req1 else {
            unreachable!()
        };
        let ptr1 = buf.as_ptr();
        let cap1 = buf.capacity();
        assert!(cap1 >= 301);

        finish_write(intrp, t, req1);
        let (req2, text2) = expect_write(intrp.poll(t, bc));
        assert_eq!(text2, "b\n");
        let IoRequest::Write { ref buf, .. } = req2 else {
            unreachable!()
        };
        assert_eq!(buf.as_ptr(), ptr1);
        assert_eq!(buf.capacity(), cap1);

        finish_write(intrp, t, req2);
        let (req3, text3) = expect_write(intrp.poll(t, bc));
        assert_eq!(text3, "c\n");
        let IoRequest::Write { ref buf, .. } = req3 else {
            unreachable!()
        };
        assert_eq!(buf.as_ptr(), ptr1);
        assert_eq!(buf.capacity(), cap1);

        finish_write(intrp, t, req3);
        expect_terminal(intrp.poll(t, bc));
    });
}

#[test]
fn stream_reuses_block_buffer_after_overshoot() {
    let mut s = Stream::new(StreamKind::File, FlushBehavior::Block(8 * 1024));
    let chunk = vec![b'x'; 8 * 1024 + 64];

    let buf1 = push_raw(&mut s, &chunk).unwrap();
    let id1 = (buf1.as_ptr(), buf1.capacity());
    assert!(id1.1 >= chunk.len());
    s.recycle(buf1);

    let buf2 = push_raw(&mut s, &chunk).unwrap();
    assert_eq!((buf2.as_ptr(), buf2.capacity()), id1);
}

#[test]
fn stream_drops_oversized_recycled_buffer() {
    let mut s = Stream::new(StreamKind::File, FlushBehavior::Line);
    let mut huge = Vec::with_capacity(128 * 1024);
    huge.extend_from_slice(b"huge\n");
    s.recycle(huge);

    let buf = push_raw(&mut s, b"small\n").unwrap();
    assert_eq!(buf, b"small\n");
    assert!(buf.capacity() < 128 * 1024);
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

mod printf {
    use crate::vm::{ExecMode, FormatError, printf::format, types::Value};

    fn fmt(f: &[u8], args: &[Value<'_>]) -> Result<String, FormatError> {
        fmt_mode(ExecMode::Uu, f, args)
    }

    fn fmt_mode(mode: ExecMode, f: &[u8], args: &[Value<'_>]) -> Result<String, FormatError> {
        let mut out = Vec::new();
        format(f, args, mode, &mut out)?;
        Ok(String::from_utf8(out).expect("UTF-8 output"))
    }

    fn fmt_bytes(f: &[u8], args: &[Value<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        format(f, args, ExecMode::Uu, &mut out).expect("format");
        out
    }

    fn num(n: f64) -> Value<'static> {
        Value::new_num(n)
    }

    fn text(s: &'static [u8]) -> Value<'static> {
        Value::new_str(s)
    }

    #[test]
    fn integer_conversions_match_gawk() {
        assert_eq!(fmt(b"%d|%i", &[num(-7.9), num(3.9)]).unwrap(), "-7|3");
        assert_eq!(
            fmt(b"%5d|%-5d|%05d", &[num(42.), num(7.), num(42.)]).unwrap(),
            "   42|7    |00042"
        );
        assert_eq!(fmt(b"%+d|% d", &[num(5.), num(5.)]).unwrap(), "+5| 5");
        assert_eq!(
            fmt(b"%.3d|%+5.3d", &[num(5.), num(7.)]).unwrap(),
            "005| +007"
        );
        assert_eq!(fmt(b"[%.0d]", &[num(0.)]).unwrap(), "[]");
        assert_eq!(fmt(b"%d", &[num(1e20)]).unwrap(), "100000000000000000000");
        assert_eq!(
            fmt(b"%d", &[num(-9_223_372_036_854_775_808.0)]).unwrap(),
            "-9223372036854775808"
        );
        assert_eq!(
            fmt(b"%.21d", &[num(-9_223_372_036_854_775_808.0)]).unwrap(),
            "-009223372036854775808"
        );
        assert_eq!(
            fmt(b"%i", &[num(9_223_372_036_854_775_808.0)]).unwrap(),
            "9223372036854775808"
        );
        assert_eq!(fmt(b"%+.0d|", &[num(0.)]).unwrap(), "+|");
    }

    #[test]
    fn fraction_that_truncates_to_zero_is_not_an_empty_integer() {
        let tenth = [0.1; 6].map(num);
        assert_eq!(
            fmt(b"%.0d|%5.0i|%+.0d|%.0x|%.0o|%.0u|", &tenth).unwrap(),
            "0|    0|+0|0|0|0|"
        );
        assert_eq!(
            fmt(b"%#x|%#.0X|%#.3x|%#05x|%#5x|%#o|", &tenth).unwrap(),
            "0x0|0X0|0x000|0x000|  0x0|0|"
        );
        assert_eq!(
            fmt(b"%.0d|%#.0x|", &[num(-0.1), num(-0.1)]).unwrap(),
            "0|0x0|"
        );
        assert_eq!(
            fmt(b"%.0d|%#x|%#.3x|", &[num(0.), num(0.), num(0.)]).unwrap(),
            "|0|000|"
        );
    }

    #[test]
    fn unsigned_conversions_match_gawk() {
        assert_eq!(
            fmt(b"%x|%X|%o", &[num(-1.), num(255.), num(8.)]).unwrap(),
            "ffffffffffffffff|FF|10"
        );
        assert_eq!(fmt(b"%u", &[num(-1.)]).unwrap(), "18446744073709551615");
        assert_eq!(fmt(b"%o", &[num(-8.)]).unwrap(), "1777777777777777777770");
        assert_eq!(
            fmt(b"%#x|%#o|%#x", &[num(255.), num(8.), num(0.)]).unwrap(),
            "0xff|010|0"
        );
        assert_eq!(fmt(b"%#.3o|", &[num(8.)]).unwrap(), "010|");
        assert_eq!(
            fmt(b"%+x|%08x", &[num(10.), num(255.)]).unwrap(),
            "a|000000ff"
        );
    }

    #[test]
    fn unsigned_at_and_above_2_64_match_gawk() {
        // gawk's result depends on the platform here; this is x86-64's.
        assert_eq!(
            fmt(b"%x", &[num(18_446_744_073_709_551_616.0)]).unwrap(),
            "1.84467e+19"
        );
        assert_eq!(
            fmt(b"%x", &[num(18_446_744_073_709_555_712.0)]).unwrap(),
            "1.84467e+19"
        );
        assert_eq!(fmt(b"%o", &[num(1e30)]).unwrap(), "1e+30");
        assert_eq!(fmt(b"%X", &[num(1e20)]).unwrap(), "1e+20");
    }

    #[test]
    fn unsigned_out_of_range_keeps_sign_flags_and_precision() {
        assert_eq!(
            fmt(
                b"%x|%o|%u|%X",
                &[num(-1e30), num(-1e30), num(-1e19), num(-1e30)]
            )
            .unwrap(),
            "-1e+30|-1e+30|-1e+19|-1e+30"
        );
        assert_eq!(
            fmt(
                b"%x|%x",
                &[
                    num(-9_223_372_036_854_775_808.0),
                    num(-9_223_372_036_854_777_856.0)
                ]
            )
            .unwrap(),
            "8000000000000000|-9.22337e+18"
        );
        assert_eq!(
            fmt(
                b"%.25u|%+x|%#x|%#u|%010x|%10.3x",
                &[
                    num(1e20),
                    num(1e30),
                    num(1e30),
                    num(1e30),
                    num(-1e30),
                    num(1e30)
                ]
            )
            .unwrap(),
            "100000000000000000000|+1e+30|1.00000e+30|1e+30|-00001e+30|     1e+30"
        );
    }

    #[test]
    fn huge_integers_are_zero_filled_to_the_precision() {
        assert_eq!(
            fmt(
                b"%.25d|%.25i|%+.22d|%#.3d",
                &[num(1e20), num(-1e20), num(1e20), num(1e20)]
            )
            .unwrap(),
            "0000100000000000000000000|-0000100000000000000000000|\
             +0100000000000000000000|100000000000000000000"
        );
        assert_eq!(
            fmt(b"%025.22d|%-25.22d|", &[num(1e20), num(1e20)]).unwrap(),
            "   0100000000000000000000|0100000000000000000000   |"
        );
    }

    #[test]
    fn float_conversions_match_gawk() {
        assert_eq!(
            fmt(b"%5.2f|%f", &[num(1.23456), num(1e15)]).unwrap(),
            " 1.23|1000000000000000.000000"
        );
        assert_eq!(
            fmt(
                b"%e|%.2e|%E",
                &[num(123_456_789.), num(0.000_123), num(1e100)]
            )
            .unwrap(),
            "1.234568e+08|1.23e-04|1.000000E+100"
        );
        assert_eq!(
            fmt(b"%.15e", &[num(1. / 3.)]).unwrap(),
            "3.333333333333333e-01"
        );
        assert_eq!(
            fmt(
                b"%g|%g|%g|%g|%g",
                &[
                    num(100_000.),
                    num(1_000_000.),
                    num(0.0001),
                    num(0.00001),
                    num(123.456)
                ]
            )
            .unwrap(),
            "100000|1e+06|0.0001|1e-05|123.456"
        );
        assert_eq!(
            fmt(b"%.10g|%.17g", &[num(1. / 3.), num(0.1)]).unwrap(),
            "0.3333333333|0.10000000000000001"
        );
        assert_eq!(
            fmt(b"%#.3g|%#g|%g", &[num(1.), num(1.), num(0.5)]).unwrap(),
            "1.00|1.00000|0.5"
        );
        assert_eq!(
            fmt(b"%-8.3e|%+g|%05.1f", &[num(1234.5), num(2.), num(2.25)]).unwrap(),
            "1.234e+03|+2|002.2"
        );
        assert_eq!(fmt(b"%g|%g", &[num(-0.0), num(0.)]).unwrap(), "-0|0");
        assert_eq!(
            fmt(b"%.0e|%#.0f", &[num(15.), num(3.)]).unwrap(),
            "2e+01|3."
        );
    }

    #[test]
    fn hexadecimal_floats_match_gawk() {
        assert_eq!(
            fmt(
                b"%a|%a|%A|%a|%.20a",
                &[num(0.1), num(0.), num(-255.5), num(f64::MAX), num(0.1)]
            )
            .unwrap(),
            "0x1.999999999999ap-4|0x0p+0|-0X1.FFP+7|0x1.fffffffffffffp+1023|\
             0x1.999999999999a0000000p-4"
        );
        assert_eq!(
            fmt(
                b"%.0a|%.3a|%#.0a|%#A|%#.2a|%.12a|%.13a",
                &[
                    num(0.),
                    num(0.),
                    num(1.),
                    num(0.),
                    num(1.),
                    num(0.1),
                    num(0.1)
                ]
            )
            .unwrap(),
            "0x0p+0|0x0.000p+0|0x1.p+0|0X0.P+0|0x1.00p+0|0x1.99999999999ap-4|\
             0x1.999999999999ap-4"
        );
        assert_eq!(
            fmt(
                b"%030.3a|%+08a|% a|%-8a|%a|%5A",
                &[
                    num(-0.1),
                    num(0.),
                    num(1.),
                    num(1.),
                    num(-0.0),
                    num(f64::INFINITY)
                ]
            )
            .unwrap(),
            "-0x00000000000000000001.99ap-4|+0x00p+0| 0x1p+0|0x1p+0  |-0x0p+0| +INF"
        );
    }

    #[test]
    fn hexadecimal_floats_round_ties_to_even_like_glibc() {
        let halves = [1.5, 1.25, 1.75, 3., 2.5].map(num);
        assert_eq!(
            fmt(b"%.0a %.0a %.0a %.0a %.0a", &halves).unwrap(),
            "0x2p+0 0x1p+0 0x2p+0 0x2p+1 0x1p+1"
        );
        let sixteenths = [1.03125, 1.09375, 1.96875, 1.97].map(num);
        assert_eq!(
            fmt(b"%.1a %.1a %.1a %.1a", &sixteenths).unwrap(),
            "0x1.0p+0 0x1.2p+0 0x2.0p+0 0x2.0p+0"
        );
    }

    #[test]
    fn hexadecimal_subnormals_match_glibc() {
        let tiny = f64::from_bits(1);
        assert_eq!(
            fmt(
                b"%a|%.3a|%.0a|%a|%a",
                &[
                    num(tiny),
                    num(tiny),
                    num(tiny),
                    num(f64::MIN_POSITIVE),
                    num(f64::MIN_POSITIVE / 2.)
                ]
            )
            .unwrap(),
            "0x0.0000000000001p-1022|0x0.000p-1022|0x0p-1022|0x1p-1022|0x0.8p-1022"
        );
    }

    #[test]
    fn alternate_form_keeps_the_point_for_g() {
        assert_eq!(
            fmt(b"%#.3g|%#g", &[num(123.), num(100_000.)]).unwrap(),
            "123.|100000."
        );
    }

    #[test]
    fn non_finite_values_match_gawk() {
        assert_eq!(
            fmt(b"%f|%E", &[num(f64::INFINITY), num(f64::INFINITY)]).unwrap(),
            "+inf|+INF"
        );
        assert_eq!(
            fmt(
                b"%5.2f|%-6e|%f",
                &[
                    num(f64::NEG_INFINITY),
                    num(f64::NEG_INFINITY),
                    num(f64::NAN)
                ]
            )
            .unwrap(),
            " -inf|-inf  |+nan"
        );
        assert_eq!(fmt(b"%08f", &[num(f64::NAN)]).unwrap(), "    +nan");
        assert_eq!(fmt(b"%d", &[num(f64::INFINITY)]).unwrap(), "+inf");
    }

    #[test]
    fn negative_nan_prints_with_its_sign_bit() {
        let negative_nan = f64::from_bits(0xfff8_0000_0000_0000);
        assert!(negative_nan.is_nan() && negative_nan.is_sign_negative());
        assert_eq!(
            fmt(
                b"%f|%08.2f|%E",
                &[num(negative_nan), num(negative_nan), num(negative_nan)]
            )
            .unwrap(),
            "-nan|    -nan|-NAN"
        );
    }

    #[test]
    fn string_conversions_match_gawk() {
        assert_eq!(
            fmt(
                b"%.3s|%10s|%-10s|%.0s|",
                &[text(b"abcdef"), text(b"hi"), text(b"hi"), text(b"xyz")]
            )
            .unwrap(),
            "abc|        hi|hi        ||"
        );
        assert_eq!(fmt(b"%05s", &[text(b"ab")]).unwrap(), "   ab");
        assert_eq!(fmt(b"%c%c", &[num(65.), text(b"hello")]).unwrap(), "Ah");
        assert_eq!(
            fmt(b"%5c|%-3c|", &[text(b"x"), num(66.)]).unwrap(),
            "    x|B  |"
        );
        assert_eq!(
            fmt(b"[%c][%2c]", &[text(b""), text(b"")]).unwrap(),
            "[\0][ \0]"
        );
    }

    #[test]
    fn string_width_and_precision_count_characters() {
        assert_eq!(
            fmt(
                "%.1s|%3s|%3c|".as_bytes(),
                &[
                    text("éa".as_bytes()),
                    text("é".as_bytes()),
                    text("é".as_bytes())
                ]
            )
            .unwrap(),
            "é|  é|  é|"
        );
        assert_eq!(
            fmt_bytes("%.1s".as_bytes(), &[text("éa".as_bytes())]),
            "é".as_bytes()
        );
    }

    #[test]
    fn grouping_flag_is_accepted_and_ignored() {
        assert_eq!(
            fmt(b"%'d|%'.2f|", &[num(1234.), num(1234.5)]).unwrap(),
            "1234|1234.50|"
        );
    }

    #[test]
    fn star_takes_width_and_precision_from_arguments() {
        assert_eq!(fmt(b"%*d|", &[num(5.), num(42.)]).unwrap(), "   42|");
        assert_eq!(fmt(b"%-*d|", &[num(-4.), num(7.)]).unwrap(), "7   |");
        assert_eq!(fmt(b"%.*f|", &[num(2.), num(1.23456)]).unwrap(), "1.23|");
        assert_eq!(
            fmt(b"%*.*d|", &[num(6.), num(3.), num(5.)]).unwrap(),
            "   005|"
        );
        assert_eq!(
            fmt(b"%.*s|", &[num(-2.), text(b"abcdef")]).unwrap(),
            "abcdef|"
        );
    }

    #[test]
    fn positional_arguments_select_by_number() {
        assert_eq!(fmt(b"%2$s%1$s|", &[text(b"a"), text(b"b")]).unwrap(), "ba|");
        assert_eq!(fmt(b"%1$s %1$s|", &[text(b"a")]).unwrap(), "a a|");
        assert_eq!(fmt(b"%1$s|", &[text(b"a"), text(b"b")]).unwrap(), "a|");
    }

    #[test]
    fn positional_and_plain_conversions_cannot_mix() {
        assert!(matches!(
            fmt(b"%s %1$s|", &[text(b"a")]),
            Err(FormatError::MixedPositional)
        ));
        assert!(matches!(
            fmt(b"%1$s %s|", &[text(b"a"), text(b"b")]),
            Err(FormatError::MixedPositional)
        ));
        assert!(matches!(
            fmt(b"%2$s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
    }

    #[test]
    fn flags_may_follow_a_width() {
        let args = [1., 2., 3., 4., 5., 3., 6., 7.].map(num);
        assert_eq!(
            fmt(b"%5+d|%5-d|%5 d|%5#x|%-5-d|%5*d|%12-5d|", &args).unwrap(),
            "   +1|2    |    3|  0x4|5    |  6|7    |"
        );
    }

    #[test]
    fn position_may_follow_flags() {
        assert_eq!(
            fmt(b"%-1$5d|%+1$d|%1$-5d|%-1$05d|%1$1$d|", &[num(3.)]).unwrap(),
            "3    |+3|3    |3    |3|"
        );
    }

    #[test]
    fn position_is_checked_even_when_nothing_is_formatted() {
        for f in ["%5$k", "%5$%", "%5$"] {
            let res = fmt(f.as_bytes(), &[num(1.)]);
            assert!(
                matches!(res, Err(FormatError::NotEnoughArgs)),
                "{f}: {res:?}"
            );
        }
        for f in ["%1$%|%d", "%1$k|%d", "%d|%1$%|%d", "%d|%1$%|%1$d"] {
            let res = fmt(f.as_bytes(), &[num(4.)]);
            assert!(
                matches!(res, Err(FormatError::MixedPositional)),
                "{f}: {res:?}"
            );
        }
    }

    #[test]
    fn position_without_a_conversion_can_follow_plain_conversions() {
        assert_eq!(fmt(b"%d|%1$%|%1$k|", &[num(4.)]).unwrap(), "4|%|%1$k|");
    }

    #[test]
    fn plain_star_cannot_follow_a_position() {
        for f in ["%d|%1$*k", "%d|%1$.*%"] {
            let res = fmt(f.as_bytes(), &[num(4.), num(5.)]);
            assert!(
                matches!(res, Err(FormatError::MixedPositional)),
                "{f}: {res:?}"
            );
        }
        assert!(matches!(
            fmt(b"%d|%1$*5k", &[num(4.), num(5.)]),
            Err(FormatError::StarDigitsWithoutDollar)
        ));
    }

    #[test]
    fn position_zero_is_an_error_even_when_nothing_is_formatted() {
        for f in ["%0$s", "%00$s", "%$s", "%0$z", "%0$", "%*0$d", "%.*0$d"] {
            let res = fmt(f.as_bytes(), &[num(3.), num(42.)]);
            assert!(
                matches!(res, Err(FormatError::ZeroPosition)),
                "{f}: {res:?}"
            );
        }
    }

    #[test]
    fn digits_after_a_star_need_a_dollar() {
        for f in ["%*5d", "%.*5d", "%*05d", "%*0d", "%*5%", "%*5", "%1$*5d"] {
            for args in [&[][..], &[num(3.), num(42.)]] {
                if f.starts_with("%1$") && args.is_empty() {
                    continue;
                }
                let res = fmt(f.as_bytes(), args);
                assert!(
                    matches!(res, Err(FormatError::StarDigitsWithoutDollar)),
                    "{f}: {res:?}"
                );
            }
        }
        assert!(matches!(
            fmt(b"%*5$d", &[num(3.)]),
            Err(FormatError::NotEnoughArgs)
        ));
    }

    #[test]
    fn flags_may_follow_a_star() {
        assert_eq!(
            fmt(b"%*-d|%*+d|", &[num(5.), num(42.), num(5.), num(42.)]).unwrap(),
            "42   |  +42|"
        );
    }

    #[test]
    fn posix_mode_has_no_positions() {
        for f in ["%1$s", "%0$s", "%$s", "%*1$d", "%-1$d", "%5$", "%1$%"] {
            let res = fmt_mode(ExecMode::Posix, f.as_bytes(), &[num(3.)]);
            assert!(
                matches!(res, Err(FormatError::PosixPosition)),
                "{f}: {res:?}"
            );
        }
    }

    #[test]
    fn posix_mode_width_digits_replace_a_star() {
        let args = [num(3.), num(42.), num(7.)];
        let posix = |f| fmt_mode(ExecMode::Posix, f, &args).unwrap();
        assert_eq!(posix(b"%*5d|%d"), "   42|7");
        assert_eq!(posix(b"%*05d|%d"), "00042|7");
        assert_eq!(posix(b"%.*5d|%d"), "%.*5d|42");
        assert_eq!(posix(b"%.*1$d|%d"), "%.*1$d|42");
    }

    #[test]
    fn positional_star_takes_its_argument() {
        assert_eq!(fmt(b"%*1$d|", &[num(5.), num(3.)]).unwrap(), "    5|");
        assert_eq!(fmt(b"%*2$d|%d", &[num(5.), num(3.)]).unwrap(), "  5|3");
        assert_eq!(fmt(b"%1$*2$d|", &[num(5.), num(3.)]).unwrap(), "  5|");
        assert!(matches!(
            fmt(b"%1$*d|", &[num(5.), num(3.)]),
            Err(FormatError::MixedPositional)
        ));
    }

    #[test]
    fn width_or_precision_above_int_is_an_error() {
        assert!(matches!(
            fmt(b"%999999999999d|", &[num(1.)]),
            Err(FormatError::TooLarge)
        ));
        assert!(matches!(
            fmt(b"%.*s|", &[num(1e15), text(b"a")]),
            Err(FormatError::TooLarge)
        ));
        assert!(matches!(
            fmt(b"%.*d|", &[num(4_294_967_297.), num(1.)]),
            Err(FormatError::TooLarge)
        ));
        assert!(matches!(
            fmt(b"%*s|", &[num(-3e9), text(b"a")]),
            Err(FormatError::TooLarge)
        ));
        assert_eq!(fmt(b"%999999999999%|", &[]).unwrap(), "%|");
    }

    #[test]
    fn wide_numbers_are_not_limited() {
        let out = fmt(b"%1000001d|%-1000001x|", &[num(1.), num(255.)]).unwrap();
        assert_eq!(out.len(), 2_000_004);
        let (right, left) = out.split_at(1_000_002);
        assert!(right.starts_with(' ') && right.ends_with("1|"));
        assert!(left.starts_with("ff ") && left.ends_with(" |"));
    }

    #[test]
    fn zero_fill_goes_after_the_sign_and_prefix() {
        assert_eq!(
            fmt(
                b"%+06d|% 06d|%#08x|%011.2e",
                &[num(-5.), num(5.), num(255.), num(-1.5)]
            )
            .unwrap(),
            "-00005| 00005|0x0000ff|-001.50e+00"
        );
    }

    #[test]
    fn percent_and_unknown_conversions_match_gawk() {
        assert_eq!(fmt(b"%%|%5%|", &[]).unwrap(), "%|%|");
        assert_eq!(fmt(b"%z|", &[num(3.)]).unwrap(), "%z|");
        assert_eq!(
            fmt(b"%ld|%hd|%lld", &[num(1.), num(2.)]).unwrap(),
            "1|2|%lld"
        );
        assert_eq!(
            fmt(
                b"%zs|%jc|%tg|%ze",
                &[text(b"a"), num(66.), num(2.), num(3.)]
            )
            .unwrap(),
            "a|B|2|3.000000e+00"
        );
        assert_eq!(
            fmt(b"%ll%d|%lh|%z%|%jzthlL", &[num(3.)]).unwrap(),
            "%ll3|%lh|%|%jzthlL"
        );
        assert_eq!(fmt(b"%", &[]).unwrap(), "%");
        assert_eq!(fmt(b"%5", &[]).unwrap(), "%5");
    }

    #[test]
    fn extra_arguments_are_ignored() {
        assert_eq!(fmt(b"abc\n", &[num(1.), num(2.)]).unwrap(), "abc\n");
    }

    #[test]
    fn missing_arguments_are_an_error() {
        assert!(matches!(
            fmt(b"%s %s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
        assert!(matches!(
            fmt(b"%*d", &[num(3.)]),
            Err(FormatError::NotEnoughArgs)
        ));
        assert!(matches!(fmt(b"%d", &[]), Err(FormatError::NotEnoughArgs)));
    }

    #[test]
    fn huge_precision_is_exact_and_does_not_panic() {
        let out = fmt(b"%.70000f", &[num(1.)]).unwrap();
        assert_eq!(out.len(), 70_002);
        assert!(out.starts_with("1.") && out[2..].bytes().all(|b| b == b'0'));
        let out = fmt(b"%.*e", &[num(70_000.), num(1.)]).unwrap();
        assert!(out.starts_with("1.") && out.ends_with("e+00"));
        assert_eq!(out.len(), 70_002 + 4);
        assert_eq!(fmt(b"%.70000d", &[num(1.)]).unwrap().len(), 70_000);
        assert_eq!(fmt(b"%.70000g", &[num(1.)]).unwrap(), "1");
    }

    #[test]
    fn character_from_a_negative_number_is_nul() {
        assert_eq!(fmt_bytes(b"%c", &[num(-1.)]), vec![0]);
        assert_eq!(fmt_bytes(b"%c", &[num(-65.)]), vec![0]);
        // 2^63 has zero low 32 bits, and 2^64 + 4096 saturates to all ones.
        assert_eq!(
            fmt_bytes(b"%c", &[num(9_223_372_036_854_775_808.)]),
            vec![0]
        );
        assert_eq!(
            fmt_bytes(b"%c", &[num(18_446_744_073_709_555_712.)]),
            vec![0xff]
        );
    }

    #[test]
    fn numeric_character_is_the_low_bits_of_the_value() {
        assert_eq!(fmt_bytes(b"%c", &[num(4_294_967_361.)]), b"A");
        assert_eq!(fmt_bytes(b"%c", &[num(256.)]), "\u{100}".as_bytes());
        // 1e10 has no code point in its low 32 bits, so its low byte: NUL.
        assert_eq!(fmt_bytes(b"%c", &[num(1e10)]), vec![0]);
    }

    #[test]
    fn numeric_character_is_padded_like_a_string() {
        assert_eq!(
            fmt(b"%5c|%5c|", &[num(233.), text("\u{e9}".as_bytes())]).unwrap(),
            "    \u{e9}|    \u{e9}|"
        );
    }

    #[test]
    fn invalid_utf8_counts_one_character_per_byte() {
        assert_eq!(fmt_bytes(b"[%.0s]", &[text(b"\x80")]), b"[]");
        assert_eq!(fmt_bytes(b"[%.1s]", &[text(b"\xa35")]), b"[\xa3]");
        assert_eq!(fmt_bytes(b"[%3s]", &[text(b"\x80")]), b"[  \x80]");
        assert_eq!(fmt_bytes(b"[%3s]", &[text(b"\x80\x80")]), b"[ \x80\x80]");
        assert_eq!(fmt_bytes(b"[%.1s]", &[text(b"\xe3\x81")]), b"[\xe3]");
        assert_eq!(fmt_bytes(b"[%.2s]", &[text(b"\xe3\x81")]), b"[\xe3\x81]");
        assert_eq!(fmt_bytes(b"[%.2s]", &[text(b"\x80a")]), b"[\x80a]");
    }

    #[test]
    fn precision_ends_on_a_character_of_any_length() {
        let s = "a\u{e9}\u{3042}\u{1f600}\u{1f600}\u{1f600}z";
        for n in 0..=8 {
            let expected: String = s.chars().take(n).collect();
            let f = format!("%.{n}s");
            assert_eq!(fmt(f.as_bytes(), &[text(s.as_bytes())]).unwrap(), expected);
        }
        assert_eq!(fmt_bytes(b"%.2s", &[text(b"\xf0\x9f\x98a")]), b"\xf0\x9f");
        assert_eq!(fmt(b"%.3s|%.0s", &[num(12345.), num(1.)]).unwrap(), "123|");
        assert_eq!(fmt(b"%.2147483647s", &[text(b"ab")]).unwrap(), "ab");
    }

    #[test]
    fn character_from_an_invalid_lead_is_one_byte() {
        assert_eq!(fmt_bytes(b"%c", &[text(b"\xe9ab")]), b"\xe9");
        assert_eq!(fmt_bytes(b"%c", &[text(b"\xffabc")]), b"\xff");
        // An encoded surrogate is not a character.
        assert_eq!(fmt_bytes(b"%c", &[text(b"\xed\xa0\x80")]), b"\xed");
        assert_eq!(
            fmt_bytes(b"%c", &[text("\u{3042}x".as_bytes())]),
            "\u{3042}".as_bytes()
        );
        assert_eq!(fmt_bytes(b"%3c|", &[text(b"\xe9")]), b"  \xe9|");
    }

    #[test]
    fn infinity_and_nan_follow_the_case_of_the_conversion() {
        assert_eq!(
            fmt(
                b"%X|%x|%F|%d|",
                &[
                    num(f64::INFINITY),
                    num(f64::INFINITY),
                    num(f64::INFINITY),
                    num(f64::INFINITY)
                ]
            )
            .unwrap(),
            "+INF|+inf|+INF|+inf|"
        );
        assert_eq!(
            fmt(
                b"%X|%x|%F|%d|",
                &[num(f64::NAN), num(f64::NAN), num(f64::NAN), num(f64::NAN)]
            )
            .unwrap(),
            "+NAN|+nan|+NAN|+nan|"
        );
    }

    #[test]
    fn plain_star_and_positional_conversions_cannot_mix() {
        assert!(matches!(
            fmt(b"%1$s %*d|", &[text(b"a"), num(3.)]),
            Err(FormatError::MixedPositional)
        ));
        assert!(matches!(
            fmt(b"%*d %1$s|", &[num(3.), text(b"a")]),
            Err(FormatError::MixedPositional)
        ));
    }

    #[test]
    fn position_too_large_for_any_argument_is_missing() {
        assert!(matches!(
            fmt(b"%99999999999999999999$s|", &[text(b"a")]),
            Err(FormatError::NotEnoughArgs)
        ));
    }
}

#[test]
fn self_join_returns_error_with_span() {
    let src = r"
        function bad() { return join(self_id) }
        BEGIN { self_id = @concurrent bad() }
    ";
    with_vm(src, |intrp, bc| {
        let main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(child)) = intrp.poll(main, bc) else {
            panic!("expected child spawn");
        };
        expect_terminal(intrp.poll(main, bc));
        assert!(matches!(
            intrp.poll(child, bc),
            Err(InterpreterError::SelfJoin(_)),
        ));
    });
}

#[test]
fn invalid_and_double_join_return_invalid_task_error() {
    with_vm("BEGIN { join(0) }", |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        assert!(matches!(
            intrp.poll(t, bc),
            Err(InterpreterError::InvalidTask(_)),
        ));
    });

    with_vm("BEGIN { join(42) }", |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        assert!(matches!(
            intrp.poll(t, bc),
            Err(InterpreterError::InvalidTask(_)),
        ));
    });

    let src = r"
        function f() { return 7 }
        BEGIN { t = @concurrent f(); join(t); join(t) }
    ";
    with_vm(src, |intrp, bc| {
        let main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(child)) = intrp.poll(main, bc) else {
            panic!("expected child spawn");
        };
        expect_terminal(intrp.poll(child, bc));
        assert!(matches!(
            intrp.poll(main, bc),
            Err(InterpreterError::InvalidTask(_)),
        ));
    });
}

#[test]
fn joining_task_after_next_or_nextfile_yields_unassigned() {
    let src = r#"
        function bail_next() { next }
        function bail_nextfile() { nextfile }
        BEGIN {
            t1 = @concurrent bail_next()
            t2 = @concurrent bail_nextfile()
        }
        ENDFILE { print "[" join(t1) "][" join(t2) "]" }
        END { join(t1) }
    "#;
    with_vm(src, |intrp, bc| {
        let mut main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(c1)) = intrp.poll(main, bc) else {
            panic!("expected c1 spawn");
        };
        let Ok(Signal::Spawn(c2)) = intrp.poll(main, bc) else {
            panic!("expected c2 spawn");
        };
        expect_terminal(intrp.poll(main, bc));
        expect_terminal(intrp.poll(c1, bc));
        expect_terminal(intrp.poll(c2, bc));

        main.recycle(intrp, bc.end_file_code()).unwrap();
        let (req, text) = expect_write(intrp.poll(main, bc));
        assert_eq!(text, "[][]\n");
        finish_write(intrp, main, req);
        expect_terminal(intrp.poll(main, bc));

        // Joining `t1` consumed its finished entry, so joining it again fails.
        main.recycle(intrp, bc.end_code()).unwrap();
        assert!(matches!(
            intrp.poll(main, bc),
            Err(InterpreterError::InvalidTask(_)),
        ));
    });
}

#[test]
fn concurrent_duplicate_join_returns_invalid_task_error() {
    let src = r"
        function worker() { yield(); return 1 }
        function waiter() { print join(t) }
        BEGIN {
            t = @concurrent worker()
            w1 = @concurrent waiter()
            w2 = @concurrent waiter()
            w3 = @concurrent waiter()
        }
    ";
    with_vm(src, |intrp, bc| {
        let main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(worker)) = intrp.poll(main, bc) else {
            panic!("expected worker spawn");
        };
        let Ok(Signal::Spawn(w1)) = intrp.poll(main, bc) else {
            panic!("expected w1 spawn");
        };
        let Ok(Signal::Spawn(w2)) = intrp.poll(main, bc) else {
            panic!("expected w2 spawn");
        };
        let Ok(Signal::Spawn(w3)) = intrp.poll(main, bc) else {
            panic!("expected w3 spawn");
        };
        expect_terminal(intrp.poll(main, bc));

        // First waiter parks on `worker`, marking it awaited.
        assert!(matches!(intrp.poll(w1, bc), Ok(Signal::Wait)));
        // Second concurrent waiter fails immediately instead of parking.
        assert!(matches!(
            intrp.poll(w2, bc),
            Err(InterpreterError::InvalidTask(_)),
        ));

        // Finishing `worker` eagerly resolves `w1`'s join and removes `worker`,
        // so `w3` cannot join it afterwards.
        expect_yield(intrp.poll(worker, bc));
        assert!(matches!(
            intrp.poll(worker, bc),
            Ok(Signal::Terminal(CtrlSig::End, Some(woken))) if woken == w1,
        ));
        assert!(matches!(
            intrp.poll(w3, bc),
            Err(InterpreterError::InvalidTask(_)),
        ));

        let (req, text) = expect_write(intrp.poll(w1, bc));
        assert_eq!(text, "1\n");
        finish_write(intrp, w1, req);
        expect_terminal(intrp.poll(w1, bc));
    });
}

#[test]
fn eager_join_in_nested_call_respects_register_offset() {
    let src = r"
        function worker() { yield(); return 35 }
        function inner(a, b) { return a + join(t) + b }
        function outer(x) { return inner(x, 5) }
        BEGIN {
            t = @concurrent worker()
            print outer(2)
        }
    ";
    with_vm(src, |intrp, bc| {
        let main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(worker)) = intrp.poll(main, bc) else {
            panic!("expected worker spawn");
        };
        assert!(matches!(intrp.poll(main, bc), Ok(Signal::Wait)));
        expect_yield(intrp.poll(worker, bc));
        assert!(matches!(
            intrp.poll(worker, bc),
            Ok(Signal::Terminal(CtrlSig::End, Some(woken))) if woken == main,
        ));
        let (req, text) = expect_write(intrp.poll(main, bc));
        assert_eq!(text, "42\n");
        finish_write(intrp, main, req);
        expect_terminal(intrp.poll(main, bc));
    });
}

#[test]
fn recycle_reslots_inflight_io_and_invalidates_old_generation() {
    with_vm(r#"BEGIN { print "x" }"#, |intrp, bc| {
        let mut t = intrp.spawn(bc.begin_code());
        let old = t;
        let (IoRequest::Write { id, buf }, _) = expect_write(intrp.poll(t, bc)) else {
            unreachable!()
        };

        t.recycle(intrp, bc.begin_code()).unwrap();
        assert_ne!(t, old);
        assert_eq!(intrp.complete_write(Some(old), id, Ok(buf)).unwrap(), None);

        let (req, text) = expect_write(intrp.poll(t, bc));
        assert_eq!(text, "x\n");
        finish_write(intrp, t, req);
        expect_terminal(intrp.poll(t, bc));
    });
}

#[test]
#[should_panic(expected = "waiting on join")]
fn polling_task_waiting_on_join_panics() {
    let src = r"
        function worker() { yield(); return 1 }
        BEGIN { t = @concurrent worker(); join(t) }
    ";
    with_vm(src, |intrp, bc| {
        let main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(_)) = intrp.poll(main, bc) else {
            panic!("expected worker spawn");
        };
        assert!(matches!(intrp.poll(main, bc), Ok(Signal::Wait)));
        let _ = intrp.poll(main, bc);
    });
}

#[test]
fn joining_task_without_explicit_return_value_succeeds() {
    let src = r#"
        function noop() { return }
        BEGIN { t = @concurrent noop(); print "[" join(t) "]" }
    "#;
    with_vm(src, |intrp, bc| {
        let main = intrp.spawn(bc.begin_code());
        let Ok(Signal::Spawn(child)) = intrp.poll(main, bc) else {
            panic!("expected child spawn");
        };
        expect_terminal(intrp.poll(child, bc));
        let (req, text) = expect_write(intrp.poll(main, bc));
        assert_eq!(text, "[]\n");
        finish_write(intrp, main, req);
        expect_terminal(intrp.poll(main, bc));
    });
}

fn collect_sans_io_records(
    intrp: &mut Interpreter,
    bc: &Bytecode,
    input: &[u8],
    chunk_size: usize,
) -> Vec<(String, String)> {
    let mut t = intrp.spawn(bc.begin_code());
    expect_terminal(intrp.poll(t, bc));

    let stdin = intrp.select_stdin().expect("stdin open");
    let mut chunks = input.chunks(chunk_size.max(1));
    let mut records = Vec::new();
    loop {
        t.recycle(intrp, bc.rules_code()).unwrap();
        loop {
            match intrp.poll(t, bc).unwrap() {
                Signal::Terminal(CtrlSig::End, None) => {
                    let rec = String::from_utf8(intrp.vm.record.raw().to_vec()).unwrap();
                    let rt = intrp.vm.symbols.rt.to_string();
                    records.push((rec, rt));
                    break;
                }
                Signal::Terminal(CtrlSig::NextFile, None) => return records,
                Signal::Suspend(IoRequest::Read { id, mut buf }) => {
                    assert_eq!(id, stdin);
                    assert!(buf.capacity() >= 8 * 1024);
                    if let Some(chunk) = chunks.next() {
                        buf.extend_from_slice(chunk);
                    }
                    assert_eq!(intrp.complete_read(id, Ok(buf))[..], [t]);
                }
                other => panic!("unexpected poll signal: {other:?}"),
            }
        }
    }
}

#[test]
fn read_record_splits_across_arbitrary_chunk_boundaries() {
    for chunk_size in [1, 2, 3, 7, 64] {
        with_vm(r#"BEGIN { RS = "🤪" } {}"#, |intrp, bc| {
            let got =
                collect_sans_io_records(intrp, bc, "alpha🤪beta🤪gamma".as_bytes(), chunk_size);
            assert_eq!(
                got,
                vec![
                    ("alpha".into(), "🤪".into()),
                    ("beta".into(), "🤪".into()),
                    ("gamma".into(), String::new()),
                ],
            );
        });

        with_vm(r#"BEGIN { RS = "\n+" } {}"#, |intrp, bc| {
            let got = collect_sans_io_records(intrp, bc, b"a\n\n\nb\n\nc", chunk_size);
            assert_eq!(
                got,
                vec![
                    ("a".into(), "\n\n\n".into()),
                    ("b".into(), "\n\n".into()),
                    ("c".into(), String::new()),
                ],
            );
        });

        with_vm(r#"BEGIN { RS = "" } {}"#, |intrp, bc| {
            let got = collect_sans_io_records(intrp, bc, b"\n\n\na\nb\n\n\nc\n", chunk_size);
            assert_eq!(
                got,
                vec![("a\nb".into(), "\n\n\n".into()), ("c".into(), "\n".into()),],
            );
        });
    }
}

#[test]
fn read_record_reuses_and_lends_input_buffer() {
    with_vm("{}", |intrp, bc| {
        let stdin = intrp.select_stdin().unwrap();
        let mut t = intrp.spawn(bc.rules_code());

        let Signal::Suspend(IoRequest::Read { id, mut buf }) = intrp.poll(t, bc).unwrap() else {
            panic!("expected initial Read");
        };
        assert_eq!(id, stdin);
        let id1 = (buf.as_ptr(), buf.capacity());
        buf.extend_from_slice(b"only\npart");
        assert_eq!(intrp.complete_read(id, Ok(buf))[..], [t]);

        assert!(matches!(
            intrp.poll(t, bc).unwrap(),
            Signal::Terminal(CtrlSig::End, None),
        ));
        assert_eq!(intrp.vm.record.raw(), b"only");

        t.recycle(intrp, bc.rules_code()).unwrap();
        let Signal::Suspend(IoRequest::Read { id, buf: buf2 }) = intrp.poll(t, bc).unwrap() else {
            panic!("expected second Read");
        };
        assert_eq!(id, stdin);
        assert_eq!((buf2.as_ptr(), buf2.capacity()), id1);
        assert_eq!(buf2, b"part");
    });
}

#[test]
fn read_record_resets_scan_cursor_when_rs_changes_mid_read() {
    with_vm("{}", |intrp, bc| {
        let stdin = intrp.select_stdin().unwrap();
        let t = intrp.spawn(bc.rules_code());

        let Signal::Suspend(IoRequest::Read { id, mut buf }) = intrp.poll(t, bc).unwrap() else {
            panic!("expected initial Read");
        };
        assert_eq!(id, stdin);
        buf.extend_from_slice(b"first:second");
        assert_eq!(intrp.complete_read(id, Ok(buf))[..], [t]);

        // No `\n` yet, so the scan cursor advances past `first:second`.
        let Signal::Suspend(IoRequest::Read { id, buf: buf2 }) = intrp.poll(t, bc).unwrap() else {
            panic!("expected second Read");
        };

        // Changing `RS` mid-read must reset the scan cursor and find `:` in the
        // already-buffered chunk.
        intrp.vm.symbols.rs = crate::vm::types::Value::new_str(b":");
        assert_eq!(intrp.complete_read(id, Ok(buf2))[..], [t]);
        assert!(matches!(
            intrp.poll(t, bc).unwrap(),
            Signal::Terminal(CtrlSig::End, None),
        ));
        assert_eq!(intrp.vm.record.raw(), b"first");
        assert_eq!(intrp.vm.symbols.rt.to_string(), ":");
    });
}

#[test]
fn stale_read_completion_does_not_land_in_reused_stream_slot() {
    with_vm("{}", |intrp, bc| {
        let s1 = intrp.open_input_stream();
        let mut t = intrp.spawn(bc.rules_code());

        let Signal::Suspend(IoRequest::Read { id, buf: mut buf1 }) = intrp.poll(t, bc).unwrap()
        else {
            panic!("expected Read on s1");
        };
        assert_eq!(id, s1);

        // Close s1 and open s2, reusing the freed slot with a new generation.
        t.recycle(intrp, bc.rules_code()).unwrap();
        intrp.close_input_stream(s1);
        let s2 = intrp.open_input_stream();
        assert_eq!(s1.slot(), s2.slot());
        assert_ne!(s1, s2);

        let Signal::Suspend(IoRequest::Read { id: id2, buf: mut buf2 }) =
            intrp.poll(t, bc).unwrap()
        else {
            panic!("expected Read on s2");
        };
        assert_eq!(id2, s2);

        // Late completion for s1 must be ignored and must not wake t or corrupt s2.
        buf1.extend_from_slice(b"stale\n");
        assert!(intrp.complete_read(s1, Ok(buf1)).is_empty());

        buf2.extend_from_slice(b"fresh\n");
        assert_eq!(intrp.complete_read(s2, Ok(buf2))[..], [t]);
        assert!(matches!(
            intrp.poll(t, bc).unwrap(),
            Signal::Terminal(CtrlSig::End, None),
        ));
        assert_eq!(intrp.vm.record.raw(), b"fresh");
    });
}

#[test]
fn abort_live_tasks_clears_read_waiter() {
    with_vm("{}", |intrp, bc| {
        let stdin = intrp.select_stdin().unwrap();
        let bg = intrp.spawn(bc.rules_code());
        intrp.tasks[bg.0].state = super::TaskState::Running;

        let Signal::Suspend(IoRequest::Read { id, mut buf }) = intrp.poll(bg, bc).unwrap() else {
            panic!("expected Read on stdin");
        };
        assert_eq!(id, stdin);

        intrp.abort_live_tasks().unwrap();

        let root = intrp.spawn(bc.rules_code());
        assert!(matches!(intrp.poll(root, bc).unwrap(), Signal::Wait));

        buf.extend_from_slice(b"ok\n");
        assert_eq!(intrp.complete_read(stdin, Ok(buf))[..], [root]);
        assert!(matches!(
            intrp.poll(root, bc).unwrap(),
            Signal::Terminal(CtrlSig::End, None),
        ));
        assert_eq!(intrp.vm.record.raw(), b"ok");
    });
}

#[test]
fn finished_task_is_kept_only_if_its_handle_is_used() {
    for (src, kept) in [
        ("function f() { return 1 } BEGIN { @concurrent f() }", 0),
        ("function f() { return 1 } BEGIN { t = @concurrent f() }", 1),
    ] {
        with_vm(src, |intrp, bc| {
            let main = intrp.spawn(bc.begin_code());
            let Ok(Signal::Spawn(child)) = intrp.poll(main, bc) else {
                panic!("expected child spawn");
            };
            assert!(intrp.has_live_tasks());
            expect_terminal(intrp.poll(main, bc));
            expect_terminal(intrp.poll(child, bc));
            assert!(!intrp.has_live_tasks());
            assert_eq!(intrp.tasks.len(), 1 + kept, "{src}");
        });
    }
}

fn expect_request(res: crate::vm::Result<Signal>) -> IoRequest {
    match res {
        Ok(Signal::Suspend(req)) => req,
        other => panic!("expected the task to suspend, got {other:?}"),
    }
}

fn expect_open(res: crate::vm::Result<Signal>) -> StreamId {
    match expect_request(res) {
        IoRequest::Open { id, .. } => id,
        other => panic!("expected an open, got {other:?}"),
    }
}

fn expect_read(res: crate::vm::Result<Signal>) -> (StreamId, Vec<u8>) {
    match expect_request(res) {
        IoRequest::Read { id, buf } => (id, buf),
        other => panic!("expected a read, got {other:?}"),
    }
}

#[test]
fn getline_reads_only_when_no_record_is_buffered() {
    let source = r#"BEGIN { while ((r = getline l < "f") > 0) print l; print r }"#;
    with_vm(source, |intrp, bc| {
        let t = intrp.spawn(bc.begin_code());
        let print = |intrp: &mut Interpreter, expected: &str| {
            let (req, text) = expect_write(intrp.poll(t, bc));
            assert_eq!(text, expected);
            finish_write(intrp, t, req);
        };
        let answer = |intrp: &mut Interpreter, input: &[u8]| {
            let (id, mut buf) = expect_read(intrp.poll(t, bc));
            buf.extend_from_slice(input);
            assert_eq!(intrp.complete_read(id, Ok(buf))[..], [t]);
        };

        let id = expect_open(intrp.poll(t, bc));
        assert_eq!(intrp.complete_open(id, Ok(()))[..], [t]);
        answer(intrp, b"one\ntwo\nthr");
        print(intrp, "one\n");
        print(intrp, "two\n");
        answer(intrp, b"ee");
        answer(intrp, b"");
        print(intrp, "three\n");
        print(intrp, "0\n");
        expect_terminal(intrp.poll(t, bc));
    });
}

#[test]
fn getline_returns_minus_one_when_its_requests_fail() {
    let source = r#"BEGIN { l = "old"; print getline l < "f", l; print getline l < "f", l }"#;
    with_vm(source, |intrp, bc| {
        let failed = || io::Error::from(io::ErrorKind::PermissionDenied);
        let t = intrp.spawn(bc.begin_code());
        let first = expect_open(intrp.poll(t, bc));
        assert_eq!(intrp.complete_open(first, Err(failed()))[..], [t]);
        let (req, text) = expect_write(intrp.poll(t, bc));
        assert_eq!(text, "-1 old\n");
        finish_write(intrp, t, req);

        let second = expect_open(intrp.poll(t, bc));
        assert_ne!(first, second);
        assert_eq!(intrp.complete_open(second, Ok(()))[..], [t]);
        let (id, _) = expect_read(intrp.poll(t, bc));
        assert_eq!(intrp.complete_read(id, Err(failed()))[..], [t]);
        let (req, text) = expect_write(intrp.poll(t, bc));
        assert_eq!(text, "-1 old\n");
        finish_write(intrp, t, req);
        expect_terminal(intrp.poll(t, bc));
    });
}

#[test]
fn tasks_can_wait_for_the_same_stream() {
    let source = r#"BEGIN { getline x < "f"; print x }"#;
    with_vm(source, |intrp, bc| {
        let [a, b] = [(); 2].map(|()| intrp.spawn(bc.begin_code()));
        let id = expect_open(intrp.poll(a, bc));
        assert!(matches!(intrp.poll(b, bc), Ok(Signal::Wait)));
        assert_eq!(intrp.complete_open(id, Ok(()))[..], [a, b]);

        let (id, mut buf) = expect_read(intrp.poll(a, bc));
        assert!(matches!(intrp.poll(b, bc), Ok(Signal::Wait)));
        buf.extend_from_slice(b"one\ntwo\n");
        assert_eq!(intrp.complete_read(id, Ok(buf))[..], [a, b]);
        assert_eq!(expect_write(intrp.poll(a, bc)).1, "one\n");
        assert_eq!(expect_write(intrp.poll(b, bc)).1, "two\n");
    });
}

#[test]
fn task_waiting_for_a_failed_open_tries_again() {
    let source = r#"BEGIN { print getline x < "f" }"#;
    with_vm(source, |intrp, bc| {
        let [a, b] = [(); 2].map(|()| intrp.spawn(bc.begin_code()));
        let id = expect_open(intrp.poll(a, bc));
        assert!(matches!(intrp.poll(b, bc), Ok(Signal::Wait)));
        let failed = io::ErrorKind::NotFound.into();
        assert_eq!(intrp.complete_open(id, Err(failed))[..], [a, b]);
        assert_eq!(expect_write(intrp.poll(a, bc)).1, "-1\n");
        assert_ne!(expect_open(intrp.poll(b, bc)), id);
    });
}
