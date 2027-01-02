// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! This module implemens a small I/O engine with a reactive layer and a thread
//! pool fallback. It is very similar to what `smol` or `tokio` do (using the
//! former's low-level crates!), but we own the implementation here for two main
//! reasons:
//!   - We already have a runtime, and we don't need to encapsulate and bridge
//!     another one.
//!   - We don't actually need a whole async executor, just the I/O bits.
//!
//! This is also a great learning exercise :)

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Result, Write, stderr},
    mem::{self, DropGuard},
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use interpreter::{
    TaskId,
    io::{IoRequest, LARGE_BLOCK_SIZE, StreamId, StreamSource},
};
use parking_lot::Mutex;
#[cfg(unix)]
use polling::Event;
use polling::{Events, Poller};

use crate::event::{Completion, InputSource, IoDispatch, StreamMap, stdout};

type QueuedWrite = (Vec<u8>, Option<TaskId>);

const INITIAL_EVENTS_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();
const MAX_SPARE_QUEUE_CAPACITY: usize = 256;

/// An I/O engine based on the `smol` ecosystem's crates, with a reactive layer
/// and a thread pool as a fallback. This is selected at runtime when `io_uring`
/// is unavailable (or unimplemented).
pub struct ReactiveDispatch {
    wake: Arc<ReactorWake>,
    events: Events,
    reactor_in_flight: usize,
    blocking_inputs_in_flight: usize,
    ready: VecDeque<Completion>,
    blocking_buf: Vec<BlockingCompletion>,
    /// Workers hold a clone, so closing mid-read is safe.
    inputs: StreamMap<Arc<InputSource>>,
    #[cfg(unix)]
    pipe_reads: StreamMap<Vec<u8>>,
    stdout: StreamId,
    stderr: StreamId,
    /// Per-stream write queues so concurrent writes to stdout/stderr preserve
    /// submission order while running off-thread on `blocking`.
    stdout_writes: WriteQueue,
    stderr_writes: WriteQueue,
}

/// Coordinates sleeping in [`ReactiveDispatch::complete`] with completions from
/// `blocking` workers. This makes ops _"check empty + mark waiting"_ and _"push
/// completion + check waiting"_ atomic, avoiding lost wakeups and coalescing
/// concurrent completions into a single [`Poller::notify`] call.
struct ReactorWake {
    reactor: Poller,
    blocking: Mutex<BlockingState>,
    /// Tracks whether any blocking op completed (or panicked) for lock-free
    /// checks in non-blocking polls. [`Relaxed`] accesses are enough.
    has_completed: AtomicBool,
}

impl ReactorWake {
    /// Updates the blocking state & notifies the reactor if currently waiting,
    /// clearing `waiting` under the lock so concurrent completions coalesce
    /// into a single wakeup.
    fn complete_blocking(&self, update: impl FnOnce(&mut BlockingState)) {
        let notify = {
            let mut state = self.blocking.lock();
            update(&mut state);
            self.has_completed.store(true, Relaxed);
            mem::replace(&mut state.waiting, false)
        };
        if notify {
            // this can only fail on OOM in kqueue/IOCP systems.
            self.reactor.notify().unwrap();
        }
    }
}

enum BlockingCompletion {
    Open { stream: StreamId, res: Result<InputSource> },
    Read { stream: StreamId, res: Result<Vec<u8>> },
    StdioWrite { out: StdioOut, result: WriteCompletion },
}

enum WriteCompletion {
    One { res: Result<Vec<u8>>, task: Option<TaskId> },
    Many { items: Vec<QueuedWrite>, errs: Vec<(usize, io::Error)> },
}

enum WriteBatch {
    One(QueuedWrite),
    Many(Vec<QueuedWrite>),
}

#[derive(Clone, Copy)]
enum StdioOut {
    Stdout,
    Stderr,
}

#[derive(Default)]
struct BlockingState {
    completed: Vec<BlockingCompletion>,
    waiting: bool,
    panicked: bool,
}

#[derive(Default)]
struct WriteQueue {
    in_flight: bool,
    queued: Vec<QueuedWrite>,
    spare: Vec<QueuedWrite>,
}

impl WriteQueue {
    #[inline]
    const fn is_in_flight(&self) -> bool {
        self.in_flight
    }

    fn enqueue(&mut self, item: QueuedWrite) -> Option<WriteBatch> {
        if self.in_flight {
            self.queued.push(item);
            None
        } else {
            self.in_flight = true;
            Some(WriteBatch::One(item))
        }
    }

    fn finish(&mut self, recycled: Option<Vec<QueuedWrite>>) -> Option<WriteBatch> {
        debug_assert!(self.in_flight);
        if let Some(spare) = recycled {
            debug_assert_eq!(spare.len(), 0);
            if spare.capacity() <= MAX_SPARE_QUEUE_CAPACITY {
                self.spare = spare;
            }
        }
        let next = match self.queued.len() {
            0 => {
                self.in_flight = false;
                None
            }
            1 => self.queued.pop().map(WriteBatch::One),
            _ => {
                let spare = mem::take(&mut self.spare);
                return Some(WriteBatch::Many(mem::replace(&mut self.queued, spare)));
            }
        };
        if self.spare.capacity() > self.queued.capacity() {
            mem::swap(&mut self.queued, &mut self.spare);
        }
        next
    }
}

impl ReactiveDispatch {
    pub fn new(stdin: Option<StreamId>, stdout: StreamId, stderr: StreamId) -> Result<Self> {
        let mut inputs = StreamMap::default();
        if let Some(stdin) = stdin {
            inputs.insert(stdin, Arc::new(InputSource::Stdin));
        }
        Ok(Self {
            wake: Arc::new(ReactorWake {
                reactor: Poller::new()?,
                blocking: Mutex::new(BlockingState::default()),
                has_completed: AtomicBool::new(false),
            }),
            events: Events::with_capacity(INITIAL_EVENTS_CAPACITY),
            reactor_in_flight: 0,
            blocking_inputs_in_flight: 0,
            ready: VecDeque::new(),
            blocking_buf: Vec::new(),
            inputs,
            #[cfg(unix)]
            pipe_reads: StreamMap::default(),
            stdout,
            stderr,
            stdout_writes: WriteQueue::default(),
            stderr_writes: WriteQueue::default(),
        })
    }

    const fn stdio_stream(&self, out: StdioOut) -> StreamId {
        match out {
            StdioOut::Stdout => self.stdout,
            StdioOut::Stderr => self.stderr,
        }
    }

    const fn stdio_queue_mut(&mut self, out: StdioOut) -> &mut WriteQueue {
        match out {
            StdioOut::Stdout => &mut self.stdout_writes,
            StdioOut::Stderr => &mut self.stderr_writes,
        }
    }

    #[inline]
    const fn has_blocking_in_flight(&self) -> bool {
        self.stdout_writes.is_in_flight()
            || self.stderr_writes.is_in_flight()
            || self.blocking_inputs_in_flight > 0
    }

    #[inline]
    const fn has_in_flight(&self) -> bool {
        self.reactor_in_flight > 0 || self.has_blocking_in_flight()
    }

    fn spawn_blocking(&self, f: impl FnOnce() -> BlockingCompletion + Send + 'static) {
        let wake = Arc::clone(&self.wake);
        blocking::unblock(move || {
            let guard = DropGuard::new(&wake, |wake| {
                wake.complete_blocking(|state| state.panicked = true);
            });
            let completion = f();
            wake.complete_blocking(|state| state.completed.push(completion));
            DropGuard::dismiss(guard);
        })
        .detach();
    }

    fn submit_open(&mut self, id: StreamId, source: StreamSource) {
        let StreamSource::File(path) = source else {
            // Only opening a file may block.
            let res = InputSource::open(source).map(|(source, child)| {
                self.inputs.insert(id, Arc::new(source));
                child
            });
            self.ready.push_back(Completion::Open { stream: id, res });
            return;
        };
        self.blocking_inputs_in_flight += 1;
        self.spawn_blocking(move || {
            let res = InputSource::open_file(path);
            BlockingCompletion::Open { stream: id, res }
        });
    }

    fn submit_read(&mut self, id: StreamId, buf: Vec<u8>) {
        let Some(source) = self.inputs.get(id).cloned() else {
            unreachable!("read on unregistered input stream {id:?}");
        };
        #[cfg(unix)]
        if let InputSource::Pipe(pipe) = &*source {
            // SAFETY: the pipe is deleted from the poller before it is closed.
            match unsafe { self.wake.reactor.add(pipe, Event::readable(id.slot())) } {
                Ok(()) => {
                    self.reactor_in_flight += 1;
                    self.pipe_reads.insert(id, buf);
                }
                Err(err) => {
                    let res = Err(err);
                    self.ready.push_back(Completion::Read { stream: id, res });
                }
            }
            return;
        }
        self.blocking_inputs_in_flight += 1;
        self.spawn_blocking(move || {
            let res = source.read(buf, LARGE_BLOCK_SIZE);
            BlockingCompletion::Read { stream: id, res }
        });
    }

    /// Submits a stdio write to the `blocking` pool rather than registering the
    /// fd with `polling`: stdout/stderr may be redirected to a regular file
    /// (where `epoll` returns `EPERM`), may be non-socket handles on Windows,
    /// and must not have `O_NONBLOCK` toggled on inherited open file descriptions.
    fn submit_stdio_write(&mut self, out: StdioOut, buf: Vec<u8>, task: Option<TaskId>) {
        if let Some(batch) = self.stdio_queue_mut(out).enqueue((buf, task)) {
            self.spawn_stdio_writes(out, batch);
        }
    }

    fn spawn_stdio_writes(&self, out: StdioOut, batch: WriteBatch) {
        self.spawn_blocking(move || {
            let result = match out {
                StdioOut::Stdout => write_stdio_batch(&mut stdout(), batch),
                StdioOut::Stderr => write_stdio_batch(&mut stderr().lock(), batch),
            };
            BlockingCompletion::StdioWrite { out, result }
        });
    }

    /// Lock-free fast path for [`Self::drain_blocking`] when not arming or
    /// disarming `waiting`.
    fn try_drain_blocking(&mut self) {
        if self.wake.has_completed.load(Relaxed) {
            self.drain_blocking(false);
        }
    }

    /// Drains completed blocking ops into `self.ready` and spawns any follow-up
    /// batches. Under the same lock, sets `waiting` to `sleep_if_empty` when
    /// empty (and clears it when draining), returning `true` iff the caller
    /// should sleep in [`Self::wait_reactor`].
    fn drain_blocking(&mut self, sleep_if_empty: bool) -> bool {
        let mut completed = {
            let mut state = self.wake.blocking.lock();
            assert!(!state.panicked, "I/O worker panicked!");
            if state.completed.is_empty() {
                state.waiting = sleep_if_empty;
                return sleep_if_empty;
            }
            self.wake.has_completed.store(false, Relaxed);
            state.waiting = false;
            mem::replace(&mut state.completed, mem::take(&mut self.blocking_buf))
        };
        for completion in completed.drain(..) {
            match completion {
                BlockingCompletion::Open { stream, res } => {
                    self.blocking_inputs_in_flight -= 1;
                    let res = res.map(|source| {
                        self.inputs.insert(stream, Arc::new(source));
                        None
                    });
                    self.ready.push_back(Completion::Open { stream, res });
                }
                BlockingCompletion::Read { stream, res } => {
                    self.blocking_inputs_in_flight -= 1;
                    self.ready.push_back(Completion::Read { stream, res });
                }
                BlockingCompletion::StdioWrite { out, result } => {
                    self.complete_stdio_write(out, result);
                }
            }
        }
        self.blocking_buf = completed;
        false
    }

    fn complete_stdio_write(&mut self, out: StdioOut, result: WriteCompletion) {
        let stream = self.stdio_stream(out);
        let recycled = match result {
            WriteCompletion::One { res, task } => {
                self.ready
                    .push_back(Completion::Write { stream, task, res });
                None
            }
            WriteCompletion::Many { mut items, errs } => {
                self.ready.reserve(items.len());
                if errs.is_empty() {
                    self.ready
                        .extend(items.drain(..).map(|(buf, task)| Completion::Write {
                            stream,
                            task,
                            res: Ok(buf),
                        }));
                } else {
                    let mut errs = errs.into_iter().peekable();
                    self.ready
                        .extend(items.drain(..).enumerate().map(|(idx, (buf, task))| {
                            let res = match errs.next_if(|&(err_idx, _)| err_idx == idx) {
                                Some((_, err)) => Err(err),
                                None => Ok(buf),
                            };
                            Completion::Write { stream, task, res }
                        }));
                    debug_assert!(errs.next().is_none());
                }
                Some(items)
            }
        };
        if let Some(batch) = self.stdio_queue_mut(out).finish(recycled) {
            self.spawn_stdio_writes(out, batch);
        }
    }

    fn wait_reactor(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.events.clear();
        match self.wake.reactor.wait(&mut self.events, timeout) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
        #[cfg(unix)]
        for event in self.events.iter() {
            let Some((stream, buf)) = self.pipe_reads.take_slot(event.key) else {
                continue;
            };
            self.reactor_in_flight -= 1;
            let Some(source) = self.inputs.get(stream) else {
                unreachable!("event on unregistered input stream {stream:?}");
            };
            let res = stop_polling(&self.wake.reactor, source)
                // The pipe is ready and nobody else reads it, so this does not block.
                .and_then(|()| source.read(buf, LARGE_BLOCK_SIZE));
            self.ready.push_back(Completion::Read { stream, res });
        }
        Ok(())
    }
}

#[cfg(unix)]
fn stop_polling(reactor: &Poller, source: &InputSource) -> Result<()> {
    match source {
        InputSource::Pipe(pipe) => reactor.delete(pipe),
        InputSource::Stdin | InputSource::File(_) => Ok(()),
    }
}

fn write_stdio_batch(writer: &mut impl Write, batch: WriteBatch) -> WriteCompletion {
    match batch {
        WriteBatch::One((buf, task)) => {
            let res = writer.write_all(&buf).map(|()| buf);
            WriteCompletion::One { res, task }
        }
        WriteBatch::Many(mut items) => {
            // we aggregate errors instead of short-circuiting on the first one
            // because of `PROCINFO["NONFATAL"]`.
            let mut errs = Vec::new();
            // We don't use `write_vectored` because batching and buffering
            // already amortize the costs in the typical case, and it isn't
            // worth the extra bookkeeping (tracking per-task buffer boundaries
            // on partial writes or errors). It's also not vectored on Windows.
            for (idx, (buf, _)) in items.iter_mut().enumerate() {
                if let Err(err) = writer.write_all(buf) {
                    drop(mem::take(buf));
                    errs.push((idx, err));
                }
            }
            WriteCompletion::Many { items, errs }
        }
    }
}

impl IoDispatch for ReactiveDispatch {
    fn register_file(&mut self, id: StreamId, file: File) {
        self.inputs.insert(id, Arc::new(InputSource::File(file)));
    }

    fn unregister(&mut self, id: StreamId) {
        self.inputs.remove(id);
    }

    fn close_inputs(&mut self) {
        #[cfg(unix)]
        for (stream, _) in self.pipe_reads.0.drain(..).flatten() {
            self.reactor_in_flight -= 1;
            if let Some(source) = self.inputs.get(stream) {
                let _ = stop_polling(&self.wake.reactor, source);
            }
        }
        self.inputs = StreamMap::default();
    }

    fn submit(&mut self, req: IoRequest, task: Option<TaskId>) {
        match req {
            IoRequest::Open { id, source } => self.submit_open(id, source),
            IoRequest::Read { id, buf } => self.submit_read(id, buf),
            IoRequest::Write { id, buf } if id == self.stdout => {
                self.submit_stdio_write(StdioOut::Stdout, buf, task);
            }
            IoRequest::Write { id, buf } if id == self.stderr => {
                self.submit_stdio_write(StdioOut::Stderr, buf, task);
            }
            IoRequest::Write { .. } => todo!(),
            IoRequest::Dependent(..) => todo!(),
            IoRequest::Batched(..) => todo!(),
        }
    }

    fn complete(&mut self) -> Result<Option<Completion>> {
        loop {
            if let Some(done) = self.ready.pop_front() {
                return Ok(Some(done));
            }
            if !self.has_in_flight() {
                return Ok(None);
            }
            if !self.has_blocking_in_flight() {
                self.wait_reactor(None)?;
                continue;
            }
            if self.drain_blocking(true) {
                // Disarm `waiting` before returning; if `ready` is still empty,
                // the next iteration re-enters `drain_blocking(true)`, which
                // clears or re-arms `waiting` under the same lock.
                match self.wait_reactor(None) {
                    Err(err) => {
                        self.wake.blocking.lock().waiting = false;
                        return Err(err);
                    }
                    Ok(()) if !self.ready.is_empty() => {
                        self.drain_blocking(false);
                    }
                    Ok(()) => {}
                }
            }
        }
    }

    fn try_complete(&mut self) -> Result<Option<Completion>> {
        // fast path
        if let Some(done) = self.ready.pop_front() {
            return Ok(Some(done));
        }

        if self.has_blocking_in_flight() {
            self.try_drain_blocking();
            if let Some(done) = self.ready.pop_front() {
                return Ok(Some(done));
            }
        }
        if self.reactor_in_flight == 0 {
            return Ok(None);
        }
        self.wait_reactor(Some(Duration::ZERO))?;
        Ok(self.ready.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailOnSecond {
        writes: usize,
        out: Vec<u8>,
    }

    impl Write for FailOnSecond {
        fn write(&mut self, buf: &[u8]) -> Result<usize> {
            self.writes += 1;
            if self.writes == 2 {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_stdio_batch_one_returns_same_buffer() {
        let mut sink = Vec::new();
        let mut buf = Vec::with_capacity(256);
        buf.extend_from_slice(b"hello\n");
        let expected = (buf.as_ptr(), buf.capacity());

        let WriteCompletion::One { res: Ok(buf), task: None } =
            write_stdio_batch(&mut sink, WriteBatch::One((buf, None)))
        else {
            panic!("expected Ok write");
        };
        assert_eq!((buf.as_ptr(), buf.capacity()), expected);
        assert_eq!(sink, b"hello\n");
    }

    #[test]
    fn write_stdio_batch_many_keeps_ok_buffers_and_drops_failed_ones() {
        let mut sink = FailOnSecond { writes: 0, out: Vec::new() };
        let mut b1 = Vec::with_capacity(200);
        b1.extend_from_slice(b"one\n");
        let id1 = (b1.as_ptr(), b1.capacity());

        let mut b2 = Vec::with_capacity(200);
        b2.extend_from_slice(b"two\n");

        let mut b3 = Vec::with_capacity(200);
        b3.extend_from_slice(b"three\n");
        let id3 = (b3.as_ptr(), b3.capacity());

        let WriteCompletion::Many { items, errs } = write_stdio_batch(
            &mut sink,
            WriteBatch::Many(vec![(b1, None), (b2, None), (b3, None)]),
        ) else {
            panic!("expected WriteCompletion::Many");
        };

        assert_eq!(sink.out, b"one\nthree\n");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].0, 1);
        assert_eq!(errs[0].1.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!((items[0].0.as_ptr(), items[0].0.capacity()), id1);
        assert_eq!(items[1].0.capacity(), 0);
        assert_eq!((items[2].0.as_ptr(), items[2].0.capacity()), id3);
    }
}
