// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::File,
    io::{self, Result},
    mem::take,
    rc::Rc,
};

use bumpalo::Bump;
use interpreter::{CodeGen, ExecMode, Interpreter};
use parser::{FileCache, Parser};

use super::*;

#[derive(Default)]
struct MockState {
    submitted: Vec<Vec<u8>>,
    submitted_bufs: Vec<(usize, usize)>,
    pending: VecDeque<(StreamId, Vec<u8>, Option<TaskId>)>,
    pending_reads: VecDeque<(StreamId, Vec<u8>)>,
    input_chunks: VecDeque<Vec<u8>>,
    delayed_input: Option<(usize, Vec<u8>)>,
    ready: VecDeque<Completion>,
    fail_kind: Option<io::ErrorKind>,
}

#[derive(Clone, Default)]
struct MockDispatch(Rc<RefCell<MockState>>);

impl MockDispatch {
    fn make_write_result(fail_kind: Option<io::ErrorKind>, buf: Vec<u8>) -> Result<Vec<u8>> {
        fail_kind.map_or(Ok(buf), |k| Err(io::Error::from(k)))
    }

    fn flush_pending_to_ready(&self) {
        let mut st = self.0.borrow_mut();
        let fail = st.fail_kind;
        while let Some((stream, buf, task)) = st.pending.pop_front() {
            st.ready.push_back(Completion::Write {
                stream,
                task,
                res: Self::make_write_result(fail, buf),
            });
        }
    }

    fn push_input(&self, chunk: &[u8]) {
        let mut st = self.0.borrow_mut();
        if let Some((stream, mut buf)) = st.pending_reads.pop_front() {
            buf.extend_from_slice(chunk);
            st.ready
                .push_back(Completion::Read { stream, res: Ok(buf) });
        } else {
            st.input_chunks.push_back(chunk.to_vec());
        }
    }
}

impl IoDispatch for MockDispatch {
    fn register_file(&mut self, _id: StreamId, _file: File) {}

    fn unregister(&mut self, _id: StreamId) {}

    fn close_inputs(&mut self) {}

    fn submit(&mut self, req: IoRequest, task: Option<TaskId>) {
        let mut st = self.0.borrow_mut();
        match req {
            IoRequest::Write { id, buf } => {
                st.submitted.push(buf.clone());
                st.submitted_bufs
                    .push((buf.as_ptr() as usize, buf.capacity()));
                st.pending.push_back((id, buf, task));
            }
            IoRequest::Read { id, mut buf } => {
                if let Some(chunk) = st.input_chunks.pop_front() {
                    buf.extend_from_slice(&chunk);
                    st.ready
                        .push_back(Completion::Read { stream: id, res: Ok(buf) });
                } else {
                    st.pending_reads.push_back((id, buf));
                }
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    fn complete(&mut self) -> Result<Option<Completion>> {
        let mut st = self.0.borrow_mut();
        if let Some(done) = st.ready.pop_front() {
            return Ok(Some(done));
        }
        if let Some((stream, buf, task)) = st.pending.pop_front() {
            let fail = st.fail_kind;
            return Ok(Some(Completion::Write {
                stream,
                task,
                res: Self::make_write_result(fail, buf),
            }));
        }
        if st
            .delayed_input
            .as_ref()
            .is_some_and(|(n, _)| st.submitted.len() >= *n)
            && let Some((_, chunk)) = st.delayed_input.take()
        {
            st.input_chunks.push_back(chunk);
        }
        if let Some((stream, mut buf)) = st.pending_reads.pop_front()
            && let Some(chunk) = st.input_chunks.pop_front()
        {
            buf.extend_from_slice(&chunk);
            return Ok(Some(Completion::Read { stream, res: Ok(buf) }));
        }
        Ok(None)
    }

    fn try_complete(&mut self) -> Result<Option<Completion>> {
        Ok(self.0.borrow_mut().ready.pop_front())
    }
}

fn with_async_rt_queue(
    source: &str,
    tty: bool,
    queue: &[ArgQueueItem],
    dispatch: MockDispatch,
    f: impl FnOnce(&mut AwkRt<'_, '_, AsyncDriver<MockDispatch>>, &MockDispatch),
) {
    let arena = Bump::new();
    let mut parser = Parser::new(&arena, false);
    let ast = parser
        .parse(FileCache::Cli(0), source.as_bytes())
        .expect("parse");
    let mut cg = CodeGen::new(&arena);
    cg.lower_ast(ast).expect("lower");
    let metadata = take(&mut ast.loc_metadata);
    let diagnostics = take(&mut ast.diagnostics);
    let bc = cg.bytecode();
    let mut intrp = Interpreter::new(ExecMode::Uu, cg, metadata);
    let driver = AsyncDriver::new(dispatch.clone());
    let mut rt = AwkRt::new(&mut intrp, bc, queue, driver, diagnostics);
    rt.intrp.set_stdout_tty(tty);
    f(&mut rt, &dispatch);
}

fn with_async_rt(
    source: &str,
    tty: bool,
    dispatch: MockDispatch,
    f: impl FnOnce(&mut AwkRt<'_, '_, AsyncDriver<MockDispatch>>, &MockDispatch),
) {
    with_async_rt_queue(source, tty, &[], dispatch, f);
}

#[test]
fn spawned_task_submits_io_before_chunk_returns() {
    let src = r#"
            function bg() { print "bg" }
            BEGIN { @concurrent bg() }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        rt.begin_event_loop().unwrap();
        {
            let st = dispatch.0.borrow();
            assert_eq!(st.submitted, vec![b"bg\n".to_vec()]);
            assert_eq!(
                st.pending.len(),
                1,
                "I/O should be in flight, not blocked on",
            );
        }
        rt.flush_streams().unwrap();
        assert!(dispatch.0.borrow().pending.is_empty());
    });
}

#[test]
fn recursive_spawn_post_root_turn_is_bounded() {
    let src = r"
            function f() { @concurrent f() }
            BEGIN { @concurrent f() }
        ";
    with_async_rt(src, true, MockDispatch::default(), |rt, _| {
        rt.begin_event_loop().unwrap();
        assert_eq!(rt.driver.ready.len(), 1);
    });
}

#[test]
fn yield_drains_multiple_completions_before_rotating() {
    // `BEGIN` spawns `a` and `b`, whose initial writes remain in flight.
    // Both completions then become ready together before `ENDFILE` yields,
    // so `yield()` must drain both and run `a` and `b` before `"main\n"`.
    let src = r#"
            function w(tag) { print tag; print tag "_done" }
            BEGIN {
                a = @concurrent w("a")
                b = @concurrent w("b")
            }
            ENDFILE {
                yield()
                print "main"
                join(a)
                join(b)
            }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        rt.begin_event_loop().unwrap();
        assert_eq!(dispatch.0.borrow().pending.len(), 2);
        dispatch.flush_pending_to_ready();

        rt.end_file_event_loop().unwrap();
        let submitted: Vec<String> = dispatch
            .0
            .borrow()
            .submitted
            .iter()
            .map(|b| String::from_utf8(b.clone()).unwrap())
            .collect();
        assert_eq!(
            submitted,
            vec!["a\n", "b\n", "a_done\n", "b_done\n", "main\n"],
        );
    });
}

#[test]
fn flush_streams_propagates_driver_write_error() {
    let dispatch = MockDispatch::default();
    dispatch.0.borrow_mut().fail_kind = Some(io::ErrorKind::StorageFull);
    with_async_rt(r#"BEGIN { print "buffered" }"#, false, dispatch, |rt, _| {
        rt.begin_event_loop().unwrap();
        let err = rt.flush_streams().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    });
}

#[test]
fn disjoint_join_cycle_does_not_hang_chunk() {
    let src = r"
            function a() { return join(tb) }
            function b() { return join(ta) }
            BEGIN {
                ta = @concurrent a()
                tb = @concurrent b()
            }
            ENDFILE { join(ta) }
        ";
    with_async_rt(src, true, MockDispatch::default(), |rt, _| {
        rt.begin_event_loop().unwrap();
        assert!(rt.driver.ready.is_empty());

        rt.main_task
            .recycle(rt.intrp, rt.bc.end_file_code())
            .unwrap();
        assert!(matches!(
            rt.intrp.poll(rt.main_task, &rt.bc),
            Err(InterpreterError::InvalidTask(_)),
        ));
    });
}

#[test]
fn abandoning_root_unawaits_its_join_target() {
    let src = r"
            function worker() { yield(); return 7 }
            function bail() { next }
            BEGIN {
                t = @concurrent worker()
                @concurrent bail()
                join(t)
            }
            ENDFILE { print join(t) }
        ";
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        assert!(rt.begin_event_loop().is_err());

        rt.end_file_event_loop().unwrap();
        assert_eq!(dispatch.0.borrow().submitted, vec![b"7\n".to_vec()]);
    });
}

#[test]
fn task_calling_nextfile_while_awaited_by_root_consumes_its_join() {
    let src = r#"
            function skip() { yield(); nextfile }
            BEGINFILE {
                t = @concurrent skip()
                join(t)
                print "unreachable"
            }
            ENDFILE { join(t) }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        assert!(rt.begin_file_event_loop(None, Ok(None)).unwrap());
        assert_eq!(dispatch.0.borrow().submitted, Vec::<Vec<u8>>::new());

        rt.main_task
            .recycle(rt.intrp, rt.bc.end_file_code())
            .unwrap();
        assert!(matches!(
            rt.intrp.poll(rt.main_task, &rt.bc),
            Err(InterpreterError::InvalidTask(_)),
        ));
    });
}

#[test]
fn abandoning_root_mid_io_keeps_background_io_in_flight_and_ignores_late_completion() {
    let src = r#"
            function bg() { print "bg_1"; print "bg_2" }
            function bail() { yield(); nextfile }
            BEGINFILE {
                b = @concurrent bg()
                @concurrent bail()
                print "root_1"
                print "unreachable"
            }
            ENDFILE {
                print "endfile"
                join(b)
            }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        let old_main = rt.main_task;
        assert!(rt.begin_file_event_loop(None, Ok(None)).unwrap());
        assert_ne!(rt.main_task, old_main);
        assert_eq!(
            rt.driver.inflight_writes, 2,
            "abandon must not block draining in-flight I/O",
        );
        assert_eq!(dispatch.0.borrow().pending.len(), 2);

        // Both completions (including the abandoned `old_main` write) arrive together.
        dispatch.flush_pending_to_ready();
        rt.end_file_event_loop().unwrap();
        rt.flush_streams().unwrap();
        assert_eq!(rt.driver.inflight_writes, 0);

        let submitted: Vec<String> = dispatch
            .0
            .borrow()
            .submitted
            .iter()
            .map(|b| String::from_utf8(b.clone()).unwrap())
            .collect();
        assert_eq!(submitted, vec!["root_1\n", "bg_1\n", "endfile\n", "bg_2\n"]);
    });
}

#[test]
fn sibling_waiter_receives_unassigned_after_nextfile() {
    let src = r#"
            function skip() { yield(); nextfile }
            function waiter() { print "w:[" join(t) "]" }
            BEGINFILE {
                t = @concurrent skip()
                w = @concurrent waiter()
                yield()
                yield()
                print "unreachable"
            }
            ENDFILE { join(w) }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        assert!(rt.begin_file_event_loop(None, Ok(None)).unwrap());
        rt.end_file_event_loop().unwrap();
        assert_eq!(dispatch.0.borrow().submitted, vec![b"w:[]\n".to_vec()]);
    });
}

fn submitted_strings(dispatch: &MockDispatch) -> Vec<String> {
    dispatch
        .0
        .borrow()
        .submitted
        .iter()
        .map(|b| String::from_utf8(b.clone()).unwrap())
        .collect()
}

#[test]
fn eof_drains_inflight_tasks_before_and_after_end() {
    let src = r#"
            function pre() { print "pre_1"; print "pre_2"; return 42 }
            function post() { print "post_1"; print "post_2" }
            BEGIN { t = @concurrent pre() }
            END {
                print "end:" join(t)
                @concurrent post()
            }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        rt.begin_event_loop().unwrap();
        assert_eq!(submitted_strings(dispatch), vec!["pre_1\n"]);
        assert_eq!(rt.driver.inflight_writes, 1);

        let code = rt.run_end(EndCause::Eof).unwrap();
        assert_eq!(code, None);
        rt.flush_streams().unwrap();
        assert_eq!(rt.driver.inflight_writes, 0);
        assert_eq!(
            submitted_strings(dispatch),
            vec!["pre_1\n", "pre_2\n", "end:42\n", "post_1\n", "post_2\n"],
        );
    });
}

#[test]
fn bare_exit_aborts_inflight_and_ready_tasks_before_end() {
    let src = r#"
            function io_bg() { print "io_1"; print "io_2" }
            function ready_bg() { yield(); print "ready" }
            BEGIN {
                @concurrent io_bg()
                @concurrent ready_bg()
            }
            END {
                yield()
                print "end"
            }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        rt.begin_event_loop().unwrap();
        assert_eq!(rt.driver.inflight_writes, 1);
        assert_eq!(rt.driver.ready.len(), 1);

        let code = rt.run_end(EndCause::Exit(None)).unwrap();
        assert_eq!(code, Some(0));
        rt.flush_streams().unwrap();
        assert_eq!(rt.driver.inflight_writes, 0);
        assert!(rt.driver.ready.is_empty());
        assert_eq!(submitted_strings(dispatch), vec!["io_1\n", "end\n"]);
    });
}

#[test]
fn pre_end_drain_task_exit_aborts_siblings_and_sets_status() {
    let src = r#"
            function exiter() { yield(); exit 7 }
            function sibling() { yield(); yield(); print "sibling" }
            BEGIN {
                @concurrent exiter()
                @concurrent sibling()
            }
            END { print "end" }
        "#;
    with_async_rt(src, true, MockDispatch::default(), |rt, dispatch| {
        rt.begin_event_loop().unwrap();
        let code = rt.run_end(EndCause::Eof).unwrap();
        assert_eq!(code, Some(7));
        rt.flush_streams().unwrap();
        assert_eq!(submitted_strings(dispatch), vec!["end\n"]);
    });
}

#[test]
fn post_end_drain_task_exit_aborts_siblings_and_respects_status() {
    let src_keep = r#"
            function exiter() { yield(); exit }
            function sibling() { yield(); yield(); print "sibling" }
            END {
                @concurrent exiter()
                @concurrent sibling()
            }
        "#;
    with_async_rt(src_keep, true, MockDispatch::default(), |rt, dispatch| {
        let code = rt.run_end(EndCause::Exit(Some(4))).unwrap();
        assert_eq!(code, Some(4));
        rt.flush_streams().unwrap();
        assert_eq!(submitted_strings(dispatch), Vec::<String>::new());
    });

    let src_override = r#"
            function exiter() { yield(); exit 9 }
            function sibling() { yield(); yield(); print "sibling" }
            END {
                @concurrent exiter()
                @concurrent sibling()
            }
        "#;
    with_async_rt(
        src_override,
        true,
        MockDispatch::default(),
        |rt, dispatch| {
            let code = rt.run_end(EndCause::Exit(Some(4))).unwrap();
            assert_eq!(code, Some(9));
            rt.flush_streams().unwrap();
            assert_eq!(submitted_strings(dispatch), Vec::<String>::new());
        },
    );
}

#[test]
fn eof_join_cycle_returns_deadlock() {
    let src = r"
            function a() { return join(tb) }
            function b() { return join(ta) }
            BEGIN {
                ta = @concurrent a()
                tb = @concurrent b()
            }
        ";
    with_async_rt(src, true, MockDispatch::default(), |rt, _| {
        rt.begin_event_loop().unwrap();
        let Err(RtStop::Error(err)) = rt.run_end(EndCause::Eof) else {
            panic!("expected a fatal error");
        };
        assert!(err.to_string().contains("fatal: all tasks are blocked"));
    });
}

#[test]
fn async_driver_reuses_returned_write_buffers() {
    let long = "a".repeat(300);
    let src = format!(
        r#"
            BEGIN {{ print "{long}"; print "second" }}
            ENDFILE {{ print "third" }}
        "#
    );
    with_async_rt(&src, true, MockDispatch::default(), |rt, dispatch| {
        rt.begin_event_loop().unwrap();
        rt.end_file_event_loop().unwrap();
        let bufs = &dispatch.0.borrow().submitted_bufs;
        assert_eq!(bufs.len(), 3);
        assert!(bufs[0].1 >= 301);
        assert_eq!(bufs[1], bufs[0]);
        assert_eq!(bufs[2], bufs[0]);
    });
}

#[test]
fn background_tasks_advance_while_input_read_is_pending() {
    let src = r#"
            function worker(x) {
                print "w1:" x
                print "w2:" x
            }
            { @concurrent worker($0); print "rule:" $0 }
        "#;
    let dispatch = MockDispatch::default();
    dispatch.push_input(b"rec1\n");
    // Deliver `"rec2\n"` only after `rule:rec1`, `w1:rec1`, and `w2:rec1` have
    // all been submitted, proving `worker("rec1")` completes while the second
    // input read is still blocked.
    dispatch.0.borrow_mut().delayed_input = Some((3, b"rec2\n".to_vec()));
    with_async_rt(src, true, dispatch, |rt, dispatch| {
        rt.intrp.select_stdin();
        assert_eq!(rt.drive(rt.bc.rules_code()).unwrap(), CtrlSig::End);
        assert_eq!(
            submitted_strings(dispatch),
            vec!["rule:rec1\n", "w1:rec1\n"],
        );

        assert_eq!(rt.drive(rt.bc.rules_code()).unwrap(), CtrlSig::End);
        assert_eq!(
            submitted_strings(dispatch),
            vec![
                "rule:rec1\n",
                "w1:rec1\n",
                "w2:rec1\n",
                "rule:rec2\n",
                "w1:rec2\n",
            ],
        );
    });
}

#[test]
fn concurrent_next_reuses_inflight_input_read() {
    let src = r#"
            function nudge() {
                print "nudge"
                next
            }
            NR == 1 { @concurrent nudge() }
            { print "rec:" $0 }
        "#;
    let dispatch = MockDispatch::default();
    dispatch.push_input(b"one\n");
    // Deliver `"two\n"` only after `rec:one` and `nudge` have been submitted;
    // `nudge` calls `next` while the second read is in flight, so the next
    // `ReadRecord` must wait on the existing read instead of submitting another.
    dispatch.0.borrow_mut().delayed_input = Some((2, b"two\n".to_vec()));
    with_async_rt(src, true, dispatch, |rt, dispatch| {
        rt.intrp.select_stdin();
        assert_eq!(rt.drive(rt.bc.rules_code()).unwrap(), CtrlSig::End);
        assert_eq!(rt.drive(rt.bc.rules_code()).unwrap(), CtrlSig::Next);
        assert_eq!(dispatch.0.borrow().pending_reads.len(), 1);
        assert_eq!(rt.drive(rt.bc.rules_code()).unwrap(), CtrlSig::End);
        assert_eq!(
            submitted_strings(dispatch),
            vec!["rec:one\n", "nudge\n", "rec:two\n"],
        );
    });
}

#[test]
fn concurrent_nextfile_aborts_pending_input_read_and_ignores_stale_completion() {
    let src = r#"
            function skip_later() {
                print "bg_step1"
                nextfile
            }
            { @concurrent skip_later() }
            ENDFILE { print "endfile_ran" }
        "#;
    let dispatch = MockDispatch::default();
    dispatch.push_input(b"rec1\n");
    let queue = [ArgQueueItem::Stdio];
    with_async_rt_queue(src, true, &queue, dispatch, |rt, dispatch| {
        rt.rule_event_loop().unwrap();
        assert_eq!(
            submitted_strings(dispatch),
            vec!["bg_step1\n", "endfile_ran\n"],
        );
        assert_eq!(dispatch.0.borrow().pending_reads.len(), 1);

        // Late arrival of the abandoned stdin read must be dropped harmlessly.
        dispatch.push_input(b"stale\n");
        rt.poll_completions().unwrap();
        assert!(dispatch.0.borrow().ready.is_empty());
        assert!(rt.driver.ready.is_empty());
    });
}
