//! Graphics for user programs (B7): one linear 32-bit XRGB framebuffer as
//! `/dev/fb0` and a pointer device as `/dev/input/mice`.
//!
//! `/dev/fb0`: `ioctl(FBIOGET_VSCREENINFO)` / `ioctl(FBIOGET_FSCREENINFO)`
//! fill the Linux structures (geometry, 32 bpp, line length) and `pwrite`
//! copies pixels at a byte offset. The display switches to graphics when the
//! first descriptor is opened and back to the text console when the last
//! one is closed.
//!
//! `/dev/input/mice`: 4-byte ImPS/2 packets (buttons and sign bits, dx, dy
//! with y up, wheel). Unlike Linux, which starts in 3-byte PS/2 mode until a
//! program sends the IntelliMouse sequence, IRON always reports the wheel.

extern crate alloc;

use crate::sync::SpinLock;
use alloc::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    /// Bytes per row.
    pub pitch: u32,
}

/// Boot option for the screen size (`-fw_cfg name=…,string=WxH`, or `auto`
/// for the mode the display's EDID prefers).
pub const RESOLUTION_OPTION: &str = "opt/iron/resolution";
const DEFAULT_MODE: (u32, u32) = (1024, 768);

/// Bytes of a `width`×`height` picture, or `None` for a size not accepted.
pub fn mode_bytes(width: u32, height: u32) -> Option<u64> {
    // The Bochs adapter rounds widths down to a multiple of 8.
    ((640..=4096).contains(&width) && (480..=2160).contains(&height) && width.is_multiple_of(8))
        .then(|| u64::from(width) * 4 * u64::from(height))
}

/// `1920x1080`.
pub fn parse_mode(text: &[u8]) -> Option<(u32, u32)> {
    let text = core::str::from_utf8(text).ok()?.trim();
    let (width, height) = text.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// Size of the first detailed timing of an EDID block (the preferred mode).
pub fn edid_preferred(edid: &[u8]) -> Option<(u32, u32)> {
    let block = edid.get(..128)?;
    if block[..8] != [0, 255, 255, 255, 255, 255, 255, 0]
        || block.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) != 0
    {
        return None;
    }
    let d = &block[54..72];
    if d[0] == 0 && d[1] == 0 {
        return None; // a display descriptor, not a timing
    }
    let width = u32::from(d[2]) | (u32::from(d[4] & 0xf0) << 4);
    let height = u32::from(d[5]) | (u32::from(d[7] & 0xf0) << 4);
    Some((width, height))
}

/// The mode to set: what the boot option asks for when it is sane and `fits`
/// in video memory, else 1024x768 (and `log` says why).
pub fn choose_mode(
    option: &[u8],
    edid: Option<(u32, u32)>,
    fits: impl Fn(u32, u32) -> bool,
    log: fn(&str),
) -> (u32, u32) {
    if option.is_empty() {
        return DEFAULT_MODE;
    }
    let auto = option.trim_ascii() == b"auto";
    let wanted = if auto { edid } else { parse_mode(option) };
    match wanted {
        Some((w, h)) if mode_bytes(w, h).is_some() && fits(w, h) => (w, h),
        _ => {
            log(if auto {
                "[INFO] No usable preferred mode from the display: using 1024x768\n"
            } else {
                "[FAIL] opt/iron/resolution is not a mode this display can show: using 1024x768\n"
            });
            DEFAULT_MODE
        }
    }
}

/// Hooks of the architecture's display adapter.
#[derive(Clone, Copy)]
pub struct Adapter {
    /// Kernel virtual address of the pixels.
    pub base: usize,
    pub info: Info,
    /// Switches between the graphics mode (true) and the text console.
    pub set_graphics: fn(bool),
    /// Shows the picture that starts at a row of the mapped memory, whole and
    /// at once. `None` when there is room for one picture only.
    pub show_row: Option<fn(u32)>,
}

impl Adapter {
    /// Pictures that fit in the mapped memory.
    fn pictures(&self) -> u32 {
        if self.show_row.is_some() { 2 } else { 1 }
    }
}

struct State {
    adapter: Option<Adapter>,
    users: usize,
}

static FB: SpinLock<State> = SpinLock::new(State {
    adapter: None,
    users: 0,
});

static SWAP_RED_BLUE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// For RGBx adapters: `/dev/fb0` stays XRGB8888 and `write` converts.
pub fn set_red_blue_swapped() {
    SWAP_RED_BLUE.store(true, core::sync::atomic::Ordering::Relaxed);
}

pub fn register(adapter: Adapter) {
    FB.lock().adapter = Some(adapter);
}

pub fn info() -> Option<Info> {
    FB.lock().adapter.map(|a| a.info)
}

/// `FBIOPAN_DISPLAY`: shows the picture that starts at `row`.
pub fn pan(row: u32) -> bool {
    let st = FB.lock();
    match st.adapter {
        Some(a) if st.users > 0 && row <= (a.pictures() - 1) * a.info.height => {
            if let Some(show) = a.show_row {
                show(row);
            }
            true
        }
        _ => false,
    }
}

/// Rows of video memory, for `yres_virtual`.
fn virtual_rows(i: Info) -> u32 {
    i.height * FB.lock().adapter.map_or(1, |a| a.pictures())
}

/// A descriptor of `/dev/fb0` was opened.
pub fn acquire() -> bool {
    let mut st = FB.lock();
    let Some(adapter) = st.adapter else {
        return false;
    };
    st.users += 1;
    if st.users == 1 {
        (adapter.set_graphics)(true);
        crate::pc::CHORDS.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    true
}

/// The last reference to an opened `/dev/fb0` went away.
pub fn release() {
    let mut st = FB.lock();
    st.users = st.users.saturating_sub(1);
    if st.users == 0
        && let Some(adapter) = st.adapter
    {
        (adapter.set_graphics)(false);
        crate::pc::CHORDS.store(false, core::sync::atomic::Ordering::Relaxed);
    }
}

/// The pixels at byte `offset`, up to `length` bytes, to be written without a
/// copy in between. `None` when they need converting or are out of range.
pub fn direct(offset: u64, length: usize) -> Option<&'static mut [u8]> {
    let st = FB.lock();
    let a = st.adapter?;
    let size = a.info.pitch as u64 * a.info.height as u64 * u64::from(a.pictures());
    if offset >= size || SWAP_RED_BLUE.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let n = (length as u64).min(size - offset) as usize;
    // SAFETY: device memory mapped for good, in range; programs that write the
    // same pixels at once only mix colours.
    Some(unsafe { core::slice::from_raw_parts_mut((a.base + offset as usize) as *mut u8, n) })
}

/// Copies `data` to the framebuffer at byte `offset`; returns the count.
pub fn write(offset: u64, data: &[u8]) -> usize {
    let st = FB.lock();
    let Some(a) = st.adapter else { return 0 };
    let size = a.info.pitch as u64 * a.info.height as u64 * u64::from(a.pictures());
    if offset >= size {
        return 0;
    }
    let n = (data.len() as u64).min(size - offset) as usize;
    if SWAP_RED_BLUE.load(core::sync::atomic::Ordering::Relaxed) {
        for (i, &byte) in data[..n].iter().enumerate() {
            let at = offset as usize + i;
            // Bytes 0 and 2 of each pixel trade places.
            let at = at ^ (2 * (!at & 1));
            if at < size as usize {
                // SAFETY: inside the mapped framebuffer.
                unsafe { ((a.base + at) as *mut u8).write_volatile(byte) };
            }
        }
        return n;
    }
    // SAFETY: the adapter maps `size` bytes at `base`; the range is clipped.
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), (a.base + offset as usize) as *mut u8, n)
    };
    n
}

/// `struct fb_var_screeninfo` (160 bytes) for FBIOGET_VSCREENINFO.
pub fn var_screeninfo(i: Info) -> [u8; 160] {
    let mut v = [0u8; 160];
    let mut put = |at: usize, value: u32| v[at..at + 4].copy_from_slice(&value.to_le_bytes());
    put(0, i.width);
    put(4, i.height);
    put(8, i.width); // xres_virtual
    put(12, virtual_rows(i));
    put(24, 32); // bits_per_pixel
    // red, green, blue, transp bitfields: offset, length, msb_right.
    put(32, 16);
    put(36, 8);
    put(44, 8);
    put(48, 8);
    put(56, 0);
    put(60, 8);
    put(68, 24);
    put(72, 0);
    v
}

/// `struct fb_fix_screeninfo` (80 bytes on 64-bit, 68 on 32-bit) for
/// FBIOGET_FSCREENINFO: id, smem_len, type (packed pixels), visual
/// (truecolor) and line_length.
pub fn fix_screeninfo(i: Info, word: usize) -> alloc::vec::Vec<u8> {
    let mut v = alloc::vec![0u8; if word == 8 { 80 } else { 68 }];
    v[..8].copy_from_slice(b"IRON fb\0");
    let p = if word == 8 { 24 } else { 20 }; // after id[16] + smem_start
    let len = i.pitch * virtual_rows(i);
    v[p..p + 4].copy_from_slice(&len.to_le_bytes());
    // type = 0 (FB_TYPE_PACKED_PIXELS), visual = 2 (FB_VISUAL_TRUECOLOR).
    v[p + 12..p + 16].copy_from_slice(&2u32.to_le_bytes());
    v[p + 18..p + 20].copy_from_slice(&1u16.to_le_bytes()); // ypanstep
    v[p + 24..p + 28].copy_from_slice(&i.pitch.to_le_bytes()); // after the pan/wrap steps and padding
    v
}

// --- Pointer -------------------------------------------------------------------

static MICE: SpinLock<VecDeque<[u8; 4]>> = SpinLock::new(VecDeque::new());
static MICE_PRESENT: SpinLock<bool> = SpinLock::new(false);

pub fn mouse_channel() -> usize {
    &MICE as *const _ as usize
}

pub fn set_mouse_present() {
    *MICE_PRESENT.lock() = true;
}

pub fn mouse_present() -> bool {
    *MICE_PRESENT.lock()
}

/// Queues one movement (y grows upwards, like PS/2). Safe from interrupts.
pub fn mouse_event(buttons: u8, dx: i32, dy: i32, wheel: i32) {
    let (dx, dy) = (dx.clamp(-255, 255), dy.clamp(-255, 255));
    let mut b0 = 0x08 | (buttons & 7);
    if dx < 0 {
        b0 |= 0x10;
    }
    if dy < 0 {
        b0 |= 0x20;
    }
    let packet = [b0, dx as u8, dy as u8, wheel.clamp(-8, 7) as i8 as u8];
    {
        let mut q = MICE.lock();
        if q.len() >= 256 {
            q.pop_front();
        }
        q.push_back(packet);
    }
    crate::sched::wake(mouse_channel());
    crate::files::wake_poll();
}

pub fn mouse_readable() -> bool {
    !MICE.lock().is_empty()
}

/// Whole packets into `out`; 0 when none are queued.
pub fn mouse_read(out: &mut [u8]) -> usize {
    let mut q = MICE.lock();
    let mut n = 0;
    while n + 4 <= out.len() {
        let Some(p) = q.pop_front() else { break };
        out[n..n + 4].copy_from_slice(&p);
        n += 4;
    }
    n
}

/// Decoder for the 4-byte IntelliMouse packets of a PS/2 mouse.
pub struct Ps2Decoder {
    packet: [u8; 4],
    len: usize,
    pub size: usize,
}

impl Ps2Decoder {
    pub const fn new() -> Self {
        Ps2Decoder {
            packet: [0; 4],
            len: 0,
            size: 3,
        }
    }

    /// Feeds one byte; returns (buttons, dx, dy, wheel) for complete packets.
    pub fn feed(&mut self, byte: u8) -> Option<(u8, i32, i32, i32)> {
        if self.len == 0 && byte & 0x08 == 0 {
            return None; // resynchronize on the always-one bit
        }
        self.packet[self.len] = byte;
        self.len += 1;
        if self.len < self.size {
            return None;
        }
        self.len = 0;
        let p = self.packet;
        if p[0] & 0xc0 != 0 {
            return None; // overflow
        }
        let dx = p[1] as i32 - if p[0] & 0x10 != 0 { 256 } else { 0 };
        let dy = p[2] as i32 - if p[0] & 0x20 != 0 { 256 } else { 0 };
        let wheel = if self.size == 4 {
            (p[3] as i8 as i32).clamp(-8, 7)
        } else {
            0
        };
        Some((p[0] & 7, dx, dy, wheel))
    }
}

impl Default for Ps2Decoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_come_from_the_option_or_the_edid() {
        let any = |_, _| true;
        let quiet: fn(&str) = |_| {};
        assert_eq!(
            choose_mode(b"", Some((1920, 1080)), any, quiet),
            (1024, 768)
        );
        assert_eq!(choose_mode(b"1920x1200", None, any, quiet), (1920, 1200));
        for bad in [&b"1x1"[..], b"99999x99999", b"1366x768", b"big", b"1280x"] {
            assert_eq!(choose_mode(bad, None, any, quiet), (1024, 768));
        }
        let narrow = |w, _| w < 1280;
        assert_eq!(choose_mode(b"1920x1080", None, narrow, quiet), (1024, 768));
        let mut edid = [0u8; 128];
        edid[1..7].fill(255);
        edid[54] = 1;
        (edid[56], edid[58], edid[59], edid[61]) = (0x00, 0x50, 0x20, 0x30); // 1280x800
        edid[127] = 0u8.wrapping_sub(edid.iter().fold(0u8, |s, &b| s.wrapping_add(b)));
        assert_eq!(edid_preferred(&edid), Some((1280, 800)));
        let preferred = edid_preferred(&edid);
        assert_eq!(choose_mode(b"auto", preferred, any, quiet), (1280, 800));
        edid[127] = edid[127].wrapping_add(1);
        assert_eq!(edid_preferred(&edid), None);
    }

    #[test]
    fn ps2_packets_and_screeninfo() {
        let mut d = Ps2Decoder::new();
        d.size = 4;
        assert_eq!(d.feed(0x00), None); // not synchronized
        assert_eq!(d.feed(0x09), None);
        assert_eq!(d.feed(5), None);
        assert_eq!(d.feed(0xfe), None);
        // dy byte 0xfe without the sign bit is +254.
        assert_eq!(d.feed(0xff), Some((1, 5, 254, -1)));
        assert_eq!(d.feed(0x38), None);
        assert_eq!(d.feed(0xfb), None);
        assert_eq!(d.feed(0x02), None);
        assert_eq!(d.feed(0x00), Some((0, -5, -254, 0)));
        let v = var_screeninfo(Info {
            width: 1024,
            height: 768,
            pitch: 4096,
        });
        assert_eq!(u32::from_le_bytes(v[24..28].try_into().unwrap()), 32);
        let f = fix_screeninfo(
            Info {
                width: 1024,
                height: 768,
                pitch: 4096,
            },
            8,
        );
        assert_eq!(u32::from_le_bytes(f[48..52].try_into().unwrap()), 4096);
    }
}

/// PC hardware: the QEMU/Bochs display adapter (PCI 1234:1111, also the
/// default `-vga std`) and the PS/2 mouse on the 8042 auxiliary port.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub mod x86 {
    use super::{Info, Ps2Decoder};
    use crate::port::{inb, inw, outb, outw};
    use crate::sync::SpinLock;
    use core::sync::atomic::{AtomicU32, Ordering};

    /// True when QEMU's fw_cfg carries the file `name`, e.g. a boot option
    /// given with `-fw_cfg name=opt/…,string=1`.
    pub fn fw_cfg_has_file(name: &str) -> bool {
        fw_cfg_find(name).is_some()
    }

    /// Reads the fw_cfg file `name` into `out`; returns the bytes read.
    fn fw_cfg_read(name: &str, out: &mut [u8]) -> usize {
        let Some((select, size)) = fw_cfg_find(name) else {
            return 0;
        };
        let n = out.len().min(size as usize);
        // SAFETY: the fw_cfg selector and data ports found above.
        unsafe {
            outw(0x510, select);
            for b in out[..n].iter_mut() {
                *b = inb(0x511);
            }
        }
        n
    }

    /// Selector and size of the fw_cfg (I/O ports 0x510/0x511) file `name`.
    fn fw_cfg_find(name: &str) -> Option<(u16, u32)> {
        // SAFETY: fw_cfg selector and data ports; a missing device reads 0xff.
        unsafe {
            outw(0x510, 0);
            let mut signature = [0u8; 4];
            for b in signature.iter_mut() {
                *b = inb(0x511);
            }
            if &signature != b"QEMU" {
                return None;
            }
            outw(0x510, 0x19);
            let mut word = [0u8; 4];
            for b in word.iter_mut() {
                *b = inb(0x511);
            }
            let count = u32::from_be_bytes(word);
            for _ in 0..count.min(256) {
                let mut entry = [0u8; 64];
                for b in entry.iter_mut() {
                    *b = inb(0x511);
                }
                let end = entry[8..].iter().position(|&c| c == 0).unwrap_or(56);
                if &entry[8..8 + end] == name.as_bytes() {
                    let size = u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]]);
                    return Some((u16::from_be_bytes([entry[4], entry[5]]), size));
                }
            }
        }
        None
    }

    fn dispi_write(index: u16, value: u16) {
        // SAFETY: Bochs VBE DISPI index/data ports.
        unsafe {
            outw(0x1ce, index);
            outw(0x1cf, value);
        }
    }
    fn dispi_read(index: u16) -> u16 {
        // SAFETY: as above.
        unsafe {
            outw(0x1ce, index);
            inw(0x1cf)
        }
    }

    static WIDTH: AtomicU32 = AtomicU32::new(super::DEFAULT_MODE.0);
    static HEIGHT: AtomicU32 = AtomicU32::new(super::DEFAULT_MODE.1);
    /// Whether video memory holds two pictures.
    static DOUBLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

    /// The VGA text console (characters and the font in planes 0–2) lives in
    /// the first 256 KiB of video memory and must survive graphics mode, so
    /// the picture starts after these rows.
    fn skip_rows(width: u32) -> u32 {
        (256u32 << 10).div_ceil(width * 4)
    }

    /// Preferred mode in the EDID of the adapter's MMIO BAR.
    fn edid_mode(slot: u8, map: fn(u64, u64) -> Option<u64>) -> Option<(u32, u32)> {
        let bar = crate::virtio::pci::read32(0, slot, 0, 0x18);
        if bar & 1 != 0 || bar & !0xf == 0 {
            return None;
        }
        let at = map(u64::from(bar & !0xf), 0x1000)? as usize;
        let mut edid = [0u8; 128];
        for (i, b) in edid.iter_mut().enumerate() {
            // SAFETY: the first bytes of the mapped MMIO page.
            *b = unsafe { ((at + i) as *const u8).read_volatile() };
        }
        super::edid_preferred(&edid)
    }

    /// Finds the adapter and picks its mode: (framebuffer physical address,
    /// bytes needed, offset of the visible picture).
    pub fn bga_find(map: fn(u64, u64) -> Option<u64>, log: fn(&str)) -> Option<(u64, u64, u64)> {
        for slot in 0..32u8 {
            let id = crate::virtio::pci::read32(0, slot, 0, 0);
            if id == 0x1111_1234 {
                let bar = crate::virtio::pci::read32(0, slot, 0, 0x10) as u64 & !0xf;
                // DISPI interface id (0xB0C0..0xB0C5); 0xB0C2+ has 32 bpp.
                if !(0xb0c2..=0xb0cf).contains(&dispi_read(0)) {
                    return None;
                }
                // Video memory, in 64 KiB units.
                let vram = u64::from(dispi_read(0xa)) << 16;
                let fits = |w: u32, h: u32| {
                    u64::from(w) * 4 * u64::from(skip_rows(w) + h) <= vram.max(4 << 20)
                };
                let mut option = [0u8; 16];
                let n = fw_cfg_read(super::RESOLUTION_OPTION, &mut option);
                let edid = edid_mode(slot, map);
                let (width, height) = super::choose_mode(&option[..n], edid, fits, log);
                WIDTH.store(width, Ordering::Relaxed);
                HEIGHT.store(height, Ordering::Relaxed);
                let pitch = u64::from(width) * 4;
                let offset = u64::from(skip_rows(width)) * pitch;
                let double = offset + 2 * pitch * u64::from(height) <= vram;
                DOUBLE.store(double, Ordering::Relaxed);
                let pictures = if double { 2 } else { 1 };
                return Some((bar, offset + pictures * pitch * u64::from(height), offset));
            }
        }
        None
    }

    /// VGA registers of the text console, saved before graphics mode:
    /// enabling the Bochs interface reprograms them and disabling it does
    /// not put them back.
    struct VgaState {
        misc: u8,
        seq: [u8; 5],
        crtc: [u8; 25],
        gc: [u8; 9],
        ac: [u8; 21],
    }

    static SAVED: SpinLock<Option<VgaState>> = SpinLock::new(None);

    fn indexed_read(port: u16, index: u8) -> u8 {
        // SAFETY: VGA index/data register pairs.
        unsafe {
            outb(port, index);
            inb(port + 1)
        }
    }

    fn indexed_write(port: u16, index: u8, value: u8) {
        // SAFETY: as above.
        unsafe {
            outb(port, index);
            outb(port + 1, value);
        }
    }

    fn vga_save() -> VgaState {
        let mut st = VgaState {
            misc: 0,
            seq: [0; 5],
            crtc: [0; 25],
            gc: [0; 9],
            ac: [0; 21],
        };
        // SAFETY: VGA ports; 0x3DA resets the attribute flip-flop.
        unsafe {
            st.misc = inb(0x3cc);
            for (i, v) in st.seq.iter_mut().enumerate() {
                *v = indexed_read(0x3c4, i as u8);
            }
            for (i, v) in st.crtc.iter_mut().enumerate() {
                *v = indexed_read(0x3d4, i as u8);
            }
            for (i, v) in st.gc.iter_mut().enumerate() {
                *v = indexed_read(0x3ce, i as u8);
            }
            for (i, v) in st.ac.iter_mut().enumerate() {
                inb(0x3da);
                outb(0x3c0, i as u8);
                *v = inb(0x3c1);
            }
            inb(0x3da);
            outb(0x3c0, 0x20); // video on
        }
        st
    }

    fn vga_restore(st: &VgaState) {
        // SAFETY: VGA ports, same order as a mode set.
        unsafe {
            outb(0x3c2, st.misc);
            for (i, v) in st.seq.iter().enumerate() {
                indexed_write(0x3c4, i as u8, *v);
            }
            // Unlock CRTC registers 0-7 (bit 7 of register 0x11).
            indexed_write(0x3d4, 0x11, st.crtc[0x11] & 0x7f);
            for (i, v) in st.crtc.iter().enumerate() {
                indexed_write(0x3d4, i as u8, *v);
            }
            for (i, v) in st.gc.iter().enumerate() {
                indexed_write(0x3ce, i as u8, *v);
            }
            for (i, v) in st.ac.iter().enumerate() {
                inb(0x3da);
                outb(0x3c0, i as u8);
                outb(0x3c0, *v);
            }
            inb(0x3da);
            outb(0x3c0, 0x20);
        }
    }

    /// Graphics mode on (32 bpp, linear) or back to the VGA text console.
    pub fn bga_set_graphics(on: bool) {
        if on {
            let mut saved = SAVED.lock();
            if saved.is_none() {
                *saved = Some(vga_save());
            }
            let Info { width, height, .. } = info();
            let skip = skip_rows(width);
            dispi_write(4, 0);
            dispi_write(1, width as u16);
            dispi_write(2, height as u16);
            dispi_write(3, 32);
            dispi_write(6, width as u16); // virtual width
            dispi_write(7, (height * 2 + skip) as u16);
            dispi_write(4, 0x01 | 0x40); // enabled, linear framebuffer
            // Offsets after enabling (enabling resets them).
            dispi_write(8, 0);
            dispi_write(9, skip as u16);
        } else {
            dispi_write(4, 0);
            if let Some(st) = SAVED.lock().take() {
                vga_restore(&st);
            }
        }
    }

    /// The picture shown changes between two frames of the display.
    pub fn show_row() -> Option<fn(u32)> {
        fn show(row: u32) {
            let skip = skip_rows(WIDTH.load(Ordering::Relaxed));
            dispi_write(9, (skip + row) as u16);
        }
        DOUBLE.load(Ordering::Relaxed).then_some(show as fn(u32))
    }

    pub fn info() -> Info {
        let width = WIDTH.load(Ordering::Relaxed);
        Info {
            width,
            height: HEIGHT.load(Ordering::Relaxed),
            pitch: width * 4,
        }
    }

    // --- PS/2 mouse ------------------------------------------------------------

    static DECODER: SpinLock<Ps2Decoder> = SpinLock::new(Ps2Decoder::new());

    fn wait_write() -> bool {
        for _ in 0..100_000 {
            // SAFETY: 8042 status port.
            if unsafe { inb(0x64) } & 0x02 == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn read_data() -> Option<u8> {
        for _ in 0..100_000 {
            // SAFETY: 8042 status/data ports.
            unsafe {
                if inb(0x64) & 0x01 != 0 {
                    return Some(inb(0x60));
                }
            }
            core::hint::spin_loop();
        }
        None
    }

    fn command(c: u8) {
        if wait_write() {
            // SAFETY: 8042 command port.
            unsafe { outb(0x64, c) }
        }
    }

    fn mouse_send(b: u8) -> bool {
        command(0xd4);
        if !wait_write() {
            return false;
        }
        // SAFETY: data port, forwarded to the auxiliary device.
        unsafe { outb(0x60, b) };
        read_data() == Some(0xfa)
    }

    /// Enables the auxiliary port, IRQ 12 and IntelliMouse wheel reports.
    /// Call with interrupts masked for the 8042 (before unmasking IRQ 12).
    pub fn ps2_mouse_init() -> bool {
        command(0xa8); // enable aux port
        command(0x20); // read configuration byte
        let Some(config) = read_data() else {
            return false;
        };
        command(0x60);
        if !wait_write() {
            return false;
        }
        // SAFETY: new configuration: IRQ 12 on, aux clock on.
        unsafe { outb(0x60, (config | 0x02) & !0x20) };
        if !mouse_send(0xf6) {
            return false; // defaults; no mouse answered
        }
        // IntelliMouse: sample rate 200, 100, 80 then read the id.
        for rate in [200u8, 100, 80] {
            mouse_send(0xf3);
            mouse_send(rate);
        }
        mouse_send(0xf2);
        let id = read_data().unwrap_or(0);
        DECODER.lock().size = if id == 3 { 4 } else { 3 };
        let ok = mouse_send(0xf4); // enable reporting
        if ok {
            super::set_mouse_present();
        }
        ok
    }

    /// IRQ 12 body: reads mouse bytes from the 8042 and queues packets.
    pub fn ps2_mouse_interrupt() {
        let mut decoder = DECODER.lock();
        for _ in 0..16 {
            // SAFETY: 8042 status/data; only auxiliary (bit 5) bytes are taken.
            let status = unsafe { inb(0x64) };
            if status & 0x21 != 0x21 {
                break;
            }
            let byte = unsafe { inb(0x60) };
            if let Some((buttons, dx, dy, wheel)) = decoder.feed(byte) {
                super::mouse_event(buttons, dx, dy, wheel);
            }
        }
    }
}

/// QEMU `ramfb` (AArch64 `virt` and others): a framebuffer in guest RAM that
/// the hypervisor displays once its address is written to the fw_cfg file
/// `etc/ramfb` through the fw_cfg DMA interface.
/// Name of the QEMU fw_cfg file that asks IRON OS to boot into the
/// graphical desktop (`-fw_cfg name=opt/iron/desktop,string=1`).
pub const DESKTOP_OPTION: &str = "opt/iron/desktop";

/// Runs `/bin/iron-desktop` (the graphical desktop) until the user leaves
/// it, then returns so the text console takes over. Needs `/dev/fb0`.
pub fn run_desktop(log: fn(&str)) {
    if info().is_none() {
        log("[INFO] Desktop requested, but there is no framebuffer (/dev/fb0)\n");
        return;
    }
    log("[OK] Boot option opt/iron/desktop: starting /bin/iron-desktop\n");
    match crate::process::run_path_status("/bin/iron-desktop", &["iron-desktop"], crate::vfs::ROOT)
    {
        Ok(0) => log("[OK] Desktop closed: text console\n"),
        Ok(status) => {
            // A `wait4` status: the signal in the low bits, else the exit code.
            let (what, number) = match status & 0x7f {
                0 => ("exit status", status >> 8),
                signal => ("signal", signal),
            };
            log(&alloc::format!(
                "[FAIL] Desktop ended with {what} {number}: text console\n"
            ));
        }
        Err(_) => log("[FAIL] Cannot start /bin/iron-desktop\n"),
    }
}

pub mod ramfb {
    use super::Info;
    use crate::virtio::DmaHal;
    use core::sync::atomic::{Ordering, fence};

    fn w16(base: usize, off: usize, v: u16) {
        // SAFETY: fw_cfg MMIO registers at `base` (the selector is write-only).
        unsafe { core::ptr::write_volatile((base + off) as *mut u16, v) }
    }
    fn r8(base: usize) -> u8 {
        // SAFETY: data register.
        unsafe { core::ptr::read_volatile(base as *const u8) }
    }

    /// fw_cfg selector of `name`, from the file directory (key 0x19).
    fn find_file(base: usize, name: &str) -> Option<u16> {
        // The selector register is big-endian on MMIO fw_cfg.
        w16(base, 8, 0x19u16.to_be());
        let mut word = [0u8; 4];
        for b in word.iter_mut() {
            *b = r8(base);
        }
        let count = u32::from_be_bytes(word);
        for _ in 0..count.min(256) {
            let mut entry = [0u8; 64];
            for b in entry.iter_mut() {
                *b = r8(base);
            }
            let select = u16::from_be_bytes([entry[4], entry[5]]);
            let end = entry[8..].iter().position(|&c| c == 0).unwrap_or(56);
            if &entry[8..8 + end] == name.as_bytes() {
                return Some(select);
            }
        }
        None
    }

    /// True when the fw_cfg at `base` carries the file `name` (QEMU
    /// `-fw_cfg name=opt/…,string=…` boot options).
    pub fn fw_cfg_has_file(base: usize, name: &str) -> bool {
        find_file(base, name).is_some()
    }

    /// Sets up an XRGB framebuffer of the size the boot option asks for
    /// (ramfb has no EDID). `fw_cfg` is the mapped register window. Returns
    /// (kernel virtual address, geometry).
    pub fn init(fw_cfg: usize, hal: DmaHal, log: fn(&str)) -> Result<(usize, Info), &'static str> {
        let select = find_file(fw_cfg, "etc/ramfb").ok_or("no ramfb device (fw_cfg etc/ramfb)")?;
        let mut option = [0u8; 16];
        if let Some(file) = find_file(fw_cfg, super::RESOLUTION_OPTION) {
            w16(fw_cfg, 8, file.to_be());
            // Short strings only: the device reads zeros past the end.
            option.fill_with(|| r8(fw_cfg));
        }
        let n = option.iter().position(|&c| c == 0).unwrap_or(option.len());
        let (width, height) = super::choose_mode(&option[..n], None, |_, _| true, log);
        let pitch = width * 4;
        let pages = (pitch * height).div_ceil(4096) as usize;
        let fb =
            (hal.allocate_contiguous)(pages).ok_or("no contiguous memory for the framebuffer")?;
        let virt = (hal.phys_to_virt)(fb);
        // SAFETY: freshly allocated frames.
        unsafe { core::ptr::write_bytes(virt, 0, pages * 4096) };
        // RAMFBCfg (big-endian) and the DMA descriptor, in one frame.
        let page = (hal.allocate_frame)().ok_or("no memory for the fw_cfg request")?;
        let p = (hal.phys_to_virt)(page);
        let mut cfg = [0u8; 28];
        cfg[0..8].copy_from_slice(&fb.to_be_bytes());
        cfg[8..12].copy_from_slice(&0x3432_5258u32.to_be_bytes()); // 'XR24'
        cfg[16..20].copy_from_slice(&width.to_be_bytes());
        cfg[20..24].copy_from_slice(&height.to_be_bytes());
        cfg[24..28].copy_from_slice(&pitch.to_be_bytes());
        let mut dma = [0u8; 16];
        let control = ((select as u32) << 16) | 0x08 | 0x10; // select + write
        dma[0..4].copy_from_slice(&control.to_be_bytes());
        dma[4..8].copy_from_slice(&28u32.to_be_bytes());
        dma[8..16].copy_from_slice(&(page + 64).to_be_bytes());
        // SAFETY: the frame is ours; descriptor at 0, payload at 64.
        unsafe {
            core::ptr::copy_nonoverlapping(dma.as_ptr(), p, 16);
            core::ptr::copy_nonoverlapping(cfg.as_ptr(), p.add(64), 28);
        }
        fence(Ordering::SeqCst);
        // DMA address register (big-endian 64-bit): high word, then low word.
        // SAFETY: fw_cfg DMA register at offset 0x10.
        unsafe {
            core::ptr::write_volatile((fw_cfg + 0x10) as *mut u32, ((page >> 32) as u32).to_be());
            core::ptr::write_volatile((fw_cfg + 0x14) as *mut u32, (page as u32).to_be());
        }
        for _ in 0..1_000_000 {
            fence(Ordering::SeqCst);
            // SAFETY: the descriptor's control word, cleared by the device.
            let c = u32::from_be(unsafe { core::ptr::read_volatile(p as *const u32) });
            if c & !0x01 == 0 {
                return if c & 0x01 != 0 {
                    Err("fw_cfg DMA error")
                } else {
                    Ok((
                        virt as usize,
                        Info {
                            width,
                            height,
                            pitch,
                        },
                    ))
                };
            }
            core::hint::spin_loop();
        }
        Err("fw_cfg DMA timeout")
    }

    /// The ramfb picture stays on screen: there is no text mode to go back to.
    pub fn set_graphics(_on: bool) {}
}

/// A VirtIO relative pointer (`virtio-mouse-device` / `-pci`), polled by a
/// kernel thread; its events become `/dev/input/mice` packets.
/// VirtIO input devices (QEMU `virtio-mouse-device`, `virtio-keyboard-device`
/// and their PCI forms): relative mice feed `/dev/input/mice`, keyboards feed
/// the console TTY through the same scancode decoder as the PC keyboard.
pub mod virtio_input {
    use super::alloc::vec::Vec;
    use crate::pc::Keyboard;
    use crate::sync::SpinLock;
    use crate::virtio::{self, DmaHal, Queue, Transport};

    /// What a device turned out to be.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Kind {
        Mouse,
        Keyboard,
    }

    struct Device {
        t: Transport,
        q: Queue,
        /// Buffer of each descriptor id in the device's hands.
        bufs: Vec<Option<(u64, *mut u8)>>,
        kind: Kind,
        buttons: u8,
        dx: i32,
        dy: i32,
        wheel: i32,
        keyboard: Keyboard,
    }

    // SAFETY: reached only through the DEVICES lock.
    unsafe impl Send for Device {}

    static DEVICES: SpinLock<Vec<Device>> = SpinLock::new(Vec::new());

    const CFG_EV_BITS: u8 = 0x11;
    const EV_KEY: u8 = 1;
    const EV_REL: u8 = 2;

    /// Size of the bitmap of event `kind` the device reports (0 = none).
    fn has_events(t: &Transport, kind: u8) -> bool {
        t.set_config8(0, CFG_EV_BITS);
        t.set_config8(1, kind);
        t.config8(2) != 0
    }

    pub fn init(t: Transport, hal: DmaHal) -> Result<Kind, &'static str> {
        t.set_status(0);
        t.set_status(virtio::STATUS_ACKNOWLEDGE);
        t.set_status(virtio::STATUS_ACKNOWLEDGE | virtio::STATUS_DRIVER);
        t.set_guest_features(0);
        let kind = if has_events(&t, EV_REL) {
            Kind::Mouse
        } else if has_events(&t, EV_KEY) {
            Kind::Keyboard
        } else {
            t.set_status(virtio::STATUS_FAILED);
            return Err("neither a relative pointer nor a keyboard");
        };
        let mut q = Queue::new(&t, hal, 0, 64)?;
        let frame = (hal.allocate_frame)().ok_or("no memory for input events")?;
        let virt = (hal.phys_to_virt)(frame);
        let mut bufs = super::alloc::vec![None; q.size as usize];
        for i in 0..(q.size as usize).min(64) {
            // SAFETY: 8-byte slots inside the frame (64 × 8 = 512 bytes).
            let slot = (frame + 8 * i as u64, unsafe { virt.add(8 * i) });
            let id = q.push(slot.0, 8, true).ok_or("input queue full")?;
            bufs[id as usize] = Some(slot);
        }
        t.set_status(virtio::STATUS_ACKNOWLEDGE | virtio::STATUS_DRIVER | virtio::STATUS_DRIVER_OK);
        t.notify(0);
        DEVICES.lock().push(Device {
            t,
            q,
            bufs,
            kind,
            buttons: 0,
            dx: 0,
            dy: 0,
            wheel: 0,
            keyboard: Keyboard::default(),
        });
        if kind == Kind::Mouse {
            super::set_mouse_present();
        }
        Ok(kind)
    }

    /// PC set-1 scancode bytes for a Linux key code (equal below 0x59;
    /// the navigation keys are `0xE0`-prefixed). `None` for other keys.
    pub fn scancode(code: u16) -> Option<(bool, u8)> {
        Some(match code {
            1..=0x58 => (false, code as u8),
            96 => (true, 0x1c),  // keypad Enter
            97 => (true, 0x1d),  // right Ctrl
            98 => (true, 0x35),  // keypad /
            100 => (true, 0x38), // AltGr
            102 => (true, 0x47), // Home
            103 => (true, 0x48), // Up
            104 => (true, 0x49), // Page Up
            105 => (true, 0x4b), // Left
            106 => (true, 0x4d), // Right
            107 => (true, 0x4f), // End
            108 => (true, 0x50), // Down
            109 => (true, 0x51), // Page Down
            111 => (true, 0x53), // Delete
            125 => (true, 0x5b), // left Super
            126 => (true, 0x5c), // right Super
            _ => return None,
        })
    }

    fn event(d: &mut Device, kind: u16, code: u16, value: i32) {
        match (kind, code) {
            (2, 0) => d.dx += value,
            (2, 1) => d.dy -= value, // PS/2 y grows upwards
            (2, 8) => d.wheel += value,
            // Left, right and middle map to PS/2 bits 0, 1 and 2.
            (1, 0x110..=0x112) => {
                let bit = 1 << (code - 0x110);
                if value != 0 {
                    d.buttons |= bit
                } else {
                    d.buttons &= !bit
                }
            }
            (1, _) if d.kind == Kind::Keyboard => {
                let Some((extended, make)) = scancode(code) else {
                    return;
                };
                if extended {
                    d.keyboard.feed(0xe0);
                }
                // value: 0 release, 1 press, 2 autorepeat.
                d.keyboard.feed(if value == 0 { make | 0x80 } else { make });
                let mut bytes = [0u8; 16];
                let mut n = 0;
                while let Some(b) = d.keyboard.pop() {
                    bytes[n] = b;
                    n += 1;
                    if n == bytes.len() {
                        crate::tty::input(&bytes);
                        n = 0;
                    }
                }
                crate::tty::input(&bytes[..n]);
            }
            (0, 0) if d.kind == Kind::Mouse => {
                super::mouse_event(d.buttons, d.dx, d.dy, -d.wheel);
                (d.dx, d.dy, d.wheel) = (0, 0, 0);
            }
            _ => {}
        }
    }

    /// Drains the events of every device.
    pub fn poll() {
        let mut devices = DEVICES.lock();
        for d in devices.iter_mut() {
            let mut any = false;
            while let Some((id, _len)) = d.q.pop_used() {
                let Some((phys, virt)) = d.bufs.get_mut(id as usize).and_then(Option::take) else {
                    continue;
                };
                // SAFETY: the device wrote one 8-byte virtio_input_event.
                let ev = unsafe { core::slice::from_raw_parts(virt, 8) };
                let kind = u16::from_le_bytes([ev[0], ev[1]]);
                let code = u16::from_le_bytes([ev[2], ev[3]]);
                let value = i32::from_le_bytes([ev[4], ev[5], ev[6], ev[7]]);
                event(d, kind, code, value);
                if let Some(new) = d.q.push(phys, 8, true) {
                    d.bufs[new as usize] = Some((phys, virt));
                }
                any = true;
            }
            if any {
                d.t.notify(0);
            }
        }
    }

    pub fn thread_main(_: usize) {
        loop {
            poll();
            crate::sched::sleep_ms(5);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::scancode;

        #[test]
        fn linux_key_codes_become_pc_scancodes() {
            assert_eq!(scancode(30), Some((false, 0x1e))); // A
            assert_eq!(scancode(28), Some((false, 0x1c))); // Enter
            assert_eq!(scancode(103), Some((true, 0x48))); // Up
            assert_eq!(scancode(111), Some((true, 0x53))); // Delete
            assert_eq!(scancode(200), None);
        }
    }
}
