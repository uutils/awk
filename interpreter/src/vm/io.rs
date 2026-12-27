// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
use std::{
    io::{self, BufRead, ErrorKind},
    mem::{self},
    num::NonZero,
    path::{Path, PathBuf},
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
const DEFAULT_LINE_SIZE: usize = 128;
// Drop oversized buffers on recycle so one huge write or record does not pin memory.
const MAX_RETAINED_BUF_CAP: usize = 64 * 1024;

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
    fn new(rs: &Value, mode: ExecMode) -> Self {
        let bytes = rs.to_bytes();
        // Checked first: an empty `@//` also means paragraph mode.
        if bytes.is_empty() {
            return Self::Paragraph;
        }
        if rs.is_regex() {
            return Self::Regex;
        }
        let posix = mode == ExecMode::Posix;
        let delim = if posix { first_char(&bytes) } else { exactly_one_char(&bytes) };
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

    fn take_read_buf(&mut self) -> Vec<u8> {
        debug_assert!(self.inflight_len.is_none());
        if self.pos > 0 {
            let rem = self.buf.len() - self.pos;
            self.buf.copy_within(self.pos.., 0);
            self.buf.truncate(rem);
            self.pos = 0;
        }
        if self.buf.capacity() - self.buf.len() < DEFAULT_BLOCK_SIZE / 2 {
            self.buf.reserve(DEFAULT_BLOCK_SIZE);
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
        let stdout = self.io.stdout();
        self.io.set_flush(stdout, flush);
    }

    pub const fn stdin_stream(&self) -> Option<StreamId> {
        self.io.stdin()
    }

    pub const fn stdout_stream(&self) -> StreamId {
        self.io.stdout()
    }

    pub const fn stderr_stream(&self) -> StreamId {
        self.io.stderr()
    }

    pub const fn current_input_stream(&self) -> Option<StreamId> {
        self.io.current_input()
    }

    pub fn flush_one(&mut self) -> Option<IoRequest> {
        self.io.flush_one()
    }

    pub fn flush_all(&mut self) -> IoRequest {
        self.io.flush_all()
    }

    pub fn flush_iter(&mut self) -> impl Iterator<Item = IoRequest> {
        self.io.flush_iter()
    }

    pub const fn select_stdin(&mut self) -> Option<StreamId> {
        self.io.select_stdin()
    }

    pub fn open_input_stream(&mut self) -> StreamId {
        self.io.open_input()
    }

    pub fn close_input_stream(&mut self, id: StreamId) {
        self.io.close_input(id);
    }

    pub fn complete_read(&mut self, id: StreamId, res: io::Result<Vec<u8>>) -> Option<TaskId> {
        let stream = self.io.get_mut_opt(id)?;
        stream.input.ingest(res);
        let waiter = stream.input.waiter.take()?;
        let task = self.tasks.get_mut(waiter.0)?;
        debug_assert!(matches!(task.pending, Some(Pending::Read(s)) if s == id));
        task.pending = None;
        Some(waiter)
    }

    pub fn complete_write(
        &mut self,
        task: Option<TaskId>,
        id: StreamId,
        res: io::Result<Vec<u8>>,
    ) -> Option<TaskId> {
        let err = match res {
            Ok(buf) => {
                self.io.recycle(id, buf);
                None
            }
            Err(err) => Some(err),
        };
        let tid = task?;
        let slot = self.tasks.get_mut(tid.0)?;
        if !matches!(slot.pending, Some(Pending::Write(s)) if s == id) {
            return None;
        }
        match err {
            None => {
                slot.pending = None;
                slot.program_counter += 1;
            }
            Some(err) => slot.pending = Some(Pending::WriteErr(err)),
        }
        Some(tid)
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

        self.symbols.filename = Value::new_string(name.into());
        self.symbols.errno = Value::new_int(errno);
        self.symbols.fnr = Value::new_int(0);
        // Like gawk, BEGINFILE never sees the previous file's last record.
        // Without BEGINFILE, $0 survives an empty last file for END.
        if has_begin_file {
            self.record.clear();
        }

        // Leftover input must not leak across files.
        self.rs_leftover.clear();

        // TODO: an open error isn't fatal when `PROCINFO` marks input as non-fatal.
        res.map_or(Ok(()), Err)
    }

    // TODO: on Windows, we must strip `\r` depending on BINMODE.
    pub(crate) fn step_read_record(
        &mut self,
        current: TaskId,
        metadata: &[Option<MetaId>],
    ) -> crate::vm::Result<Option<Signal>> {
        let Some(id) = self.io.current_input() else {
            return Ok(Some(self.finish(
                current,
                CtrlSig::NextFile,
                Value::new_unassigned(),
            )));
        };

        let input = &mut self.io.get_mut(id).input;
        if input.read_in_flight() {
            debug_assert!(input.waiter.is_none());
            input.waiter = Some(current);
            self.ctx.pending = Some(Pending::Read(id));
            return Ok(Some(Signal::Wait));
        }
        if let Some(err) = input.err.take() {
            return Err(InterpreterError::Io(self.get_span_opt(metadata), err));
        }

        let mode = Splitter::new(&self.symbols.rs, self.mode);
        if mode == Splitter::Regex {
            ensure_rs_regex(
                &mut self.rs_regex_cache,
                &self.symbols.rs.regex_source(self.mode),
            );
        }

        if mode == Splitter::Paragraph && input.scan_start(mode) == 0 && skip_newlines(input) {
            self.symbols.rt = Value::new_str(b"");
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
                let Some(re) = self.rs_regex_cache.as_ref() else {
                    unreachable!("populated above");
                };
                // A match touching the end may still grow.
                match re.find_nonempty_match(data, self.mode) {
                    Ok(m) => m
                        .filter(|m| eof || m.end < data.len())
                        .map(|m| (m.start, m.end)),
                    Err(e) => return Err(InterpreterError::Regex(self.get_span_opt(metadata), e)),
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
            let buf = input.take_read_buf();
            input.waiter = Some(current);
            self.ctx.pending = Some(Pending::Read(id));
            return Ok(Some(Signal::Suspend(IoRequest::Read { id, buf })));
        };
        self.record.write_new().extend_from_slice(&data[..len]);
        self.symbols.rt = rt_value(&data[len..end]);
        input.consume(end);
        // TODO: optimize and make more ergonomic
        self.symbols.nr = &self.symbols.nr + &Value::new_int(1);
        self.symbols.fnr = &self.symbols.fnr + &Value::new_int(1);
        Ok(None)
    }

    pub fn read_record(&mut self, mut reader: impl BufRead) -> io::Result<bool> {
        // At EOF, keep NR, FNR and $0 of the last record for END.
        // Leftover bytes from a prior regexp `RS` still form a record.
        if self.rs_leftover.is_empty() && reader.fill_buf()?.is_empty() {
            return Ok(false);
        }

        // Update vars
        // TODO: optimize and make more ergonomic
        self.symbols.nr = &self.symbols.nr + &Value::new_int(1);
        self.symbols.fnr = &self.symbols.fnr + &Value::new_int(1);

        let rs = self.symbols.rs.clone();
        let rs_bytes = &*rs.to_bytes();

        if rs_bytes.is_empty() {
            // Blank-line separated records (`RS = ""`).
            self.read_record_blank_lines(reader)
        } else if rs.is_regex() {
            // `@/./` is a regexp even though it is a single character.
            self.read_record_regex(&rs.regex_source(self.mode), reader)
        } else if self.mode == ExecMode::Posix {
            // POSIX: never a regexp — only the first character (or first byte).
            if let Some(c) = first_char(rs_bytes) {
                self.read_record_until_char(c, reader)
            } else {
                self.read_record_until_byte(rs_bytes[0], reader)
            }
        } else if let Some(c) = exactly_one_char(rs_bytes) {
            self.read_record_until_char(c, reader)
        } else {
            // Multi-character (or non-UTF-8) `RS` is a regexp (gawk extension).
            self.read_record_regex(&rs.regex_source(self.mode), reader)
        }
    }

    pub fn read_record_regex(&mut self, rs: &[u8], mut reader: impl BufRead) -> io::Result<bool> {
        ensure_rs_regex(&mut self.rs_regex_cache, rs);

        // Grow the leftover buffer until we see a usable non-empty match or EOF.
        // Empty matches are ignored: `RS = "()"` must not split between chars.
        // A match that ends at the buffer end may still grow (e.g. `RS = "\n+"`),
        // so keep reading unless we have reached EOF.
        let mut at_eof = false;
        loop {
            let range = {
                let re = self.rs_regex_cache.as_ref().unwrap();
                re.find_nonempty_match(&self.rs_leftover, self.mode)
                    .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?
            };
            if let Some(range) = range {
                let touches_end = range.end == self.rs_leftover.len();
                if !touches_end || at_eof {
                    let rec = self.record.write_new();
                    rec.extend_from_slice(&self.rs_leftover[..range.start]);
                    self.symbols.rt =
                        Value::new_string(self.rs_leftover[range.start..range.end].into());
                    self.rs_leftover.drain(..range.end);
                    return Ok(true);
                }
                // Match reaches the end of the buffered input; try to extend it.
            }

            if at_eof {
                if self.rs_leftover.is_empty() {
                    self.symbols.rt = Value::new_str(b"");
                    return Ok(false);
                }
                let rec = self.record.write_new();
                rec.append(&mut self.rs_leftover);
                self.symbols.rt = Value::new_str(b"");
                return Ok(true);
            }

            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                at_eof = true;
                continue;
            }
            let n = buf.len();
            self.rs_leftover.extend_from_slice(buf);
            reader.consume(n);
        }
    }

    pub fn read_record_until_char(
        &mut self,
        c: char,
        mut reader: impl BufRead,
    ) -> io::Result<bool> {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).as_bytes();
        self.read_record_until_delim(bytes, &mut reader)
    }

    fn read_record_until_byte(&mut self, byte: u8, mut reader: impl BufRead) -> io::Result<bool> {
        self.read_record_until_delim(&[byte], &mut reader)
    }

    /// Character / byte `RS`, consuming any `rs_leftover` from a previous regexp
    /// `RS` before reading the underlying stream.
    fn read_record_until_delim(
        &mut self,
        delim: &[u8],
        reader: &mut impl BufRead,
    ) -> io::Result<bool> {
        // Drain leftover from a prior regexp RS first so mid-file RS changes
        // do not drop already-buffered input.
        if let Some(pos) = find_delim(&self.rs_leftover, delim) {
            let rec = self.record.write_new();
            rec.extend_from_slice(&self.rs_leftover[..pos]);
            self.symbols.rt = Value::new_string(delim.into());
            self.rs_leftover.drain(..pos + delim.len());
            return Ok(true);
        }

        // It is correct behavior that we terminate the record on EOF too,
        // even if the text file is malformed (no trailing newline).
        let (read_ok, found_delim) = {
            let rec = self.record.write_new();
            rec.append(&mut self.rs_leftover);
            match *delim {
                [byte] => {
                    // fast path: single search
                    let read = reader.read_until(byte, rec)?;
                    let found_delim = rec.pop_if(|&mut last| last == byte).is_some();
                    (read > 0 || !rec.is_empty() || found_delim, found_delim)
                }
                [.., last] => {
                    // slow path: loop searching multiple bytes or EOF.
                    let mut found = false;
                    let mut read_any = false;
                    while reader.read_until(last, rec)? > 0 {
                        read_any = true;
                        if rec.ends_with(delim) {
                            rec.truncate(rec.len() - delim.len());
                            found = true;
                            break;
                        }
                    }
                    (found || read_any || !rec.is_empty(), found)
                }
                // This would be a bug in the std. It is often optimized away.
                _ => unreachable!(),
            }
        };
        self.symbols.rt = if found_delim {
            Value::new_string(delim.into())
        } else {
            Value::new_str(b"")
        };
        Ok(read_ok)
    }

    /// Blank-line record separation for `RS = ""`.
    ///
    /// Leading newlines are skipped. A record ends at the first blank line; the
    /// run of separating newlines becomes `RT`. A final newline at EOF (without
    /// a following blank line) is stripped from the record and stored in `RT`.
    ///
    /// Any `rs_leftover` from a previous regexp `RS` is consumed first.
    pub fn read_record_blank_lines(&mut self, mut reader: impl BufRead) -> io::Result<bool> {
        // Merge leftover into a working buffer so mid-file RS changes keep bytes.
        let mut pending = mem::take(&mut self.rs_leftover);
        let start = pending
            .iter()
            .position(|&b| b != b'\n')
            .unwrap_or(pending.len());
        pending.drain(..start);

        if pending.is_empty() {
            // Skip leading newlines on the stream (byte `\n`, not a UTF-8 char).
            loop {
                let buf = reader.fill_buf()?;
                if buf.is_empty() {
                    self.symbols.rt = Value::new_str(b"");
                    return Ok(false);
                }
                if let [b'\n', ..] = buf {
                    reader.consume(1);
                    continue;
                }
                break;
            }
        }

        let (rt, tail) = {
            let rec = self.record.write_new();
            rec.append(&mut pending);

            loop {
                if let Some((content_len, rt_len)) = blank_line_split(rec, 0) {
                    let rt = rec[content_len..content_len + rt_len].to_vec();
                    let tail = rec.split_off(content_len + rt_len);
                    rec.truncate(content_len);
                    break (rt, tail);
                }

                let n = reader.read_until(b'\n', rec)?;
                if n == 0 || !rec.ends_with(b"\n") {
                    break (Vec::new(), Vec::new());
                }

                let buf = reader.fill_buf()?;
                if buf.is_empty() {
                    rec.pop();
                    break (Vec::from(b"\n".as_slice()), Vec::new());
                }
                if let [b'\n', ..] = buf {
                    rec.pop();
                    let mut rt = Vec::from(b"\n".as_slice());
                    while {
                        let b = reader.fill_buf()?;
                        matches!(b.first(), Some(&b'\n'))
                    } {
                        rt.push(b'\n');
                        reader.consume(1);
                    }
                    break (rt, Vec::new());
                }
            }
        };

        self.rs_leftover = tail;
        self.symbols.rt = Value::new_string(rt.as_slice().into());
        Ok(true)
    }
}

/// Caches a regex `Value` for `RS` while the pattern is unchanged.
///
/// gawk keeps `typeof(RS)` as `"string"` after regexp splitting, so we do
/// not type-taint `symbols.rs`; the automaton lives in this cache instead.
fn ensure_rs_regex(cache: &mut Option<Value<'_>>, rs: &[u8]) {
    let needs_compile = cache.as_ref().is_none_or(|v| v.as_str() != Some(rs));
    if needs_compile {
        *cache = Some(Value::new_regex(rs.into()));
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
fn rt_value<'a>(rt: &[u8]) -> Value<'a> {
    match rt {
        b"" => Value::new_str(b""),
        b"\n" => Value::new_str(b"\n"),
        _ => Value::new_string(rt.into()),
    }
}

/// Finds a blank-line boundary in `buf`.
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

/// Byte offset of the first occurrence of `delim` in `haystack`.
fn find_delim(haystack: &[u8], delim: &[u8]) -> Option<usize> {
    if delim.is_empty() {
        return None;
    }
    memmem::find(haystack, delim)
}
