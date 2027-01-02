// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
use std::{
    ffi::OsString,
    io, mem,
    num::NonZero,
    path::{Path, PathBuf},
};

use atoi::atoi;
use hashbrown::HashMap;
use memchr::memmem;
use parser::MetaId;
use smallvec::SmallVec;
use thunderdome::Arena as Thunderdome;
use uucore::error::strip_errno;

use super::{ExecMode, Pending, Place};
use crate::{
    CtrlSig, Interpreter, InterpreterError, Signal, TaskId, exactly_one_char, first_char,
    ir::{Arg, ArgTy, Reg},
    vm::{symbols::Record, types::Value},
};

#[derive(Debug)]
pub enum FilePath {
    Stdin,
    Stdout,
    Stderr,
    Fd(NonZero<i32>),
    Path(PathBuf),
}

#[derive(Debug)]
pub enum StreamSource {
    File(FilePath),
    Command(OsString),
    Coprocess(OsString),
}

impl StreamSource {
    fn new(name: &[u8], kind: StreamKind) -> Self {
        match kind {
            StreamKind::File if name == b"-" => Self::File(FilePath::Stdin),
            StreamKind::File => Self::File(name.into()),
            StreamKind::Command => Self::Command(os_string(name)),
            StreamKind::Coprocess => Self::Coprocess(os_string(name)),
        }
    }
}

/// An I/O operation the VM hands to the driver.
#[derive(Debug)]
pub enum IoRequest {
    Open { id: StreamId, source: StreamSource },
    Read { id: StreamId, buf: Vec<u8> },
    Write { id: StreamId, buf: Vec<u8> },
    Dependent(Box<[Self]>),
    Batched(Box<[Self]>),
}

/// Generational handle to a stream in the VM's [`IoTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct StreamId(thunderdome::Index);

impl StreamId {
    #[inline]
    pub const fn slot(self) -> usize {
        self.0.slot() as usize
    }
}

/// Default buffer size for block-buffered streams and input reads.
pub const DEFAULT_BLOCK_SIZE: usize = 8 * 1024;
/// Buffer size for input reads that are expensive to dispatch.
pub const LARGE_BLOCK_SIZE: usize = 64 * 1024;
const DEFAULT_LINE_SIZE: usize = 128;
// Drop oversized buffers on recycle so one huge write or record does not pin memory.
const MAX_RETAINED_BUF_CAP: usize = LARGE_BLOCK_SIZE;

/// It is a bit unfortunate that the VM has to own the flushing logic IMO.
/// Unfortunately, it's the only sensible way to keep a fast path for buffered
/// I/O and not blow up the memory in the process. The driver could own this,
/// but perf for block-buffered I/O in hot loops would probably plummet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlushBehavior {
    Block(usize),
    Line,
    Unbuffered,
}

/// How `RS` splits input. Also tags the scan cursor, so that changing `RS`
/// between reads restarts the scan.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Splitter {
    Regex,
    Delim([u8; 4], u8),
    Paragraph,
}

impl Splitter {
    #[inline(always)]
    fn new(rs: &Value, mode: ExecMode) -> Self {
        if let Some(&[byte @ ..=0x7F]) = rs.as_str()
            && !rs.is_regex()
        {
            return Self::Delim([byte, 0, 0, 0], 1);
        }
        let bytes = rs.to_bytes();
        // Checked first: an empty `@//` also means paragraph mode.
        if bytes.is_empty() {
            return Self::Paragraph;
        }
        if rs.is_regex() {
            return Self::Regex;
        }
        let posix = mode == ExecMode::Posix;
        let delim = if posix {
            first_char(&bytes)
        } else {
            exactly_one_char(&bytes)
        };
        match delim {
            Some(c) => Self::delim(c.encode_utf8(&mut [0; 4]).as_bytes()),
            // POSIX never treats `RS` as a regexp: fall back to the first byte.
            None if posix => Self::delim(&bytes[..1]),
            None => Self::Regex,
        }
    }

    fn delim(bytes: &[u8]) -> Self {
        let mut buf = [0; 4];
        buf[..bytes.len()].copy_from_slice(bytes);
        Self::Delim(buf, bytes.len() as u8)
    }
}

pub(crate) struct InputBuf {
    buf: Vec<u8>,
    pos: usize,
    scanned: usize,
    scan_mode: Splitter,
    /// Length of `buf` when lent to the driver; `Some` while a read is in flight.
    inflight_len: Option<usize>,
    opening: bool,
    waiters: Waiters,
    err: Option<io::Error>,
    eof: bool,
}

impl InputBuf {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            scanned: 0,
            scan_mode: Splitter::Regex,
            inflight_len: None,
            opening: false,
            waiters: SmallVec::new_const(),
            err: None,
            eof: false,
        }
    }

    #[inline]
    fn data(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    #[inline]
    const fn eof(&self) -> bool {
        self.eof
    }

    #[inline]
    const fn is_busy(&self) -> bool {
        self.opening || self.inflight_len.is_some()
    }

    #[inline]
    fn scan_start(&self, mode: Splitter) -> usize {
        if self.scan_mode == mode {
            self.scanned
        } else {
            0
        }
    }

    #[inline]
    const fn set_scanned(&mut self, mode: Splitter, offset: usize) {
        self.scan_mode = mode;
        self.scanned = offset;
    }

    #[inline]
    fn consume(&mut self, n: usize) {
        self.pos += n;
        self.scanned = 0;
        if self.pos == self.buf.len() {
            self.pos = 0;
            if self.buf.capacity() > MAX_RETAINED_BUF_CAP {
                self.buf = Vec::new();
            } else {
                self.buf.clear();
            }
        }
    }

    fn take_read_buf(&mut self, block_size: usize) -> Vec<u8> {
        debug_assert!(self.inflight_len.is_none());
        if self.pos > 0 {
            let rem = self.buf.len() - self.pos;
            self.buf.copy_within(self.pos.., 0);
            self.buf.truncate(rem);
            self.pos = 0;
        }
        if self.buf.capacity() - self.buf.len() < block_size / 2 {
            self.buf.reserve(block_size);
        }
        self.inflight_len = Some(self.buf.len());
        mem::take(&mut self.buf)
    }

    fn ingest(&mut self, res: io::Result<Vec<u8>>) {
        let prev_len = self
            .inflight_len
            .take()
            .expect("read completed without an in-flight read");
        match res {
            Ok(buf) => {
                debug_assert!(buf.len() >= prev_len);
                if buf.len() == prev_len {
                    self.eof = true;
                }
                self.buf = buf;
                self.pos = 0;
            }
            Err(err) => {
                self.pos = 0;
                self.scanned = 0;
                self.err = Some(err);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamKind {
    File,
    Command,
    Coprocess,
}

pub type Waiters = SmallVec<[TaskId; 1]>;

pub(crate) struct IoTable {
    // bikeshed: there might be a read and write stream.
    by_name: HashMap<Box<[u8]>, SmallVec<[StreamId; 2]>>,
    slots: Thunderdome<Stream>,
    stdin: Option<StreamId>,
    stdout: StreamId,
    stderr: StreamId,
    current_input: Option<StreamId>,
    input_ended: bool,
    read_size: usize,
}

pub(crate) struct Stream {
    kind: StreamKind,
    // state: StreamState,      // bikeshed: Opening | Open { flush } | Closed
    /// Bytes printed but not yet handed to the driver.
    out: Vec<u8>,
    pub(crate) input: InputBuf,
    flush: FlushBehavior,
}

impl Stream {
    #[inline]
    pub(crate) const fn new(kind: StreamKind, flush: FlushBehavior) -> Self {
        Self {
            kind,
            out: Vec::new(),
            input: InputBuf::new(),
            flush,
        }
    }

    #[inline]
    const fn default_cap(&self) -> usize {
        match self.flush {
            FlushBehavior::Block(n) => n,
            FlushBehavior::Line | FlushBehavior::Unbuffered => DEFAULT_LINE_SIZE,
        }
    }

    /// Enables write access to the inner buffer; returns the inner buffer if it
    /// needs flushing. What `f` wrote is dropped if it fails.
    #[inline]
    pub(crate) fn fill_with<E>(
        &mut self,
        f: impl FnOnce(&mut Vec<u8>) -> Result<(), E>,
    ) -> Result<Option<Vec<u8>>, E> {
        if self.out.capacity() == 0 {
            self.out.reserve(self.default_cap());
        }
        let mid = self.out.len();
        f(&mut self.out).inspect_err(|_| self.out.truncate(mid))?;
        Ok(self.flush_new(mid))
    }

    /// Applies the flush policy after `out[mid..]` was appended, and
    /// returns the bytes to send to the driver, if any.
    fn flush_new(&mut self, mid: usize) -> Option<Vec<u8>> {
        match self.flush {
            FlushBehavior::Unbuffered => self.take(),
            FlushBehavior::Block(n) => (self.out.len() >= n).then(|| self.take()).flatten(),
            FlushBehavior::Line => {
                let nl = memchr::memrchr(b'\n', &self.out[mid..])?;
                let end = mid + nl + 1;
                if end == self.out.len() {
                    self.take()
                } else {
                    // Keep the partial line for the next flush.
                    let tail = self.out.split_off(end);
                    Some(mem::replace(&mut self.out, tail))
                }
            }
        }
    }

    /// Takes the inner buffer if it is not empty.
    pub(crate) fn take(&mut self) -> Option<Vec<u8>> {
        (!self.out.is_empty()).then(|| mem::take(&mut self.out))
    }

    pub(crate) fn recycle(&mut self, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        let max_cap = MAX_RETAINED_BUF_CAP.max(self.default_cap().saturating_mul(2));
        if self.out.is_empty() && cap > self.out.capacity() && cap <= max_cap {
            buf.clear();
            self.out = buf;
        }
    }
}

impl IoTable {
    pub fn new() -> Self {
        let mut slots = Thunderdome::new();
        let mut insert = |flush| StreamId(slots.insert(Stream::new(StreamKind::File, flush)));
        let stdin = insert(FlushBehavior::Unbuffered);
        let stdout = insert(FlushBehavior::Line);
        let stderr = insert(FlushBehavior::Unbuffered);
        Self {
            by_name: HashMap::new(),
            slots,
            stdin: Some(stdin),
            stdout,
            stderr,
            current_input: None,
            input_ended: false,
            read_size: DEFAULT_BLOCK_SIZE,
        }
    }

    pub(crate) fn get_mut(&mut self, id: StreamId) -> &mut Stream {
        &mut self.slots[id.0]
    }

    pub(crate) fn get_mut_opt(&mut self, id: StreamId) -> Option<&mut Stream> {
        self.slots.get_mut(id.0)
    }

    pub(crate) const fn stdin(&self) -> Option<StreamId> {
        self.stdin
    }

    pub(crate) const fn stdout(&self) -> StreamId {
        self.stdout
    }

    pub(crate) const fn stderr(&self) -> StreamId {
        self.stderr
    }

    pub(crate) const fn current_input(&self) -> Option<StreamId> {
        self.current_input
    }

    pub(crate) const fn select_stdin(&mut self) -> Option<StreamId> {
        self.current_input = self.stdin;
        self.stdin
    }

    pub(crate) fn set_flush(&mut self, id: StreamId, flush: FlushBehavior) {
        self.get_mut(id).flush = flush;
    }

    fn insert(&mut self, kind: StreamKind) -> StreamId {
        let stream = Stream::new(kind, FlushBehavior::Unbuffered);
        StreamId(self.slots.insert(stream))
    }

    pub(crate) fn open_input(&mut self) -> StreamId {
        let id = self.insert(StreamKind::File);
        self.current_input = Some(id);
        id
    }

    fn find(&self, name: &[u8], kind: StreamKind) -> Option<StreamId> {
        let ids = self.by_name.get(name)?;
        ids.iter().copied().find(|id| self.slots[id.0].kind == kind)
    }

    fn open_named(&mut self, name: &[u8], kind: StreamKind) -> StreamId {
        let id = self.insert(kind);
        self.get_mut(id).input.opening = true;
        self.by_name.entry(name.into()).or_default().push(id);
        id
    }

    fn remove_named(&mut self, name: &[u8], id: StreamId) {
        if let Some(ids) = self.by_name.get_mut(name) {
            ids.retain(|other| *other != id);
            if ids.is_empty() {
                self.by_name.remove(name);
            }
        }
        self.slots.remove(id.0);
    }

    pub(crate) fn close_input(&mut self, id: StreamId) {
        if self.stdin == Some(id) {
            self.stdin = None;
        }
        if self.current_input == Some(id) {
            self.current_input = None;
        }
        self.slots.remove(id.0);
    }

    pub(crate) fn clear_read_waiter(&mut self, id: StreamId, waiter: TaskId) {
        if let Some(s) = self.get_mut_opt(id) {
            s.input.waiters.retain(|other| *other != waiter);
        }
    }

    /// Takes the buffered output of the first stream that has any.
    pub(crate) fn flush_one(&mut self) -> Option<IoRequest> {
        self.slots.iter_mut().find_map(|(i, s)| {
            s.take()
                .map(|buf| IoRequest::Write { id: StreamId(i), buf })
        })
    }

    /// Takes the buffered output of all open writable streams.
    pub(crate) fn flush_all(&mut self) -> IoRequest {
        IoRequest::Batched(self.flush_iter().collect())
    }

    /// Takes the buffered output of all open writable streams.
    pub(crate) fn flush_iter(&mut self) -> impl Iterator<Item = IoRequest> {
        self.slots.iter_mut().filter_map(|(i, s)| {
            s.take()
                .map(|buf| IoRequest::Write { id: StreamId(i), buf })
        })
    }

    pub(crate) fn recycle(&mut self, id: StreamId, buf: Vec<u8>) {
        if let Some(stream) = self.slots.get_mut(id.0) {
            stream.recycle(buf);
        }
    }
}

impl Default for IoTable {
    fn default() -> Self {
        Self::new()
    }
}

impl From<&[u8]> for FilePath {
    fn from(value: &[u8]) -> Self {
        match value {
            b"/dev/stdin" | b"/dev/fd/0" => Self::Stdin,
            b"/dev/stdout" | b"/dev/fd/1" => Self::Stdout,
            b"/dev/stderr" | b"/dev/fd/2" => Self::Stderr,
            s if let Some(n) = s.strip_prefix(b"/dev/fd/").and_then(atoi::<i32>)
                && n.is_positive() =>
            {
                // SAFETY: The zero variant is handled in the first arm *and* in
                // the `is_positive` check.
                Self::Fd(unsafe { NonZero::new_unchecked(n) })
            }
            s => Self::Path(os_string(s).into()),
        }
    }
}

fn os_string(bytes: &[u8]) -> OsString {
    cfg_select! {
        unix => OsStr::from_bytes(bytes).into(),
        _ => String::from_utf8_lossy(bytes).into_owned().into(),
    }
}

impl<'a> Interpreter<'a> {
    /// A bit dirty, but does the trick.
    pub fn set_stdout_tty(&mut self, is_a_tty: bool) {
        let flush = if is_a_tty {
            FlushBehavior::Line
        } else {
            FlushBehavior::Block(DEFAULT_BLOCK_SIZE)
        };
        let stdout = self.vm.io.stdout();
        self.vm.io.set_flush(stdout, flush);
    }

    /// Sets how much buffer space each input read is given.
    pub const fn set_read_size(&mut self, size: usize) {
        self.vm.io.read_size = size;
    }

    pub const fn stdin_stream(&self) -> Option<StreamId> {
        self.vm.io.stdin()
    }

    pub const fn stdout_stream(&self) -> StreamId {
        self.vm.io.stdout()
    }

    pub const fn stderr_stream(&self) -> StreamId {
        self.vm.io.stderr()
    }

    pub const fn current_input_stream(&self) -> Option<StreamId> {
        self.vm.io.current_input()
    }

    pub fn has_unflushed_prompt(&mut self) -> bool {
        let stdout = self.vm.io.stdout();
        let stdout = self.vm.io.get_mut(stdout);
        stdout.flush == FlushBehavior::Line && !stdout.out.is_empty()
    }

    pub fn flush_one(&mut self) -> Option<IoRequest> {
        self.vm.io.flush_one()
    }

    pub fn flush_all(&mut self) -> IoRequest {
        self.vm.io.flush_all()
    }

    pub fn flush_iter(&mut self) -> impl Iterator<Item = IoRequest> {
        self.vm.io.flush_iter()
    }

    pub const fn select_stdin(&mut self) -> Option<StreamId> {
        self.vm.io.select_stdin()
    }

    pub fn open_input_stream(&mut self) -> StreamId {
        self.vm.io.open_input()
    }

    pub fn close_input_stream(&mut self, id: StreamId) -> Waiters {
        let waiters = self.wake_readers(id);
        self.vm.io.close_input(id);
        waiters
    }

    pub const fn end_input(&mut self) {
        self.vm.io.input_ended = true;
    }

    /// Pushes a completion result for a read operation of the given stream to
    /// the I/O table, and marks the stream as available. Afterwards, the parked
    /// tasks are returned and may be resumed at any time. This also reclaims the
    /// stream's buffer. Ignores closed streams and ingests abandoned stream's
    /// data, returning no tasks in either case.
    pub fn complete_read(&mut self, id: StreamId, res: io::Result<Vec<u8>>) -> Waiters {
        let Some(stream) = self.vm.io.get_mut_opt(id) else {
            return Waiters::new();
        };
        stream.input.ingest(res);
        self.wake_readers(id)
    }

    pub fn has_reached_eof(&mut self, id: StreamId) -> bool {
        let stream = self.vm.io.get_mut_opt(id);
        stream.is_some_and(|stream| stream.input.eof())
    }

    pub fn complete_open(&mut self, id: StreamId, res: io::Result<()>) -> Waiters {
        let input = &mut self.vm.io.get_mut(id).input;
        debug_assert!(input.opening);
        match res {
            Ok(()) => input.opening = false,
            Err(err) => input.err = Some(err),
        }
        self.wake_readers(id)
    }

    fn wake_readers(&mut self, id: StreamId) -> Waiters {
        let waiters = mem::take(&mut self.vm.io.get_mut(id).input.waiters);
        for waiter in &waiters {
            let task = &mut self.tasks[waiter.0];
            debug_assert!(matches!(task.pending, Some(Pending::Read(s)) if s == id));
            task.pending = None;
        }
        waiters
    }

    fn park_reader(&mut self, current: TaskId, id: StreamId) {
        self.vm.io.get_mut(id).input.waiters.push(current);
        self.tasks[current.0].pending = Some(Pending::Read(id));
    }

    /// Pushes a completion result for a write operation of the given stream to
    /// the original task, if any; this may be resumed if the return value is
    /// [`Some`]. A [`None`] `task` argument means this was initiated by the
    /// driver (e.g., error flushes), and the driver handles errors. This also
    /// recycles the buffers for later reuse. Gives the error back if no task
    /// will be resumed and observe it.
    pub fn complete_write(
        &mut self,
        task: Option<TaskId>,
        id: StreamId,
        res: io::Result<Vec<u8>>,
    ) -> io::Result<Option<TaskId>> {
        let err = match res {
            Ok(buf) => {
                self.vm.io.recycle(id, buf);
                None
            }
            Err(err) => Some(err),
        };
        let waiting = task.and_then(|tid| {
            let slot = self.tasks.get_mut(tid.0)?;
            matches!(slot.pending, Some(Pending::Write(s)) if s == id).then_some((tid, slot))
        });
        let Some((tid, slot)) = waiting else {
            return err.map_or(Ok(None), Err);
        };
        match err {
            None => {
                slot.pending = None;
                slot.program_counter += 1;
            }
            Some(err) => slot.pending = Some(Pending::WriteErr(err)),
        }
        Ok(Some(tid))
    }

    /// sets the built-in variables about the new file and handles errors from the I/O layer
    /// appropriately. Note that the VM is sans-io, so such logic lives separated here.
    ///
    /// Gives `res` back when the open error is fatal.
    pub fn begin_file_prelude(
        &mut self,
        f: Option<&Path>,
        res: Option<io::Error>,
        has_begin_file: bool,
    ) -> io::Result<()> {
        // If path is none, this is stdin (filename `-`).
        let name = f.map_or(b"-".as_slice(), |p| p.as_os_str().as_encoded_bytes());
        let errno = match res {
            Some(ref e) => e.raw_os_error().unwrap_or(-1) as _,
            None => 0,
        };

        self.vm.symbols.filename = Value::new_string(name.into());
        self.vm.symbols.errno = Value::new_int(errno);
        self.vm.symbols.fnr = Value::new_int(0);
        // Like gawk, BEGINFILE never sees the previous file's last record.
        // Without BEGINFILE, $0 survives an empty last file for END.
        if has_begin_file {
            self.vm.record.clear();
        }

        // TODO: an open error isn't fatal when `PROCINFO` marks input as non-fatal.
        res.map_or(Ok(()), Err)
    }

    pub(crate) fn step_read_record(
        &mut self,
        current: TaskId,
        metadata: &[Option<MetaId>],
    ) -> crate::vm::Result<Option<Signal>> {
        let step = match self.vm.io.current_input() {
            Some(id) => self.step_input(current, id, metadata, Record::replace)?,
            None => InputStep::Eof,
        };
        match step {
            InputStep::Record(()) => {
                self.vm.symbols.nr.increment();
                self.vm.symbols.fnr.increment();
                Ok(None)
            }
            InputStep::Eof => Ok(Some(self.finish(
                current,
                CtrlSig::NextFile,
                Value::new_unassigned(),
            ))),
            InputStep::Failed(err) => {
                let pc = self.tasks[current.0].program_counter;
                Err(InterpreterError::Io(self.vm.span_opt_at(pc, metadata), err))
            }
            InputStep::Park(sig) => Ok(Some(sig)),
        }
    }

    #[inline(never)]
    pub(super) fn step_getline(
        &mut self,
        current: TaskId,
        dest: Reg,
        place: Option<Place>,
        named: Option<(Arg, ArgTy, StreamKind)>,
        metadata: &[Option<MetaId>],
    ) -> crate::vm::Result<Option<Signal>> {
        let store = |record: &mut Record, data: &[u8]| {
            if place.is_none() {
                record.replace(data);
            }
            place.map(|place| (place, Value::new_input_string(data.into())))
        };
        let Some((name, ty, kind)) = named else {
            let step = match self.vm.io.current_input() {
                Some(id) => self.step_input(current, id, metadata, store)?,
                None => InputStep::Eof,
            };
            if matches!(step, InputStep::Eof) && !self.vm.io.input_ended {
                return Ok(Some(Signal::NextInput));
            }
            match step {
                InputStep::Record(_) => {
                    self.vm.symbols.nr.increment();
                    self.vm.symbols.fnr.increment();
                }
                // Go on with the next file, or a loop over a directory never ends.
                InputStep::Failed(_) => {
                    if let Some(id) = self.vm.io.current_input() {
                        self.vm.io.get_mut(id).input.eof = true;
                    }
                }
                InputStep::Eof | InputStep::Park(_) => {}
            }
            return self.finish_getline(current, dest, step, metadata);
        };

        let mut ctx = self.ctx(current);
        let name = ctx.get_val(name, ty, metadata, Value::clone)?;
        let name = &*name.to_bytes();
        let Some(id) = ctx.vm.io.find(name, kind) else {
            let refused = if name.is_empty() {
                Some(io::ErrorKind::InvalidInput)
            } else {
                ctx.vm.sandbox.then_some(io::ErrorKind::PermissionDenied)
            };
            if let Some(err) = refused {
                return Err(InterpreterError::Io(ctx.get_span_opt(metadata), err.into()));
            }
            let id = ctx.vm.io.open_named(name, kind);
            self.park_reader(current, id);
            let source = StreamSource::new(name, kind);
            return Ok(Some(Signal::Suspend(IoRequest::Open { id, source })));
        };

        let step = self.step_input(current, id, metadata, store)?;
        if matches!(step, InputStep::Failed(_)) && self.vm.io.get_mut(id).input.opening {
            self.vm.io.remove_named(name, id);
        }
        self.finish_getline(current, dest, step, metadata)
    }

    fn finish_getline(
        &mut self,
        current: TaskId,
        dest: Reg,
        step: InputStep<Option<(Place, Value<'a>)>>,
        metadata: &[Option<MetaId>],
    ) -> crate::vm::Result<Option<Signal>> {
        let ret = match step {
            InputStep::Record(var) => {
                if let Some((place, val)) = var {
                    place.write(&mut self.ctx(current), val, metadata)?;
                }
                1
            }
            // BUG(gawk): a field target raises NF here, even though nothing is stored.
            InputStep::Eof => 0,
            InputStep::Failed(err) => {
                self.vm.symbols.errno = Value::new_string(strip_errno(&err).as_bytes().into());
                -1
            }
            InputStep::Park(sig) => return Ok(Some(sig)),
        };
        self.ctx(current).write_reg(dest, Value::new_int(ret));
        Ok(None)
    }

    // TODO: on Windows, we must strip `\r` depending on BINMODE.
    #[inline(always)]
    fn step_input<T>(
        &mut self,
        current: TaskId,
        id: StreamId,
        metadata: &[Option<MetaId>],
        f: impl FnOnce(&mut Record, &[u8]) -> T,
    ) -> crate::vm::Result<InputStep<T>> {
        let read_size = self.vm.io.read_size;
        let input = &mut self.vm.io.get_mut(id).input;
        if let Some(err) = input.err.take() {
            return Ok(InputStep::Failed(err));
        }
        if input.is_busy() {
            self.park_reader(current, id);
            return Ok(InputStep::Park(Signal::Wait));
        }

        let mode = Splitter::new(&self.vm.symbols.rs, self.vm.settings.mode);

        if mode == Splitter::Paragraph && input.scan_start(mode) == 0 && skip_newlines(input) {
            self.vm.symbols.rt = Value::new_str(b"");
        }
        let (data, eof, start) = (input.data(), input.eof(), input.scan_start(mode));

        // Each splitter yields `(record_len, consumed)`; `data[record_len..consumed]` is `RT`.
        let mut resume = 0;
        let found = match mode {
            _ if data.is_empty() => None,
            Splitter::Delim(buf, len) => {
                let delim = &buf[..usize::from(len)];
                resume = data.len().saturating_sub(delim.len() - 1);
                let hay = &data[start..];
                let hit = match *delim {
                    [byte] => memchr::memchr(byte, hay),
                    _ => memmem::find(hay, delim),
                };
                hit.map(|i| (start + i, start + i + delim.len()))
            }
            Splitter::Paragraph => {
                let split = blank_line_split(data, start).map(|(len, rt)| (len, len + rt));
                resume = split.map_or(
                    data.len() - usize::from(data.ends_with(b"\n")),
                    |(len, _)| len,
                );
                split.filter(|&(_, end)| eof || end < data.len())
            }
            Splitter::Regex => {
                let re = self.vm.rs_regex.get_or_insert_with(|| {
                    self.vm
                        .regexes
                        .resolve(&self.vm.symbols.rs, self.vm.settings.mode)
                });
                // A match touching the end may still grow.
                match re.find_nonempty_match(data, self.vm.settings) {
                    Ok(m) => m
                        .filter(|m| eof || m.end < data.len())
                        .map(|m| (m.start, m.end)),
                    Err(e) => {
                        let pc = self.tasks[current.0].program_counter;
                        return Err(InterpreterError::Regex(
                            self.vm.span_opt_at(pc, metadata),
                            e,
                        ));
                    }
                }
            }
        };
        let found = found.or_else(|| {
            let trim = usize::from(mode == Splitter::Paragraph && data.ends_with(b"\n"));
            (eof && !data.is_empty()).then(|| (data.len() - trim, data.len()))
        });

        let Some((len, end)) = found else {
            if eof {
                return Ok(InputStep::Eof);
            }
            input.set_scanned(mode, resume);
            let buf = input.take_read_buf(read_size);
            self.park_reader(current, id);
            return Ok(InputStep::Park(Signal::Suspend(IoRequest::Read {
                id,
                buf,
            })));
        };
        let record = f(&mut self.vm.record, &data[..len]);
        set_rt(&mut self.vm.symbols.rt, &data[len..end]);
        input.consume(end);
        Ok(InputStep::Record(record))
    }
}

enum InputStep<T> {
    Record(T),
    Eof,
    Failed(io::Error),
    Park(Signal),
}

/// Drops the newlines ahead of a paragraph. One is kept while nothing else has
/// arrived, so that a newline-only stream still clears `RT` (returns `true`).
fn skip_newlines(input: &mut InputBuf) -> bool {
    let data = input.data();
    let lead = data.iter().take_while(|&&b| b == b'\n').count();
    if lead < data.len() {
        input.consume(lead);
    } else if lead > 0 {
        if input.eof() {
            input.consume(lead);
            return true;
        }
        input.consume(lead - 1);
    }
    false
}

#[inline(always)]
fn set_rt(var: &mut Value<'_>, rt: &[u8]) {
    var.set(match rt {
        b"" => Value::new_str(b""),
        b"\n" => Value::new_str(b"\n"),
        b"\n\n" => Value::new_str(b"\n\n"),
        // Often the same as in the last record: don't allocate it again.
        _ if var.is_string() && var.as_str() == Some(rt) => return,
        _ => Value::new_string(rt.into()),
    });
}

/// Finds a blank-line boundary in `buf`, starting from `start`.
///
/// Returns `(content_len, rt_len)` where `buf[..content_len]` is the record and
/// `buf[content_len..content_len + rt_len]` is the run of separator newlines.
/// Boundaries are newline *bytes* (`0x0A`), matching awk's byte-oriented records.
fn blank_line_split(buf: &[u8], start: usize) -> Option<(usize, usize)> {
    for rel in memchr::memchr_iter(b'\n', &buf[start..]) {
        let i = start + rel;
        if buf.get(i + 1) == Some(&b'\n') {
            let rt_len = buf[i..].iter().take_while(|&&c| c == b'\n').count();
            return Some((i, rt_len));
        }
    }
    None
}
