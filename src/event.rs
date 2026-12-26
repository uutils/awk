// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use std::{
    collections::HashMap,
    convert::Infallible,
    ffi::OsStr,
    fs::File,
    io::{self, ErrorKind, IsTerminal, Read, Result, Stdin, Write, stderr, stdin},
    mem::{ManuallyDrop, replace},
    path::Path,
    process::{Child, Command, Stdio, exit},
};

use interpreter::{
    Bytecode, CodeRange, CtrlSig, Interpreter, InterpreterError, Signal, Task,
    io::{FilePath, InputSource, IoRequest, IoResponse, StreamId},
};
use parser::DiagnosticStore;

use crate::{
    cli::{ArgQueueItem, KeyValue},
    utils::{AWK_FATAL_CODE, exit_err},
};

pub struct AwkRt<'a, 'b> {
    intrp: &'b mut Interpreter<'a>,
    /// Finished tasks to reuse (see [`Task::recycle`]). There is more than one
    /// only if a plain `getline` had to run `BEGINFILE` or `ENDFILE`.
    tasks: Vec<Task<'a>>,
    // Owned (not `&'a Bytecode<'a>`) so arena-invariant values like
    // `Rc<RefCell<_>>` arrays do not force a self-borrow of a local.
    bc: Bytecode<'a>,
    queue: &'a [ArgQueueItem],
    reader: Option<ReadSource>,
    file_rule: Option<&'static str>,
    exit_code: Option<i32>,
    ending: bool,
    diagnostics: DiagnosticStore,
    sources: HashMap<StreamId, ReadSource>,
    interactive: bool,
}

impl<'a, 'b> AwkRt<'a, 'b> {
    pub fn new(
        intrp: &'b mut Interpreter<'a>,
        bc: Bytecode<'a>,
        queue: &'a [ArgQueueItem],
        diagnostics: DiagnosticStore,
    ) -> Self {
        let interactive = stdout().is_terminal();
        intrp.set_stdout_tty(interactive);
        Self {
            intrp,
            tasks: Vec::new(),
            bc,
            queue,
            reader: None,
            file_rule: None,
            exit_code: None,
            ending: false,
            diagnostics,
            sources: HashMap::new(),
            interactive,
        }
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
        let flushed = self.flush_streams();
        self.wait_for_commands();
        match flushed {
            Ok(()) => exit(code),
            Err(err) => exit_err(Some(err), AWK_FATAL_CODE),
        }
    }

    fn wait_for_commands(&mut self) {
        let mut children = Vec::new();
        for (_, source) in self.sources.drain() {
            if let ReadSource::Command(mut child) = source {
                drop((child.stdin.take(), child.stdout.take()));
                children.push(child);
            }
        }
        for mut child in children {
            let _ = child.wait();
        }
    }

    /// Runs `code` to completion, dispatching I/O signals from the VM.
    fn drive(&mut self, code: CodeRange) -> Result<CtrlSig> {
        let mut task = match self.tasks.pop() {
            Some(task) => task,
            None => self.intrp.spawn(CodeRange::default()),
        };
        task.recycle(code);
        let res = self.run_task(&mut task);
        self.tasks.push(task);
        res
    }

    fn run_task(&mut self, task: &mut Task<'a>) -> Result<CtrlSig> {
        let mut wake = None;
        loop {
            match self.intrp.poll(task, &self.bc, wake.take()) {
                Ok(Signal::Suspend(IoRequest::NextInput)) => {
                    if let Some(rule) = self.file_rule {
                        return Err(EventError::MisplacedCtrlSig { stmt: "getline", rule }.into());
                    }
                    wake = Some(self.next_input()?.map(|more| {
                        if more {
                            IoResponse::Empty
                        } else {
                            IoResponse::EndOfInput
                        }
                    }));
                }
                Ok(Signal::Suspend(req)) => wake = Some(self.perform_io(req)),
                Ok(Signal::Terminal(t)) => return Ok(t),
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
        match self.drive_file_rule("BEGINFILE", code)? {
            // Like gawk, BEGINFILE may skip a file that didn't open; if it doesn't, that's fatal.
            CtrlSig::NextFile => Ok(true),
            CtrlSig::End => open_res.map(|_| false),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| false),
            sig @ CtrlSig::Next => Err(misplaced_ctrl_sig(&sig, "BEGINFILE").into()),
        }
    }

    fn drive_file_rule(&mut self, name: &'static str, code: CodeRange) -> Result<CtrlSig> {
        self.file_rule = Some(name);
        let sig = self.drive(code);
        self.file_rule = None;
        sig
    }

    pub fn end_file_event_loop(&mut self) -> Result<()> {
        match self.drive_file_rule("ENDFILE", self.bc.end_file_code())? {
            CtrlSig::End => Ok(()),
            CtrlSig::Exit(code) => self.end_event_loop(code).map(|_| ()),
            sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                Err(misplaced_ctrl_sig(&sig, "ENDFILE").into())
            }
        }
    }

    /// Runs the END rules and exits. `code` is the status of an earlier `exit`, if any; a bare
    /// `exit` in END keeps it, and with neither the status is 0.
    pub fn end_event_loop(&mut self, code: Option<i32>) -> Result<Infallible> {
        self.exit_code = code.or(self.exit_code);
        if !replace(&mut self.ending, true) {
            match self.drive(self.bc.end_code())? {
                CtrlSig::Exit(end_code) => self.exit_code = end_code.or(self.exit_code),
                CtrlSig::End => {}
                sig @ (CtrlSig::Next | CtrlSig::NextFile) => {
                    return Err(misplaced_ctrl_sig(&sig, "END").into());
                }
            }
        }
        self.finish(self.exit_code.unwrap_or(0))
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

        loop {
            while !self.intrp.read_record()? {
                if !self.next_input()?? {
                    return Ok(());
                }
            }
            match self.drive(range.clone())? {
                CtrlSig::End | CtrlSig::Next => {} // read next record & run rules
                CtrlSig::NextFile => {
                    self.intrp.skip_input();
                    self.close_input()?;
                }
                CtrlSig::Exit(code) => return self.end_event_loop(code).map(|_| ()),
            }
        }
    }

    fn next_input(&mut self) -> Result<Result<bool>> {
        if !self.intrp.input_ended()
            && let Some(mut reader) = self.reader.take()
        {
            let res = self
                .prepare_to_block()
                .and_then(|()| self.intrp.fill_input(&mut reader));
            self.reader = Some(reader);
            return Ok(res.map(|()| true));
        }
        self.close_input()?;
        self.open_next_input().map(Ok)
    }

    fn close_input(&mut self) -> Result<()> {
        if self.reader.take().is_some() {
            self.end_file_event_loop()?;
        }
        Ok(())
    }

    fn open_next_input(&mut self) -> Result<bool> {
        while let Some(item) = self.queue.split_off_first() {
            let (path, res) = match item {
                ArgQueueItem::File(path) => {
                    (Some(path.as_path()), File::open(path).map(ReadSource::File))
                }
                ArgQueueItem::Stdio => (None, Ok(ReadSource::Stdin(stdin()))),
                ArgQueueItem::Assignment(KeyValue { .. }) => {
                    // TODO assign variable
                    continue;
                }
            };
            let err = match res {
                Ok(src) => {
                    self.reader = Some(src);
                    None
                }
                Err(err) => Some(err),
            };
            if !self.begin_file_event_loop(path, err)? {
                return Ok(true);
            }
            self.reader = None;
        }
        Ok(false)
    }

    fn prepare_to_block(&mut self) -> Result<()> {
        if self.interactive {
            self.flush_streams()?;
        }
        Ok(())
    }

    /// Writes out everything the VM still buffers.
    fn flush_streams(&mut self) -> Result<()> {
        // on a sync driver, draining each stream is less wasteful since it
        // doesn't incur the batched request for io_uring.
        while let Some(req) = self.intrp.flush_one() {
            self.perform_io(req)?;
        }
        Ok(())
    }

    fn perform_io(&mut self, req: IoRequest) -> Result<IoResponse> {
        if matches!(req, IoRequest::Open { .. } | IoRequest::Read { .. }) {
            self.prepare_to_block()?;
        }
        match req {
            IoRequest::Open { id, source } => {
                self.sources.insert(id, ReadSource::open(source)?);
                Ok(IoResponse::Empty)
            }
            IoRequest::Read { id, mut buf } => {
                let source = self.sources.get_mut(&id).ok_or(ErrorKind::NotFound)?;
                let n = buf.read_from(source)?;
                Ok(IoResponse::Read { buf, n })
            }
            IoRequest::Write { id: StreamId::STDOUT, buf } => {
                stdout().write_all(&buf).map(|()| IoResponse::Empty)
            }
            IoRequest::Write { id: StreamId::STDERR, buf } => {
                stderr().write_all(&buf).map(|()| IoResponse::Empty)
            }
            _ => todo!(),
        }
    }
}

#[inline]
fn stdout() -> ManuallyDrop<File> {
    cfg_select! {
        windows => {
            use std::os::windows::io::{AsRawHandle, FromRawHandle};
            // SAFETY: stdout handle stays open; ManuallyDrop never closes it (assumes it is valid).
            ManuallyDrop::new(unsafe { File::from_raw_handle(io::stdout().as_raw_handle()) })
        }
        _ => {
            use std::os::fd::{AsRawFd, FromRawFd};
            // SAFETY: fd 1 stays open; ManuallyDrop never closes it (assumes it was open at start).
            ManuallyDrop::new(unsafe { File::from_raw_fd(io::stdout().as_raw_fd()) })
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

enum ReadSource {
    Stdin(Stdin),
    File(File),
    Command(Child),
}

impl ReadSource {
    fn open(source: InputSource) -> Result<Self> {
        let path = match source {
            InputSource::File(path) => path,
            InputSource::Command(command) => {
                let child = shell(&command).stdout(Stdio::piped()).spawn()?;
                return Ok(Self::Command(child));
            }
            InputSource::Coprocess(command) => {
                let mut command = shell(&command);
                let child = command.stdin(Stdio::piped()).stdout(Stdio::piped());
                return Ok(Self::Command(child.spawn()?));
            }
        };
        let file = match path {
            FilePath::Stdin => return Ok(Self::Stdin(stdin())),
            FilePath::Stdout => File::open("/dev/stdout"),
            FilePath::Stderr => File::open("/dev/stderr"),
            FilePath::Fd(fd) => duplicate_fd(fd.get()),
            FilePath::Path(path) => File::open(path),
        };
        file.map(Self::File)
    }
}

fn shell(command: &OsStr) -> Command {
    let (program, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("/bin/sh", "-c")
    };
    let mut shell = Command::new(program);
    shell.arg(flag).arg(command);
    shell
}

#[cfg(unix)]
fn duplicate_fd(fd: i32) -> Result<File> {
    use std::os::fd::BorrowedFd;
    // SAFETY: `fd` is positive, and duplicating it reports an error if it is not open.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    fd.try_clone_to_owned().map(File::from)
}

#[cfg(not(unix))]
fn duplicate_fd(_: i32) -> Result<File> {
    Err(ErrorKind::Unsupported.into())
}

impl Read for ReadSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self {
            Self::File(f) => f.read(buf),
            Self::Stdin(f) => f.read(buf),
            Self::Command(child) => child.stdout.as_mut().map_or(Ok(0), |f| f.read(buf)),
        }
    }
}
