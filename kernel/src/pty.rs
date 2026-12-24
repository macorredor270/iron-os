//! Unix98 pseudoterminals. A PTY is a bidirectional pair of endpoints:
//! bytes written to the master enter the slave line discipline, while bytes
//! written by the slave are read back from the master.

extern crate alloc;

use crate::errno::{EAGAIN, EINTR, EIO};
use crate::sched;
use crate::sync::SpinLock;
use crate::tty::{self, ISIG, LineDiscipline, Termios, VMIN, VSUSP, VTIME};
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

const QUEUE_LIMIT: usize = 64 * 1024;

static NEXT_PTY: AtomicU32 = AtomicU32::new(0);
static REGISTRY: SpinLock<Vec<(u32, Weak<Pty>)>> = SpinLock::new(Vec::new());

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowSize {
    pub rows: u16,
    pub columns: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

struct State {
    input: VecDeque<u8>,
    output: VecDeque<u8>,
    /// Cursor column, for the ONOCR/ONLRET output transformations.
    column: usize,
    discipline: LineDiscipline,
    termios: Termios,
    foreground_pgid: u32,
    session_id: u32,
    window: WindowSize,
    locked: bool,
    master_open: bool,
    slave_handles: u32,
}

/// True when the calling task has a signal to handle: blocking PTY calls
/// then return (`EINTR`, or what they already transferred) so the signal is
/// delivered, as on Linux. Without this, `cat` on a PTY ignored Ctrl-C until
/// its next input line arrived.
fn interrupted() -> bool {
    crate::process::current_has_unblocked_signal()
}

/// Shared state for one master/slave pair. The registry stores weak
/// references, so a PTY disappears after its last open file is closed.
pub struct Pty {
    id: u32,
    state: SpinLock<State>,
}

impl Pty {
    fn new(id: u32) -> Self {
        Self {
            id,
            state: SpinLock::new(State {
                input: VecDeque::new(),
                output: VecDeque::new(),
                column: 0,
                discipline: LineDiscipline::new(),
                termios: Termios::default_console(),
                foreground_pgid: 0,
                session_id: 0,
                window: WindowSize {
                    rows: 25,
                    columns: 80,
                    xpixel: 0,
                    ypixel: 0,
                },
                locked: true,
                master_open: true,
                slave_handles: 0,
            }),
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    fn channel(&self) -> usize {
        &self.state as *const SpinLock<State> as usize
    }

    pub fn set_locked(&self, locked: bool) {
        self.state.lock().locked = locked;
        crate::files::wake_poll();
    }

    pub fn unlock(&self) -> Result<(), i64> {
        self.set_locked(false);
        Ok(())
    }

    pub fn open_slave(&self) -> Result<(), i64> {
        let mut state = self.state.lock();
        if state.locked {
            return Err(EIO);
        }
        if !state.master_open {
            return Err(EIO);
        }
        state.slave_handles = state.slave_handles.saturating_add(1);
        Ok(())
    }

    pub fn close_master(&self) {
        self.state.lock().master_open = false;
        sched::wake(self.channel());
        crate::files::wake_poll();
    }

    pub fn close_slave(&self) {
        let mut state = self.state.lock();
        state.slave_handles = state.slave_handles.saturating_sub(1);
        drop(state);
        sched::wake(self.channel());
        crate::files::wake_poll();
    }

    pub fn fully_closed(&self) -> bool {
        let state = self.state.lock();
        !state.master_open && state.slave_handles == 0
    }

    pub fn termios(&self) -> Termios {
        self.state.lock().termios
    }

    pub fn set_termios(&self, termios: Termios, flush: bool) -> Result<(), i64> {
        if !termios.supported() {
            return Err(crate::errno::EINVAL);
        }
        let mut state = self.state.lock();
        if flush {
            state.input.clear();
            state.discipline.flush();
        }
        state.termios = termios;
        drop(state);
        sched::wake(self.channel());
        crate::files::wake_poll();
        Ok(())
    }

    pub fn foreground_group(&self) -> u32 {
        self.state.lock().foreground_pgid
    }

    pub fn set_foreground_group(&self, pgid: u32) -> Result<(), i64> {
        if pgid == 0 {
            return Err(crate::errno::EINVAL);
        }
        self.state.lock().foreground_pgid = pgid;
        Ok(())
    }

    pub fn session_id(&self) -> u32 {
        self.state.lock().session_id
    }
    pub fn set_session_id(&self, sid: u32) {
        self.state.lock().session_id = sid;
    }

    pub fn window_size(&self) -> WindowSize {
        self.state.lock().window
    }
    pub fn set_window_size(&self, size: WindowSize) {
        self.state.lock().window = size;
        sched::wake(self.channel());
        crate::files::wake_poll();
    }

    fn master_readable(&self) -> bool {
        let state = self.state.lock();
        !state.output.is_empty() || state.slave_handles == 0
    }

    fn slave_readable(&self) -> bool {
        let state = self.state.lock();
        if state.termios.canonical() {
            state.discipline.readable() || !state.master_open
        } else {
            !state.input.is_empty() || !state.master_open
        }
    }

    pub fn poll_master(&self, requested: u16) -> u16 {
        let state = self.state.lock();
        let mut ready = 0;
        if requested & crate::pipe::POLLIN != 0
            && (!state.output.is_empty() || state.slave_handles == 0)
        {
            ready |= crate::pipe::POLLIN;
        }
        // The same queues that make `write_master` wait.
        let queued = if state.termios.canonical() {
            state.output.len()
        } else {
            state.input.len()
        };
        if requested & crate::pipe::POLLOUT != 0 && state.slave_handles != 0 && queued < QUEUE_LIMIT
        {
            ready |= crate::pipe::POLLOUT;
        }
        if state.slave_handles == 0 {
            ready |= crate::pipe::POLLHUP;
        }
        ready
    }

    pub fn available_master(&self) -> usize {
        self.state.lock().output.len()
    }

    pub fn available_slave(&self) -> usize {
        let state = self.state.lock();
        if state.termios.canonical() {
            0
        } else {
            state.input.len()
        }
    }

    pub fn poll_slave(&self, requested: u16) -> u16 {
        let state = self.state.lock();
        let readable = if state.termios.canonical() {
            state.discipline.readable()
        } else {
            !state.input.is_empty()
        };
        let mut ready = 0;
        if requested & crate::pipe::POLLIN != 0 && (readable || !state.master_open) {
            ready |= crate::pipe::POLLIN;
        }
        if requested & crate::pipe::POLLOUT != 0
            && state.master_open
            && state.output.len() < QUEUE_LIMIT
        {
            ready |= crate::pipe::POLLOUT;
        }
        if !state.master_open {
            ready |= crate::pipe::POLLHUP;
        }
        ready
    }

    /// Writes terminal input through the slave line discipline.
    pub fn write_master(&self, bytes: &[u8], nonblocking: bool) -> Result<usize, i64> {
        let mut written = 0;
        for &byte in bytes {
            loop {
                let mut state = self.state.lock();
                if !state.master_open || state.slave_handles == 0 {
                    return if written > 0 { Ok(written) } else { Err(EIO) };
                }
                let settings = state.termios;
                if settings.lflag & ISIG != 0 {
                    let signal = if byte == settings.cc[0] {
                        Some(2)
                    } else if byte == settings.cc[1] {
                        Some(3)
                    } else if byte == settings.cc[VSUSP] {
                        Some(20)
                    } else {
                        None
                    };
                    if let Some(signal) = signal {
                        if settings.echo() && state.output.len() + 4 <= QUEUE_LIMIT {
                            let echo: &[u8] = match signal {
                                2 => b"^C\r\n",
                                3 => b"^\\\r\n",
                                _ => b"^Z\r\n",
                            };
                            state.output.extend(echo.iter().copied());
                        }
                        state.input.clear();
                        state.discipline.flush();
                        let pgid = state.foreground_pgid;
                        drop(state);
                        if pgid != 0 {
                            let _ = crate::process::signal_process_group(pgid, signal);
                        }
                        sched::wake(self.channel());
                        crate::files::wake_poll();
                        written += 1;
                        break;
                    }
                }
                if settings.canonical() {
                    if state.output.len() >= QUEUE_LIMIT {
                        drop(state);
                        if nonblocking {
                            return if written > 0 {
                                Ok(written)
                            } else {
                                Err(EAGAIN)
                            };
                        }
                        sched::wait_until(self.channel(), || {
                            self.state.lock().output.len() < QUEUE_LIMIT
                                || !self.state.lock().master_open
                                || interrupted()
                        });
                        if interrupted() {
                            return if written > 0 { Ok(written) } else { Err(EINTR) };
                        }
                        continue;
                    }
                    let mut echoed = Vec::new();
                    state.discipline.feed_line(
                        byte,
                        tty::LineModes::from_termios(&settings),
                        &mut |part| echoed.extend_from_slice(part),
                    );
                    let available = QUEUE_LIMIT - state.output.len();
                    state.output.extend(echoed.into_iter().take(available));
                } else {
                    if state.input.len() >= QUEUE_LIMIT {
                        drop(state);
                        if nonblocking {
                            return if written > 0 {
                                Ok(written)
                            } else {
                                Err(EAGAIN)
                            };
                        }
                        sched::wait_until(self.channel(), || {
                            self.state.lock().input.len() < QUEUE_LIMIT
                                || !self.state.lock().master_open
                                || interrupted()
                        });
                        if interrupted() {
                            return if written > 0 { Ok(written) } else { Err(EINTR) };
                        }
                        continue;
                    }
                    let Some(byte) = crate::tty::translate_input(byte, settings.iflag) else {
                        written += 1;
                        break;
                    };
                    state.input.push_back(byte);
                    if settings.echo() && state.output.len() < QUEUE_LIMIT {
                        if byte == b'\n' && settings.oflag & 0x5 == 0x5 {
                            state.output.push_back(b'\r');
                        }
                        if state.output.len() < QUEUE_LIMIT {
                            state.output.push_back(byte);
                        }
                    }
                }
                drop(state);
                sched::wake(self.channel());
                crate::files::wake_poll();
                written += 1;
                break;
            }
        }
        Ok(written)
    }

    /// Reads bytes produced by the slave side (terminal output).
    pub fn read_master(&self, length: usize, nonblocking: bool) -> Result<Vec<u8>, i64> {
        if length == 0 {
            return Ok(Vec::new());
        }
        loop {
            let mut state = self.state.lock();
            if !state.output.is_empty() {
                let count = length.min(state.output.len());
                let data = state.output.drain(..count).collect();
                drop(state);
                sched::wake(self.channel());
                crate::files::wake_poll();
                return Ok(data);
            }
            if state.slave_handles == 0 {
                return Err(EIO);
            }
            drop(state);
            if nonblocking {
                return Err(EAGAIN);
            }
            sched::wait_until(self.channel(), || self.master_readable() || interrupted());
            if interrupted() && !self.master_readable() {
                return Err(EINTR);
            }
        }
    }

    /// Reads terminal input from the master side's peer (the slave).
    pub fn read_slave(&self, length: usize, nonblocking: bool) -> Result<Vec<u8>, i64> {
        if length == 0 {
            return Ok(Vec::new());
        }
        let mut data = Vec::with_capacity(length.min(4096));
        loop {
            let mut state = self.state.lock();
            if state.termios.canonical() {
                let mut buffer = alloc::vec![0u8; length.min(4096)];
                if let Some(count) = state.discipline.take(&mut buffer) {
                    data.extend_from_slice(&buffer[..count]);
                    drop(state);
                    sched::wake(self.channel());
                    crate::files::wake_poll();
                    return Ok(data);
                }
                if !state.master_open {
                    return Ok(Vec::new());
                }
                drop(state);
                if nonblocking {
                    return Err(EAGAIN);
                }
                sched::wait_until(self.channel(), || self.slave_readable() || interrupted());
                if interrupted() && !self.slave_readable() {
                    return Err(EINTR);
                }
                continue;
            }
            let settings = state.termios;
            let min = (settings.cc[VMIN] as usize).min(length);
            let timeout_ms = settings.cc[VTIME] as u64 * 100;
            while data.len() < length {
                let Some(byte) = state.input.pop_front() else {
                    break;
                };
                data.push(byte);
            }
            if !data.is_empty() && (data.len() >= min || data.len() == length || min == 0) {
                drop(state);
                sched::wake(self.channel());
                crate::files::wake_poll();
                return Ok(data);
            }
            if !state.master_open && data.is_empty() {
                return Ok(data);
            }
            drop(state);
            if nonblocking {
                return if data.is_empty() {
                    Err(EAGAIN)
                } else {
                    Ok(data)
                };
            }
            if min == 0 && timeout_ms == 0 {
                return Ok(data);
            }
            let wait = if timeout_ms == 0 || (min > 0 && data.is_empty()) {
                None
            } else {
                Some(timeout_ms)
            };
            let resumed = sched::wait_until_timeout(self.channel(), wait, || {
                self.slave_readable() || interrupted()
            });
            if !resumed {
                return Ok(data);
            }
            if interrupted() && !self.slave_readable() {
                return if data.is_empty() {
                    Err(EINTR)
                } else {
                    Ok(data)
                };
            }
            // VMIN>0/VTIME>0 restarts its timer after each byte batch.
        }
    }

    pub fn write_slave(&self, bytes: &[u8], nonblocking: bool) -> Result<usize, i64> {
        if bytes.is_empty() {
            return Ok(0);
        }
        loop {
            let mut state = self.state.lock();
            if !state.master_open {
                return Err(EIO);
            }
            let available = QUEUE_LIMIT.saturating_sub(state.output.len());
            if available > 0 {
                let count = available.min(bytes.len());
                // A newline may become two bytes, so the queue can pass its
                // limit by one write; the next one waits.
                let oflag = state.termios.oflag;
                let post = tty::post_process_at(&bytes[..count], oflag, &mut state.column);
                state.output.extend(post);
                drop(state);
                sched::wake(self.channel());
                crate::files::wake_poll();
                return Ok(count);
            }
            drop(state);
            if nonblocking {
                return Err(EAGAIN);
            }
            sched::wait_until(self.channel(), || {
                self.state.lock().output.len() < QUEUE_LIMIT
                    || !self.state.lock().master_open
                    || interrupted()
            });
            if interrupted() {
                return Err(EINTR);
            }
        }
    }
}

/// Allocates a new master endpoint and registers its slave number.
pub fn open_master() -> Arc<Pty> {
    let id = NEXT_PTY.fetch_add(1, Ordering::Relaxed);
    let pty = Arc::new(Pty::new(id));
    let mut registry = REGISTRY.lock();
    registry.retain(|(_, weak)| weak.strong_count() != 0);
    registry.push((id, Arc::downgrade(&pty)));
    pty
}

/// Opens an unlocked slave endpoint by its `/dev/pts/N` number.
pub fn open_slave(id: u32) -> Result<Arc<Pty>, i64> {
    let pty = REGISTRY
        .lock()
        .iter()
        .find(|(number, _)| *number == id)
        .and_then(|(_, weak)| weak.upgrade())
        .ok_or(crate::errno::ENOENT)?;
    pty.open_slave()?;
    Ok(pty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_unlock_slave_and_bidirectional_data() {
        let master = open_master();
        assert_eq!(open_slave(master.id()).err(), Some(EIO));
        master.unlock().unwrap();
        let slave = open_slave(master.id()).unwrap();
        let canonical = Termios {
            lflag: tty::ICANON,
            ..master.termios()
        };
        master.set_termios(canonical, true).unwrap();
        assert_eq!(master.write_master(b"hello\n", true), Ok(6));
        assert_eq!(slave.read_slave(32, true), Ok(b"hello\n".to_vec()));
        assert_eq!(slave.write_slave(b"world\n", true), Ok(6));
        assert_eq!(master.read_master(32, true), Ok(b"world\r\n".to_vec()));
        slave.close_slave();
        master.close_master();
    }

    #[test]
    fn raw_mode_transfers_bytes_without_line_completion() {
        let master = open_master();
        master.unlock().unwrap();
        let slave = open_slave(master.id()).unwrap();
        let settings = Termios {
            lflag: 0,
            ..master.termios()
        };
        master.set_termios(settings, true).unwrap();
        assert_eq!(master.write_master(b"raw", true), Ok(3));
        assert_eq!(slave.read_slave(3, true), Ok(b"raw".to_vec()));
        let out = crate::pipe::POLLOUT;
        assert_eq!(master.poll_master(out), out);
        let full = alloc::vec![b'x'; QUEUE_LIMIT];
        assert_eq!(master.write_master(&full, true), Ok(QUEUE_LIMIT));
        assert_eq!(master.poll_master(out), 0);
        slave.close_slave();
        master.close_master();
    }
}
