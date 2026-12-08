//! Graphical browser on IRON OS (B7): the shared `gui` engine drawn on the
//! kernel framebuffer `/dev/fb0`, the pointer from `/dev/input/mice` and
//! the keyboard from the console. Only changed rows are written each frame.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use iron_browser_core::browser::KeyDecoder;
use iron_browser_core::gui::{Event, Gui};
use iron_browser_core::paint::Canvas;
use iron_rt::sys;

#[cfg(target_arch = "x86_64")]
const PWRITE64: usize = 18;
#[cfg(target_arch = "x86")]
const PWRITE64: usize = 181;
#[cfg(target_arch = "aarch64")]
const PWRITE64: usize = 68;

const FBIOGET_VSCREENINFO: usize = 0x4600;
const FBIOGET_FSCREENINFO: usize = 0x4602;

fn pwrite(fd: usize, data: &[u8], offset: u64) -> bool {
    let mut done = 0;
    while done < data.len() {
        let at = offset + done as u64;
        let rest = &data[done..];
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        #[cfg(target_arch = "x86")]
        let r = unsafe {
            sys::syscall6(
                PWRITE64,
                fd,
                rest.as_ptr() as usize,
                rest.len(),
                at as usize,
                (at >> 32) as usize,
                0,
            )
        };
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        #[cfg(not(target_arch = "x86"))]
        let r = unsafe {
            sys::syscall4(
                PWRITE64,
                fd,
                rest.as_ptr() as usize,
                rest.len(),
                at as usize,
            )
        };
        if r <= 0 {
            return false;
        }
        done += r as usize;
    }
    true
}

pub(crate) struct Screen {
    fd: usize,
    pub width: usize,
    pub height: usize,
    /// Bytes per row of the device.
    pitch: usize,
    shown: Vec<u32>,
    next: Vec<u32>,
}

impl Screen {
    pub fn open() -> Result<Screen, String> {
        let fd = sys::openat(sys::AT_FDCWD, "/dev/fb0", sys::O_RDWR, 0).map_err(|e| {
            format!(
                "no hay pantalla gráfica (/dev/fb0: {}). En QEMU x86 usa la tarjeta estándar (-vga std) y una ventana o VNC",
                sys::strerror(e)
            )
        })?;
        let mut var = [0u8; 160];
        let mut fix = [0u8; 80];
        if sys::ioctl(fd, FBIOGET_VSCREENINFO, var.as_mut_ptr() as usize).is_err()
            || sys::ioctl(fd, FBIOGET_FSCREENINFO, fix.as_mut_ptr() as usize).is_err()
        {
            let _ = sys::close(fd);
            return Err(String::from("/dev/fb0 no informa de su geometría"));
        }
        let word =
            |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        let (width, height, bpp) = (word(&var, 0), word(&var, 4), word(&var, 24));
        let pitch = word(
            &fix,
            if cfg!(target_pointer_width = "64") {
                48
            } else {
                44
            },
        );
        if bpp != 32 || width == 0 || height == 0 || pitch < width * 4 {
            let _ = sys::close(fd);
            return Err(format!(
                "formato de /dev/fb0 no soportado ({width}x{height}, {bpp} bpp)"
            ));
        }
        Ok(Screen {
            fd,
            width,
            height,
            pitch,
            shown: Vec::new(),
            next: vec![0; width * height],
        })
    }

    /// Writes the rows that differ from what is on screen.
    fn show(&mut self, gui: &mut Gui) {
        let frame = gui.frame();
        self.put(&frame, 0, self.height);
    }

    /// Copies rows `y0..y1` of `canvas` (screen-sized) where they differ
    /// from what is on screen.
    pub fn put(&mut self, canvas: &Canvas, y0: usize, y1: usize) {
        let first = self.shown.is_empty();
        if first {
            self.shown = vec![0; self.width * self.height];
        }
        let (y0, y1) = if first {
            (0, self.height)
        } else {
            (y0.min(self.height), y1.min(self.height))
        };
        let w = self.width.min(canvas.width);
        // Convert the rows and find which changed.
        let mut changed = vec![false; y1.saturating_sub(y0)];
        for y in y0..y1.min(canvas.height) {
            let src = &canvas.pixels[y * canvas.width * 3..(y * canvas.width + w) * 3];
            let dst = &mut self.next[y * self.width..y * self.width + w];
            for (d, px) in dst.iter_mut().zip(src.chunks_exact(3)) {
                *d = (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
            }
            changed[y - y0] = first
                || self.shown[y * self.width..(y + 1) * self.width]
                    != self.next[y * self.width..(y + 1) * self.width];
        }
        let mut y = y0;
        while y < y1 {
            if !changed[y - y0] {
                y += 1;
                continue;
            }
            let start = y;
            while y < y1 && changed[y - y0] {
                y += 1;
            }
            let mut bytes = Vec::with_capacity((y - start) * self.pitch);
            for r in start..y {
                for px in &self.next[r * self.width..(r + 1) * self.width] {
                    bytes.extend_from_slice(&px.to_le_bytes());
                }
                bytes.resize((r + 1 - start) * self.pitch, 0);
            }
            pwrite(self.fd, &bytes, (start * self.pitch) as u64);
            self.shown[start * self.width..y * self.width]
                .copy_from_slice(&self.next[start * self.width..y * self.width]);
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = sys::close(self.fd); // the kernel returns to the text console
    }
}

/// Runs the graphical browser; returns the exit status.
pub fn run(start: &str, loader: &mut crate::VfsLoader) -> Result<i32, String> {
    let mut screen = Screen::open()?;
    let mice = sys::openat(
        sys::AT_FDCWD,
        "/dev/input/mice",
        sys::O_RDONLY | sys::O_NONBLOCK,
        0,
    )
    .ok();
    let (w, h) = (screen.width as i32, screen.height as i32);
    let mut gui = Gui::new(w, h, start, loader);
    gui.draw_pointer = true;
    let (mut px, mut py) = (w / 2, h / 2);
    gui.handle(Event::Move(px, py), loader);
    screen.show(&mut gui);
    let mut decoder = KeyDecoder::new();
    let mut buttons = 0u8;
    loop {
        let mut fds = [
            sys::PollFd {
                fd: 0,
                events: sys::POLLIN,
                revents: 0,
            },
            sys::PollFd {
                fd: mice.map_or(-1, |m| m as i32),
                events: sys::POLLIN,
                revents: 0,
            },
        ];
        if sys::ppoll(&mut fds, None).is_err() {
            continue;
        }
        let mut events = Vec::new();
        if fds[0].revents != 0 {
            let mut buf = [0u8; 32];
            match sys::read(0, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for &b in &buf[..n] {
                        if let Some(key) = decoder.feed(b) {
                            events.push(Event::Key(key));
                        }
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
                    events.push(Event::Wheel(wheel));
                }
                let pressed = p[0] & 1 != 0 && buttons & 1 == 0;
                buttons = p[0] & 7;
                if pressed {
                    px = (px + dx * 2).clamp(0, w - 1);
                    py = (py - dy * 2).clamp(0, h - 1);
                    (dx, dy) = (0, 0);
                    events.push(Event::Click(px, py));
                }
            }
            if dx != 0 || dy != 0 {
                px = (px + dx * 2).clamp(0, w - 1);
                py = (py - dy * 2).clamp(0, h - 1);
                events.push(Event::Move(px, py));
            }
        }
        for ev in events {
            if !gui.handle(ev, loader) {
                return Ok(0);
            }
        }
        screen.show(&mut gui);
    }
    Ok(0)
}
