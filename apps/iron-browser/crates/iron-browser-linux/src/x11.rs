//! A minimal X11 client written for IRON Browser (core protocol only, no
//! Xlib/XCB): connection (local socket or TCP, as `ssh -X` provides) with
//! MIT-MAGIC-COOKIE-1 authorization from `.Xauthority`, one window, WM_NAME,
//! WM_DELETE_WINDOW, PutImage of 24-bit ZPixmap frames, keyboard mapping,
//! and pointer/keyboard/expose/configure events.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;

pub trait Stream: Read + Write + std::os::fd::AsRawFd {
    fn set_nonblocking(&self, on: bool) -> std::io::Result<()>;
}

impl Stream for UnixStream {
    fn set_nonblocking(&self, on: bool) -> std::io::Result<()> {
        UnixStream::set_nonblocking(self, on)
    }
}

impl Stream for TcpStream {
    fn set_nonblocking(&self, on: bool) -> std::io::Result<()> {
        TcpStream::set_nonblocking(self, on)
    }
}

/// How the server stores a pixel: channel shifts and byte order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    pub red: u32,
    pub green: u32,
    pub blue: u32,
    /// Most significant byte first (image-byte-order MSBFirst).
    pub msb: bool,
}

impl PixelFormat {
    /// Appends the server pixel for `rgb` (0xRRGGBB).
    pub fn push(&self, rgb: u32, out: &mut Vec<u8>) {
        let px = ((rgb >> 16) & 0xff) << self.red
            | ((rgb >> 8) & 0xff) << self.green
            | (rgb & 0xff) << self.blue;
        if self.msb {
            out.extend_from_slice(&px.to_be_bytes());
        } else {
            out.extend_from_slice(&px.to_le_bytes());
        }
    }
}

/// The channel masks of visual `id` in a screen's allowed-depths list
/// (`b[i..]`, `count` depths), as shifts of 8-bit channels.
fn visual_shifts(b: &[u8], mut i: usize, count: usize, id: u32) -> Option<(u32, u32, u32)> {
    for _ in 0..count {
        let visuals = u16le(b, i + 2) as usize;
        let mut v = i + 8;
        for _ in 0..visuals {
            if u32le(b, v) == id {
                let shift = |m: u32| (m != 0).then(|| m.trailing_zeros());
                return Some((
                    shift(u32le(b, v + 8))?,
                    shift(u32le(b, v + 12))?,
                    shift(u32le(b, v + 16))?,
                ));
            }
            v += 24;
        }
        i = v;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XEvent {
    /// keysym and modifier state.
    Key(u32, u16),
    Button(u8, i32, i32),
    Release(u8),
    Motion(i32, i32),
    Expose,
    Configure(i32, i32),
    Close,
}

pub struct Display {
    io: Box<dyn Stream>,
    id_base: u32,
    id_mask: u32,
    next_id: u32,
    root: u32,
    visual: u32,
    depth: u8,
    pub format: PixelFormat,
    max_request: usize,
    min_keycode: u8,
    keysyms_per: usize,
    keymap: Vec<u32>,
    wm_delete: u32,
    pub window: u32,
    gc: u32,
    /// Events read while waiting for a reply.
    queued: Vec<[u8; 32]>,
    /// Bytes read ahead by `pending`.
    input: Vec<u8>,
}

fn pad4(n: usize) -> usize {
    (4 - n % 4) % 4
}

/// (host, display number) from `$DISPLAY` (":0", "localhost:10.0", "unix:1").
pub fn parse_display(d: &str) -> Option<(String, u32)> {
    let (host, rest) = d.rsplit_once(':')?;
    let number = rest.split('.').next()?.parse().ok()?;
    Some((host.to_string(), number))
}

/// MIT-MAGIC-COOKIE-1 for display `number` from an Xauthority file.
pub fn find_cookie(data: &[u8], number: u32) -> Option<Vec<u8>> {
    let mut i = 0;
    let field = |i: &mut usize| -> Option<Vec<u8>> {
        let len = u16::from_be_bytes([*data.get(*i)?, *data.get(*i + 1)?]) as usize;
        let v = data.get(*i + 2..*i + 2 + len)?.to_vec();
        *i += 2 + len;
        Some(v)
    };
    let mut fallback = None;
    while i + 2 <= data.len() {
        i += 2; // family
        let _address = field(&mut i)?;
        let disp = field(&mut i)?;
        let name = field(&mut i)?;
        let value = field(&mut i)?;
        if name == b"MIT-MAGIC-COOKIE-1" {
            if disp == number.to_string().as_bytes() {
                return Some(value);
            }
            if disp.is_empty() {
                fallback = Some(value);
            }
        }
    }
    fallback
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

struct Req(Vec<u8>);

impl Req {
    fn new(opcode: u8, data: u8) -> Req {
        Req(vec![opcode, data, 0, 0])
    }
    fn u8(mut self, v: u8) -> Req {
        self.0.push(v);
        self
    }
    fn u16(mut self, v: u16) -> Req {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(mut self, v: u32) -> Req {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(mut self, v: &[u8]) -> Req {
        self.0.extend_from_slice(v);
        let pad = pad4(self.0.len());
        self.0.extend(std::iter::repeat_n(0, pad));
        self
    }
    fn finish(mut self) -> Vec<u8> {
        let words = (self.0.len() / 4) as u16;
        self.0[2..4].copy_from_slice(&words.to_le_bytes());
        self.0
    }
}

impl Display {
    pub fn open() -> Result<Display, String> {
        let name = std::env::var("DISPLAY").map_err(|_| {
            String::from(
                "no hay $DISPLAY: usa `ssh -X` o ejecuta dentro de un escritorio X11/XWayland",
            )
        })?;
        let (host, number) =
            parse_display(&name).ok_or_else(|| format!("$DISPLAY no válido: {name}"))?;
        let io: Box<dyn Stream> = if host.is_empty() || host == "unix" {
            let path = format!("/tmp/.X11-unix/X{number}");
            Box::new(UnixStream::connect(&path).map_err(|e| format!("{path}: {e}"))?)
        } else {
            let addr = format!("{host}:{}", 6000 + number);
            let s = TcpStream::connect(&addr).map_err(|e| format!("{addr}: {e}"))?;
            s.set_nodelay(true).ok();
            Box::new(s)
        };
        let auth = std::env::var_os("XAUTHORITY")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".Xauthority"))
            })
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|d| find_cookie(&d, number));
        Display::handshake(io, auth)
    }

    fn handshake(mut io: Box<dyn Stream>, cookie: Option<Vec<u8>>) -> Result<Display, String> {
        let (name, data): (&[u8], Vec<u8>) = match &cookie {
            Some(c) => (b"MIT-MAGIC-COOKIE-1", c.clone()),
            None => (b"", Vec::new()),
        };
        let mut setup = vec![b'l', 0];
        setup.extend_from_slice(&11u16.to_le_bytes());
        setup.extend_from_slice(&0u16.to_le_bytes());
        setup.extend_from_slice(&(name.len() as u16).to_le_bytes());
        setup.extend_from_slice(&(data.len() as u16).to_le_bytes());
        setup.extend_from_slice(&[0, 0]);
        setup.extend_from_slice(name);
        setup.extend(std::iter::repeat_n(0, pad4(name.len())));
        setup.extend_from_slice(&data);
        setup.extend(std::iter::repeat_n(0, pad4(data.len())));
        io.write_all(&setup).map_err(|e| e.to_string())?;
        let mut head = [0u8; 8];
        io.read_exact(&mut head).map_err(|e| e.to_string())?;
        let extra = u16le(&head, 6) as usize * 4;
        let mut body = vec![0u8; extra];
        io.read_exact(&mut body).map_err(|e| e.to_string())?;
        if head[0] != 1 {
            let reason =
                String::from_utf8_lossy(&body[..(head[1] as usize).min(body.len())]).into_owned();
            return Err(format!("el servidor X rechazó la conexión: {reason}"));
        }
        let b = &body;
        let id_base = u32le(b, 4);
        let id_mask = u32le(b, 8);
        let vendor_len = u16le(b, 16) as usize;
        let max_request = u16le(b, 18) as usize * 4;
        let screens = b[20];
        let formats = b[21] as usize;
        let msb = b[22] == 1;
        let min_keycode = b[26];
        let mut i = 32 + vendor_len + pad4(vendor_len);
        let mut bpp = [0u8; 2]; // bits per pixel of depths 24 and 32
        for _ in 0..formats {
            match b[i] {
                24 => bpp[0] = b[i + 1],
                32 => bpp[1] = b[i + 1],
                _ => {}
            }
            i += 8;
        }
        if screens == 0 {
            return Err(String::from("el servidor X no tiene pantallas"));
        }
        let root = u32le(b, i);
        let visual = u32le(b, i + 32);
        let depth = b[i + 38];
        let bits = match depth {
            24 => bpp[0],
            32 => bpp[1],
            _ => 0,
        };
        if bits != 32 {
            return Err(format!(
                "pantalla X de {depth} bits no soportada (se necesitan 24 o 32 bits en 32 bpp)"
            ));
        }
        let (red, green, blue) = visual_shifts(b, i + 40, b[i + 39] as usize, visual)
            .ok_or_else(|| String::from("el visual de la pantalla X no es TrueColor"))?;
        let format = PixelFormat {
            red,
            green,
            blue,
            msb,
        };
        let mut d = Display {
            io,
            id_base,
            id_mask,
            next_id: 1,
            root,
            visual,
            depth,
            format,
            max_request: max_request.max(4096),
            min_keycode,
            keysyms_per: 0,
            keymap: Vec::new(),
            wm_delete: 0,
            window: 0,
            gc: 0,
            queued: Vec::new(),
            input: Vec::new(),
        };
        let max_keycode = b[27];
        d.load_keymap(min_keycode, max_keycode)?;
        Ok(d)
    }

    fn id(&mut self) -> u32 {
        let id = self.id_base | (self.next_id & self.id_mask);
        self.next_id += 1;
        id
    }

    fn send(&mut self, req: Vec<u8>) -> Result<(), String> {
        self.io.write_all(&req).map_err(|e| format!("X11: {e}"))
    }

    /// Fills `buf`, first from the bytes read ahead.
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let n = self.input.len().min(buf.len());
        buf[..n].copy_from_slice(&self.input[..n]);
        self.input.drain(..n);
        self.io
            .read_exact(&mut buf[n..])
            .map_err(|e| format!("X11: {e}"))
    }

    /// Reads one 32-byte packet plus any reply extension.
    fn packet(&mut self) -> Result<(Vec<u8>, bool), String> {
        let mut p = [0u8; 32];
        self.read_exact(&mut p)?;
        if p[0] == 1 {
            let extra = u32le(&p, 4) as usize * 4;
            let mut v = p.to_vec();
            v.resize(32 + extra, 0);
            self.read_exact(&mut v[32..])?;
            return Ok((v, true));
        }
        if p[0] == 0 {
            return Err(format!(
                "X11: error {} en la petición {} (valor {:#x})",
                p[1],
                p[10],
                u32le(&p, 4)
            ));
        }
        Ok((p.to_vec(), false))
    }

    fn reply(&mut self) -> Result<Vec<u8>, String> {
        loop {
            let (p, is_reply) = self.packet()?;
            if is_reply {
                return Ok(p);
            }
            self.queued.push(p[..32].try_into().unwrap());
        }
    }

    fn intern(&mut self, name: &str) -> Result<u32, String> {
        let req = Req::new(16, 0)
            .u16(name.len() as u16)
            .u16(0)
            .bytes(name.as_bytes())
            .finish();
        self.send(req)?;
        Ok(u32le(&self.reply()?, 8))
    }

    fn load_keymap(&mut self, min: u8, max: u8) -> Result<(), String> {
        let count = max - min + 1;
        let req = Req::new(101, 0).u8(min).u8(count).u16(0).finish();
        self.send(req)?;
        let r = self.reply()?;
        self.keysyms_per = r[1] as usize;
        self.keymap = r[32..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32le(c, 0))
            .collect();
        Ok(())
    }

    /// Keysym for `keycode` with modifier `state` (Shift / Lock / AltGr).
    pub fn keysym(&self, keycode: u8, state: u16) -> u32 {
        let per = self.keysyms_per.max(1);
        let base = (keycode.saturating_sub(self.min_keycode)) as usize * per;
        let get = |i: usize| {
            if i < per {
                self.keymap.get(base + i).copied().unwrap_or(0)
            } else {
                0
            }
        };
        let shift = state & 1 != 0;
        let lock = state & 2 != 0;
        // Mode_switch / AltGr is usually Mod5 (0x80) and selects group 2.
        let group = if state & 0x80 != 0 && per >= 4 { 2 } else { 0 };
        let (lower, upper) = (get(group), get(group + 1));
        let upper = if upper == 0 { lower } else { upper };
        let letter = (0x61..=0x7a).contains(&lower) || (0xe0..=0xfe).contains(&lower);
        if shift ^ (lock && letter) {
            upper
        } else {
            lower
        }
    }

    pub fn create_window(&mut self, title: &str, w: u16, h: u16) -> Result<(), String> {
        self.window = self.id();
        // Event mask: KeyPress | ButtonPress | PointerMotion | Exposure | StructureNotify.
        let mask = 0x1 | 0x4 | 0x8 | 0x40 | 0x8000 | 0x20000;
        let req = Req::new(1, self.depth)
            .u32(self.window)
            .u32(self.root)
            .u16(0)
            .u16(0)
            .u16(w)
            .u16(h)
            .u16(0)
            .u16(1) // InputOutput
            .u32(self.visual)
            .u32(0x2 | 0x800) // back pixel, event mask
            .u32(0)
            .u32(mask)
            .finish();
        self.send(req)?;
        let wm_name = Req::new(18, 0)
            .u32(self.window)
            .u32(39) // WM_NAME
            .u32(31) // STRING
            .u8(8)
            .u8(0)
            .u16(0)
            .u32(title.len() as u32)
            .bytes(title.as_bytes())
            .finish();
        self.send(wm_name)?;
        let utf8 = self.intern("UTF8_STRING")?;
        let net_name = self.intern("_NET_WM_NAME")?;
        let req = Req::new(18, 0)
            .u32(self.window)
            .u32(net_name)
            .u32(utf8)
            .u8(8)
            .u8(0)
            .u16(0)
            .u32(title.len() as u32)
            .bytes(title.as_bytes())
            .finish();
        self.send(req)?;
        let protocols = self.intern("WM_PROTOCOLS")?;
        self.wm_delete = self.intern("WM_DELETE_WINDOW")?;
        let req = Req::new(18, 0)
            .u32(self.window)
            .u32(protocols)
            .u32(4) // ATOM
            .u8(32)
            .u8(0)
            .u16(0)
            .u32(1)
            .u32(self.wm_delete)
            .finish();
        self.send(req)?;
        self.gc = self.id();
        let req = Req::new(55, 0)
            .u32(self.gc)
            .u32(self.window)
            .u32(0)
            .finish();
        self.send(req)?;
        self.send(Req::new(8, 0).u32(self.window).finish())?; // MapWindow
        Ok(())
    }

    /// Draws rows `y0..y1` of `pixels` (0xRRGGBB, `w` per row) at the same
    /// place in the window, split into requests that fit the server's
    /// maximum request length.
    pub fn put_rows(
        &mut self,
        pixels: &[u32],
        w: usize,
        y0: usize,
        y1: usize,
    ) -> Result<(), String> {
        let row_bytes = w * 4;
        let rows_per = ((self.max_request - 24) / row_bytes.max(1)).max(1);
        let mut y = y0;
        while y < y1 {
            let n = rows_per.min(y1 - y);
            let mut req = Req::new(72, 2) // ZPixmap
                .u32(self.window)
                .u32(self.gc)
                .u16(w as u16)
                .u16(n as u16)
                .u16(0)
                .u16(y as u16)
                .u8(0)
                .u8(self.depth)
                .u16(0);
            req.0.reserve(n * row_bytes);
            for &px in &pixels[y * w..(y + n) * w] {
                self.format.push(px, &mut req.0);
            }
            self.send(req.finish())?;
            y += n;
        }
        self.io.flush().map_err(|e| e.to_string())
    }

    /// The server connection, to poll for events.
    pub fn fd(&self) -> std::os::fd::RawFd {
        self.io.as_raw_fd()
    }

    /// True when an event can be read without waiting.
    pub fn pending(&mut self) -> bool {
        if !self.queued.is_empty() || !self.input.is_empty() {
            return true;
        }
        let mut buf = [0u8; 4096];
        if self.io.set_nonblocking(true).is_err() {
            return false;
        }
        let n = self.io.read(&mut buf).unwrap_or(0);
        let _ = self.io.set_nonblocking(false);
        self.input.extend_from_slice(&buf[..n]);
        n > 0
    }

    fn decode(&self, p: &[u8; 32]) -> Option<XEvent> {
        let i16le = |i: usize| i16::from_le_bytes([p[i], p[i + 1]]) as i32;
        match p[0] & 0x7f {
            2 => Some(XEvent::Key(self.keysym(p[1], u16le(p, 28)), u16le(p, 28))),
            4 => Some(XEvent::Button(p[1], i16le(24), i16le(26))),
            5 => Some(XEvent::Release(p[1])),
            6 => Some(XEvent::Motion(i16le(24), i16le(26))),
            12 if u16le(p, 16) == 0 => Some(XEvent::Expose),
            22 => Some(XEvent::Configure(u16le(p, 20) as i32, u16le(p, 22) as i32)),
            33 if u32le(p, 8) == self.wm_delete => Some(XEvent::Close),
            _ => None,
        }
    }

    /// Blocks until the next event this client handles.
    pub fn next_event(&mut self) -> Result<XEvent, String> {
        loop {
            let p = if self.queued.is_empty() {
                let (p, _) = self.packet()?;
                p[..32].try_into().unwrap()
            } else {
                self.queued.remove(0)
            };
            if let Some(e) = self.decode(&p) {
                return Ok(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_and_cookies() {
        assert_eq!(parse_display(":0"), Some((String::new(), 0)));
        assert_eq!(
            parse_display("localhost:10.0"),
            Some((String::from("localhost"), 10))
        );
        assert_eq!(parse_display("bad"), None);
        let mut auth = Vec::new();
        for (disp, cookie) in [("0", [1u8; 16]), ("10", [2u8; 16])] {
            auth.extend_from_slice(&256u16.to_be_bytes());
            for f in [
                b"host".as_slice(),
                disp.as_bytes(),
                b"MIT-MAGIC-COOKIE-1",
                &cookie,
            ] {
                auth.extend_from_slice(&(f.len() as u16).to_be_bytes());
                auth.extend_from_slice(f);
            }
        }
        assert_eq!(find_cookie(&auth, 10), Some(vec![2u8; 16]));
        assert_eq!(find_cookie(&auth, 3), None);
    }

    #[test]
    fn pixel_formats_follow_the_server() {
        let mut out = Vec::new();
        let rgb = PixelFormat {
            red: 16,
            green: 8,
            blue: 0,
            msb: false,
        };
        rgb.push(0x112233, &mut out);
        assert_eq!(out, [0x33, 0x22, 0x11, 0]);
        out.clear();
        let bgr_msb = PixelFormat {
            red: 0,
            green: 8,
            blue: 16,
            msb: true,
        };
        bgr_msb.push(0x112233, &mut out);
        assert_eq!(out, [0, 0x33, 0x22, 0x11]);
        // One depth (24) with two visuals; the second one is ours.
        let mut b = vec![24, 0, 2, 0, 0, 0, 0, 0];
        for (id, masks) in [
            (0x21u32, [0xffu32, 0xff00, 0xff_0000]),
            (0x22, [0xff_0000, 0xff00, 0xff]),
        ] {
            b.extend_from_slice(&id.to_le_bytes());
            b.extend_from_slice(&[4, 8, 0, 1]);
            for m in masks {
                b.extend_from_slice(&m.to_le_bytes());
            }
            b.extend_from_slice(&[0; 4]);
        }
        assert_eq!(visual_shifts(&b, 0, 1, 0x22), Some((16, 8, 0)));
        assert_eq!(visual_shifts(&b, 0, 1, 0x21), Some((0, 8, 16)));
        assert_eq!(visual_shifts(&b, 0, 1, 0x99), None);
    }

    #[test]
    fn requests_are_padded_and_sized() {
        let r = Req::new(16, 0).u16(3).u16(0).bytes(b"abc").finish();
        assert_eq!(r.len(), 12);
        assert_eq!(u16le(&r, 2), 3);
    }
}
