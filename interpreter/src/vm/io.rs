// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

#[cfg(unix)]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
use std::{
    ffi::OsString,
    io::{self, ErrorKind, Read},
    mem::{self},
    num::NonZero,
    path::{Path, PathBuf},
};

use atoi::atoi;
use hashbrown::HashMap;
use memchr::{memchr, memchr_iter, memmem::Finder};
use minrx::RegexError;
use slab::Slab;
use smallvec::SmallVec;

use super::ExecMode;
use crate::{Interpreter, exactly_one_char, first_char, vm::types::Value};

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
    Open { id: StreamId, source: InputSource },
    Read { id: StreamId, buf: ReadBuf },
    Write { id: StreamId, buf: Vec<u8> },
    NextInput,
    Dependent(Box<[Self]>),
    Batched(Box<[Self]>),
}

#[derive(Debug)]
pub enum IoResponse {
    Empty,
    EndOfInput,
    Read { buf: ReadBuf, n: usize },
}

#[derive(Debug)]
pub enum InputSource {
    File(FilePath),
    Command(OsString),
    Coprocess(OsString),
}

impl InputSource {
    pub(crate) fn new(name: &[u8], kind: StreamKind) -> Self {
        match kind {
            StreamKind::File if name == b"-" => Self::File(FilePath::Stdin),
            StreamKind::File => Self::File(name.into()),
            StreamKind::Command => Self::Command(os_string(name)),
            StreamKind::Coprocess => Self::Coprocess(os_string(name)),
        }
    }
}

/// Identifies a stream in the VM's [`IoTable`]. The first three are stdio and
/// registered when the table is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamId(usize);

impl StreamId {
    pub const STDIN: Self = Self(0);
    pub const STDOUT: Self = Self(1);
    pub const STDERR: Self = Self(2);
}

/// Default buffer size for block-buffered streams.
const DEFAULT_BLOCK_SIZE: usize = 8 * 1024;

const READ_SIZE: usize = 64 * 1024;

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

pub(crate) struct IoTable {
    // bikeshed: there might be a read and write stream.
    by_name: HashMap<Box<[u8]>, SmallVec<[StreamId; 2]>>,
    slots: Slab<Stream>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamKind {
    File,
    Command,
    Coprocess,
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
    pub(crate) fn new(kind: StreamKind, flush: FlushBehavior) -> Self {
        Self {
            kind,
            out: Vec::new(),
            input: InputBuf::default(),
            flush,
        }
    }

    /// Enables write access to the inner buffer; returns the inner buffer if it
    /// needs flushing. What `f` wrote is dropped if it fails.
    #[inline]
    pub(crate) fn fill_with<E>(
        &mut self,
        f: impl FnOnce(&mut Vec<u8>) -> Result<(), E>,
    ) -> Result<Option<Vec<u8>>, E> {
        let mid = self.out.len();
        f(&mut self.out).inspect_err(|_| self.out.truncate(mid))?;
        Ok(self.flush_new(mid))
    }

    /// Applies the flush flushing after `out[mid..]` was appended, and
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

    /// Replaces the inner buffer with a fresh one if it is not empty.
    pub(crate) fn take(&mut self) -> Option<Vec<u8>> {
        if self.out.is_empty() {
            return None;
        }
        let cap = match self.flush {
            FlushBehavior::Block(n) => n,
            FlushBehavior::Line | FlushBehavior::Unbuffered => 128,
        };
        Some(mem::replace(&mut self.out, Vec::with_capacity(cap)))
    }
}

impl IoTable {
    pub fn new() -> Self {
        let mut slots = Slab::new();
        for flush in [
            FlushBehavior::Unbuffered, // stdin: never written to
            FlushBehavior::Line,       // stdout: the driver sets it by tty-ness
            FlushBehavior::Unbuffered, // stderr
        ] {
            slots.insert(Stream::new(StreamKind::File, flush));
        }
        Self { by_name: HashMap::new(), slots }
    }

    pub(crate) fn get_mut(&mut self, id: StreamId) -> &mut Stream {
        &mut self.slots[id.0]
    }

    pub(crate) fn find(&self, name: &[u8], kind: StreamKind) -> Option<StreamId> {
        let ids = self.by_name.get(name)?;
        ids.iter().copied().find(|id| self.slots[id.0].kind == kind)
    }

    pub(crate) fn open(&mut self, name: &[u8], kind: StreamKind) -> StreamId {
        let stream = Stream::new(kind, FlushBehavior::Unbuffered);
        let id = StreamId(self.slots.insert(stream));
        self.by_name.entry(name.into()).or_default().push(id);
        id
    }

    pub(crate) fn kind(&self, id: StreamId) -> StreamKind {
        self.slots[id.0].kind
    }

    pub(crate) fn remove(&mut self, id: StreamId) {
        self.by_name.retain(|_, ids| {
            ids.retain(|other| *other != id);
            !ids.is_empty()
        });
        self.slots.remove(id.0);
    }

    pub(crate) fn set_flush(&mut self, id: StreamId, flush: FlushBehavior) {
        self.get_mut(id).flush = flush;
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
        IoRequest::Batched(
            self.slots
                .iter_mut()
                .filter_map(|(i, s)| {
                    s.take()
                        .map(|buf| IoRequest::Write { id: StreamId(i), buf })
                })
                .collect(),
        )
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
        self.io.set_flush(StreamId::STDOUT, flush);
    }

    pub fn flush_one(&mut self) -> Option<IoRequest> {
        self.io.flush_one()
    }

    pub fn flush_all(&mut self) -> IoRequest {
        self.io.flush_all()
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
        self.input.clear();

        // TODO: an open error isn't fatal when `PROCINFO` marks input as non-fatal.
        res.map_or(Ok(()), Err)
    }

    pub fn read_record(&mut self) -> io::Result<bool> {
        self.next_input_record(None)
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))
    }

    // TODO: on Windows, we must strip `\r` depending on BINMODE.
    pub(super) fn next_input_record(
        &mut self,
        val: Option<&mut Value<'a>>,
    ) -> Result<bool, RegexError> {
        match self.input.next_record(&self.separator, self.mode)? {
            Scan::Record { record, rt } => {
                self.record.receive(record, val);
                self.symbols.rt = rt;
                // TODO: optimize and make more ergonomic
                self.symbols.nr = &self.symbols.nr + &Value::new_int(1);
                self.symbols.fnr = &self.symbols.fnr + &Value::new_int(1);
                return Ok(true);
            }
            // At EOF, keep NR, FNR and $0 of the last record for END.
            Scan::End { skipped: true } => self.symbols.rt = Value::new_str(b""),
            Scan::End { skipped: false } | Scan::NeedMore => {}
        }
        Ok(false)
    }

    pub const fn input_ended(&self) -> bool {
        self.input.eof
    }

    pub fn fill_input(&mut self, reader: &mut impl Read) -> io::Result<()> {
        self.input.fill(reader)
    }

    pub const fn skip_input(&mut self) {
        self.input.clear();
    }
}

pub(crate) enum Separator<'a> {
    Byte(u8, Value<'a>),
    Str(Box<Finder<'static>>, Value<'a>),
    BlankLines,
    Regex(Value<'a>, usize),
}

impl<'a> Separator<'a> {
    pub(crate) fn new(rs: &Value<'a>, mode: ExecMode) -> Self {
        let bytes = &*rs.to_bytes();
        if bytes.is_empty() {
            return Self::BlankLines;
        }
        // `@/./` is a regexp even though it is a single character.
        if rs.is_regex() {
            return Self::regex(rs.clone());
        }
        let posix = mode == ExecMode::Posix;
        let char = if posix {
            first_char(bytes)
        } else {
            exactly_one_char(bytes)
        };
        match char {
            Some(c) => Self::literal(c.encode_utf8(&mut [0; 4]).as_bytes()),
            // POSIX: never a regexp — only the first character (or first byte).
            None if posix => Self::literal(&bytes[..1]),
            // Multi-character (or non-UTF-8) `RS` is a regexp (gawk extension).
            // gawk keeps `typeof(RS)` as `"string"` after regexp splitting, so we do
            // not type-taint `symbols.rs`.
            None => Self::regex(Value::new_regex(rs.regex_source(mode).as_ref().into())),
        }
    }

    fn regex(regex: Value<'a>) -> Self {
        let lookahead = match &*regex.to_bytes() {
            source if source.iter().any(|b| b"*+?{|".contains(b)) => source.len(),
            _ => 1,
        };
        Self::Regex(regex, lookahead)
    }

    fn literal(bytes: &[u8]) -> Self {
        let rt = Value::new_string(bytes.into());
        match *bytes {
            [byte] => Self::Byte(byte, rt),
            _ => Self::Str(Box::new(Finder::new(bytes).into_owned()), rt),
        }
    }
}

#[derive(Debug, Default)]
pub struct ReadBuf {
    bytes: Vec<u8>,
    len: usize,
}

impl ReadBuf {
    pub fn read_from(&mut self, reader: &mut impl Read) -> io::Result<usize> {
        if self.bytes.len() - self.len < READ_SIZE {
            self.bytes.resize(self.len + self.len.max(READ_SIZE), 0);
        }
        loop {
            match reader.read(&mut self.bytes[self.len..]) {
                Ok(n) => {
                    self.len += n;
                    return Ok(n);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn filled(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    fn consume(&mut self, n: usize) {
        if n > 0 {
            self.bytes.copy_within(n..self.len, 0);
            self.len -= n;
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct InputBuf {
    buf: ReadBuf,
    pos: usize,
    scanned: usize,
    blank: usize,
    skipped: bool,
    eof: bool,
}

pub(crate) enum Scan<'b, 'a> {
    Record { record: &'b [u8], rt: Value<'a> },
    End { skipped: bool },
    NeedMore,
}

impl InputBuf {
    pub(crate) fn next_record<'a>(
        &mut self,
        separator: &Separator<'a>,
        mode: ExecMode,
    ) -> Result<Scan<'_, 'a>, RegexError> {
        if matches!(separator, Separator::BlankLines) {
            let newlines = count_newlines(&self.buf.filled()[self.pos..]);
            self.pos += newlines;
            self.skipped |= newlines > 0;
        }
        let tail = &self.buf.filled()[self.pos..];
        if tail.is_empty() {
            if !self.eof {
                return Ok(Scan::NeedMore);
            }
            return Ok(Scan::End { skipped: mem::take(&mut self.skipped) });
        }

        let unseen = &tail[self.scanned..];
        let found = match separator {
            Separator::Byte(byte, _) => memchr(*byte, unseen).map(|i| i..i + 1),
            Separator::Str(finder, _) => finder.find(unseen).map(|i| i..i + finder.needle().len()),
            Separator::BlankLines if self.blank > 0 => {
                Some(0..self.blank + count_newlines(&unseen[self.blank..]))
            }
            Separator::BlankLines => memchr_iter(b'\n', unseen)
                .find(|&i| unseen.get(i + 1) == Some(&b'\n'))
                .map(|i| i..i + count_newlines(&unseen[i..])),
            // Empty matches are ignored: `RS = "()"` must not split between chars.
            Separator::Regex(regex, _) => regex.find_nonempty_match(unseen, mode)?,
        }
        .map(|found| self.scanned + found.start..self.scanned + found.end);

        // A match that ends at the buffer end may still grow (e.g. `RS = "\n+"`),
        // so keep reading unless we have reached EOF.
        let lookahead = match separator {
            Separator::Byte(..) | Separator::Str(..) => 0,
            Separator::BlankLines => 1,
            Separator::Regex(_, lookahead) => *lookahead,
        };
        let found = match found {
            Some(found) if self.eof || found.end + lookahead <= tail.len() => found,
            _ if !self.eof => {
                (self.scanned, self.blank) = match separator {
                    Separator::Byte(..) => (tail.len(), 0),
                    Separator::Str(finder, _) => {
                        ((tail.len() + 1).saturating_sub(finder.needle().len()), 0)
                    }
                    Separator::BlankLines => {
                        found.map_or((tail.len() - 1, 0), |found| (found.start, found.len()))
                    }
                    Separator::Regex(..) => (0, 0),
                };
                return Ok(Scan::NeedMore);
            }
            _ if matches!(separator, Separator::BlankLines) && tail.ends_with(b"\n") => {
                tail.len() - 1..tail.len()
            }
            // It is correct behavior that we terminate the record on EOF too,
            // even if the text file is malformed (no trailing newline).
            _ => tail.len()..tail.len(),
        };

        let rt = match separator {
            _ if found.is_empty() => Value::new_str(b""),
            Separator::Byte(_, rt) | Separator::Str(_, rt) => rt.clone(),
            _ => Value::new_string(tail[found.clone()].into()),
        };
        self.pos += found.end;
        self.scanned = 0;
        self.blank = 0;
        self.skipped = false;
        Ok(Scan::Record { record: &tail[..found.start], rt })
    }

    pub(crate) fn fill(&mut self, reader: &mut impl Read) -> io::Result<()> {
        self.buf.consume(self.pos);
        self.pos = 0;
        let res = self.buf.read_from(reader);
        if let Ok(n) = res {
            self.eof = n == 0;
        } else {
            self.scanned = 0;
            self.blank = 0;
        }
        res.map(drop)
    }

    pub(crate) fn take(&mut self) -> ReadBuf {
        self.buf.consume(self.pos);
        self.pos = 0;
        mem::take(&mut self.buf)
    }

    pub(crate) fn refill(&mut self, buf: ReadBuf, n: usize) {
        self.buf = buf;
        self.eof = n == 0;
    }

    pub(crate) const fn clear(&mut self) {
        self.buf.len = 0;
        self.pos = 0;
        self.scanned = 0;
        self.blank = 0;
        self.skipped = false;
        self.eof = false;
    }
}

fn count_newlines(buf: &[u8]) -> usize {
    buf.iter().take_while(|&&b| b == b'\n').count()
}
