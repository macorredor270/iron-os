//! Graphical browser on IRON OS (B7): the shared `gui` engine drawn on the
//! kernel framebuffer `/dev/fb0`, the pointer from `/dev/input/mice` and
//! the keyboard from the console. Only changed rows are written each frame.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use iron_browser_core::browser::KeyDecoder;
use iron_browser_core::gui::{Event, Gui};
use iron_browser_core::layout::Rect;
use iron_browser_core::paint::Canvas;
use iron_browser_core::tabs::Shortcut;
use iron_desktop::keys::{Chords, SUPER};
use iron_rt::sys;

#[cfg(target_arch = "x86_64")]
const PWRITE64: usize = 18;
#[cfg(target_arch = "x86")]
const PWRITE64: usize = 181;
#[cfg(target_arch = "aarch64")]
const PWRITE64: usize = 68;

const FBIOGET_VSCREENINFO: usize = 0x4600;
const FBIOGET_FSCREENINFO: usize = 0x4602;
const FBIOPAN_DISPLAY: usize = 0x4606;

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

/// RGB bytes to the device's BGRx.
fn to_xrgb(src: &[u8], out: &mut [u8]) {
    #[allow(unused_mut)]
    let mut done = 0;
    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    if core::arch::x86_64::__cpuid(1).ecx & (1 << 9) != 0 {
        // SAFETY: the processor has SSSE3, just checked.
        done = unsafe { to_xrgb_ssse3(src, out) };
    }
    let rest = src[done * 3..].as_chunks::<3>().0;
    for (px, d) in rest.iter().zip(out[done * 4..].as_chunks_mut::<4>().0) {
        *d = [px[2], px[1], px[0], 0];
    }
}

/// Four pixels at a time; returns how many were converted.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[target_feature(enable = "ssse3")]
fn to_xrgb_ssse3(src: &[u8], out: &mut [u8]) -> usize {
    use core::arch::x86_64::{_mm_loadu_si128, _mm_setr_epi8, _mm_shuffle_epi8, _mm_storeu_si128};
    let order = _mm_setr_epi8(2, 1, 0, -1, 5, 4, 3, -1, 8, 7, 6, -1, 11, 10, 9, -1);
    let mut n = 0;
    while (n + 4) * 4 <= out.len() && n * 3 + 16 <= src.len() {
        // SAFETY: 16 bytes are left in both, checked above; unaligned accesses.
        unsafe {
            let px = _mm_loadu_si128(src.as_ptr().add(n * 3).cast());
            _mm_storeu_si128(
                out.as_mut_ptr().add(n * 4).cast(),
                _mm_shuffle_epi8(px, order),
            );
        }
        n += 4;
    }
    n
}

pub(crate) struct Screen {
    fd: usize,
    pub width: usize,
    pub height: usize,
    /// Bytes per row of the device.
    pitch: usize,
    /// RGB rows last copied by [`Screen::put`] (browser window only).
    shown: Vec<u8>,
    /// Reused buffer for the pixels of one write.
    bytes: Vec<u8>,
    /// The device keeps two pictures and shows one: [`Screen::present`] draws
    /// on the other and swaps them, so a half-drawn frame is never seen.
    double: bool,
    /// First row of the picture being drawn (0 unless `double`).
    base: usize,
    /// What the last frame changed, which the other picture still lacks.
    behind: Vec<Rect>,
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
            bytes: Vec::new(),
            double: word(&var, 12) >= height * 2,
            base: 0,
            behind: Vec::new(),
        })
    }

    /// Writes the rows that differ from what is on screen.
    fn show(&mut self, gui: &mut Gui, canvas: &mut Canvas) {
        gui.frame_into(canvas);
        self.put(canvas);
    }

    /// Copies the rows of `canvas` (screen-sized) that differ from what is
    /// on screen.
    fn put(&mut self, canvas: &Canvas) {
        let (w, h) = (self.width.min(canvas.width), self.height.min(canvas.height));
        let first = self.shown.len() != w * h * 3;
        if first {
            self.shown = vec![0; w * h * 3];
        }
        let mut start = None;
        for y in 0..=h {
            let changed = y < h && {
                let src = &canvas.pixels[y * canvas.width * 3..][..w * 3];
                let old = &mut self.shown[y * w * 3..][..w * 3];
                let changed = first || old != src;
                if changed {
                    old.copy_from_slice(src);
                }
                changed
            };
            match start {
                None if changed => start = Some(y),
                Some(y0) if !changed => {
                    self.put_rect(canvas, 0, y0, w, y - y0);
                    start = None;
                }
                _ => {}
            }
        }
    }

    /// Shows a frame: `canvas` with what changed in it since the last one.
    pub fn present(&mut self, canvas: &Canvas, damage: Vec<Rect>) {
        if damage.is_empty() {
            return;
        }
        if self.double {
            self.base = self.height - self.base; // the hidden picture
        }
        let behind = core::mem::take(&mut self.behind);
        let covered = |r: &Rect| {
            damage.iter().any(|d| {
                d.x <= r.x && d.y <= r.y && r.x + r.w <= d.x + d.w && r.y + r.h <= d.y + d.h
            })
        };
        for r in behind.iter().filter(|r| !covered(r)).chain(&damage) {
            self.put_rect(
                canvas,
                r.x as usize,
                r.y as usize,
                r.w as usize,
                r.h as usize,
            );
        }
        if self.double {
            let mut var = [0u8; 160];
            var[20..24].copy_from_slice(&(self.base as u32).to_le_bytes());
            if sys::ioctl(self.fd, FBIOPAN_DISPLAY, var.as_mut_ptr() as usize).is_err() {
                // Back to one picture, whole.
                self.double = false;
                self.base = 0;
                self.put_rect(canvas, 0, 0, self.width, self.height);
            } else {
                self.behind = damage;
            }
        }
    }

    /// Writes the rectangle (`x`, `y`, `w`, `h`) of `canvas` to the screen.
    fn put_rect(&mut self, canvas: &Canvas, x: usize, y: usize, w: usize, h: usize) {
        let x1 = (x + w).min(self.width).min(canvas.width);
        let y1 = (y + h).min(self.height).min(canvas.height);
        if x >= x1 || y >= y1 {
            return;
        }
        // Whole rows go out in one piece; parts of them, one by one.
        let whole = self.pitch == self.width * 4 && canvas.width == self.width;
        let (x, x1) = if whole && (x1 - x) * 2 > self.width {
            (0, self.width)
        } else {
            (x, x1)
        };
        // Rows that fill the pitch are contiguous on the device: send them
        // in bands that fit the processor's cache. Others take one write each.
        let band = if (x1 - x) * 4 == self.pitch { 32 } else { 1 };
        let mut row = y;
        while row < y1 {
            let end = (row + band).min(y1);
            self.bytes.resize((end - row) * (x1 - x) * 4, 0);
            for (r, out) in (row..end).zip(self.bytes.chunks_exact_mut((x1 - x) * 4)) {
                let src = &canvas.pixels[(r * canvas.width + x) * 3..(r * canvas.width + x1) * 3];
                to_xrgb(src, out);
            }
            pwrite(
                self.fd,
                &self.bytes,
                ((self.base + row) * self.pitch + x * 4) as u64,
            );
            row = end;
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
    gui.releases = true;
    let (mut px, mut py) = (w / 2, h / 2);
    gui.handle(Event::Move(px, py), loader);
    // One canvas for the whole session: the glyph cache stays warm.
    let mut canvas = gui.frame();
    screen.put(&canvas);
    let mut decoder = KeyDecoder::new();
    let mut chords = Chords::default();
    let mut buttons = 0u8;
    loop {
        // Timers and sockets of the page, as in the text browser.
        let tick = gui.tick(loader);
        let busy = tick.redrawn;
        if busy {
            screen.show(&mut gui, &mut canvas);
        }
        let mut fds = Vec::from([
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
        ]);
        fds.extend(loader.socket_fds().map(|(fd, write)| sys::PollFd {
            fd: fd as i32,
            events: if write { sys::POLLOUT } else { sys::POLLIN },
            revents: 0,
        }));
        let wait = match (loader.rest_limit(busy), tick.next) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if sys::ppoll(&mut fds, wait).is_err() {
            continue;
        }
        let mut events = Vec::new();
        if fds[0].revents != 0 {
            let mut buf = [0u8; 32];
            match sys::read(0, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut plain = Vec::new();
                    for &b in &buf[..n] {
                        // With the screen open the console reports Alt
                        // chords apart: here they just type the character.
                        if let Some((mods, c)) = chords.feed(b, &mut plain)
                            && mods & SUPER == 0
                        {
                            // The decoder reads two ESC as the Escape key.
                            if c == '\x1b' {
                                plain.push(0x1b);
                            }
                            plain.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                        }
                        for &b in &plain {
                            // Control characters are Ctrl chords here.
                            let chord = match b {
                                0x04 => Some('d'),
                                0x06 => Some('f'),
                                0x0c => Some('l'),
                                0x12 => Some('r'),
                                0x14 => Some('t'),
                                0x17 => Some('w'),
                                _ => None,
                            };
                            if let Some(c) = chord.and_then(|c| Shortcut::with_ctrl(c, false)) {
                                events.push(Event::Shortcut(c));
                            } else if let Some(key) = decoder.feed(b) {
                                events.push(Event::Key(key));
                            }
                        }
                        plain.clear();
                    }
                }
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
                    events.push(Event::Wheel(wheel));
                }
                // Left, right and middle, in that order.
                let pressed = p[0] & 7 & !buttons;
                let released = buttons & !p[0] & 1 != 0;
                buttons = p[0] & 7;
                if pressed != 0 {
                    px = (px + dx * 2).clamp(0, w - 1);
                    py = (py - dy * 2).clamp(0, h - 1);
                    (dx, dy) = (0, 0);
                    events.push(match pressed {
                        p if p & 1 != 0 => Event::Click(px, py),
                        p if p & 2 != 0 => Event::Context(px, py),
                        _ => Event::Middle(px, py),
                    });
                }
                if released {
                    events.push(Event::Release);
                }
            }
            if dx != 0 || dy != 0 {
                px = (px + dx * 2).clamp(0, w - 1);
                py = (py - dy * 2).clamp(0, h - 1);
                events.push(Event::Move(px, py));
            }
        }
        // A wake-up for the page alone draws nothing here.
        let input = !events.is_empty();
        for ev in events {
            if !gui.handle(ev, loader) {
                return Ok(0);
            }
        }
        if input {
            screen.show(&mut gui, &mut canvas);
        }
    }
    Ok(0)
}
