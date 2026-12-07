//! `/bin/iron-desktop`: the IRON OS graphical desktop (`iron-desktop` crate)
//! on the kernel framebuffer `/dev/fb0`, with the pointer from
//! `/dev/input/mice` and the keyboard from the console.
//!
//! Terminal windows run `/bin/sh` connected through pipes (IRON OS has no
//! pseudo-terminals yet): the shell's standard input is a pipe the desktop
//! writes each typed line to, and its output and errors come back through
//! another pipe.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::KeyDecoder;
use iron_desktop::{Action, Desktop, Input};
use iron_rt::sys;

use crate::VfsLoader;
use crate::window::Screen;

const SIGINT: usize = 2;
const SIGHUP: usize = 1;
const CLOCK_REALTIME: usize = 0;

/// The shell of one terminal window.
struct Shell {
    window: u32,
    pid: isize,
    /// Write end of the shell's standard input (closed on hang-up).
    input: Option<usize>,
    /// Read end of the shell's output (non-blocking).
    output: usize,
}

fn close_fd(fd: usize) {
    let _ = sys::close(fd);
}

/// Starts `/bin/sh` with pipes for its input and output.
fn spawn_shell(window: u32) -> Result<Shell, String> {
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
    let pid = match sys::fork() {
        Ok(pid) => pid,
        Err(e) => {
            for fd in [in_r, in_w, out_r, out_w] {
                close_fd(fd);
            }
            return Err(err("fork", e));
        }
    };
    if pid == 0 {
        // Child: pipes as standard streams (dup2 clears close-on-exec), a
        // session of its own, then the shell.
        let ok = sys::dup2(in_r, 0).is_ok()
            && sys::dup2(out_w, 1).is_ok()
            && sys::dup2(out_w, 2).is_ok();
        if ok {
            let _ = sys::setsid();
            sys::execve(
                "/bin/sh",
                &["sh"],
                &["PATH=/bin", "HOME=/root", "TERM=dumb", "IRON_DESKTOP=1"],
            );
        }
        let _ = sys::write_all(2, b"iron-desktop: no se puede ejecutar /bin/sh\n");
        sys::exit_group(127);
    }
    close_fd(in_r);
    close_fd(out_w);
    let flags = sys::fcntl(out_r, sys::F_GETFL, 0).unwrap_or(0);
    let _ = sys::fcntl(out_r, sys::F_SETFL, flags | sys::O_NONBLOCK);
    Ok(Shell {
        window,
        pid,
        input: Some(in_w),
        output: out_r,
    })
}

/// "HH:MM UTC" from the kernel wall clock (empty without an RTC).
fn clock() -> String {
    match sys::clock_gettime(CLOCK_REALTIME) {
        Ok(t) => {
            let day = (t.sec as i64).rem_euclid(86_400);
            format!("{:02}:{:02} UTC", day / 3600, day % 3600 / 60)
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
        sys::O_RDONLY | sys::O_NONBLOCK,
        0,
    )
    .ok();
    let (w, h) = (screen.width as i32, screen.height as i32);
    let mut desktop = Desktop::new(w, h);
    desktop.set_clock(&clock());
    let mut shells: Vec<Shell> = Vec::new();
    // Hung-up shells still to be reaped.
    let mut zombies: Vec<isize> = Vec::new();
    let mut decoder = KeyDecoder::new();
    let (mut px, mut py) = (w / 2, h / 2);
    let mut buttons = 0u8;
    let mut running = true;
    while running {
        let (frame, damage) = desktop.frame();
        if let Some((y0, y1)) = damage {
            screen.put(frame, y0, y1);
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
        let _ = sys::ppoll(&mut fds, Some(1000));
        let mut inputs = Vec::new();
        if fds[0].revents != 0 {
            let mut buf = [0u8; 64];
            if let Ok(n) = sys::read(0, &mut buf) {
                for &b in &buf[..n] {
                    if let Some(key) = decoder.feed(b) {
                        inputs.push(Input::Key(key));
                    }
                }
            }
        }
        if let Some(m) = mice.filter(|_| fds[1].revents != 0) {
            let mut buf = [0u8; 256];
            let n = sys::read(m, &mut buf).unwrap_or(0);
            let (mut dx, mut dy) = (0i32, 0i32);
            for p in buf[..n].chunks_exact(4) {
                dx += p[1] as i32 - if p[0] & 0x10 != 0 { 256 } else { 0 };
                dy += p[2] as i32 - if p[0] & 0x20 != 0 { 256 } else { 0 };
                let wheel = p[3] as i8 as i32;
                if wheel != 0 {
                    inputs.push(Input::Wheel(wheel));
                }
                let left = p[0] & 1;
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
            desktop.handle(input, loader);
        }
        for action in desktop.take_actions() {
            match action {
                Action::SpawnShell(id) => match spawn_shell(id) {
                    Ok(s) => {
                        crate::err(&format!(
                            "iron-desktop: terminal {id}: /bin/sh (pid {})\n",
                            s.pid
                        ));
                        shells.push(s);
                    }
                    Err(e) => {
                        desktop.terminal_exited(id, &format!("no se pudo abrir la shell: {e}"))
                    }
                },
                Action::Write(id, bytes) => {
                    if let Some(fd) = shells.iter().find(|s| s.window == id).and_then(|s| s.input) {
                        let _ = sys::write_all(fd, &bytes);
                    }
                }
                Action::Interrupt(id) => {
                    if let Some(s) = shells.iter().find(|s| s.window == id) {
                        let _ = sys::kill(s.pid, SIGINT);
                    }
                }
                Action::Hangup(id) => ended.push(id),
                Action::Exit => running = false,
            }
        }
        // Finished or closed shells: close their pipes and reap them.
        for id in ended {
            if let Some(i) = shells.iter().position(|s| s.window == id) {
                let s = shells.remove(i);
                if let Some(fd) = s.input {
                    close_fd(fd);
                }
                close_fd(s.output);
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
        desktop.set_clock(&clock());
    }
    for s in shells {
        if let Some(fd) = s.input {
            close_fd(fd);
        }
        close_fd(s.output);
        let _ = sys::kill(s.pid, SIGHUP);
        let _ = sys::waitpid(s.pid, 0);
    }
    Ok(0)
}
