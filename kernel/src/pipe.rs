//! In-memory Unix pipes (`pipe`/`pipe2`): ring buffer, reference-counted
//! read/write ends, blocking & non-blocking I/O, EOF/`EPIPE`, and poll state.

extern crate alloc;

use crate::errno::*;
use crate::sched;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI32, Ordering};

/// Pipe buffer capacity in bytes (must exceed `PIPE_BUF` 4096).
pub const CAPACITY: usize = 16 * 1024;
/// Descriptor batches that may wait in one pipe (`SCM_RIGHTS`).
const MAX_PENDING_RIGHTS: usize = 16;

/// Open files in flight with a message.
pub type Rights = Vec<Arc<crate::files::OpenFile>>;

pub const POLLIN: u16 = 0x0001;
pub const POLLOUT: u16 = 0x0004;
pub const POLLERR: u16 = 0x0008;
pub const POLLHUP: u16 = 0x0010;
pub const POLLNVAL: u16 = 0x0020;

struct State {
    buffer: VecDeque<u8>,
    readers: usize,
    writers: usize,
    total_read: u64,
    total_written: u64,
    /// Descriptors attached to the byte at the given stream position.
    rights: VecDeque<(u64, Rights)>,
}

/// Shared kernel pipe buffer.
pub struct Pipe {
    state: SpinLock<State>,
}

/// Read or write half stored inside [`crate::files::OpenFile`].
/// Dropping the last open file description on an end wakes peers cleanly.
pub enum PipeEnd {
    Read(Arc<Pipe>),
    Write(Arc<Pipe>),
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let pipe = match self {
            PipeEnd::Read(pipe) => {
                // Undelivered descriptors are closed here, outside the lock.
                let undelivered = {
                    let mut state = pipe.state.lock();
                    state.readers = state.readers.saturating_sub(1);
                    core::mem::take(&mut state.rights)
                };
                drop(undelivered);
                pipe
            }
            PipeEnd::Write(pipe) => {
                {
                    let mut state = pipe.state.lock();
                    state.writers = state.writers.saturating_sub(1);
                }
                pipe
            }
        };
        pipe.notify();
    }
}

impl Pipe {
    /// Creates a connected `(read_end, write_end)` pair.
    pub fn pair() -> (PipeEnd, PipeEnd) {
        let pipe = Arc::new(Self {
            state: SpinLock::new(State {
                buffer: VecDeque::new(),
                readers: 1,
                writers: 1,
                total_read: 0,
                total_written: 0,
                rights: VecDeque::new(),
            }),
        });
        (PipeEnd::Read(pipe.clone()), PipeEnd::Write(pipe))
    }

    fn channel(&self) -> usize {
        self as *const Pipe as usize
    }

    fn notify(&self) {
        sched::wake(self.channel());
        crate::files::wake_poll();
    }

    /// Bytes currently queued for reading.
    pub fn buffered(&self) -> usize {
        self.state.lock().buffer.len()
    }

    /// Reads up to `out.len()` bytes. Returns `Ok(0)` on EOF when all writers
    /// have closed and the buffer is empty, or `Err(EAGAIN)` if `nonblock`.
    pub fn read(&self, out: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        // A plain read discards any descriptors sent with these bytes.
        self.read_with(out, nonblock).map(|(count, _)| count)
    }

    /// `read` that also returns the descriptors sent with the first byte. It
    /// stops before the next byte that carries descriptors.
    pub fn read_with(&self, out: &mut [u8], nonblock: bool) -> Result<(usize, Rights), i64> {
        if out.is_empty() {
            return Ok((0, Rights::new()));
        }
        loop {
            let done = {
                let mut state = self.state.lock();
                if !state.buffer.is_empty() {
                    let start = state.total_read;
                    let rights = match state.rights.front() {
                        Some((at, _)) if *at == start => {
                            state.rights.pop_front().map(|entry| entry.1)
                        }
                        _ => None,
                    };
                    let mut count = out.len().min(state.buffer.len());
                    if let Some((at, _)) = state.rights.front() {
                        count = count.min((*at - start) as usize);
                    }
                    state.total_read += count as u64;
                    for slot in out.iter_mut().take(count) {
                        *slot = state.buffer.pop_front().unwrap_or(0);
                    }
                    Some(Ok((count, rights.unwrap_or_default())))
                } else if state.writers == 0 {
                    Some(Ok((0, Rights::new())))
                } else if nonblock || !sched::is_initialized() {
                    Some(Err(EAGAIN))
                } else {
                    None
                }
            };
            if let Some(result) = done {
                if matches!(result, Ok((count, _)) if count > 0) {
                    self.notify();
                }
                return result;
            }
            let resumed = sched::wait_until_interruptible(
                self.channel(),
                || {
                    let state = self.state.lock();
                    !state.buffer.is_empty() || state.writers == 0
                },
                crate::process::current_has_unblocked_signal,
            );
            if !resumed {
                return Err(crate::errno::EINTR);
            }
        }
    }

    /// Writes up to `data.len()` bytes. Blocks until all bytes fit (unless
    /// `nonblock`), returning `Err(EPIPE)` if all readers have closed.
    pub fn write(&self, data: &[u8], nonblock: bool) -> Result<usize, i64> {
        self.write_with(data, nonblock, &mut Rights::new())
    }

    /// `write` that attaches `rights` to the first byte; they stay with the
    /// caller when nothing is written.
    pub fn write_with(
        &self,
        data: &[u8],
        nonblock: bool,
        rights: &mut Rights,
    ) -> Result<usize, i64> {
        if data.is_empty() {
            return if self.state.lock().readers == 0 {
                Err(EPIPE)
            } else {
                Ok(0)
            };
        }
        let mut written = 0usize;
        while written < data.len() {
            let action = {
                let mut state = self.state.lock();
                if state.readers == 0 {
                    if written > 0 {
                        Some(Ok(written))
                    } else {
                        Some(Err(EPIPE))
                    }
                } else {
                    let space = CAPACITY.saturating_sub(state.buffer.len());
                    if !rights.is_empty() && state.rights.len() >= MAX_PENDING_RIGHTS {
                        Some(Err(crate::errno::ETOOMANYREFS))
                    } else if space > 0 {
                        if !rights.is_empty() {
                            let at = state.total_written;
                            state.rights.push_back((at, core::mem::take(rights)));
                        }
                        let count = space.min(data.len() - written);
                        state.buffer.extend(&data[written..written + count]);
                        written += count;
                        state.total_written += count as u64;
                        if written == data.len() || nonblock || !sched::is_initialized() {
                            Some(Ok(written))
                        } else {
                            None
                        }
                    } else if written > 0 && (nonblock || !sched::is_initialized()) {
                        Some(Ok(written))
                    } else if nonblock || !sched::is_initialized() {
                        Some(Err(EAGAIN))
                    } else {
                        None
                    }
                }
            };
            if written > 0 {
                self.notify();
            }
            if let Some(result) = action {
                return result;
            }
            let resumed = sched::wait_until_interruptible(
                self.channel(),
                || {
                    let state = self.state.lock();
                    state.buffer.len() < CAPACITY || state.readers == 0
                },
                crate::process::current_has_unblocked_signal,
            );
            if !resumed {
                return if written > 0 {
                    Ok(written)
                } else {
                    Err(crate::errno::EINTR)
                };
            }
        }
        Ok(written)
    }

    fn poll_read_events(&self) -> u16 {
        let state = self.state.lock();
        let mut events = 0u16;
        if !state.buffer.is_empty() {
            events |= POLLIN;
        }
        if state.writers == 0 {
            events |= POLLHUP;
        }
        events
    }

    fn poll_write_events(&self) -> u16 {
        let state = self.state.lock();
        if state.readers == 0 {
            POLLERR
        } else if state.buffer.len() < CAPACITY {
            POLLOUT
        } else {
            0
        }
    }
}

impl PipeEnd {
    pub fn pipe(&self) -> &Arc<Pipe> {
        match self {
            PipeEnd::Read(pipe) | PipeEnd::Write(pipe) => pipe,
        }
    }

    pub fn poll_events(&self, requested: u16) -> u16 {
        let raw = match self {
            PipeEnd::Read(pipe) => pipe.poll_read_events(),
            PipeEnd::Write(pipe) => pipe.poll_write_events(),
        };
        (raw & (POLLERR | POLLHUP)) | (raw & requested & (POLLIN | POLLOUT))
    }
}

/// Kernel scheduler smoke test: a child thread writes 20 KiB (more than pipe
/// `CAPACITY`, forcing backpressure and wake-ups) and closes its write end,
/// while the reader verifies every byte and sees EOF.
pub fn self_test() -> Result<(), &'static str> {
    const TOTAL: usize = CAPACITY + 4096;
    struct Job {
        writer: PipeEnd,
        ok: Arc<AtomicI32>,
    }
    fn producer(arg: usize) {
        // SAFETY: leaked Box passed from `self_test`.
        let job = unsafe { Box::from_raw(arg as *mut Job) };
        let payload: alloc::vec::Vec<u8> = (0..TOTAL).map(|i| (i as u8).wrapping_mul(37)).collect();
        let res = match &job.writer {
            PipeEnd::Write(pipe) => pipe.write(&payload, false),
            PipeEnd::Read(_) => Err(EBADF),
        };
        job.ok
            .store(if res == Ok(TOTAL) { 1 } else { 0 }, Ordering::Release);
        // Dropping `job` closes `PipeEnd::Write`, signalling EOF to the reader.
    }

    let ok = Arc::new(AtomicI32::new(0));
    let (reader, writer) = Pipe::pair();
    let job = Box::into_raw(Box::new(Job {
        writer,
        ok: ok.clone(),
    }));
    let tid = sched::spawn("pipe-test", producer, job as usize);

    let pipe = match &reader {
        PipeEnd::Read(pipe) => pipe,
        PipeEnd::Write(_) => return Err("unexpected pipe end"),
    };
    let mut received = alloc::vec::Vec::with_capacity(TOTAL);
    let mut chunk = [0u8; 1024];
    loop {
        match pipe.read(&mut chunk, false) {
            Ok(0) => break,
            Ok(n) => received.extend_from_slice(&chunk[..n]),
            Err(_) => return Err("pipe read error in self-test"),
        }
    }
    drop(reader);
    sched::join(tid);

    if ok.load(Ordering::Acquire) != 1 {
        return Err("pipe writer self-test failed");
    }
    if received.len() != TOTAL {
        return Err("pipe self-test short read before EOF");
    }
    if received
        .iter()
        .enumerate()
        .any(|(i, &b)| b != (i as u8).wrapping_mul(37))
    {
        return Err("pipe self-test data corruption");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn fifo_read_write_wrap_and_eof() {
        let (r, w) = Pipe::pair();
        let rp = r.pipe().clone();
        let wp = w.pipe().clone();

        assert_eq!(rp.read(&mut [0; 8], true), Err(EAGAIN));
        assert_eq!(r.poll_events(POLLIN), 0);
        assert_eq!(w.poll_events(POLLOUT), POLLOUT);

        assert_eq!(wp.write(b"hola-pipe", true), Ok(9));
        assert_eq!(rp.buffered(), 9);
        assert_eq!(r.poll_events(POLLIN), POLLIN);

        let mut buf = [0u8; 4];
        assert_eq!(rp.read(&mut buf, true), Ok(4));
        assert_eq!(&buf, b"hola");
        assert_eq!(rp.read(&mut buf, true), Ok(4));
        assert_eq!(&buf, b"-pip");
        let mut last = [0u8; 4];
        assert_eq!(rp.read(&mut last, true), Ok(1));
        assert_eq!(&last[..1], b"e");
        assert_eq!(rp.buffered(), 0);

        drop(w);
        assert_eq!(r.poll_events(POLLIN), POLLHUP);
        assert_eq!(rp.read(&mut buf, false), Ok(0));
    }

    #[test]
    fn capacity_backpressure_and_epipe() {
        let (r, w) = Pipe::pair();
        let rp = r.pipe().clone();
        let wp = w.pipe().clone();

        let big = vec![0x5a; CAPACITY + 512];
        assert_eq!(wp.write(&big, true), Ok(CAPACITY));
        assert_eq!(w.poll_events(POLLOUT), 0);
        assert_eq!(wp.write(b"x", true), Err(EAGAIN));

        drop(r);
        assert_eq!(w.poll_events(POLLOUT), POLLERR);
        assert_eq!(wp.write(b"x", false), Err(EPIPE));
        let _ = rp;
    }
}
