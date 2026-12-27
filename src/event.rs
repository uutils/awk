// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(not(target_arch = "wasm32"))]
mod reactor;
#[cfg(test)]
mod tests;
// mod proactor;

use std::{
    collections::VecDeque,
    convert::Infallible,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Result, StdinLock, Write, stderr, stdin},
    ops::DerefMut,
    path::Path,
    process::exit,
};

use interpreter::{
    Bytecode, CodeRange, CtrlSig, Interpreter, InterpreterError, Signal, TaskId,
    io::{IoRequest, IoResponse},
};
use parser::DiagnosticStore;
#[cfg(not(target_arch = "wasm32"))]
pub use reactor::ReactiveDispatch;

use crate::{
    cli::{ArgQueueItem, KeyValue},
    utils::{AWK_FATAL_CODE, exit_err},
};

/// A central point for all logic of an AWK runtime, besides the
/// language execution itself. This contains the VM driver, the
/// bytecode, the arguments queue, diagnostic information, etc.
pub struct AwkRt<'a, 'b, D> {
    intrp: &'b mut Interpreter<'a>,
    // Owned (not `&'a Bytecode<'a>`) so arena-invariant values like
    // `Rc<RefCell<_>>` arrays do not force a self-borrow of a local.
    bc: Bytecode<'a>,
    queue: &'a [ArgQueueItem],
    main_task: TaskId,
    driver: D,
    diagnostics: DiagnosticStore,
}

pub(super) type Completion = (Result<IoResponse>, Option<TaskId>);

/// A common I/O interface for io_uring-esque interfaces, but it is also
/// adaptable to reactive I/O APIs.
pub(super) trait IoDispatch {
    /// Enqueues an I/O operation, from a task or from the driver itself.
    fn submit(&mut self, req: IoRequest, user_data: Option<TaskId>);

    /// Blocks on available I/O completion.
    fn complete(&mut self) -> Result<Option<Completion>>;

    /// Fetches an available I/O completion, if any.
    fn try_complete(&mut self) -> Result<Option<Completion>>;
}

/// This trait abstracts the driving of the VM, so we can especialize certain
/// workloads (especially, those that need not use concurrency).
pub trait TaskDriver {
    /// Drives `self.main_task` to completion. Returns the first [`CtrlSig`] on success.
    fn drive_task(&mut self) -> Result<CtrlSig>;

    /// Drives all remaining spawned tasks to completion.
    fn join_tasks(&mut self) -> Result<CtrlSig>;

    /// Drops all unfinished spawned tasks without polling them further.
    fn abort_tasks(&mut self);

    /// Flushes all the buffered I/O operations.
    fn flush_streams(&mut self) -> Result<()>;
}

/// An (empty) driver that encodes the basic logic needed to run regular,
/// non-concurrent awk code.
pub struct SyncDriver;

/// A VM driver that supports scheduling concurrent tasks. The I/O interface is
/// injected in [`Self::dispatch`].
pub struct AsyncDriver<E: IoDispatch> {
    ready: VecDeque<ReadyTask>,
    inflight: usize,
    // TODO: use dyn when there is an io_uring engine.
    dispatch: E,
}

/// A task from the [`AsyncDriver`] that has a completion attached and is ready
/// to be run by the interpreter.
struct ReadyTask {
    inner: TaskId,
    resume: Option<Result<IoResponse>>,
}

/// Why execution is entering the `END` phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndCause {
    Eof,
    Exit(Option<i32>),
}

/// The common code for all VM drivers. This encodes the runtime logic; that is,
/// when certain rules are run, how arguments are handled, etc.
impl<'a, 'b, D> AwkRt<'a, 'b, D>
where
    Self: TaskDriver,
{
    pub fn new(
        intrp: &'b mut Interpreter<'a>,
        bc: Bytecode<'a>,
        queue: &'a [ArgQueueItem],
        driver: D,
        diagnostics: DiagnosticStore,
    ) -> Self {
        let main_task = intrp.spawn(CodeRange::default());
        intrp.set_stdout_tty(io::stdout().is_terminal());
        Self { intrp, bc, queue, main_task, driver, diagnostics }
    }

    pub fn main_event_loop(&mut self) -> Result<()> {
        // Only fatal errors are `?` up the call stack. These include I/O errors
        // the VM does not handle, as well as runtime errors like div by zero.
        let res = self.run_phases();
        // A fatal error must not lose the output that came before it.
        let _ = self.flush_streams();
        res
    }

    fn run_phases(&mut self) -> Result<()> {
        self.begin_event_loop()?;
        self.rule_event_loop()?;
        self.end_event_loop(EndCause::Eof)?;
    }

    /// Flushes the output and exits.
    fn finish(&mut self, code: i32) -> ! {
        match self.flush_streams() {
            Ok(()) => exit(code),
            Err(err) => exit_err(Some(err), AWK_FATAL_CODE),
        }
    }

    /// Runs `code` to completion, dispatching I/O signals from the VM.
    fn drive(&mut self, code: CodeRange) -> Result<CtrlSig> {
        self.main_task.recycle(self.intrp, code);
        self.drive_task()
    }

    /// Reports a runtime error. The task that raised it is dead, so the chunk
    /// is abandoned either way; all errors are fatal today, but if one is ever
    /// not, execution carries on with the next chunk.
    fn report(&mut self, err: &InterpreterError) -> Result<CtrlSig> {
        // Keep stdout and stderr in program order.
        let _ = self.flush_streams();
        if err.emit_diagnostic(&mut self.diagnostics) {
            self.diagnostics.flush()?;
            if self.diagnostics.is_unrecoverable() {
                exit_err(Option::<io::Error>::None, AWK_FATAL_CODE);
            }
        } else {
            exit_err(Some(format!("awk: fatal: {err}")), AWK_FATAL_CODE);
        }
        Ok(CtrlSig::End)
    }

    pub fn begin_event_loop(&mut self) -> Result<()> {
        match self.drive(self.bc.begin_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(EndCause::Exit(code))?,
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "BEGIN").into())
            }
        }
    }

    /// Called by [`Self::rule_event_loop`] each time a file or stdin is processed. This is
    /// important since the VM must set some variables and handle I/O errors logic.
    #[must_use = "Handle file skipping"]
    pub fn begin_file_event_loop(
        &mut self,
        path: Option<&Path>,
        res: Option<io::Error>,
    ) -> Result<bool> {
        let code = self.bc.begin_file_code();
        let open_res = self.intrp.begin_file_prelude(path, res, !code.is_empty());
        match self.drive(code)? {
            // Like gawk, BEGINFILE may skip a file that didn't open; if it doesn't, that's fatal.
            CtrlSig::NextFile => Ok(true),
            CtrlSig::End => open_res.map(|_| false),
            CtrlSig::Exit(code) => self.end_event_loop(EndCause::Exit(code)).map(|_| false),
            sig @ CtrlSig::Next => Err(misplaced_ctrl_sig(&sig, "BEGINFILE").into()),
        }
    }

    pub fn end_file_event_loop(&mut self) -> Result<()> {
        match self.drive(self.bc.end_file_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(EndCause::Exit(code))?,
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "ENDFILE").into())
            }
        }
    }

    fn run_end(&mut self, cause: EndCause) -> Result<i32> {
        let mut code = match cause {
            EndCause::Eof => match self.join_tasks()? {
                CtrlSig::End => None,
                CtrlSig::Exit(exit_code) => {
                    self.abort_tasks();
                    exit_code
                }
                sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                    self.abort_tasks();
                    return Err(misplaced_ctrl_sig(&sig, "END").into());
                }
            },
            EndCause::Exit(exit_code) => {
                self.abort_tasks();
                exit_code
            }
        };

        let end_exited = match self.drive(self.bc.end_code())? {
            CtrlSig::Exit(end_code) => {
                code = end_code.or(code);
                true
            }
            CtrlSig::End => false,
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                self.abort_tasks();
                return Err(misplaced_ctrl_sig(&sig, "END").into());
            }
        };

        if end_exited {
            self.abort_tasks();
        } else {
            match self.join_tasks()? {
                CtrlSig::End => {}
                CtrlSig::Exit(end_code) => {
                    self.abort_tasks();
                    code = end_code.or(code);
                }
                sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                    self.abort_tasks();
                    return Err(misplaced_ctrl_sig(&sig, "END").into());
                }
            }
        }

        Ok(code.unwrap_or(0))
    }

    /// Runs the END rules and exits. Normal EOF drains prior tasks first; explicit `exit`
    /// aborts them and preserves its status unless overridden in END.
    pub fn end_event_loop(&mut self, cause: EndCause) -> Result<Infallible> {
        let code = self.run_end(cause)?;
        self.finish(code)
    }

    /// Executes the user's regular rules. Will consume the arguments queue and dispatch as needed.
    pub fn rule_event_loop(&mut self) -> Result<()> {
        let range = self.bc.rules_code();
        // Input is read unless the program has only BEGIN rules
        if range.is_empty()
            && self.bc.end_code().is_empty()
            && self.bc.begin_file_code().is_empty()
            && self.bc.end_file_code().is_empty()
        {
            return Ok(());
        }

        let mut reader = BufReader::new(ReadSource::None);

        while let Some(item) = self.queue.split_off_first() {
            let (path, res) = match item {
                ArgQueueItem::File(path) => {
                    (Some(path.as_path()), File::open(path).map(ReadSource::File))
                }
                ArgQueueItem::Stdio => (None, Ok(ReadSource::Stdin(stdin().lock()))),
                ArgQueueItem::Assignment(KeyValue { .. }) => {
                    // TODO assign variable
                    continue;
                }
            };
            let src = match res {
                Ok(src) => {
                    if self.begin_file_event_loop(path, None)? {
                        continue;
                    }
                    src
                }
                Err(err) => {
                    self.begin_file_event_loop(path, Some(err))?;
                    continue; // it not returning an error here implies `Ok(true)`.
                }
            };

            reader.consume(reader.buffer().len());
            *reader.get_mut() = src;

            // File event loop: read record, wrap rule event loop, endfile.
            while self.intrp.read_record(&mut reader)? {
                match self.drive(range.clone())? {
                    CtrlSig::End | CtrlSig::Next => {} // read next record & run rules
                    CtrlSig::NextFile => break,        // clean-up & read next file
                    CtrlSig::Exit(code) => {
                        self.end_event_loop(EndCause::Exit(code))?;
                    }
                }
            }
            self.end_file_event_loop()?;
            *reader.get_mut() = ReadSource::None; // close file before opening next one
        }
        Ok(())
    }

    fn perform_blocking_io(&mut self, req: IoRequest) -> Result<IoResponse> {
        match req {
            IoRequest::Write { id, buf } if id == self.intrp.stdout_stream() => {
                stdout().write_all(&buf).map(|()| IoResponse::Write(buf))
            }
            IoRequest::Write { id, buf } if id == self.intrp.stderr_stream() => {
                stderr().write_all(&buf).map(|()| IoResponse::Write(buf))
            }
            _ => todo!(),
        }
    }
}

impl TaskDriver for AwkRt<'_, '_, SyncDriver> {
    /// This is the event loop for any VM task when there is no concurrency.
    #[inline]
    fn drive_task(&mut self) -> Result<CtrlSig> {
        let mut wake = None;
        loop {
            match self.intrp.poll(self.main_task, &self.bc, wake.take()) {
                Ok(Signal::Suspend(req)) => wake = Some(self.perform_blocking_io(req)),
                Ok(Signal::Terminal(t, None)) => return Ok(t),
                Ok(Signal::Yield) => {} // no-op
                Err(err) => return self.report(&err),
                Ok(Signal::Spawn(_) | Signal::Join | Signal::Terminal(_, Some(_))) => {
                    unreachable!()
                }
            }
        }
    }

    #[inline]
    fn join_tasks(&mut self) -> Result<CtrlSig> {
        Ok(CtrlSig::End)
    }

    #[inline]
    fn abort_tasks(&mut self) {}

    fn flush_streams(&mut self) -> Result<()> {
        while let Some(req) = self.intrp.flush_one() {
            self.perform_blocking_io(req)?;
        }
        Ok(())
    }
}

impl<E: IoDispatch> TaskDriver for AwkRt<'_, '_, AsyncDriver<E>> {
    /// This is the core of the concurrent event loop, scheduling tasks and
    /// polling for I/O completions at [`Signal`] boundaries. Tasks are scheduled
    /// with a Round-robin scheduler with no priority, and gives spawned tasks
    /// an execution turn on spawn and when the main task completes.
    fn drive_task(&mut self) -> Result<CtrlSig> {
        let root = self.main_task;
        let mut task = ReadyTask::new(root, None);
        // Once `root` finishes normally (`CtrlSig::End`), already-ready tasks
        // (including tasks spawned by `root`) get a bounded non-blocking turn
        // so they can submit their initial I/O before advancing to the next chunk.
        let mut post_root_turns = None;

        loop {
            let sig = match self.intrp.poll(task.inner, &self.bc, task.resume.take()) {
                Ok(sig) => sig,
                // An error in any task abandons the chunk (see `report`).
                Err(err) => {
                    if task.inner != root && post_root_turns.is_none() {
                        self.abandon();
                    }
                    return self.report(&err);
                }
            };
            self.poll_completions()?;

            match sig {
                // Parked until its completion arrives, so it must not be in `ready`.
                Signal::Suspend(req) => self.driver.submit(req, Some(task.inner)),
                Signal::Spawn(child) => {
                    self.driver.ready.push_back(ReadyTask::new(child, None));
                    continue;
                }
                // Parked inside the VM until its target finishes and wakes it via `Terminal`.
                Signal::Join => {}
                Signal::Yield => self.driver.ready.push_back(task),
                Signal::Terminal(sig, woken) => {
                    if let Some(waiter) = woken {
                        self.driver.ready.push_back(ReadyTask::new(waiter, None));
                    }
                    if !matches!(sig, CtrlSig::End) {
                        // `next`, `nextfile` and `exit` in a child end the root's chunk too.
                        if task.inner != root && post_root_turns.is_none() {
                            self.abandon();
                        }
                        return Ok(sig);
                    }
                    if woken.is_some()
                        && let Some(turns) = &mut post_root_turns
                    {
                        *turns += 1;
                    }
                    if task.inner == root {
                        post_root_turns = Some(self.driver.ready.len());
                    }
                }
            }

            let Some(next) = self.next_for_turn(&mut post_root_turns)? else {
                return Ok(CtrlSig::End);
            };
            task = next;
        }
    }

    fn join_tasks(&mut self) -> Result<CtrlSig> {
        while let Some(mut task) = self.next_live_task()? {
            loop {
                let sig = match self.intrp.poll(task.inner, &self.bc, task.resume.take()) {
                    Ok(sig) => sig,
                    Err(err) => return self.report(&err),
                };
                self.poll_completions()?;

                match sig {
                    Signal::Suspend(req) => self.driver.submit(req, Some(task.inner)),
                    Signal::Spawn(child) => {
                        self.driver.ready.push_back(ReadyTask::new(child, None));
                        continue;
                    }
                    Signal::Join => {}
                    Signal::Yield => self.driver.ready.push_back(task),
                    Signal::Terminal(sig, woken) => {
                        if let Some(waiter) = woken {
                            self.driver.ready.push_back(ReadyTask::new(waiter, None));
                        }
                        if !matches!(sig, CtrlSig::End) {
                            return Ok(sig);
                        }
                    }
                }
                break;
            }
        }
        Ok(CtrlSig::End)
    }

    fn abort_tasks(&mut self) {
        self.driver.ready.clear();
        self.intrp.abort_live_tasks();
    }

    fn flush_streams(&mut self) -> Result<()> {
        // Wait for all in-flight ops. Errors of tasks still waiting are kept
        // for them; driver-owned errors are surfaced, and dropped tasks are ignored.
        let inflight_res = self.drain();

        for req in self.intrp.flush_iter() {
            self.driver.submit(req, None);
        }

        let flush_res = self.drain();
        inflight_res.and(flush_res)
    }
}

impl<E: IoDispatch> AwkRt<'_, '_, AsyncDriver<E>> {
    /// Queues the task that was waiting on a completion. Completions for tasks that have been
    /// dropped are ignored; errors on driver-issued requests (`user_data == None`) are surfaced.
    fn accept(&mut self, res: Result<IoResponse>, user_data: Option<TaskId>) -> Result<()> {
        self.driver.inflight -= 1;
        let Some(id) = user_data else {
            return res.map(|_| ());
        };
        if id.is_suspended(self.intrp) {
            self.driver.ready.push_back(ReadyTask::new(id, Some(res)));
        }
        Ok(())
    }

    /// Drains all currently ready completions without blocking.
    fn poll_completions(&mut self) -> Result<()> {
        while self.driver.inflight > 0
            && let Some((res, id)) = self.driver.dispatch.try_complete()?
        {
            self.accept(res, id)?;
        }
        Ok(())
    }

    /// Consumes every in-flight completion, returning the first error if any.
    fn drain(&mut self) -> Result<()> {
        let mut first_err = Ok(());
        while self.driver.inflight > 0 {
            match self.driver.dispatch.complete() {
                Ok(Some((res, id))) => first_err = first_err.and(self.accept(res, id)),
                Ok(None) => break,
                Err(err) => return first_err.and(Err(err)),
            }
        }
        first_err
    }

    /// Pops the next task while `root` is still active (blocking on I/O if needed), or consumes
    /// one non-blocking post-`root` turn once `root` has finished.
    fn next_for_turn(&mut self, post_root_turns: &mut Option<usize>) -> Result<Option<ReadyTask>> {
        let Some(turns) = post_root_turns else {
            return self.next_task().map(Some);
        };
        let Some(rem) = turns.checked_sub(1) else {
            return Ok(None);
        };
        *turns = rem;
        Ok(self.driver.ready.pop_front())
    }

    /// Takes the next runnable task while draining background tasks, blocking on
    /// I/O if needed. Returns `None` once no unfinished tasks remain. This is
    /// similar to the `poll_next`/`poll_progress` design.
    fn next_live_task(&mut self) -> Result<Option<ReadyTask>> {
        loop {
            if let Some(task) = self.driver.ready.pop_front() {
                return Ok(Some(task));
            }
            if !self.intrp.has_live_tasks() {
                return Ok(None);
            }
            if self.driver.inflight == 0 {
                return Err(EventError::Deadlock.into());
            }
            let Some((res, id)) = self.driver.dispatch.complete()? else {
                return Err(EventError::Deadlock.into());
            };
            self.accept(res, id)?;
        }
    }

    /// Takes the next runnable task, blocking on I/O if there is none.
    fn next_task(&mut self) -> Result<ReadyTask> {
        loop {
            if let Some(task) = self.driver.ready.pop_front() {
                return Ok(task);
            }
            if self.driver.inflight == 0 {
                // Nothing can wake anyone, e.g. tasks joining each other.
                return Err(EventError::Deadlock.into());
            }
            let Some((res, id)) = self.driver.dispatch.complete()? else {
                return Err(EventError::Deadlock.into());
            };
            self.accept(res, id)?;
        }
    }

    /// Drops the unfinished root task, leaving spawned tasks in place. If it had I/O in flight,
    /// [`TaskId::recycle`] bumps its arena generation so any late completion is ignored without
    /// draining background I/O.
    fn abandon(&mut self) {
        let old = self.main_task;
        self.driver.ready.retain(|task| task.inner != old);
        self.main_task.recycle(self.intrp, CodeRange::default());
    }
}

impl<E: IoDispatch> AsyncDriver<E> {
    pub const fn new(dispatch: E) -> Self {
        Self { ready: VecDeque::new(), inflight: 0, dispatch }
    }

    fn submit(&mut self, req: IoRequest, user_data: Option<TaskId>) {
        self.dispatch.submit(req, user_data);
        self.inflight += 1;
    }
}

impl ReadyTask {
    #[inline]
    const fn new(inner: TaskId, resume: Option<Result<IoResponse>>) -> Self {
        Self { inner, resume }
    }
}

/// Returns an unbuffered handle to stdout.
#[inline]
fn stdout() -> impl DerefMut<Target: Write + Sized> {
    cfg_select! {
        any(unix, target_os = "wasi") => {
            use std::{
                mem::ManuallyDrop,
                os::fd::{AsRawFd, FromRawFd},
            };

            // SAFETY: fd 1 stays open; ManuallyDrop never closes it (assumes it was open at start).
            ManuallyDrop::new(unsafe { File::from_raw_fd(io::stdout().as_raw_fd()) })
        }
        _ => {
            use std::ops::Deref;

            struct RawStdout(io::StdoutLock<'static>);

            impl Write for RawStdout {
                fn write(&mut self, buf: &[u8]) -> Result<usize> {
                    let n = self.0.write(buf)?;
                    self.0.flush()?;
                    Ok(n)
                }

                fn write_all(&mut self, buf: &[u8]) -> Result<()> {
                    self.0.write_all(buf)?;
                    self.0.flush()
                }

                fn flush(&mut self) -> Result<()> {
                    self.0.flush()
                }
            }

            impl Deref for RawStdout {
                type Target = Self;

                fn deref(&self) -> &Self {
                    self
                }
            }

            impl DerefMut for RawStdout {
                fn deref_mut(&mut self) -> &mut Self {
                    self
                }
            }

            RawStdout(io::stdout().lock())
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum EventError {
    /// `next` and `nextfile` are rejected by the parser in BEGIN, END, BEGINFILE and ENDFILE, but
    /// a function called from there can still reach one. gawk makes that fatal at run time.
    #[error("fatal: `{stmt}' cannot be called from a `{rule}' rule")]
    MisplacedCtrlSig { stmt: &'static str, rule: &'static str },
    /// No runnable task and no in-flight I/O remain (e.g. tasks joining each other).
    #[error("fatal: all tasks are blocked")]
    Deadlock,
}

impl From<EventError> for io::Error {
    fn from(err: EventError) -> Self {
        Self::other(err)
    }
}

const fn misplaced_ctrl_sig(sig: &CtrlSig, rule: &'static str) -> EventError {
    let stmt = if matches!(sig, CtrlSig::Next) {
        "next"
    } else {
        "nextfile"
    };
    EventError::MisplacedCtrlSig { stmt, rule }
}

enum ReadSource<'a> {
    Stdin(StdinLock<'a>),
    File(File),
    None,
}

impl Read for ReadSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self {
            Self::File(f) => f.read(buf),
            Self::Stdin(f) => f.read(buf),
            Self::None => Ok(0),
        }
    }
}
