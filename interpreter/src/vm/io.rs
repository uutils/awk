// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
use std::{
    io, mem,
    num::NonZero,
    ops::Range,
    path::{Path, PathBuf},
    str::from_utf8,
};

use atoi::atoi;
use hashbrown::HashMap;
use memchr::memmem;
use parser::MetaId;
use smallvec::SmallVec;
use thunderdome::Arena as Thunderdome;

use super::{ExecMode, Pending};
use crate::{
    CtrlSig, Interpreter, InterpreterError, Signal, TaskId, exactly_one_char, first_char,
    vm::types::Value,
};

#[derive(Debug)]
pub enum FilePath {
    Stdin,
    Stdout,
    Stderr,
    Fd(NonZero<i32>),
    Path(PathBuf),
}

/// An I/O operation the VM hands to the driver.
#[derive(Debug)]
pub enum IoRequest {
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
    #[inline]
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
    pub(crate) waiter: Option<TaskId>,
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
            waiter: None,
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
    const fn read_in_flight(&self) -> bool {
        self.inflight_len.is_some()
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

pub(crate) struct IoTable {
    // bikeshed: there might be a read and write stream.
    _by_name: HashMap<Box<[u8]>, SmallVec<[StreamId; 2]>>,
    slots: Thunderdome<Stream>,
    stdin: Option<StreamId>,
    stdout: StreamId,
    stderr: StreamId,
    current_input: Option<StreamId>,
    read_size: usize,
}

pub(crate) struct Stream {
    // kind: StreamKind,
    // state: StreamState,      // bikeshed: Opening | Open { flush } | Closed
    /// Bytes printed but not yet handed to the driver.
    out: Vec<u8>,
    pub(crate) input: InputBuf,
    flush: FlushBehavior,
}

impl Stream {
    #[inline]
    pub(crate) const fn new(flush: FlushBehavior) -> Self {
        Self { out: Vec::new(), input: InputBuf::new(), flush }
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
        let stdin = StreamId(slots.insert(Stream::new(FlushBehavior::Unbuffered)));
        let stdout = StreamId(slots.insert(Stream::new(FlushBehavior::Line)));
        let stderr = StreamId(slots.insert(Stream::new(FlushBehavior::Unbuffered)));
        Self {
            _by_name: HashMap::new(),
            slots,
            stdin: Some(stdin),
            stdout,
            stderr,
            current_input: None,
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

    pub(crate) fn open_input(&mut self) -> StreamId {
        let id = StreamId(self.slots.insert(Stream::new(FlushBehavior::Unbuffered)));
        self.current_input = Some(id);
        id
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
        if let Some(s) = self.get_mut_opt(id)
            && s.input.waiter == Some(waiter)
        {
            s.input.waiter = None;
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
            s => cfg_select! {
                unix => Self::Path(OsStr::from_bytes(s).into()),
                _ => Self::Path(String::from_utf8_lossy(s).into_owned().into()),
            },
        }
    }
}

impl Interpreter<'_> {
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

    pub fn close_input_stream(&mut self, id: StreamId) {
        self.vm.io.close_input(id);
    }

    /// Pushes a completion result for a read operation of the given stream to
    /// the I/O table, and marks the stream as available. Afterwards, the parked
    /// task is returned and may be resumed at any time. This also reclaims the
    /// stream's buffer. Ignores closed streams and ingests abandoned stream's
    /// data, returning [`None`] in either case.
    pub fn complete_read(&mut self, id: StreamId, res: io::Result<Vec<u8>>) -> Option<TaskId> {
        let stream = self.vm.io.get_mut_opt(id)?;
        stream.input.ingest(res);
        let waiter = stream.input.waiter.take()?;
        let task = self.tasks.get_mut(waiter.0)?;
        debug_assert!(matches!(task.pending, Some(Pending::Read(s)) if s == id));
        task.pending = None;
        Some(waiter)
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

    // TODO: on Windows, we must strip `\r` depending on BINMODE.
    pub(crate) fn step_read_record(
        &mut self,
        current: TaskId,
        metadata: &[Option<MetaId>],
    ) -> crate::vm::Result<Option<Signal>> {
        let Some(id) = self.vm.io.current_input() else {
            return Ok(Some(self.finish(
                current,
                CtrlSig::NextFile,
                Value::new_unassigned(),
            )));
        };

        let read_size = self.vm.io.read_size;
        let input = &mut self.vm.io.get_mut(id).input;
        if input.read_in_flight() {
            debug_assert!(input.waiter.is_none());
            input.waiter = Some(current);
            self.tasks[current.0].pending = Some(Pending::Read(id));
            return Ok(Some(Signal::Wait));
        }
        if let Some(err) = input.err.take() {
            let pc = self.tasks[current.0].program_counter;
            return Err(InterpreterError::Io(self.vm.span_opt_at(pc, metadata), err));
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
                let (re, lookahead) = self.vm.rs_regex.get_or_insert_with(|| {
                    let settings = self.vm.settings;
                    let re = self.vm.regexes.resolve(&self.vm.symbols.rs, settings.mode);
                    let groups = re.automaton(settings).map_or(0, minrx::Regex::capture_len);
                    let lookahead = Lookahead::of(&re, groups);
                    (re, lookahead)
                });
                let ready = if eof { data } else { complete_chars(data) };
                // A match this close to the end may still grow.
                match re.find_nonempty_match(ready, self.vm.settings) {
                    Ok(m) => m
                        .filter(|m| eof || lookahead.is_final(m, ready.len()))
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
                return Ok(Some(self.finish(
                    current,
                    CtrlSig::NextFile,
                    Value::new_unassigned(),
                )));
            }
            input.set_scanned(mode, resume);
            let buf = input.take_read_buf(read_size);
            input.waiter = Some(current);
            self.tasks[current.0].pending = Some(Pending::Read(id));
            return Ok(Some(Signal::Suspend(IoRequest::Read { id, buf })));
        };
        self.vm.record.write_new().extend_from_slice(&data[..len]);
        set_rt(&mut self.vm.symbols.rt, &data[len..end]);
        input.consume(end);
        self.vm.symbols.nr.increment();
        self.vm.symbols.fnr.increment();
        Ok(None)
    }
}

/// Leaves out a UTF-8 character at the end that hasn't fully arrived.
fn complete_chars(data: &[u8]) -> &[u8] {
    let is_cut = |&len: &usize| {
        from_utf8(&data[data.len() - len..])
            .is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
    };
    let cut = (1..=data.len().min(3)).find(is_cut).unwrap_or(0);
    &data[..data.len() - cut]
}

/// How much input must have arrived before a match of `RS` can't grow anymore.
#[derive(Clone, Copy)]
pub(crate) enum Lookahead {
    FromStart(usize),
    FromEnd(usize),
}

impl Lookahead {
    fn of(pattern: &[u8], groups: usize) -> Self {
        let has_any = |bytes: &[u8]| pattern.iter().any(|b| bytes.contains(b));
        if !has_any(b"*+?{|") {
            // `$` and operators like `\>` depend on the next byte.
            return Self::FromEnd(usize::from(has_any(br"$\")));
        }
        // At least the length of the longest match, unless a repetition has no limit.
        let len = pattern.iter().filter(|b| !b"?|".contains(b)).count();
        let len = len.saturating_sub(2 * groups);
        // Anything but a literal may match a character of up to four bytes.
        let is_literal = pattern.is_ascii() && !has_any(br".[\");
        let len = if is_literal { len } else { len * 4 };
        let len = pattern
            .split(|&b| b == b'{')
            .skip(1)
            .filter_map(|rest| rest.split(|&b| b == b'}').next())
            .filter_map(|counts| counts.rsplit(|&b| b == b',').find_map(atoi::<usize>))
            .fold(len, |len, count| len.saturating_mul(count.max(1)));
        if has_any(b"*+") || memmem::find(pattern, b",}").is_some() {
            Self::FromEnd(len)
        } else {
            Self::FromStart(len)
        }
    }

    const fn is_final(self, found: &Range<usize>, available: usize) -> bool {
        match self {
            Self::FromStart(len) => available - found.start >= len,
            Self::FromEnd(len) => available - found.end >= len,
        }
    }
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

#[inline]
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
