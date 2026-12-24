//! The console TTY: input from interrupt handlers, a line discipline and
//! blocking reads for processes.
//!
//! Drivers call [`input`] from their interrupt handlers (keyboard, serial
//! port). Readers block in the scheduler until input arrives:
//! - [`read`]: canonical mode with UTF-8 line editing, or noncanonical raw
//!   byte reads when the supported `termios` settings request it.
//! - [`read_raw_byte`] / [`wait_for_input`]: raw bytes for the kernel's own
//!   terminal.
//!
//! This is the global console TTY; pseudoterminals live in `pty`. Noncanonical
//! `VMIN`/`VTIME` reads, timeouts included, are implemented by [`read`].

extern crate alloc;

use crate::sched;
use crate::sync::SpinLock;
use crate::text::{utf8, width};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const RAW_CAPACITY: usize = 4096;
const LINE_CAPACITY: usize = 4096;

pub const ISIG: u32 = 0x0001;
pub const ICANON: u32 = 0x0002;
pub const ECHO: u32 = 0x0008;
pub const ECHOE: u32 = 0x0010;
pub const ECHOK: u32 = 0x0020;
pub const ECHONL: u32 = 0x0040;
pub const NOFLSH: u32 = 0x0080;
pub const TOSTOP: u32 = 0x0100;
pub const ECHOCTL: u32 = 0x0200;
pub const ECHOKE: u32 = 0x0800;
pub const IEXTEN: u32 = 0x8000;

pub const ISTRIP: u32 = 0x0020;
pub const INLCR: u32 = 0x0040;
pub const IGNCR: u32 = 0x0080;
pub const ICRNL: u32 = 0x0100;
pub const IXON: u32 = 0x0400;
pub const IXOFF: u32 = 0x1000;
pub const IUTF8: u32 = 0x4000;

pub const OPOST: u32 = 0x1;
pub const ONLCR: u32 = 0x4;
pub const OCRNL: u32 = 0x8;
pub const ONOCR: u32 = 0x10;
pub const ONLRET: u32 = 0x20;

pub const VTIME: usize = 5;
pub const VMIN: usize = 6;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VSTART: usize = 8;
pub const VSTOP: usize = 9;
pub const VSUSP: usize = 10;
pub const VLNEXT: usize = 11;

/// The subset of Linux `termios` used by the console and the PTYs. `cflag`
/// describes a serial line, so programs read it but their changes are ignored.
///
/// The common state stores 32 control-character slots; the supported Linux
/// `TCGETS`/`TCSETS` ABI currently marshals the 19-byte asm-generic layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Termios {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub cc: [u8; 32],
}

impl Termios {
    pub const fn default_console() -> Self {
        let mut cc = [0; 32];
        cc[0] = 3; // VINTR (not delivered until signal support)
        cc[1] = 0x1c; // VQUIT
        cc[VERASE] = 0x7f;
        cc[VKILL] = 0x15;
        cc[VEOF] = 4;
        cc[VTIME] = 0;
        cc[VMIN] = 1;
        cc[VSTART] = 0x11;
        cc[VSTOP] = 0x13;
        cc[VSUSP] = 0x1a; // VSUSP (Ctrl-Z)
        Self {
            iflag: 0o400, // ICRNL
            oflag: 0o5,   // OPOST | ONLCR
            cflag: 0o277,
            lflag: ICANON | ECHO | ECHOE | ISIG,
            cc,
        }
    }

    pub const fn canonical(self) -> bool {
        self.lflag & ICANON != 0
    }

    pub const fn echo(self) -> bool {
        self.lflag & ECHO != 0
    }

    /// Only accept settings whose semantics the console implements.
    ///
    /// Input transforms: ISTRIP, INLCR, IGNCR, ICRNL. IXON implements
    /// VSTART/VSTOP flow control; IXOFF and IUTF8 are accepted because the
    /// console has no modem to throttle and editing is already UTF-8 aware.
    /// Output transforms: OPOST, ONLCR, OCRNL, ONOCR and ONLRET. Local flags:
    /// canonical editing, the ECHO family, ISIG, IEXTEN (VLNEXT) and TOSTOP.
    /// VMIN/VTIME are implemented by `read`.
    pub fn supported(self) -> bool {
        // IGNBRK, BRKINT, IGNPAR, PARMRK, INPCK and IMAXBEL: nothing here has
        // breaks, parity or a full-queue bell to act on.
        const LINE_FLAGS: u32 = 0x1f | 0x2000;
        const IFLAGS: u32 = LINE_FLAGS | ISTRIP | INLCR | IGNCR | ICRNL | IXON | IXOFF | IUTF8;
        const OFLAGS: u32 = OPOST | ONLCR | OCRNL | ONOCR | ONLRET;
        const LFLAGS: u32 = ISIG
            | ICANON
            | ECHO
            | ECHOE
            | ECHOK
            | ECHONL
            | NOFLSH
            | TOSTOP
            | ECHOCTL
            | ECHOKE
            | IEXTEN;
        self.iflag & !IFLAGS == 0 && self.oflag & !OFLAGS == 0 && self.lflag & !LFLAGS == 0
    }
}

static TERMIOS: SpinLock<Termios> = SpinLock::new(Termios::default_console());
static FOREGROUND_GROUP: SpinLock<u32> = SpinLock::new(1);

pub fn foreground_group() -> u32 {
    *FOREGROUND_GROUP.lock()
}

pub fn set_foreground_group(pgid: u32) {
    *FOREGROUND_GROUP.lock() = pgid;
}

pub fn get_termios() -> Termios {
    *TERMIOS.lock()
}

pub fn set_termios(termios: Termios) -> Result<(), ()> {
    set_termios_inner(termios, false)
}

pub fn set_termios_flush(termios: Termios) -> Result<(), ()> {
    set_termios_inner(termios, true)
}

fn set_termios_inner(termios: Termios, flush: bool) -> Result<(), ()> {
    if !termios.supported() {
        return Err(());
    }
    // Apply the setting and (for TCSETSF) flush both input stages atomically
    // against the keyboard/UART interrupt handlers.
    sched::without_interrupts(|| {
        if flush {
            let mut raw = RAW.lock();
            raw.head = 0;
            raw.length = 0;
            DISCIPLINE.lock().flush();
        }
        *TERMIOS.lock() = termios;
    });
    crate::files::wake_poll();
    Ok(())
}

/// Pure line-editing state, testable on the host.
#[derive(Default)]
pub struct LineDiscipline {
    line: Vec<u8>,
    /// Completed input not yet consumed by a reader.
    ready: VecDeque<u8>,
    /// Ctrl-D on an empty line: the next read returns 0.
    end_of_file: bool,
    /// Inside an escape sequence: 1 after ESC, 2 inside CSI.
    escape: u8,
    /// A quoted (VLNEXT) byte follows and must enter the line verbatim.
    literal: bool,
}

/// Console line-discipline settings that affect editing and echo.
#[derive(Clone, Copy)]
pub struct LineModes {
    pub echo: bool,
    /// ECHOE: visual erase for VERASE/backspace.
    pub echo_erase: bool,
    /// ECHOKE: visual erase for VKILL.
    pub echo_kill: bool,
    /// ECHOK: echo a newline after VKILL.
    pub echo_kill_nl: bool,
    /// ECHONL: echo newlines even when ECHO is off.
    pub echo_nl: bool,
    /// ECHOCTL: echo control characters as `^X`.
    pub echo_ctl: bool,
    /// IEXTEN: enable VLNEXT (quoted literal input).
    pub iexten: bool,
    pub erase: u8,
    pub kill: u8,
    pub eof: u8,
    pub lnext: u8,
}

impl LineModes {
    pub fn from_termios(settings: &Termios) -> Self {
        Self {
            echo: settings.echo(),
            echo_erase: settings.lflag & ECHOE != 0,
            echo_kill: settings.lflag & ECHOKE != 0,
            echo_kill_nl: settings.lflag & ECHOK != 0,
            echo_nl: settings.lflag & ECHONL != 0,
            echo_ctl: settings.lflag & ECHOCTL != 0,
            iexten: settings.lflag & IEXTEN != 0,
            erase: settings.cc[VERASE],
            kill: settings.cc[VKILL],
            eof: settings.cc[VEOF],
            lnext: settings.cc[VLNEXT],
        }
    }
}

impl LineDiscipline {
    pub const fn new() -> Self {
        Self {
            line: Vec::new(),
            ready: VecDeque::new(),
            end_of_file: false,
            escape: 0,
            literal: false,
        }
    }

    /// True when a read can complete without more input.
    pub fn readable(&self) -> bool {
        !self.ready.is_empty() || self.end_of_file
    }

    /// Takes up to `buffer.len()` bytes of completed input. `None` when a
    /// reader must wait; `Some(0)` is end of file.
    pub fn take(&mut self, buffer: &mut [u8]) -> Option<usize> {
        if self.ready.is_empty() {
            return if core::mem::take(&mut self.end_of_file) {
                Some(0)
            } else {
                None
            };
        }
        let count = buffer.len().min(self.ready.len());
        for slot in buffer.iter_mut().take(count) {
            *slot = self.ready.pop_front().unwrap_or(0);
        }
        Some(count)
    }

    fn erase_last(&mut self, echo_enabled: bool, echo: &mut impl FnMut(&[u8])) {
        if self.line.is_empty() {
            return;
        }
        let mut start = self.line.len() - 1;
        while start > 0 && self.line[start] & 0xc0 == 0x80 {
            start -= 1;
        }
        // Control characters (entered with VLNEXT/ECHOCTL) occupy one column
        // even though their display width is zero.
        let columns = match utf8::decode_first(&self.line[start..]) {
            Ok((ch, _)) => width::char_width(ch).max(1),
            Err(_) => 1,
        };
        self.line.truncate(start);
        if echo_enabled {
            for _ in 0..columns {
                echo(b"\x08 \x08");
            }
        }
    }

    pub fn flush(&mut self) {
        self.line.clear();
        self.ready.clear();
        self.end_of_file = false;
        self.escape = 0;
        self.literal = false;
    }

    /// Processes one input byte with canonical echo settings.
    pub fn feed(&mut self, byte: u8, echo: &mut impl FnMut(&[u8])) {
        self.feed_with_modes(byte, true, true, echo);
    }

    /// Compatibility entry point used before the extended flags existed.
    pub fn feed_with_modes(
        &mut self,
        byte: u8,
        echo_enabled: bool,
        erase_echo: bool,
        echo: &mut impl FnMut(&[u8]),
    ) {
        let modes = LineModes {
            echo: echo_enabled,
            echo_erase: erase_echo,
            echo_kill: false,
            echo_kill_nl: false,
            echo_nl: false,
            echo_ctl: false,
            iexten: false,
            erase: 0x7f,
            kill: 0x15,
            eof: 0x04,
            lnext: 0x16,
        };
        self.feed_line(byte, modes, echo);
    }

    fn push_byte(&mut self, byte: u8, modes: LineModes, echo: &mut impl FnMut(&[u8])) {
        if self.line.len() >= LINE_CAPACITY {
            if modes.echo {
                echo(b"\x07");
            }
            return;
        }
        self.line.push(byte);
        if !modes.echo {
            return;
        }
        if modes.echo_ctl && byte < 0x20 && byte != b'\t' {
            echo(&[b'^', byte + 0x40]);
        } else {
            echo(&[byte]);
        }
    }

    /// Processes one byte with the console line-discipline settings.
    pub fn feed_line(&mut self, byte: u8, modes: LineModes, echo: &mut impl FnMut(&[u8])) {
        if self.literal {
            self.literal = false;
            self.push_byte(byte, modes, echo);
            return;
        }
        match self.escape {
            1 => {
                self.escape = if byte == b'[' || byte == b'O' { 2 } else { 0 };
                return;
            }
            2 => {
                if (0x40..=0x7e).contains(&byte) {
                    self.escape = 0;
                }
                return;
            }
            _ => {}
        }
        if modes.iexten && byte == modes.lnext && byte != 0 {
            self.literal = true;
            if modes.echo {
                echo(b"^");
            }
            return;
        }
        match byte {
            b'\r' | b'\n' => {
                if modes.echo || (byte == b'\n' && modes.echo_nl) {
                    echo(b"\r\n");
                }
                self.ready.extend(self.line.drain(..));
                self.ready.push_back(b'\n');
            }
            byte if byte == 0x08 || (byte == modes.erase && byte != 0) => {
                self.erase_last(modes.echo && modes.echo_erase, echo)
            }
            byte if byte == modes.kill && byte != 0 => {
                let visual = modes.echo && (modes.echo_erase || modes.echo_kill);
                while !self.line.is_empty() {
                    self.erase_last(visual, echo);
                }
                if modes.echo && modes.echo_kill_nl {
                    echo(b"\r\n");
                }
            }
            byte if byte == modes.eof && byte != 0 => {
                if self.line.is_empty() {
                    self.end_of_file = true;
                } else {
                    self.ready.extend(self.line.drain(..));
                }
            }
            0x1b => self.escape = 1,
            byte if byte < 0x20 && byte != b'\t' && byte != 0x03 => {}
            byte => self.push_byte(byte, modes, echo),
        }
    }
}

struct Raw {
    bytes: [u8; RAW_CAPACITY],
    head: usize,
    length: usize,
}

static RAW: SpinLock<Raw> = SpinLock::new(Raw {
    bytes: [0; RAW_CAPACITY],
    head: 0,
    length: 0,
});
static DISCIPLINE: SpinLock<LineDiscipline> = SpinLock::new(LineDiscipline::new());
static OUTPUT: SpinLock<Option<fn(&[u8])>> = SpinLock::new(None);
static SIGNAL_EPOCH: AtomicU64 = AtomicU64::new(0);
static LAST_SIGNAL: AtomicU32 = AtomicU32::new(0);
/// IXON flow control: VSTOP pauses input until VSTART arrives.
static FLOW_STOPPED: AtomicBool = AtomicBool::new(false);
/// Current column of the console, for ONOCR/ONLRET output processing.
static OUTPUT_COLUMN: AtomicUsize = AtomicUsize::new(0);

/// Applies the `c_oflag` output transformations and tracks the cursor column.
///
/// ONOCR/ONLRET need to know where the cursor is, so every console write goes
/// through this function. Column tracking assumes one byte per column, except
/// for tabs (next multiple of 8) and backspace.
pub fn post_process(bytes: &[u8], oflag: u32) -> Vec<u8> {
    let mut column = OUTPUT_COLUMN.load(Ordering::Relaxed);
    let out = post_process_at(bytes, oflag, &mut column);
    OUTPUT_COLUMN.store(column, Ordering::Relaxed);
    out
}

/// [`post_process`] for a terminal which tracks its own column.
pub fn post_process_at(bytes: &[u8], oflag: u32, column: &mut usize) -> Vec<u8> {
    let post = oflag & OPOST != 0;
    let mut out = Vec::with_capacity(bytes.len() + 8);
    for &byte in bytes {
        match byte {
            b'\n' => {
                if post && oflag & ONLCR != 0 {
                    out.push(b'\r');
                    *column = 0;
                }
                out.push(b'\n');
                if post && oflag & ONLRET != 0 {
                    *column = 0;
                }
            }
            b'\r' => {
                if post && oflag & OCRNL != 0 {
                    out.push(b'\n');
                    *column = 0;
                } else if post && oflag & ONOCR != 0 && *column == 0 {
                    // Never emit a carriage return at the start of a line.
                } else {
                    out.push(b'\r');
                    *column = 0;
                }
            }
            b'\t' => {
                out.push(byte);
                *column = (*column / 8 + 1) * 8;
            }
            0x08 => {
                out.push(byte);
                *column = (*column).saturating_sub(1);
            }
            byte if byte < 0x20 => out.push(byte),
            byte => {
                out.push(byte);
                *column = (*column).saturating_add(1);
            }
        }
    }
    out
}

/// Applies the input transforms (`c_iflag`) to one raw byte. `None` means the
/// byte is discarded (IGNCR).
pub fn translate_input(byte: u8, iflag: u32) -> Option<u8> {
    if byte == b'\r' {
        if iflag & IGNCR != 0 {
            return None;
        }
        if iflag & ICRNL != 0 {
            return Some(b'\n');
        }
    } else if byte == b'\n' && iflag & INLCR != 0 {
        return Some(b'\r');
    }
    Some(if iflag & ISTRIP != 0 {
        byte & 0x7f
    } else {
        byte
    })
}

fn channel() -> usize {
    &RAW as *const _ as usize
}

/// Sets the console output used for echo.
pub fn init(output: fn(&[u8])) {
    *OUTPUT.lock() = Some(output);
}

fn echo(bytes: &[u8]) {
    let output = *OUTPUT.lock();
    if let Some(output) = output {
        output(bytes);
    }
}

/// Called by drivers (normally from interrupt handlers) with new input.
pub fn input(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    // Interpret VINTR/VQUIT/VSUSP as soon as input arrives. A foreground
    // program may be computing or blocked on a pipe rather than reading the
    // terminal; waiting for its next read would make Ctrl-C/Ctrl-Z ineffective.
    let settings = get_termios();
    let mut queued = false;
    for &byte in bytes {
        if let Some(signal) = signal_number(byte, settings) {
            let _ = deliver_tty_signal(signal, settings);
            continue;
        }
        if settings.iflag & IXON != 0 && byte != 0 {
            if byte == settings.cc[VSTOP] {
                FLOW_STOPPED.store(true, Ordering::Release);
                continue;
            }
            if byte == settings.cc[VSTART] {
                FLOW_STOPPED.store(false, Ordering::Release);
                continue;
            }
            if FLOW_STOPPED.load(Ordering::Acquire) {
                continue;
            }
        }
        sched::without_interrupts(|| {
            let mut raw = RAW.lock();
            if raw.length < RAW_CAPACITY {
                let tail = (raw.head + raw.length) % RAW_CAPACITY;
                raw.bytes[tail] = byte;
                raw.length += 1;
                queued = true;
            }
        });
    }
    if queued {
        sched::wake(channel());
        crate::files::wake_poll();
    }
}

fn pop_raw() -> Option<u8> {
    sched::without_interrupts(|| {
        let mut raw = RAW.lock();
        if raw.length == 0 {
            return None;
        }
        let byte = raw.bytes[raw.head];
        raw.head = (raw.head + 1) % RAW_CAPACITY;
        raw.length -= 1;
        Some(byte)
    })
}

fn raw_pending() -> bool {
    RAW.lock().length != 0
}

/// Next raw input byte without waiting (kernel terminal).
pub fn read_raw_byte() -> Option<u8> {
    pop_raw()
}

/// Blocks until raw input is available.
pub fn wait_for_input() {
    sched::wait_until(channel(), raw_pending);
}

/// The signal a typed byte raises. A control character set to 0 is disabled.
pub fn signal_number(byte: u8, settings: Termios) -> Option<u32> {
    if settings.lflag & ISIG == 0 || byte == 0 {
        return None;
    }
    if byte == settings.cc[0] {
        Some(2) // SIGINT (VINTR)
    } else if byte == settings.cc[1] {
        Some(3) // SIGQUIT (VQUIT)
    } else if byte == settings.cc[VSUSP] {
        Some(20) // SIGTSTP (VSUSP)
    } else {
        None
    }
}

fn flush_input() {
    FLOW_STOPPED.store(false, Ordering::Release);
    sched::without_interrupts(|| {
        let mut raw = RAW.lock();
        raw.head = 0;
        raw.length = 0;
        DISCIPLINE.lock().flush();
    });
}

fn deliver_tty_signal(signal: u32, settings: Termios) -> bool {
    if settings.echo() {
        let control = match signal {
            2 => b"^C\r\n".as_slice(),
            3 => b"^\\\r\n".as_slice(),
            20 => b"^Z\r\n".as_slice(),
            _ => b"^?\r\n".as_slice(),
        };
        echo(control);
    }
    // NOFLSH keeps queued input across the signal, like Linux.
    if settings.lflag & NOFLSH == 0 {
        flush_input();
    }
    LAST_SIGNAL.store(signal, Ordering::Release);
    SIGNAL_EPOCH.fetch_add(1, Ordering::AcqRel);
    let _ = crate::process::signal_terminal_foreground_group(signal);
    // Wake a reader of the TTY even when it is blocked in a noncanonical
    // read. It checks the signal epoch and returns EINTR to the syscall edge.
    sched::wake(channel());
    crate::process::current_signal_interrupts(signal)
}

fn drain_raw() -> bool {
    let settings = get_termios();
    if !settings.canonical() {
        return false;
    }
    let mut interrupted = false;
    while let Some(byte) = pop_raw() {
        if let Some(signal) = signal_number(byte, settings) {
            interrupted |= deliver_tty_signal(signal, settings);
            continue;
        }
        let Some(byte) = translate_input(byte, settings.iflag) else {
            continue;
        };
        let mut echoes: Vec<u8> = Vec::new();
        DISCIPLINE.lock().feed_line(
            byte,
            LineModes::from_termios(&settings),
            &mut |bytes: &[u8]| echoes.extend_from_slice(bytes),
        );
        echo(&echoes);
    }
    interrupted
}

/// True if the current TTY mode can complete a read without blocking.
pub fn poll_readable() -> bool {
    let settings = get_termios();
    if !settings.canonical() {
        return raw_pending();
    }
    let _ = drain_raw();
    DISCIPLINE.lock().readable()
}

/// Attempts one TTY read without sleeping. `None` means that the current
/// line discipline cannot yet satisfy the request; this is what `O_NONBLOCK`
/// must expose as `EAGAIN` instead of entering the scheduler wait path.
pub fn try_read(buffer: &mut [u8]) -> Result<Option<usize>, i64> {
    if buffer.is_empty() {
        return Ok(Some(0));
    }
    let settings = get_termios();
    if !settings.canonical() {
        let mut count = 0;
        let mut interrupted = false;
        while count < buffer.len() {
            let Some(byte) = pop_raw() else { break };
            if let Some(signal) = signal_number(byte, settings) {
                interrupted |= deliver_tty_signal(signal, settings);
                if interrupted {
                    return Err(crate::errno::EINTR);
                }
                continue;
            }
            let Some(byte) = translate_input(byte, settings.iflag) else {
                continue;
            };
            buffer[count] = byte;
            count += 1;
        }
        if count == 0 {
            return Ok(None); // VMIN=1, VTIME=0
        }
        if settings.echo() {
            let mut echoed = Vec::with_capacity(count * 2);
            for &byte in &buffer[..count] {
                if byte == b'\n' && settings.oflag & 0x5 == 0x5 {
                    echoed.push(b'\r');
                }
                echoed.push(byte);
            }
            echo(&echoed);
        }
        return Ok(Some(count));
    }
    if drain_raw() {
        return Err(crate::errno::EINTR);
    }
    Ok(DISCIPLINE.lock().take(buffer))
}

/// Process TTY read: blocks until the line discipline can return data. A
/// zero-length read returns 0 at once, like Linux. Only one reader is expected
/// at a time (the foreground program).
/// Noncanonical reads implement all four Linux VMIN/VTIME combinations:
/// immediate, first-byte timeout, minimum-byte blocking, and inter-byte timeout.
fn read_noncanonical(buffer: &mut [u8], settings: Termios) -> Result<usize, i64> {
    let minimum = (settings.cc[VMIN] as usize).min(buffer.len());
    let timeout_ms = (settings.cc[VTIME] as u64).saturating_mul(100);
    let mut total = 0usize;
    let mut first_byte_seen = false;
    let mut observed_signal = SIGNAL_EPOCH.load(Ordering::Acquire);

    loop {
        if total < buffer.len() {
            match try_read(&mut buffer[total..]) {
                Ok(Some(count)) => {
                    total += count;
                    if total == buffer.len() || total >= minimum {
                        return Ok(total);
                    }
                    if count != 0 {
                        first_byte_seen = true;
                    }
                    // VMIN=0 completes as soon as at least one byte is ready.
                    if minimum == 0 && total != 0 {
                        return Ok(total);
                    }
                }
                Ok(None) => {}
                Err(crate::errno::EINTR) if total != 0 => return Ok(total),
                Err(error) => return Err(error),
            }
        }

        // POSIX/Linux cases:
        // VMIN=0,VTIME=0: return whatever is available, including zero.
        if minimum == 0 && timeout_ms == 0 {
            return Ok(total);
        }
        // VMIN=0,VTIME>0: timer starts with the read call.
        // VMIN>0,VTIME=0: wait until the requested minimum is available.
        // VMIN>0,VTIME>0: wait indefinitely for the first byte, then restart
        // the inter-byte timer each time additional input arrives.
        let wait_ms = if timeout_ms == 0 {
            None
        } else if minimum == 0 || first_byte_seen {
            Some(timeout_ms)
        } else {
            None
        };
        let resumed = sched::wait_until_timeout(channel(), wait_ms, || {
            raw_pending()
                || SIGNAL_EPOCH.load(Ordering::Acquire) != observed_signal
                || crate::process::current_has_unblocked_signal()
        });
        if !resumed {
            return Ok(total);
        }

        let current_epoch = SIGNAL_EPOCH.load(Ordering::Acquire);
        if current_epoch != observed_signal {
            observed_signal = current_epoch;
            let signal = LAST_SIGNAL.load(Ordering::Acquire);
            if crate::process::current_signal_interrupts(signal) {
                return if total != 0 {
                    Ok(total)
                } else {
                    Err(crate::errno::EINTR)
                };
            }
        }
        if crate::process::current_has_unblocked_signal() {
            return if total != 0 {
                Ok(total)
            } else {
                Err(crate::errno::EINTR)
            };
        }
    }
}

/// Process TTY read. Canonical mode waits for a complete line; noncanonical
/// mode honours VMIN/VTIME. O_NONBLOCK intentionally uses try_read() directly,
/// returning available bytes immediately or EAGAIN regardless of VMIN/VTIME.
pub fn read(buffer: &mut [u8]) -> Result<usize, i64> {
    if buffer.is_empty() {
        return Ok(0);
    }
    let settings = get_termios();
    if !settings.canonical() {
        return read_noncanonical(buffer, settings);
    }

    let mut observed_signal = SIGNAL_EPOCH.load(Ordering::Acquire);
    loop {
        if let Some(count) = try_read(buffer)? {
            return Ok(count);
        }
        let resumed = sched::wait_until_interruptible(
            channel(),
            || raw_pending() || SIGNAL_EPOCH.load(Ordering::Acquire) != observed_signal,
            crate::process::current_has_unblocked_signal,
        );
        if !resumed {
            return Err(crate::errno::EINTR);
        }
        let current_epoch = SIGNAL_EPOCH.load(Ordering::Acquire);
        if current_epoch != observed_signal {
            observed_signal = current_epoch;
            let signal = LAST_SIGNAL.load(Ordering::Acquire);
            let interrupts = crate::process::current_signal_interrupts(signal);
            if interrupts {
                return Err(crate::errno::EINTR);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String;

    fn feed(discipline: &mut LineDiscipline, input: &[u8]) -> String {
        let mut echoed = Vec::new();
        for &byte in input {
            discipline.feed(byte, &mut |bytes: &[u8]| echoed.extend_from_slice(bytes));
        }
        String::from_utf8(echoed).unwrap()
    }

    fn take_all(discipline: &mut LineDiscipline) -> Option<String> {
        let mut buffer = [0u8; 64];
        discipline
            .take(&mut buffer)
            .map(|count| String::from_utf8(buffer[..count].to_vec()).unwrap())
    }

    #[test]
    fn termios_accepts_canonical_echo_and_all_vmin_vtime_modes() {
        let default = Termios::default_console();
        assert!(default.supported());
        let raw = Termios {
            lflag: 0,
            ..default
        };
        assert!(raw.supported());
        for (minimum, time) in [(0, 0), (0, 5), (4, 0), (4, 5)] {
            let settings = Termios {
                lflag: 0,
                cc: {
                    let mut cc = default.cc;
                    cc[VMIN] = minimum;
                    cc[VTIME] = time;
                    cc
                },
                ..default
            };
            assert!(settings.supported(), "VMIN={minimum}, VTIME={time}");
        }
        let echo_without_visual_erase = Termios {
            lflag: ICANON | ECHO,
            ..default
        };
        assert!(echo_without_visual_erase.supported());
        let with_extended_editing = Termios {
            iflag: default.iflag | IXON,
            oflag: default.oflag | OCRNL,
            lflag: default.lflag | ECHOK | ECHONL | ECHOCTL | IEXTEN,
            ..default
        };
        assert!(with_extended_editing.supported());
        let with_signals = Termios {
            lflag: default.lflag | ISIG,
            ..default
        };
        assert!(with_signals.supported());
        let unknown_flag = Termios {
            iflag: default.iflag | 0x8000_0000,
            ..default
        };
        assert!(!unknown_flag.supported());
        // fish and zsh disable characters, change the erase key and set the
        // serial-line flags.
        let mut shell = Termios {
            iflag: default.iflag | 0x2 | 0x10,
            cflag: 0,
            ..default
        };
        shell.cc[VSUSP] = 0;
        shell.cc[0] = 0;
        assert!(shell.supported());
        assert_eq!(signal_number(0, shell), None);
        assert_eq!(signal_number(3, shell), None);
    }

    #[test]
    fn lines_are_edited_and_echoed() {
        let mut discipline = LineDiscipline::new();
        assert_eq!(feed(&mut discipline, "añ😀".as_bytes()), "añ😀");
        assert_eq!(take_all(&mut discipline), None); // no newline yet
        // Backspace removes the emoji (two columns) and then ñ (one).
        assert_eq!(
            feed(&mut discipline, b"\x7f\x7f"),
            "\x08 \x08\x08 \x08\x08 \x08"
        );
        assert_eq!(feed(&mut discipline, b"b\x1b[Dc\r"), "bc\r\n");
        assert_eq!(take_all(&mut discipline).as_deref(), Some("abc\n"));
        assert!(!discipline.readable());
    }

    #[test]
    fn control_keys_and_end_of_file() {
        let mut discipline = LineDiscipline::new();
        assert_eq!(feed(&mut discipline, b"xy\x15"), "xy\x08 \x08\x08 \x08");
        // The TTY layer intercepts VINTR before it reaches this byte-oriented
        // line discipline when ISIG is enabled.
        assert_eq!(feed(&mut discipline, b"zz\x03"), "zz\x03");
        assert_eq!(take_all(&mut discipline), None);
        feed(&mut discipline, b"ok\x04"); // Ctrl-D with text: deliver it
        assert_eq!(take_all(&mut discipline).as_deref(), Some("zz\x03ok"));
        feed(&mut discipline, b"\x04"); // Ctrl-D on an empty line: EOF
        assert_eq!(take_all(&mut discipline).as_deref(), Some(""));
        assert_eq!(take_all(&mut discipline), None);
    }

    #[test]
    fn isig_maps_vintr_vquit_and_vsusp_only_when_enabled() {
        let settings = Termios::default_console();
        assert_eq!(signal_number(3, settings), Some(2));
        assert_eq!(signal_number(0x1c, settings), Some(3));
        assert_eq!(signal_number(0x1a, settings), Some(20));
        assert_eq!(signal_number(b'x', settings), None);
        let disabled = Termios {
            lflag: ICANON | ECHO,
            ..settings
        };
        assert_eq!(signal_number(3, disabled), None);
    }

    #[test]
    fn try_read_never_waits_for_incomplete_input() {
        let canonical = Termios::default_console();
        set_termios_flush(canonical).unwrap();
        let mut buffer = [0u8; 16];
        assert_eq!(try_read(&mut buffer), Ok(None));

        input(b"line");
        assert_eq!(try_read(&mut buffer), Ok(None));
        input(b"\n");
        assert_eq!(try_read(&mut buffer), Ok(Some(5)));
        assert_eq!(&buffer[..5], b"line\n");

        let raw = Termios {
            lflag: 0,
            ..canonical
        };
        set_termios_flush(raw).unwrap();
        assert_eq!(try_read(&mut buffer), Ok(None));
        input(b"x");
        assert_eq!(try_read(&mut buffer), Ok(Some(1)));
        assert_eq!(buffer[0], b'x');

        set_termios_flush(canonical).unwrap();
    }

    #[test]
    fn small_reads_consume_a_line_in_pieces() {
        let mut discipline = LineDiscipline::new();
        feed(&mut discipline, b"hola\n");
        let mut buffer = [0u8; 3];
        assert_eq!(discipline.take(&mut buffer), Some(3));
        assert_eq!(&buffer, b"hol");
        assert_eq!(discipline.take(&mut buffer), Some(2));
        assert_eq!(&buffer[..2], b"a\n");
    }

    #[test]
    fn input_transforms_follow_c_iflag() {
        assert_eq!(translate_input(b'\r', ICRNL), Some(b'\n'));
        assert_eq!(translate_input(b'\r', 0), Some(b'\r'));
        assert_eq!(translate_input(b'\r', IGNCR), None);
        assert_eq!(translate_input(b'\n', INLCR), Some(b'\r'));
        assert_eq!(translate_input(b'\n', 0), Some(b'\n'));
        assert_eq!(translate_input(0xff, ISTRIP), Some(0x7f));
        assert_eq!(translate_input(0xff, 0), Some(0xff));
    }

    #[test]
    fn extended_flags_quote_kill_and_echo_newline() {
        let modes = LineModes {
            echo: true,
            echo_erase: true,
            echo_kill: true,
            echo_kill_nl: true,
            echo_nl: true,
            echo_ctl: true,
            iexten: true,
            erase: 0x7f,
            kill: 0x15,
            eof: 0x04,
            lnext: 0x16,
        };
        let mut discipline = LineDiscipline::new();
        let mut echoed = Vec::new();
        // VLNEXT quotes the following control byte into the line.
        discipline.feed_line(0x16, modes, &mut |b| echoed.extend_from_slice(b));
        discipline.feed_line(0x03, modes, &mut |b| echoed.extend_from_slice(b));
        assert_eq!(echoed, b"^^C");
        // ECHOKE erases the killed text and ECHOK adds the newline.
        echoed.clear();
        discipline.feed_line(0x15, modes, &mut |b| echoed.extend_from_slice(b));
        assert_eq!(echoed, b"\x08 \x08\r\n");
        assert_eq!(take_all(&mut discipline), None);
        // ECHONL echoes a newline even when ECHO is off.
        echoed.clear();
        let quiet = LineModes {
            echo: false,
            ..modes
        };
        discipline.feed_line(b'\n', quiet, &mut |b| echoed.extend_from_slice(b));
        assert_eq!(echoed, b"\r\n");
        assert_eq!(take_all(&mut discipline).as_deref(), Some("\n"));
    }

    #[test]
    fn output_transforms_apply_c_oflag() {
        let mut column = 0usize;
        assert_eq!(
            post_process_at(b"a\n", OPOST | ONLCR, &mut column),
            b"a\r\n"
        );
        column = 0;
        assert_eq!(post_process_at(b"a\n", 0, &mut column), b"a\n");
        column = 4;
        assert_eq!(post_process_at(b"\r", OPOST | OCRNL, &mut column), b"\n");
        // ONOCR drops CR at the start of a line and keeps it elsewhere.
        column = 0;
        assert_eq!(post_process_at(b"\r", OPOST | ONOCR, &mut column), b"");
        column = 3;
        assert_eq!(post_process_at(b"\r", OPOST | ONOCR, &mut column), b"\r");
    }
}
