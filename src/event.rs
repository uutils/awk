// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    collections::VecDeque,
    convert::Infallible,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Result, StdinLock, Write, stderr, stdin},
    mem,
    ops::DerefMut,
    path::Path,
    process::exit,
};

use interpreter::{
    Bytecode, CodeRange, CtrlSig, Interpreter, InterpreterError, Signal, TaskId,
    io::{IoRequest, IoResponse, StreamId},
};
use parser::DiagnosticStore;

use crate::{
    cli::{ArgQueueItem, KeyValue},
    utils::{AWK_FATAL_CODE, exit_err},
};

/// synchronous runtime. async is tbd, but I have lots of ideas :)
pub struct AwkRt<'a, 'b> {
    intrp: &'b mut Interpreter<'a>,
    /// Queue of tasks.
    spawned: VecDeque<SyncTask>,
    main_task: TaskId,
    // Owned (not `&'a Bytecode<'a>`) so arena-invariant values like
    // `Rc<RefCell<_>>` arrays do not force a self-borrow of a local.
    bc: Bytecode<'a>,
    queue: &'a [ArgQueueItem],
    diagnostics: DiagnosticStore,
}

struct RtTask<W> {
    inner: TaskId,
    waker: Option<W>,
}

/// In the sync runtime, we use the waker to store the I/O response directly.
type SyncTask = RtTask<Result<IoResponse>>;

impl<W> From<TaskId> for RtTask<W> {
    fn from(task: TaskId) -> Self {
        Self { inner: task, waker: None }
    }
}

impl<'a, 'b> AwkRt<'a, 'b> {
    pub fn new(
        intrp: &'b mut Interpreter<'a>,
        bc: Bytecode<'a>,
        queue: &'a [ArgQueueItem],
        diagnostics: DiagnosticStore,
    ) -> Self {
        let spawned = VecDeque::new();
        let main_task = intrp.spawn(CodeRange::default());
        intrp.set_stdout_tty(io::stdout().is_terminal());
        Self { intrp, spawned, main_task, bc, queue, diagnostics }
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
        match self.end_event_loop(None)? {}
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
        self.drive_task(self.main_task.into())
    }

    fn drive_task(&mut self, mut task: SyncTask) -> Result<CtrlSig> {
        let root_task = task.inner;
        loop {
            match self.intrp.poll(task.inner, &self.bc, task.waker.take()) {
                Ok(Signal::Suspend(req)) => {
                    task.waker = Some(self.perform_io(&req));
                    cycle(&mut self.spawned, &mut task);
                }
                Ok(Signal::Terminal(t)) => {
                    if task.inner == root_task || matches!(t, CtrlSig::Exit(_)) {
                        return Ok(t);
                    }
                    task = self.spawned.pop_front().unwrap();
                }
                Ok(Signal::Spawn(task)) => self.spawned.push_back(task.into()),
                Ok(Signal::Joined(id)) => {
                    if let Some(pos) = self.spawned.iter().position(|task| task.inner == id) {
                        task.waker = self.spawned[pos].waker.take();
                        self.spawned.remove(pos);
                    }
                }
                Ok(Signal::Yield) => cycle(&mut self.spawned, &mut task),
                Err(err) => return self.report(&err),
            }
        }
    }

    /// Reports a runtime error. The task that raised it is dead, so the chunk
    /// is abandoned either way; all errors are fatal today, but if one is ever
    /// not, execution carries on with the next chunk.
    fn report(&mut self, err: &InterpreterError) -> Result<CtrlSig> {
        // Keep stdout and stderr in program order.
        let _ = self.flush_streams();
        err.emit_diagnostic(&mut self.diagnostics);
        self.diagnostics.flush()?;
        if self.diagnostics.is_unrecoverable() {
            exit_err(Option::<io::Error>::None, AWK_FATAL_CODE);
        }
        Ok(CtrlSig::End)
    }

    pub fn begin_event_loop(&mut self) -> Result<()> {
        match self.drive(self.bc.begin_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| ()),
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
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| false),
            sig @ CtrlSig::Next => Err(misplaced_ctrl_sig(&sig, "BEGINFILE").into()),
        }
    }

    pub fn end_file_event_loop(&mut self) -> Result<()> {
        match self.drive(self.bc.end_file_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| ()),
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "ENDFILE").into())
            }
        }
    }

    /// Runs the END rules and exits. `code` is the status of an earlier `exit`, if any; a bare
    /// `exit` in END keeps it, and with neither the status is 0.
    pub fn end_event_loop(&mut self, mut code: Option<i32>) -> Result<Infallible> {
        code = self.drive_all_tasks(code)?;
        match self.drive(self.bc.end_code())? {
            CtrlSig::Exit(end_code) => code = end_code.or(code),
            CtrlSig::End => {}
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                return Err(misplaced_ctrl_sig(&sig, "END").into());
            }
        }
        // END may have spawned tasks too.
        code = self.drive_all_tasks(code)?;
        self.finish(code.unwrap_or(0))
    }

    /// Runs every queued task and returns an exit status.
    fn drive_all_tasks(&mut self, mut code: Option<i32>) -> Result<Option<i32>> {
        while let Some(task) = self.spawned.pop_front() {
            if let CtrlSig::Exit(other) = self.drive_task(task)? {
                code = other.or(code);
            }
        }
        Ok(code)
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
                    CtrlSig::Exit(code) => return self.end_event_loop(code).map(|_| ()),
                }
            }
            self.end_file_event_loop()?;
            *reader.get_mut() = ReadSource::None; // close file before opening next one
        }
        Ok(())
    }

    /// Writes out everything the VM still buffers.
    fn flush_streams(&mut self) -> Result<()> {
        // on a sync driver, draining each stream is less wasteful since it
        // doesn't incur the batched request for io_uring.
        while let Some(req) = self.intrp.flush_one() {
            self.perform_io(&req)?;
        }
        Ok(())
    }

    fn perform_io(&mut self, req: &IoRequest) -> Result<IoResponse> {
        match req {
            IoRequest::Write { id: StreamId::STDOUT, buf } => {
                stdout().write_all(buf).map(|()| IoResponse::Empty)
            }
            IoRequest::Write { id: StreamId::STDERR, buf } => {
                stderr().write_all(buf).map(|()| IoResponse::Empty)
            }
            _ => todo!(),
        }
    }
}

fn cycle<T>(queue: &mut VecDeque<T>, value: &mut T) {
    if let Some(front) = queue.front_mut() {
        mem::swap(front, value);
        queue.rotate_left(1);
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
