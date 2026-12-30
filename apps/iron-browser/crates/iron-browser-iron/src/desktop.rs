//! `/bin/iron-desktop`: the IRON OS graphical desktop (`iron-desktop` crate)
//! on the kernel framebuffer `/dev/fb0`, with the pointer from
//! `/dev/input/mice` and the keyboard from the console.
//!
//! Terminal windows run `/bin/sh` on a pseudo-terminal (`/dev/ptmx`): the
//! shell gets the slave side as its controlling terminal, so job control and
//! Ctrl-C reach the foreground job. The window still edits the line itself,
//! so the slave's echo is off and each typed line is written to the master.
//! Without PTYs the shell falls back to plain pipes.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{DirEntry, KeyDecoder, Loader};
use iron_desktop::files::Request;
use iron_desktop::keys::{Chords, SUPER};
use iron_desktop::stats;
use iron_desktop::terminal::Outbox;
use iron_desktop::{Action, Desktop, Input};
use iron_rt::sys;

use crate::VfsLoader;
use crate::pages::Pages;
use crate::window::Screen;

const SIGINT: usize = 2;
const SIGHUP: usize = 1;
const CLOCK_REALTIME: usize = 0;
const CLOCK_MONOTONIC: usize = 1;
/// termios local flags the window replaces with its own edit line.
/// Interrupt character (VINTR) written to the master for Ctrl-C.
const CTRL_C: u8 = 0x03;
const FD_CLOEXEC: usize = 1;
const CONFIG: &str = "/etc/iron/desktop.conf";

/// The shell of one terminal window.
struct Shell {
    window: u32,
    pid: isize,
    /// Write end of the shell's standard input (closed on hang-up).
    input: Option<usize>,
    /// Read end of the shell's output (non-blocking). With a PTY, the same
    /// master descriptor as `input`.
    output: usize,
    /// Runs on a PTY (Ctrl-C goes through the line discipline).
    pty: bool,
    /// Columns and rows the PTY was told.
    size: (u16, u16),
    /// Input still to be written.
    pending: Outbox,
}

impl Shell {
    fn close(&mut self) {
        if let Some(fd) = self.input.take()
            && !self.pty
        {
            close_fd(fd);
        }
        close_fd(self.output);
    }
}

fn close_fd(fd: usize) {
    let _ = sys::close(fd);
}

const SHELL_ENV: [&str; 5] = [
    "PATH=/bin:/usr/local/bin",
    "HOME=/root",
    "TERM=xterm-256color",
    "COLORTERM=truecolor",
    "IRON_DESKTOP=1",
];

/// Starts `/bin/sh` on a new PTY, or with pipes when there is none.
fn spawn_shell(window: u32) -> Result<Shell, String> {
    match spawn_on_pty(window) {
        Ok(shell) => Ok(shell),
        Err(e) => {
            crate::err(&format!("iron-desktop: sin PTY ({e}); uso tuberías\n"));
            spawn_on_pipes(window)
        }
    }
}

/// Starts `/bin/sh` with the slave of a new PTY as its controlling terminal.
fn spawn_on_pty(window: u32) -> Result<Shell, String> {
    let err = |what: &str, e: i64| format!("{what}: {}", sys::strerror(e));
    let (master, slave) = sys::openpty().map_err(|e| err("openpty", e))?;
    let fail = |what: &str, e: i64| {
        close_fd(master);
        close_fd(slave);
        err(what, e)
    };
    // vfork: a fork would copy the whole desktop just to run a shell. The
    // child only makes system calls until it execs or exits.
    let pid = sys::vfork();
    if pid < 0 {
        return Err(fail("vfork", -pid as i64));
    }
    if pid == 0 {
        // Child: new session, the slave as controlling terminal and as the
        // three standard streams, then the shell.
        close_fd(master);
        let ok = sys::setsid().is_ok()
            && sys::ioctl(slave, sys::TIOCSCTTY, 0).is_ok()
            && sys::dup2(slave, 0).is_ok()
            && sys::dup2(slave, 1).is_ok()
            && sys::dup2(slave, 2).is_ok();
        if ok {
            if slave > 2 {
                close_fd(slave);
            }
            sys::execve("/bin/sh", &["sh"], &SHELL_ENV);
        }
        let _ = sys::write_all(2, b"iron-desktop: no se puede ejecutar /bin/sh\n");
        sys::exit_group(127);
    }
    close_fd(slave);
    // Later shells and page processes must not hold it open.
    let _ = sys::fcntl(master, sys::F_SETFD, FD_CLOEXEC);
    let flags = sys::fcntl(master, sys::F_GETFL, 0).unwrap_or(0);
    let _ = sys::fcntl(master, sys::F_SETFL, flags | sys::O_NONBLOCK);
    Ok(Shell {
        window,
        pid,
        input: Some(master),
        output: master,
        pty: true,
        size: (0, 0),
        pending: Outbox::default(),
    })
}

/// Starts `/bin/sh` with pipes for its input and output.
fn spawn_on_pipes(window: u32) -> Result<Shell, String> {
    let err = |what: &str, e: i64| format!("{what}: {}", sys::strerror(e));
    let (in_r, in_w) = sys::pipe2(sys::O_CLOEXEC).map_err(|e| err("pipe", e))?;
    let (out_r, out_w) = match sys::pipe2(sys::O_CLOEXEC) {
        Ok(p) => p,
        Err(e) => {
            close_fd(in_r);
            close_fd(in_w);
            return Err(err("pipe", e));
        }
    };
    // vfork, as above.
    let pid = sys::vfork();
    if pid < 0 {
        for fd in [in_r, in_w, out_r, out_w] {
            close_fd(fd);
        }
        return Err(err("vfork", -pid as i64));
    }
    if pid == 0 {
        // Child: pipes as standard streams (dup2 clears close-on-exec), a
        // session of its own, then the shell.
        let ok = sys::dup2(in_r, 0).is_ok()
            && sys::dup2(out_w, 1).is_ok()
            && sys::dup2(out_w, 2).is_ok();
        if ok {
            let _ = sys::setsid();
            sys::execve("/bin/sh", &["sh"], &SHELL_ENV);
        }
        let _ = sys::write_all(2, b"iron-desktop: no se puede ejecutar /bin/sh\n");
        sys::exit_group(127);
    }
    close_fd(in_r);
    close_fd(out_w);
    // A shell that does not read must not stop the desktop.
    let flags = sys::fcntl(in_w, sys::F_GETFL, 0).unwrap_or(0);
    let _ = sys::fcntl(in_w, sys::F_SETFL, flags | sys::O_NONBLOCK);
    let flags = sys::fcntl(out_r, sys::F_GETFL, 0).unwrap_or(0);
    let _ = sys::fcntl(out_r, sys::F_SETFL, flags | sys::O_NONBLOCK);
    Ok(Shell {
        window,
        pid,
        input: Some(in_w),
        output: out_r,
        pty: false,
        size: (0, 0),
        pending: Outbox::default(),
    })
}

/// Queues input for a shell and writes what fits now.
fn send(desktop: &mut Desktop, s: &mut Shell, bytes: &[u8]) {
    if !s.pending.push(bytes) {
        desktop.notify("La terminal no lee: entrada descartada");
    }
    flush(desktop, s);
}

fn flush(desktop: &mut Desktop, s: &mut Shell) {
    let Some(fd) = s.input else {
        return;
    };
    if let Err(e) = s.pending.flush(sys::EAGAIN, |b| sys::write(fd, b)) {
        let what = sys::strerror(e);
        crate::err(&format!("iron-desktop: terminal {}: {what}\n", s.window));
        desktop.notify(&format!("No se pudo escribir en la terminal: {what}"));
    }
}

/// Tells the PTY the size of its window; the kernel then sends SIGWINCH.
fn set_size(s: &mut Shell, size: (u16, u16)) {
    if s.pty && s.size != size {
        let winsize = [size.1, size.0, 0, 0];
        if sys::ioctl(s.output, sys::TIOCSWINSZ, winsize.as_ptr() as usize).is_ok() {
            s.size = size;
        }
    }
}

/// CPU and memory percentages; `None` when the file is missing or odd.
fn sample(loader: &mut VfsLoader, ticks: &mut Option<(u64, u64)>) -> (Option<u8>, Option<u8>) {
    let mut read = |path| {
        let bytes = loader.load(path).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let now = read("/proc/stat").and_then(|t| stats::cpu_ticks(&t));
    let cpu = now.map(|n| stats::cpu_percent(ticks.unwrap_or((0, 0)), n));
    *ticks = now;
    let memory = read("/proc/meminfo").and_then(|t| stats::memory_percent(&t));
    (cpu, memory)
}

/// The `reboot` system call.
fn reboot(magic: (usize, usize), command: usize) -> isize {
    #[cfg(target_arch = "x86_64")]
    const REBOOT: usize = 169;
    #[cfg(target_arch = "x86")]
    const REBOOT: usize = 88;
    #[cfg(target_arch = "aarch64")]
    const REBOOT: usize = 142;
    // SAFETY: the arguments are plain numbers; no memory is passed.
    unsafe { sys::syscall4(REBOOT, magic.0, magic.1, command, 0) as isize }
}

/// Writes cached data out before the machine stops.
fn sync() {
    #[cfg(target_arch = "x86_64")]
    const SYNC: usize = 162;
    #[cfg(target_arch = "x86")]
    const SYNC: usize = 36;
    #[cfg(target_arch = "aarch64")]
    const SYNC: usize = 81;
    // SAFETY: takes no arguments.
    unsafe { sys::syscall4(SYNC, 0, 0, 0, 0) };
}

const REBOOT_MAGIC: (usize, usize) = (0xfee1_dead, 672_274_793);
const RESTART: usize = 0x0123_4567;
const POWER_OFF: usize = 0x4321_fedc;
const EINVAL: isize = 22;
const EPERM: isize = 1;

/// Makes a change asked for in a file window.
fn change_files(request: &Request) -> Result<(), String> {
    let cwd = sys::AT_FDCWD;
    // Never write over something that exists.
    let free = |path: &str| match sys::fstatat(cwd, path, false) {
        Ok(_) => Err(String::from("ya existe")),
        Err(_) => Ok(()),
    };
    let done = |r: Result<(), i64>| r.map_err(|e| String::from(sys::strerror(e)));
    match request {
        Request::MakeDir(path) => done(sys::mkdirat(cwd, path, 0o755)),
        Request::Rename(from, to) => {
            free(to)?;
            done(sys::renameat(cwd, from, cwd, to))
        }
        Request::Remove(path, dir) => done(sys::unlinkat(cwd, path, *dir)),
        Request::Open(_) | Request::List(_) => Ok(()),
    }
}

const CONFIG_NEW: &str = "/etc/iron/desktop.conf.new";

/// Writes the file beside the old one and renames it over it.
fn save_config(text: &str) -> Result<(), String> {
    let fail = |e: i64| String::from(sys::strerror(e));
    let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_TRUNC;
    let fd = sys::openat(sys::AT_FDCWD, CONFIG_NEW, flags, 0o644).map_err(fail)?;
    let written = sys::write_all(fd, text.as_bytes());
    close_fd(fd);
    written.map_err(fail)?;
    sync();
    sys::renameat(sys::AT_FDCWD, CONFIG_NEW, sys::AT_FDCWD, CONFIG).map_err(fail)
}

/// A regular file someone may run.
fn executable(path: &str) -> bool {
    sys::fstatat(sys::AT_FDCWD, path, true)
        .is_ok_and(|s| s.mode & 0o170_000 == 0o100_000 && s.mode & 0o111 != 0)
}

pub(crate) fn now_ms() -> u64 {
    sys::clock_gettime(CLOCK_MONOTONIC)
        .map_or(0, |t| t.sec as u64 * 1000 + t.nsec as u64 / 1_000_000)
}

/// Frames with a moved pointer in each report.
const REPORT: u64 = 100;
/// A turn of the loop longer than this is reported on its own.
const STALL_MS: u64 = 250;

/// How long the pointer waits for the loop, measured inside the system and
/// written to the console.
#[derive(Default)]
struct Meter {
    frames: u64,
    latency: (u64, u64),
    intervals: u64,
    interval: (u64, u64),
    last: Option<u64>,
    pictures: u64,
    second: Option<u64>,
}

impl Meter {
    /// Counts the frames that reach the screen while something moves.
    fn shown(&mut self, any: bool) {
        let now = now_ms();
        let started = *self.second.get_or_insert(now);
        self.pictures += u64::from(any);
        if now - started >= 1000 {
            if self.pictures >= 20 {
                crate::err(&format!(
                    "iron-desktop: pantalla {} fotogramas/s\n",
                    self.pictures * 1000 / (now - started)
                ));
            }
            (self.pictures, self.second) = (0, Some(now));
        }
    }

    /// A frame with a moved pointer is on screen; its input can have been
    /// waiting since `since`.
    fn frame(&mut self, since: u64) {
        let now = now_ms();
        let add = |(sum, worst): &mut (u64, u64), v: u64| {
            *sum += v;
            *worst = (*worst).max(v);
        };
        self.frames += 1;
        add(&mut self.latency, now.saturating_sub(since));
        if let Some(last) = self.last.replace(now) {
            self.intervals += 1;
            add(&mut self.interval, now.saturating_sub(last));
        }
        if self.frames == REPORT {
            crate::err(&format!(
                "iron-desktop: puntero {REPORT} fotogramas: latencia media {} ms, peor {} ms; intervalo medio {} ms, peor {} ms\n",
                self.latency.0 / self.frames,
                self.latency.1,
                self.interval.0 / self.intervals.max(1),
                self.interval.1,
            ));
            *self = Meter {
                last: self.last,
                pictures: self.pictures,
                second: self.second,
                ..Meter::default()
            };
        }
    }
}

/// A folder being read for a file window, a piece per turn of the loop.
struct Listing {
    window: u32,
    path: String,
    fd: usize,
}

/// Sends the next entries; `false` when the listing is over.
fn list_step(l: &Listing, desktop: &mut Desktop) -> bool {
    let mut entries = Vec::new();
    let mut buf = [0u8; 4096];
    let mut done = false;
    for _ in 0..8 {
        let n = match sys::getdents64(l.fd, &mut buf) {
            Ok(n) if n > 0 => n,
            _ => {
                done = true;
                break;
            }
        };
        let mut at = 0;
        while at + 19 <= n {
            let reclen = u16::from_le_bytes([buf[at + 16], buf[at + 17]]) as usize;
            if reclen < 19 || at + reclen > n {
                break;
            }
            let raw = &buf[at + 19..at + reclen];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            if let Ok(name) = core::str::from_utf8(&raw[..end]) {
                entries.push(DirEntry {
                    name: String::from(name),
                    dir: buf[at + 18] == 4,
                });
            }
            at += reclen;
        }
    }
    desktop.files_chunk(l.window, &l.path, Some(entries), done) && !done
}

/// "HH:MM UTC" from the kernel wall clock (empty without an RTC).
fn clock() -> String {
    match sys::clock_gettime(CLOCK_REALTIME) {
        Ok(t) => {
            let now = t.sec as i64;
            let day = (now + iron_browser_core::zone::local_offset(now * 1000) * 60).rem_euclid(86_400);
            format!("{:02}:{:02}", day / 3600, day % 3600 / 60)
        }
        Err(_) => String::new(),
    }
}

/// Runs the desktop until "Salir"; returns the exit status.
pub fn run(loader: &mut VfsLoader) -> Result<i32, String> {
    let mut screen = Screen::open()?;
    let mice = sys::openat(
        sys::AT_FDCWD,
        "/dev/input/mice",
        sys::O_RDONLY | sys::O_NONBLOCK | sys::O_CLOEXEC,
        0,
    )
    .ok();
    let (w, h) = (screen.width as i32, screen.height as i32);
    let mut desktop = Desktop::new(w, h);
    // A bad magic number never reboots. Who may not is told so on use.
    let probe = reboot((0, 0), 0);
    desktop.set_power(probe == -EINVAL || probe == -EPERM);
    // Without the file, or with bad values in it, the defaults apply.
    if let Ok(bytes) = loader.load(CONFIG) {
        desktop.load_config(String::from_utf8_lossy(&bytes).into_owned());
    }
    desktop.set_executable(executable);
    // Input and drawing never wait for a page: each has its own process.
    desktop.isolate_pages();
    let mut pages = Pages::default();
    let mut listings: Vec<Listing> = Vec::new();
    desktop.set_clock(&clock());
    let mut shells: Vec<Shell> = Vec::new();
    // Hung-up shells still to be reaped.
    let mut zombies: Vec<isize> = Vec::new();
    let mut decoder = KeyDecoder::new();
    let mut chords = Chords::default();
    let mut ticks = None;
    let mut sampled = None;
    let (mut px, mut py) = (w / 2, h / 2);
    let mut buttons = 0u8;
    let mut running = true;
    let mut meter = Meter::default();
    // When the last sleep ended, and the earliest the input of this turn can
    // have arrived; `moved` carries that to the frame which shows it.
    let mut woke = now_ms();
    let mut moved = None;
    while running {
        let (frame, damage) = desktop.frame();
        // Damage is already clipped to the screen.
        meter.shown(!damage.is_empty());
        screen.present(frame, damage);
        if let Some(since) = moved.take() {
            meter.frame(since);
        }
        let mut fds = Vec::with_capacity(2 + shells.len());
        fds.push(sys::PollFd {
            fd: 0,
            events: sys::POLLIN,
            revents: 0,
        });
        fds.push(sys::PollFd {
            fd: mice.map_or(-1, |m| m as i32),
            events: sys::POLLIN,
            revents: 0,
        });
        for s in &shells {
            fds.push(sys::PollFd {
                fd: s.output as i32,
                events: sys::POLLIN,
                revents: 0,
            });
        }
        pages.poll_fds(&mut fds);
        // Sleep until the clock changes, or a second when meters are shown.
        let mut wait = if desktop.wants_meters() || !zombies.is_empty() {
            1000
        } else {
            sys::clock_gettime(CLOCK_REALTIME).map_or(60_000, |t| {
                (60 - (t.sec as i64).rem_euclid(60)) as u64 * 1000
            })
        };
        if let Some(ms) = desktop.pending_ms() {
            wait = wait.min(ms);
        }
        // The kernel reports a PTY writable even when it is full, so POLLOUT
        // would spin: retry shortly, and only while something waits.
        if shells.iter().any(|s| !s.pending.is_empty()) {
            wait = wait.min(10);
        }
        // Do not sleep while a folder is still being read.
        if !listings.is_empty() {
            wait = 0;
        }
        // A closed page has a deadline to leave.
        if pages.waiting() {
            wait = wait.min(100);
        }
        let asleep = now_ms();
        if asleep - woke > STALL_MS {
            let ms = asleep - woke;
            crate::err(&format!("iron-desktop: el bucle estuvo ocupado {ms} ms\n"));
        }
        let _ = sys::ppoll(&mut fds, Some(wait));
        let now = now_ms();
        // Input found without sleeping was waiting for the previous turn.
        let since = if now - asleep > 1 { now } else { woke };
        woke = now;
        // Rest is not a slow frame.
        if now - asleep > STALL_MS {
            meter.last = None;
        }
        desktop.tick(now);
        let mut inputs = Vec::new();
        if fds[0].revents != 0 {
            let mut buf = [0u8; 64];
            if let Ok(n) = sys::read(0, &mut buf) {
                let mut plain = Vec::new();
                let mut after = Vec::new();
                for &raw in &buf[..n] {
                    if let Some((mods, c)) = chords.feed(raw, &mut plain) {
                        // Code 0 reports the Super key itself.
                        let input = if c == '\0' {
                            Input::Super(mods & SUPER != 0)
                        } else {
                            Input::Chord(mods, c)
                        };
                        after.push((plain.len(), input));
                    }
                }
                let mut raw = desktop.raw_keys();
                if raw {
                    chords.flush_escape(&mut plain);
                }
                // Chords keep their place among the other keys.
                let mut after = after.into_iter().peekable();
                let mut typed = Vec::new();
                for (at, &b) in plain.iter().enumerate() {
                    while let Some((_, chord)) = after.next_if(|c| c.0 <= at) {
                        if !typed.is_empty() {
                            inputs.push(Input::Bytes(core::mem::take(&mut typed)));
                        }
                        inputs.push(chord);
                    }
                    let ctrl = matches!(b, 1..=26 if !matches!(b, 3 | 8 | 9 | 10 | 13));
                    if raw && !(ctrl && desktop.binds_ctrl(b)) {
                        typed.push(b);
                        continue;
                    }
                    // A shortcut may take the keyboard away from the terminal.
                    raw = false;
                    if !typed.is_empty() {
                        inputs.push(Input::Bytes(core::mem::take(&mut typed)));
                    }
                    // Ctrl plus a letter is a shortcut. The bytes of Ctrl-C,
                    // Backspace, Tab and Enter stay keys.
                    if ctrl {
                        inputs.push(Input::Ctrl(b));
                    } else if let Some(key) = decoder.feed(b) {
                        inputs.push(Input::Key(key));
                    }
                }
                if !typed.is_empty() {
                    inputs.push(Input::Bytes(typed));
                }
                inputs.extend(after.map(|c| c.1));
            }
        }
        if let Some(m) = mice.filter(|_| fds[1].revents != 0) {
            let mut buf = [0u8; 256];
            let n = sys::read(m, &mut buf).unwrap_or(0);
            let (mut dx, mut dy) = (0i32, 0i32);
            for p in buf[..n].as_chunks::<4>().0 {
                dx += p[1] as i32 - if p[0] & 0x10 != 0 { 256 } else { 0 };
                dy += p[2] as i32 - if p[0] & 0x20 != 0 { 256 } else { 0 };
                let wheel = p[3] as i8 as i32;
                if wheel != 0 {
                    inputs.push(Input::Wheel(wheel));
                }
                let left = p[0] & 1;
                let right = p[0] & 2 != 0 && buttons & 2 == 0;
                let right_up = p[0] & 2 == 0 && buttons & 2 != 0;
                if left != buttons & 1 || dx != 0 || dy != 0 {
                    // Button changes happen where the pointer is now.
                    // 1:1 so the pointer follows a VNC viewer's cursor.
                    px = (px + dx).clamp(0, w - 1);
                    py = (py - dy).clamp(0, h - 1);
                    (dx, dy) = (0, 0);
                    inputs.push(Input::Move(px, py));
                }
                if left != buttons & 1 {
                    inputs.push(if left != 0 {
                        Input::Press(px, py)
                    } else {
                        Input::Release(px, py)
                    });
                }
                if p[0] & 4 != 0 && buttons & 4 == 0 {
                    inputs.push(Input::MiddlePress(px, py));
                }
                if right {
                    inputs.push(Input::RightPress(px, py));
                } else if right_up {
                    inputs.push(Input::Release(px, py));
                }
                buttons = p[0] & 7;
            }
        }
        // Shell output (and end of file when a shell exits).
        let mut ended = Vec::new();
        for (i, s) in shells.iter().enumerate() {
            if fds[2 + i].revents == 0 {
                continue;
            }
            let mut buf = [0u8; 4096];
            match sys::read(s.output, &mut buf) {
                Ok(0) => ended.push(s.window),
                Ok(n) => desktop.terminal_output(s.window, &buf[..n]),
                Err(e) if e == sys::EAGAIN => {}
                Err(_) => ended.push(s.window),
            }
        }
        for input in inputs {
            if matches!(input, Input::Move(..)) {
                moved = Some(since);
            }
            desktop.handle(input, loader);
        }
        // Frames the pages finished; their answers go out with the actions.
        pages.turn(&mut desktop);
        for action in desktop.take_actions() {
            match action {
                Action::Page(..) | Action::ClosePage(_) => pages.act(&mut desktop, action),
                Action::SpawnShell(id) => match spawn_shell(id) {
                    Ok(s) => {
                        crate::err(&format!(
                            "iron-desktop: terminal {id}: /bin/sh (pid {}, {})\n",
                            s.pid,
                            if s.pty { "pty" } else { "tuberías" }
                        ));
                        shells.push(s);
                    }
                    Err(e) => {
                        desktop.terminal_exited(id, &format!("no se pudo abrir la shell: {e}"))
                    }
                },
                Action::Write(id, bytes) => {
                    if let Some(s) = shells.iter_mut().find(|s| s.window == id) {
                        if s.pty {
                            send(&mut desktop, s, &bytes);
                        } else {
                            // Pipes have no line discipline: echo and map here.
                            if bytes.contains(&CTRL_C) {
                                let _ = sys::kill(s.pid, SIGINT);
                            }
                            let line: Vec<u8> = bytes
                                .iter()
                                .map(|&b| if b == b'\r' { b'\n' } else { b })
                                .collect();
                            desktop.terminal_output(id, &line);
                            send(&mut desktop, s, &line);
                        }
                    }
                }
                Action::Interrupt(id) => {
                    if let Some(s) = shells.iter_mut().find(|s| s.window == id) {
                        // On a PTY the line discipline signals the
                        // foreground job, which may not be the shell.
                        if s.pty {
                            send(&mut desktop, s, &[CTRL_C]);
                        } else {
                            let _ = sys::kill(s.pid, SIGINT);
                        }
                    }
                }
                Action::Hangup(id) => ended.push(id),
                Action::Exit => running = false,
                Action::Reboot | Action::PowerOff => {
                    let command = if action == Action::Reboot {
                        RESTART
                    } else {
                        POWER_OFF
                    };
                    sync();
                    let code = reboot(REBOOT_MAGIC, command);
                    if code == -EPERM {
                        desktop.notify("Solo el administrador puede reiniciar o apagar");
                    } else {
                        desktop.notify(&format!("No se pudo reiniciar o apagar ({code})"));
                    }
                }
                Action::Files(id, Request::List(path)) => {
                    // A newer listing replaces the one still running.
                    listings.retain(|l| {
                        if l.window == id {
                            close_fd(l.fd);
                        }
                        l.window != id
                    });
                    let flags = sys::O_RDONLY | sys::O_DIRECTORY;
                    match sys::openat(sys::AT_FDCWD, &path, flags, 0) {
                        Ok(fd) => listings.push(Listing {
                            window: id,
                            path,
                            fd,
                        }),
                        Err(_) => {
                            desktop.files_chunk(id, &path, None, true);
                        }
                    }
                }
                Action::Files(id, request) => {
                    let result = change_files(&request);
                    desktop.files_done(id, result.err().as_deref());
                }
                Action::SaveConfig(text) => {
                    if let Err(e) = save_config(&text) {
                        desktop.notify(&format!("No se guardó la configuración: {e}"));
                    }
                }
            }
        }
        // What a full PTY left unsent; a hung-up shell takes no more.
        for s in &mut shells {
            if !ended.contains(&s.window) {
                flush(&mut desktop, s);
            }
        }
        // Finished or closed shells: close their pipes and reap them.
        for id in ended {
            if let Some(i) = shells.iter().position(|s| s.window == id) {
                let mut s = shells.remove(i);
                s.close();
                let _ = sys::kill(s.pid, SIGHUP);
                let status = match sys::waitpid(s.pid, sys::WNOHANG) {
                    Ok((pid, status)) if pid as isize == s.pid => Some(status),
                    _ => {
                        zombies.push(s.pid);
                        None
                    }
                };
                let message = match status {
                    Some(st) if st & 0x7f == 0 => {
                        format!("la shell ha terminado (código {})", (st >> 8) & 0xff)
                    }
                    _ => String::from("la shell ha terminado"),
                };
                crate::err(&format!("iron-desktop: terminal {id}: {message}\n"));
                desktop.terminal_exited(id, &message);
            }
        }
        zombies.retain(
            |&pid| !matches!(sys::waitpid(pid, sys::WNOHANG), Ok((p, _)) if p as isize == pid),
        );
        listings.retain(|l| {
            let more = list_step(l, &mut desktop);
            if !more {
                close_fd(l.fd);
            }
            more
        });
        desktop.set_clock(&clock());
        // At most once a second; `ppoll` wakes at least that often.
        let second = sys::clock_gettime(CLOCK_MONOTONIC).map(|t| t.sec).ok();
        if second != sampled && desktop.wants_meters() {
            sampled = second;
            let (cpu, memory) = sample(loader, &mut ticks);
            desktop.set_stats(cpu, memory);
        }
        for s in &mut shells {
            if let Some(size) = desktop.terminal_size(s.window) {
                set_size(s, size);
            }
        }
    }
    pages.end();
    for mut s in shells {
        s.close();
        let _ = sys::kill(s.pid, SIGHUP);
        let _ = sys::waitpid(s.pid, 0);
    }
    Ok(0)
}
