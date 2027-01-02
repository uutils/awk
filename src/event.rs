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
    ffi::OsStr,
    fs::File,
    io::{self, IsTerminal, PipeReader, Read, Write, stderr},
    mem,
    ops::ControlFlow,
    path::Path,
    process::{Child, Command, Stdio},
};

use interpreter::{
    Bytecode, CodeRange, CtrlSig, Interpreter, InterpreterError, Signal, TaskId,
    io::{
        DEFAULT_BLOCK_SIZE, FilePath, IoRequest, LARGE_BLOCK_SIZE, StreamId, StreamSource, Waiters,
    },
};
use parser::DiagnosticStore;
#[cfg(not(target_arch = "wasm32"))]
pub use reactor::ReactiveDispatch;
use uucore::{
    error::{FromIo, UError, UIoError, UResult, USimpleError, strip_errno},
    show_warning,
};

use crate::{
    AWK_FATAL_CODE, EXIT_FAILURE, EXIT_SUCCESS, ExitCode,
    cli::{ArgQueueItem, KeyValue},
    fatal,
};

type Result<T, E = RtStop> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum RtStop {
    /// The status is `None` if no `exit` statement ran.
    Exit(Option<ExitCode>),
    Error(Box<dyn UError>),
}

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
    idle_tasks: Vec<TaskId>,
    file_started: bool,
    file_rule: Option<&'static str>,
    ending: bool,
    exit_code: Option<ExitCode>,
    driver: D,
    diagnostics: DiagnosticStore,
    children: Vec<Child>,
}

/// An I/O completion event. Opens and reads are stream-scoped, while writes are
/// scoped to the `task` that requested them or the driver.
pub(super) enum Completion {
    Open { stream: StreamId, res: io::Result<Option<Child>> },
    Read { stream: StreamId, res: io::Result<Vec<u8>> },
    Write { stream: StreamId, task: Option<TaskId>, res: io::Result<Vec<u8>> },
}

/// A common I/O interface for io_uring-esque interfaces, but it is also
/// adaptable to reactive I/O APIs.
pub(super) trait IoDispatch {
    /// Registers an opened file stream under `id`.
    fn register_file(&mut self, id: StreamId, file: File);

    /// Unregisters `id` and drops its file handle once no longer in flight.
    fn unregister(&mut self, id: StreamId);

    fn close_inputs(&mut self);

    /// Enqueues an I/O operation, from a task or from the driver itself.
    /// Do note reads are stream-scoped.
    fn submit(&mut self, req: IoRequest, task: Option<TaskId>);

    /// Blocks on available I/O completion.
    fn complete(&mut self) -> io::Result<Option<Completion>>;

    /// Fetches an available I/O completion, if any.
    fn try_complete(&mut self) -> io::Result<Option<Completion>>;
}

/// This trait abstracts the driving of the VM, so we can especialize certain
/// workloads (especially, those that need not use concurrency).
pub trait TaskDriver {
    /// Buffer size for each input read.
    const READ_SIZE: usize;

    /// Drives `self.main_task` to completion. Returns the first [`CtrlSig`] on success.
    fn drive_task(&mut self) -> Result<CtrlSig>;

    /// Hands an opened input file over to the driver.
    fn register_file(&mut self, id: StreamId, file: File);

    /// Drops the driver's handle on an input stream, if it has one.
    fn unregister(&mut self, id: StreamId);

    fn close_inputs(&mut self);

    fn suspend_root(&mut self, _root: TaskId) {}

    fn resume_root(&mut self) {}

    fn wake_tasks(&mut self, _woken: Waiters) {}

    /// Drives all remaining spawned tasks to completion.
    fn join_tasks(&mut self) -> Result<CtrlSig>;

    /// Drops all unfinished spawned tasks without polling them further.
    /// Returns any write error they had yet to see.
    fn abort_tasks(&mut self) -> io::Result<()>;

    /// Waits for in-flight writes, returning the first error if any.
    fn drain_writes(&mut self) -> io::Result<()>;

    /// Flushes all the buffered I/O operations.
    fn flush_streams(&mut self) -> io::Result<()>;
}

/// A driver that encodes the basic logic needed to run regular, non-concurrent
/// awk code with direct blocking I/O.
#[derive(Default)]
pub struct SyncDriver {
    inputs: StreamMap<InputSource>,
}

/// A VM driver that supports scheduling concurrent tasks. The I/O interface is
/// injected in [`Self::dispatch`].
pub struct AsyncDriver<E: IoDispatch> {
    ready: VecDeque<TaskId>,
    suspended: Vec<TaskId>,
    held: Vec<TaskId>,
    inflight_writes: usize,
    // TODO: use dyn when there is an io_uring engine.
    dispatch: E,
}

/// Why execution is entering the `END` phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndCause {
    Eof,
    Exit(Option<ExitCode>),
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
        intrp.set_read_size(Self::READ_SIZE);
        Self {
            intrp,
            bc,
            queue,
            main_task,
            idle_tasks: Vec::new(),
            file_started: false,
            file_rule: None,
            ending: false,
            exit_code: None,
            driver,
            diagnostics,
            children: Vec::new(),
        }
    }

    fn start_input(&mut self, file: Option<File>) {
        if let Some(file) = file {
            let id = self.intrp.open_input_stream();
            self.register_file(id, file);
        } else {
            self.intrp.select_stdin();
        }
        self.file_started = true;
    }

    fn close_current_input(&mut self) {
        if let Some(stream) = self.intrp.current_input_stream() {
            self.unregister(stream);
            let woken = self.intrp.close_input_stream(stream);
            self.wake_tasks(woken);
        }
    }

    fn close_stdin(&mut self) {
        if let Some(id) = self.intrp.stdin_stream() {
            self.unregister(id);
            self.intrp.close_input_stream(id);
        }
    }

    fn complete_read(&mut self, id: StreamId, res: io::Result<Vec<u8>>) -> Waiters {
        let woken = self.intrp.complete_read(id, res);
        if self.intrp.has_reached_eof(id) {
            // Don't run out of file descriptors in a program that reads many files.
            self.unregister(id);
        }
        woken
    }

    pub fn main_event_loop(&mut self) -> UResult<()> {
        let Err(stop) = self.run_phases();
        match stop {
            RtStop::Exit(_) => self.wait_for_commands(),
            RtStop::Error(_) => self.close_inputs(),
        }
        let flushed = self.flush_streams(); // flush before finishing

        match stop {
            RtStop::Exit(code) => {
                let default = if let Err(err) = flushed {
                    show_warning!("error writing standard output: {}", strip_errno(&err));
                    EXIT_FAILURE
                } else {
                    EXIT_SUCCESS
                };
                // BUG(gawk): `exit 0` hides the failed write from the status.
                match code.unwrap_or(default) {
                    EXIT_SUCCESS => Ok(()),
                    code => Err(code.into()),
                }
            }
            RtStop::Error(err) => Err(err),
        }
    }

    /// Closes the pipes first, so that an endless command stops.
    fn wait_for_commands(&mut self) {
        self.close_inputs();
        for child in &mut self.children {
            drop(child.stdin.take());
        }
        for mut child in self.children.drain(..) {
            let _ = child.wait();
        }
    }

    fn complete_open(&mut self, id: StreamId, res: io::Result<Option<Child>>) -> Waiters {
        // Don't let finished commands pile up as zombies.
        self.children
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
        let res = res.map(|child| self.children.extend(child));
        self.intrp.complete_open(id, res)
    }

    fn flush_prompt(&mut self) -> io::Result<()> {
        if self.intrp.has_unflushed_prompt() {
            self.flush_streams()?;
        }
        Ok(())
    }

    /// Runs the awk program's rules to completion. Returns [`RtStop::Exit`] or
    /// [`RtStop::Error`] in the [`Err`] branch.
    fn run_phases(&mut self) -> Result<Infallible> {
        self.begin_event_loop()?;
        self.rule_event_loop()?;
        self.end_event_loop(EndCause::Eof)
    }

    /// Runs `code` to completion, dispatching I/O signals from the VM.
    fn drive(&mut self, code: CodeRange) -> Result<CtrlSig> {
        self.main_task.recycle(self.intrp, code)?;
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
                // Like gawk, a fatal error does not wait for the commands.
                self.children.clear();
                return Err(RtStop::Exit(Some(AWK_FATAL_CODE)));
            }
        } else {
            return Err(RtStop::Error(fatal(err)));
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

    /// Called by [`Self::next_input`] each time a file or stdin is processed. This is
    /// important since the VM must set some variables and handle I/O errors logic.
    #[must_use = "Handle file skipping"]
    pub fn begin_file_event_loop(
        &mut self,
        path: Option<&Path>,
        file: io::Result<Option<File>>,
    ) -> Result<bool> {
        let code = self.bc.begin_file_code();
        let (file, err) = match file {
            Ok(file) => (file, None),
            Err(err) => (None, Some(err)),
        };
        let open_res = self.intrp.begin_file_prelude(path, err, !code.is_empty());
        match self.drive_file_rule("BEGINFILE", code)? {
            // Like gawk, BEGINFILE may skip a file that didn't open; if it doesn't, that's fatal.
            CtrlSig::NextFile => {
                if path.is_none() {
                    self.close_stdin();
                }
                Ok(true)
            }
            CtrlSig::End => {
                open_res
                    .map_err_context(|| {
                        let path = path.unwrap_or(Path::new("-")).display();
                        format!("cannot open file `{path}' for reading")
                    })
                    .map_err(|err| RtStop::Error(fatal(err)))?;
                self.start_input(file);
                Ok(false)
            }
            CtrlSig::Exit(code) => {
                // END may still read the file.
                if open_res.is_ok() {
                    self.start_input(file);
                }
                self.end_event_loop(EndCause::Exit(code)).map(|_| false)
            }
            sig @ CtrlSig::Next => Err(misplaced_ctrl_sig(&sig, "BEGINFILE").into()),
        }
    }

    pub fn end_file_event_loop(&mut self) -> Result<()> {
        match self.drive_file_rule("ENDFILE", self.bc.end_file_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(EndCause::Exit(code))?,
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "ENDFILE").into())
            }
        }
    }

    /// Gives the status of the last `exit` that had one, or 0 if none did.
    /// `None` means that no `exit` ran.
    fn run_end(&mut self, cause: EndCause) -> Result<Option<ExitCode>> {
        let mut code = match cause {
            EndCause::Eof => match self.join_tasks()? {
                CtrlSig::End => None,
                CtrlSig::Exit(exit_code) => {
                    self.abort_tasks()?;
                    exit_code.or(Some(EXIT_SUCCESS))
                }
                sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                    self.abort_tasks()?;
                    return Err(misplaced_ctrl_sig(&sig, "END").into());
                }
            },
            EndCause::Exit(exit_code) => {
                self.abort_tasks()?;
                exit_code.or(Some(EXIT_SUCCESS))
            }
        };

        self.ending = true;
        self.exit_code = code;
        let end_exited = match self.drive(self.bc.end_code())? {
            CtrlSig::Exit(end_code) => {
                code = end_code.or(code).or(Some(EXIT_SUCCESS));
                true
            }
            CtrlSig::End => false,
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                self.abort_tasks()?;
                return Err(misplaced_ctrl_sig(&sig, "END").into());
            }
        };

        if end_exited {
            self.abort_tasks()?;
        } else {
            match self.join_tasks()? {
                CtrlSig::End => {}
                CtrlSig::Exit(end_code) => {
                    self.abort_tasks()?;
                    code = end_code.or(code).or(Some(EXIT_SUCCESS));
                }
                sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                    self.abort_tasks()?;
                    return Err(misplaced_ctrl_sig(&sig, "END").into());
                }
            }
        }

        Ok(code)
    }

    /// Runs the END rules and returns the exit code for the whole program.
    /// Normal EOF drains prior tasks first; explicit `exit` aborts them and
    /// preserves its status unless overridden in END.
    pub fn end_event_loop(&mut self, cause: EndCause) -> Result<Infallible> {
        let code = match cause {
            // The END rules read the input, and a file rule called `exit`.
            EndCause::Exit(code) if self.ending => {
                self.abort_tasks()?;
                code.or(self.exit_code).or(Some(EXIT_SUCCESS))
            }
            _ => self.run_end(cause)?,
        };
        // Unlike in the final flush, these errors are fatal.
        self.drain_writes()?;
        Err(RtStop::Exit(code))
    }

    /// Executes the user's regular rules. Will consume the arguments queue and dispatch as needed.
    pub fn rule_event_loop(&mut self) -> Result<()> {
        // Spawned tasks get their turns between records.
        let range = if self.bc.needs_concurrency {
            self.bc.rules_code()
        } else {
            self.bc.rules_loop_code()
        };
        // Input is read unless the program has only BEGIN rules.
        if range.is_empty() {
            return Ok(());
        }

        let mut more = self.file_started || self.next_input()?;
        while more {
            match self.drive(range.clone())? {
                CtrlSig::End | CtrlSig::Next => {} // read next record & run rules
                CtrlSig::NextFile => more = self.next_input()?,
                CtrlSig::Exit(code) => self.end_event_loop(EndCause::Exit(code))?,
            }
        }
        Ok(())
    }

    fn next_input(&mut self) -> Result<bool> {
        let task = match self.idle_tasks.pop() {
            Some(task) => task,
            None => self.intrp.spawn(CodeRange::default()),
        };
        let main_task = mem::replace(&mut self.main_task, task);
        self.suspend_root(main_task);

        if mem::take(&mut self.file_started) {
            self.close_current_input(); // close file before ENDFILE and opening next one
            self.end_file_event_loop()?;
        }
        let more = self.start_next_file()?;
        if !more {
            self.intrp.end_input();
        }

        let task = mem::replace(&mut self.main_task, main_task);
        self.idle_tasks.push(task);
        self.resume_root();
        Ok(more)
    }

    fn start_next_file(&mut self) -> Result<bool> {
        while let Some(item) = self.queue.split_off_first() {
            let (path, file) = match item {
                ArgQueueItem::File(path) => (Some(path.as_ref()), File::open(path).map(Some)),
                ArgQueueItem::Stdio => (None, Ok(None)),
                ArgQueueItem::Assignment(KeyValue { .. }) => {
                    // TODO assign variable
                    continue;
                }
            };
            if !self.begin_file_event_loop(path, file)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn drive_file_rule(&mut self, rule: &'static str, code: CodeRange) -> Result<CtrlSig> {
        self.file_rule = Some(rule);
        let sig = self.drive(code);
        self.file_rule = None;
        sig
    }
}

impl AwkRt<'_, '_, SyncDriver> {
    fn perform_blocking_read(&mut self, id: StreamId, buf: Vec<u8>) -> io::Result<Vec<u8>> {
        if Some(id) == self.intrp.stdin_stream() {
            return read_chunk(&mut stdin(), buf, Self::READ_SIZE);
        }
        let Some(source) = self.driver.inputs.get(id) else {
            unreachable!("read on unregistered input stream {id:?}");
        };
        source.read(buf, Self::READ_SIZE)
    }

    fn perform_blocking_write(&mut self, id: StreamId, buf: Vec<u8>) -> io::Result<Vec<u8>> {
        if id == self.intrp.stdout_stream() {
            stdout().write_all(&buf).map(|()| buf)
        } else if id == self.intrp.stderr_stream() {
            stderr().write_all(&buf).map(|()| buf)
        } else {
            todo!()
        }
    }
}

impl TaskDriver for AwkRt<'_, '_, SyncDriver> {
    const READ_SIZE: usize = DEFAULT_BLOCK_SIZE;

    /// This is the event loop for any VM task when there is no concurrency.
    #[inline]
    fn drive_task(&mut self) -> Result<CtrlSig> {
        loop {
            match self.intrp.poll(self.main_task, &self.bc) {
                Ok(Signal::Suspend(req)) => match req {
                    IoRequest::Open { id, source } => {
                        self.flush_prompt()?;
                        let res = InputSource::open(source).map(|(source, child)| {
                            self.driver.inputs.insert(id, source);
                            child
                        });
                        let woken = self.complete_open(id, res);
                        debug_assert_eq!(woken[..], [self.main_task]);
                    }
                    IoRequest::Read { id, buf } => {
                        self.flush_prompt()?;
                        let res = self.perform_blocking_read(id, buf);
                        let woken = self.complete_read(id, res);
                        debug_assert_eq!(woken[..], [self.main_task]);
                    }
                    IoRequest::Write { id, buf } => {
                        let res = self.perform_blocking_write(id, buf);
                        let woken = self.intrp.complete_write(Some(self.main_task), id, res);
                        debug_assert!(matches!(woken, Ok(Some(t)) if t == self.main_task));
                    }
                    _ => todo!(),
                },
                Ok(Signal::Terminal(t, None)) => return Ok(t),
                Ok(Signal::NextInput) => {
                    if let Some(rule) = self.file_rule {
                        return Err(EventError::MisplacedCtrlSig { stmt: "getline", rule }.into());
                    }
                    self.next_input()?;
                }
                Ok(Signal::Yield) => {} // no-op
                Err(err) => return self.report(&err),
                Ok(Signal::Spawn(_) | Signal::Wait | Signal::Terminal(_, Some(_))) => {
                    unreachable!()
                }
            }
        }
    }

    fn register_file(&mut self, id: StreamId, file: File) {
        self.driver.inputs.insert(id, InputSource::File(file));
    }

    fn unregister(&mut self, id: StreamId) {
        self.driver.inputs.remove(id);
    }

    fn close_inputs(&mut self) {
        self.driver.inputs = StreamMap::default();
    }

    #[inline]
    fn join_tasks(&mut self) -> Result<CtrlSig> {
        Ok(CtrlSig::End)
    }

    #[inline]
    fn abort_tasks(&mut self) -> io::Result<()> {
        Ok(())
    }

    #[inline]
    fn drain_writes(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn flush_streams(&mut self) -> io::Result<()> {
        while let Some(req) = self.intrp.flush_one() {
            let IoRequest::Write { id, buf } = req else {
                unreachable!()
            };
            let buf = self.perform_blocking_write(id, buf)?;
            self.intrp.complete_write(None, id, Ok(buf))?;
        }
        Ok(())
    }
}

impl<E: IoDispatch> TaskDriver for AwkRt<'_, '_, AsyncDriver<E>> {
    // Each read is a round trip to another thread.
    const READ_SIZE: usize = LARGE_BLOCK_SIZE;

    /// This is the core of the concurrent event loop, scheduling tasks and
    /// polling for I/O completions at [`Signal`] boundaries. Tasks are scheduled
    /// with a Round-robin scheduler with no priority, and gives spawned tasks
    /// an execution turn on spawn and when the main task completes.
    fn drive_task(&mut self) -> Result<CtrlSig> {
        let mut task = self.main_task;
        // Once the root task finishes normally (`CtrlSig::End`), already-ready tasks
        // (including tasks spawned by it) get a bounded non-blocking turn so they
        // can submit their initial I/O before advancing to the next chunk.
        let mut post_root_turns = None;

        loop {
            if let ControlFlow::Break(sig) = self.step_task(task, Some(&mut post_root_turns))? {
                return Ok(sig);
            }

            let Some(next) = self.next_for_turn(&mut post_root_turns)? else {
                return Ok(CtrlSig::End);
            };
            task = next;
        }
    }

    fn register_file(&mut self, id: StreamId, file: File) {
        self.driver.dispatch.register_file(id, file);
    }

    fn unregister(&mut self, id: StreamId) {
        self.driver.dispatch.unregister(id);
    }

    fn close_inputs(&mut self) {
        self.driver.dispatch.close_inputs();
    }

    fn suspend_root(&mut self, root: TaskId) {
        self.driver.suspended.push(root);
        for task in mem::take(&mut self.driver.ready) {
            self.driver.wake(task);
        }
    }

    fn resume_root(&mut self) {
        self.driver.suspended.pop();
        for task in mem::take(&mut self.driver.held) {
            self.driver.wake(task);
        }
    }

    fn wake_tasks(&mut self, woken: Waiters) {
        for task in woken {
            self.driver.wake(task);
        }
    }

    fn join_tasks(&mut self) -> Result<CtrlSig> {
        while let Some(task) = self.next_live_task()? {
            // `Break(End)` is a reported, recoverable error: keep draining.
            match self.step_task(task, None)? {
                ControlFlow::Continue(()) | ControlFlow::Break(CtrlSig::End) => {}
                ControlFlow::Break(sig) => return Ok(sig),
            }
        }
        Ok(CtrlSig::End)
    }

    fn abort_tasks(&mut self) -> io::Result<()> {
        self.driver.ready.clear();
        self.driver.held.clear();
        self.intrp.abort_live_tasks()
    }

    fn drain_writes(&mut self) -> io::Result<()> {
        let mut first_err = Ok(());
        while self.driver.inflight_writes > 0 {
            match self.driver.dispatch.complete() {
                Ok(Some(done)) => first_err = first_err.and(self.accept(done)),
                Ok(None) => break,
                Err(err) => return first_err.and(Err(err)),
            }
        }
        first_err
    }

    fn flush_streams(&mut self) -> io::Result<()> {
        // Wait only for in-flight writes so an abandoned read on a blocked pipe
        // never stalls flushing on `exit` or fatal error reporting.
        let inflight_res = self.drain_writes();

        for req in self.intrp.flush_iter() {
            self.driver.submit_flush(req);
        }

        let flush_res = self.drain_writes();
        inflight_res.and(flush_res)
    }
}

impl<E: IoDispatch> AwkRt<'_, '_, AsyncDriver<E>> {
    /// Runs a task for one execution turn, until it parks, yields, or ends.
    /// Returning [`ControlFlow::Continue`] means we should keep running; the
    /// task parked, yielded, or ended normally with [`CtrlSig::End`], whereas
    /// [`ControlFlow::Break`] means a terminating control signal or an error.
    fn step_task(
        &mut self,
        task: TaskId,
        post_root_turns: Option<&mut Option<usize>>,
    ) -> Result<ControlFlow<CtrlSig>> {
        let stop = loop {
            let sig = match self.intrp.poll(task, &self.bc) {
                Ok(sig) => sig,
                Err(err) => break Err(err),
            };
            self.poll_completions()?;

            match sig {
                // Parked until its completion arrives, so it must not be in `ready`.
                Signal::Suspend(req) => {
                    if !matches!(req, IoRequest::Write { .. }) {
                        self.flush_prompt()?;
                    }
                    self.driver.submit_task(req, task);
                }
                Signal::Spawn(child) => {
                    self.driver.ready.push_back(child);
                    continue;
                }
                Signal::NextInput => {
                    let Some(rule) = self.file_rule else {
                        self.next_input()?;
                        continue;
                    };
                    if task == self.main_task {
                        return Err(EventError::MisplacedCtrlSig { stmt: "getline", rule }.into());
                    }
                    self.driver.held.push(task);
                }
                // Parked inside the VM until its target finishes or its stream read completes.
                Signal::Wait => {}
                Signal::Yield => self.driver.ready.push_back(task),
                Signal::Terminal(sig, woken) => {
                    let woke_waiter = woken.is_some();
                    if let Some(waiter) = woken {
                        self.driver.wake(waiter);
                    }
                    if !matches!(sig, CtrlSig::End) {
                        break Ok(sig);
                    }
                    if let Some(post_root_turns) = post_root_turns {
                        if task == self.main_task {
                            *post_root_turns = Some(self.driver.ready.len());
                        } else if woke_waiter && let Some(turns) = post_root_turns {
                            *turns += 1;
                        }
                    }
                }
            }
            return Ok(ControlFlow::Continue(()));
        };

        // An error, `next`, `nextfile` or `exit` in a child ends the root's chunk too.
        if post_root_turns.as_ref().is_some_and(|p| p.is_none()) && task != self.main_task {
            self.abandon()?;
        }
        let sig = match stop {
            Ok(sig) => sig,
            Err(err) => self.report(&err)?,
        };
        Ok(ControlFlow::Break(sig))
    }

    /// Processes an I/O [`Completion`]; this is handed to the VM so it can
    /// store the relevant data for the task until we re-schedule it.
    /// Re-queues woken tasks and returns write errors that no task can take.
    fn accept(&mut self, completion: Completion) -> io::Result<()> {
        match completion {
            Completion::Write { stream, task, res } => {
                self.driver.inflight_writes -= 1;
                if let Some(woken) = self.intrp.complete_write(task, stream, res)? {
                    self.driver.wake(woken);
                }
            }
            Completion::Open { stream, res } => {
                let woken = self.complete_open(stream, res);
                self.wake_tasks(woken);
            }
            Completion::Read { stream, res } => {
                let woken = self.complete_read(stream, res);
                self.wake_tasks(woken);
            }
        }
        Ok(())
    }

    /// Drains all currently ready completions without blocking.
    fn poll_completions(&mut self) -> io::Result<()> {
        while let Some(done) = self.driver.dispatch.try_complete()? {
            self.accept(done)?;
        }
        Ok(())
    }

    /// Pops the next task while `root` is still active (blocking on I/O if needed), or consumes
    /// one non-blocking post-`root` turn once `root` has finished.
    fn next_for_turn(&mut self, post_root_turns: &mut Option<usize>) -> Result<Option<TaskId>> {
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
    fn next_live_task(&mut self) -> Result<Option<TaskId>> {
        if self.driver.ready.is_empty() && !self.intrp.has_live_tasks() {
            return Ok(None);
        }
        self.next_task().map(Some)
    }

    /// Takes the next runnable task, blocking on I/O if there is none.
    fn next_task(&mut self) -> Result<TaskId> {
        loop {
            if let Some(task) = self.driver.ready.pop_front() {
                return Ok(task);
            }
            if !self.intrp.has_pending_io() {
                // Nothing can wake anyone, e.g. tasks joining each other.
                return Err(EventError::Deadlock.into());
            }
            let Some(done) = self.driver.dispatch.complete()? else {
                return Err(EventError::Deadlock.into());
            };
            self.accept(done)?;
        }
    }

    /// Clears the main task's inner data and de-queues it.
    fn abandon(&mut self) -> io::Result<()> {
        let old = self.main_task;
        self.driver.ready.retain(|&task| task != old);
        self.main_task.recycle(self.intrp, CodeRange::default())
    }
}

impl<E: IoDispatch> AsyncDriver<E> {
    pub const fn new(dispatch: E) -> Self {
        Self {
            ready: VecDeque::new(),
            suspended: Vec::new(),
            held: Vec::new(),
            inflight_writes: 0,
            dispatch,
        }
    }

    fn wake(&mut self, task: TaskId) {
        if self.suspended.contains(&task) {
            self.held.push(task);
        } else {
            self.ready.push_back(task);
        }
    }

    fn submit_task(&mut self, req: IoRequest, id: TaskId) {
        if matches!(req, IoRequest::Write { .. }) {
            self.inflight_writes += 1;
        }
        self.dispatch.submit(req, Some(id));
    }

    fn submit_flush(&mut self, req: IoRequest) {
        self.dispatch.submit(req, None);
        self.inflight_writes += 1;
    }
}

struct StreamMap<T>(Vec<Option<(StreamId, T)>>);

impl<T> Default for StreamMap<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> StreamMap<T> {
    fn insert(&mut self, id: StreamId, value: T) {
        let slot = id.slot();
        if self.0.len() <= slot {
            self.0.resize_with(slot + 1, || None);
        }
        debug_assert!(self.0[slot].is_none());
        self.0[slot] = Some((id, value));
    }

    fn get(&self, id: StreamId) -> Option<&T> {
        let (open, value) = self.0.get(id.slot())?.as_ref()?;
        (*open == id).then_some(value)
    }

    fn remove(&mut self, id: StreamId) {
        if let Some(slot) = self.0.get_mut(id.slot()) {
            slot.take_if(|(open, _)| *open == id);
        }
    }

    #[cfg(unix)]
    fn take_slot(&mut self, slot: usize) -> Option<(StreamId, T)> {
        self.0.get_mut(slot)?.take()
    }
}

enum InputSource {
    Stdin,
    File(File),
    Pipe(PipeReader),
}

impl InputSource {
    fn open(source: StreamSource) -> io::Result<(Self, Option<Child>)> {
        let (command, stdin) = match source {
            StreamSource::File(path) => return Self::open_file(path).map(|file| (file, None)),
            StreamSource::Command(command) => (command, Stdio::inherit()),
            StreamSource::Coprocess(command) => (command, Stdio::piped()),
        };
        let (reader, writer) = io::pipe()?;
        let child = shell(&command).stdin(stdin).stdout(writer).spawn()?;
        Ok((Self::Pipe(reader), Some(child)))
    }

    fn open_file(path: FilePath) -> io::Result<Self> {
        let file = match path {
            FilePath::Stdin => return Ok(Self::Stdin),
            FilePath::Stdout => duplicate_fd(1),
            FilePath::Stderr => duplicate_fd(2),
            FilePath::Fd(fd) => duplicate_fd(fd.get()),
            FilePath::Path(path) => File::open(path),
        };
        file.map(Self::File)
    }

    fn read(&self, buf: Vec<u8>, limit: usize) -> io::Result<Vec<u8>> {
        match self {
            Self::Stdin => read_chunk(&mut stdin(), buf, limit),
            Self::File(file) => read_chunk(&mut &*file, buf, limit),
            Self::Pipe(pipe) => read_chunk(&mut &*pipe, buf, limit),
        }
    }
}

fn shell(command: &OsStr) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let mut shell = Command::new("cmd");
        // `cmd` doesn't understand the escaped quotes that `arg` would add.
        shell.arg("/C").raw_arg(command);
        shell
    }
    #[cfg(not(windows))]
    {
        let mut shell = Command::new("/bin/sh");
        shell.arg("-c").arg(command);
        shell
    }
}

#[cfg(unix)]
fn duplicate_fd(fd: i32) -> io::Result<File> {
    use std::os::fd::BorrowedFd;

    // SAFETY: `fd` is positive, and duplicating it reports an error if it is not open.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    fd.try_clone_to_owned().map(File::from)
}

#[cfg(not(unix))]
fn duplicate_fd(_: i32) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Performs a blocking read of at most `limit` bytes into `buf`
/// from `reader`, and returns the buf back. This appends to the buffer and
/// requires there is some available space.
#[inline]
pub(super) fn read_chunk(
    reader: &mut impl Read,
    mut buf: Vec<u8>,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let start = buf.len();
    let target = buf.capacity().min(start + limit);
    debug_assert!(target > start);
    buf.resize(target, 0);
    loop {
        match reader.read(&mut buf[start..]) {
            Ok(n) => {
                buf.truncate(start + n);
                return Ok(buf);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// Returns an unbuffered handle to stdin.
#[inline]
pub(super) fn stdin() -> impl Read {
    cfg_select! {
        any(unix, target_os = "wasi") => {
            use std::{
                mem::ManuallyDrop,
                os::fd::{AsRawFd, FromRawFd},
            };

            struct RawStdin(ManuallyDrop<File>);

            impl Read for RawStdin {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    self.0.read(buf)
                }
            }

            // SAFETY: fd 0 stays open; ManuallyDrop never closes it (assumes it was open at start).
            RawStdin(ManuallyDrop::new(unsafe {
                File::from_raw_fd(io::stdin().as_raw_fd())
            }))
        }
        _ => io::stdin().lock(),
    }
}

/// Returns an unbuffered handle to stdout.
#[inline]
fn stdout() -> impl Write {
    cfg_select! {
        any(unix, target_os = "wasi") => {
            use std::{
                mem::ManuallyDrop,
                os::fd::{AsRawFd, FromRawFd},
            };

            struct RawStdout(ManuallyDrop<File>);

            impl Write for RawStdout {
                fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                    let res = self.0.write(buf);
                    // Retrying with the default handler dies from SIGPIPE, like gawk.
                    #[cfg(unix)]
                    if res.as_ref().is_err_and(|err| err.kind() == io::ErrorKind::BrokenPipe)
                        && uucore::signals::enable_pipe_errors().is_ok()
                    {
                        return self.0.write(buf);
                    }
                    res
                }

                fn flush(&mut self) -> io::Result<()> {
                    self.0.flush()
                }
            }

            // SAFETY: fd 1 stays open; ManuallyDrop never closes it (assumes it was open at start).
            RawStdout(ManuallyDrop::new(unsafe {
                File::from_raw_fd(io::stdout().as_raw_fd())
            }))
        }
        _ => {
            struct RawStdout(io::StdoutLock<'static>);

            impl Write for RawStdout {
                fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                    let n = self.0.write(buf)?;
                    self.0.flush()?;
                    Ok(n)
                }

                fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
                    self.0.write_all(buf)?;
                    self.0.flush()
                }

                fn flush(&mut self) -> io::Result<()> {
                    self.0.flush()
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

impl From<EventError> for RtStop {
    fn from(err: EventError) -> Self {
        Self::Error(USimpleError::new(AWK_FATAL_CODE, err.to_string()))
    }
}

impl From<io::Error> for RtStop {
    fn from(err: io::Error) -> Self {
        Self::Error(fatal(UIoError::from(err)))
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
