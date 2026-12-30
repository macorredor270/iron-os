//! Browser pages in processes of their own (`iron_desktop::remote`), so that
//! the desktop never waits for one: the desktop's end, and the process
//! itself (`iron-browser --page FILE`).
//!
//! Requests go down one pipe and replies up another; the pixels go through a
//! file in `/tmp` (the RAM filesystem). The kernel has no shared memory yet,
//! and 16 KiB pipes would take some seventy process switches per frame.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_desktop::remote::{self, Inbox, Reply, Request};
use iron_desktop::terminal::Outbox;
use iron_desktop::{Action, Desktop};
use iron_rt::sys;

use crate::VfsLoader;
use crate::desktop::now_ms;

const SIGKILL: usize = 9;
const SEEK_SET: usize = 0;
const F_DUPFD_CLOEXEC: usize = 1030;
/// A closed page gets this long to run its unload handlers.
const LEAVE_MS: u64 = 2000;
/// Most bytes read from one page in a turn of the desktop loop.
const TURN: usize = 1 << 16;

fn close_fd(fd: usize) {
    let _ = sys::close(fd);
}

fn read_at(fd: usize, at: usize, out: &mut [u8]) -> bool {
    let mut done = 0;
    if sys::lseek(fd, at as isize, SEEK_SET).is_err() {
        return false;
    }
    while done < out.len() {
        match sys::read(fd, &mut out[done..]) {
            Ok(n) if n > 0 => done += n,
            _ => return false,
        }
    }
    true
}

/// One page process, as the desktop sees it.
struct Child {
    window: u32,
    pid: isize,
    /// Requests, non-blocking.
    down: usize,
    /// Replies, non-blocking.
    up: usize,
    /// The shared buffer and where it lives.
    pixels: usize,
    path: String,
    inbox: Inbox,
    pending: Outbox,
}

impl Child {
    fn close(&self) {
        for fd in [self.down, self.up, self.pixels] {
            close_fd(fd);
        }
        let _ = sys::unlinkat(sys::AT_FDCWD, &self.path, false);
    }

    fn flush(&mut self) {
        let down = self.down;
        // A dead page shows up as the end of its replies.
        let _ = self.pending.flush(sys::EAGAIN, |b| sys::write(down, b));
    }
}

fn spawn(window: u32) -> Result<Child, String> {
    let err = |what: &str, e: i64| format!("{what}: {}", sys::strerror(e));
    let path = format!("/tmp/.iron-page-{}-{window}", sys::getpid());
    let _ = sys::unlinkat(sys::AT_FDCWD, &path, false);
    let flags = sys::O_RDONLY | sys::O_CREAT | sys::O_EXCL | sys::O_CLOEXEC;
    let pixels = sys::openat(sys::AT_FDCWD, &path, flags, 0o600).map_err(|e| err(&path, e))?;
    let drop_file = |what: &str, e: i64| {
        close_fd(pixels);
        let _ = sys::unlinkat(sys::AT_FDCWD, &path, false);
        err(what, e)
    };
    let (down_r, down_w) = sys::pipe2(sys::O_CLOEXEC).map_err(|e| drop_file("pipe", e))?;
    let (up_r, up_w) = match sys::pipe2(sys::O_CLOEXEC) {
        Ok(p) => p,
        Err(e) => {
            close_fd(down_r);
            close_fd(down_w);
            return Err(drop_file("pipe", e));
        }
    };
    let args = ["iron-browser", "--page", path.as_str()];
    // vfork, as for the shells: the child only makes system calls until exec.
    let pid = sys::vfork();
    if pid == 0 {
        // A session of its own, and the pipes as standard streams (dup2
        // clears close-on-exec); the console keeps the error stream.
        let _ = sys::setsid();
        if sys::dup2(down_r, 0).is_ok() && sys::dup2(up_w, 1).is_ok() {
            sys::execve("/bin/iron-browser", &args, &["HOME=/root"]);
        }
        sys::exit_group(127);
    }
    close_fd(down_r);
    close_fd(up_w);
    if pid < 0 {
        close_fd(down_w);
        close_fd(up_r);
        return Err(drop_file("vfork", -pid as i64));
    }
    for fd in [down_w, up_r] {
        let flags = sys::fcntl(fd, sys::F_GETFL, 0).unwrap_or(0);
        let _ = sys::fcntl(fd, sys::F_SETFL, flags | sys::O_NONBLOCK);
    }
    Ok(Child {
        window,
        pid,
        down: down_w,
        up: up_r,
        pixels,
        path,
        inbox: Inbox::default(),
        pending: Outbox::default(),
    })
}

/// The page processes of the desktop.
#[derive(Default)]
pub struct Pages {
    children: Vec<Child>,
    /// Closed ones still to be reaped, and when to stop waiting for them.
    leaving: Vec<(isize, u64)>,
}

impl Pages {
    /// What to wake up for, one entry per page (more when input waits).
    pub fn poll_fds(&self, fds: &mut Vec<sys::PollFd>) {
        let entry = |fd: usize, events| sys::PollFd {
            fd: fd as i32,
            events,
            revents: 0,
        };
        for c in &self.children {
            fds.push(entry(c.up, sys::POLLIN));
            if !c.pending.is_empty() {
                fds.push(entry(c.down, sys::POLLOUT));
            }
        }
    }

    /// A closed page has yet to exit.
    pub fn waiting(&self) -> bool {
        !self.leaving.is_empty()
    }

    /// Carries out [`Action::Page`] and [`Action::ClosePage`].
    pub fn act(&mut self, desktop: &mut Desktop, action: Action) {
        match action {
            Action::Page(window, request) => {
                if matches!(request, Request::Open { .. }) {
                    match spawn(window) {
                        Ok(child) => {
                            crate::err(&format!(
                                "iron-desktop: ventana {window}: página (pid {})\n",
                                child.pid
                            ));
                            self.children.push(child);
                        }
                        Err(e) => {
                            desktop.page_ended(window, &format!("No se pudo abrir la página: {e}"));
                        }
                    }
                }
                if let Some(c) = self.children.iter_mut().find(|c| c.window == window) {
                    // A page that does not read for this long loses input.
                    let _ = c.pending.push(&request.encode());
                    c.flush();
                }
            }
            Action::ClosePage(window) => self.drop_child(window, now_ms() + LEAVE_MS),
            _ => {}
        }
    }

    fn drop_child(&mut self, window: u32, deadline: u64) {
        if let Some(i) = self.children.iter().position(|c| c.window == window) {
            let child = self.children.remove(i);
            child.close();
            self.leaving.push((child.pid, deadline));
        }
    }

    /// Takes what the pages sent, sends what waits and reaps the gone ones.
    /// Never blocks.
    pub fn turn(&mut self, desktop: &mut Desktop) {
        let mut over = Vec::new();
        for c in &mut self.children {
            c.flush();
            let mut buf = [0u8; 4096];
            let mut taken = 0;
            let mut alive = true;
            while alive && taken < TURN {
                match sys::read(c.up, &mut buf) {
                    Ok(n) if n > 0 => {
                        c.inbox.push(&buf[..n]);
                        taken += n;
                    }
                    Err(e) if e == sys::EAGAIN => break,
                    _ => alive = false,
                }
            }
            let mut closed = false;
            loop {
                match c.inbox.take().map(|m| m.map(|m| Reply::decode(&m))) {
                    Ok(Some(Some(Reply::Update(update)))) => {
                        let pixels = c.pixels;
                        desktop.page_update(c.window, &update, &mut |at, out| {
                            read_at(pixels, at, out)
                        });
                    }
                    Ok(Some(Some(Reply::Closed))) => closed = true,
                    Ok(None) => break,
                    // Nonsense: not a page any more.
                    Ok(Some(None)) | Err(_) => {
                        alive = false;
                        break;
                    }
                }
            }
            if closed {
                desktop.page_closed(c.window);
            } else if !alive {
                crate::err(&format!(
                    "iron-desktop: ventana {}: la página se ha detenido\n",
                    c.window
                ));
                desktop.page_ended(c.window, "La página se ha detenido. Cierra la ventana.");
                over.push(c.window);
            }
        }
        for window in over {
            self.drop_child(window, 0);
        }
        let now = now_ms();
        self.leaving.retain(|&(pid, deadline)| {
            if matches!(sys::waitpid(pid, sys::WNOHANG), Ok((p, _)) if p as isize == pid) {
                return false;
            }
            if now >= deadline {
                let _ = sys::kill(pid, SIGKILL);
            }
            true
        });
    }

    /// Ends every page.
    pub fn end(self) {
        for child in &self.children {
            child.close();
            let _ = sys::kill(child.pid, SIGKILL);
        }
        for pid in self
            .children
            .iter()
            .map(|c| c.pid)
            .chain(self.leaving.iter().map(|l| l.0))
        {
            let _ = sys::kill(pid, SIGKILL);
            let _ = sys::waitpid(pid, 0);
        }
    }
}

/// `iron-browser --page FILE`: one browser window of the desktop. Requests
/// arrive on standard input, replies leave on standard output.
pub fn serve(loader: &mut VfsLoader, path: &str) -> Result<i32, String> {
    let err = |what: &str, e: i64| format!("{what}: {}", sys::strerror(e));
    let pixels = sys::openat(sys::AT_FDCWD, path, sys::O_WRONLY | sys::O_CLOEXEC, 0)
        .map_err(|e| err(path, e))?;
    // The protocol moves off descriptor 1, so that nothing printed gets mixed
    // into it.
    let up = sys::fcntl(1, F_DUPFD_CLOEXEC, 3).map_err(|e| err("fcntl", e))?;
    sys::dup2(2, 1).map_err(|e| err("dup2", e))?;
    // The pointer and the windows go before what a page computes.
    let _ = sys::nice(5);
    let mut inbox = Inbox::default();
    let mut page: Option<remote::Page> = None;
    let mut wait = None;
    let mut buf = [0u8; 4096];
    loop {
        let mut fds = Vec::new();
        fds.push(sys::PollFd {
            fd: 0,
            events: sys::POLLIN,
            revents: 0,
        });
        fds.extend(loader.socket_fds().map(|(fd, write)| sys::PollFd {
            fd: fd as i32,
            events: if write { sys::POLLOUT } else { sys::POLLIN },
            revents: 0,
        }));
        let _ = sys::ppoll(&mut fds, wait);
        if fds[0].revents != 0 {
            match sys::read(0, &mut buf) {
                Ok(n) if n > 0 => inbox.push(&buf[..n]),
                // The window was closed.
                _ => break,
            }
        }
        let mut open = true;
        while let Some(message) = inbox.take().map_err(|_| String::from("mensaje roto"))? {
            let request = Request::decode(&message).ok_or("mensaje roto")?;
            match (&mut page, request) {
                (
                    None,
                    Request::Open {
                        width,
                        height,
                        light,
                        address,
                    },
                ) => {
                    let new = remote::Page::new(width, height, light, &address, loader);
                    page = Some(new);
                }
                (Some(p), request) => open &= p.request(request, loader),
                (None, _) => return Err("la primera orden no abre la página".into()),
            }
        }
        let Some(p) = &mut page else {
            continue;
        };
        if !open {
            let _ = sys::write_all(up, &Reply::Closed.encode());
            break;
        }
        let tick = p.tick(loader);
        wait = tick.next;
        if let Some(limit) = loader.rest_limit(tick.redrawn) {
            wait = Some(wait.map_or(limit, |w| w.min(limit)));
        }
        if let Some(update) = p.update() {
            let shared = p.pixels();
            let width = update.width as usize;
            for r in &update.rects {
                for range in remote::rows(width, *r) {
                    sys::lseek(pixels, range.start as isize, SEEK_SET)
                        .map_err(|e| err("lseek", e))?;
                    sys::write_all(pixels, &shared[range]).map_err(|e| err("write", e))?;
                }
            }
            sys::write_all(up, &Reply::Update(update).encode()).map_err(|e| err("write", e))?;
        }
    }
    if let Some(page) = page {
        page.leave(loader);
    }
    Ok(0)
}
