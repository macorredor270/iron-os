//! Text console on the loader's linear framebuffer, for firmware without VGA
//! text mode (UEFI). Shared with the x86-32 kernel. Escapes, wrapping and
//! scrolling are `TextScreen`'s; only the cells that changed are repainted.

use core::sync::atomic::{AtomicUsize, Ordering};
use iron_core::pc::{COLUMNS, ROWS, TextScreen, cp437};
use iron_core::sync::SpinLock;

/// The project's own bitmap font (IRON Browser's), reused as is.
#[allow(dead_code)]
#[path = "../../../apps/iron-browser/crates/iron-paint/src/font.rs"]
mod font;

const CELLS: usize = COLUMNS * ROWS;
/// Font units per cell: a 5x9 glyph plus spacing.
const CELL_WIDTH: usize = 6;
const CELL_HEIGHT: usize = 10;
const MAX_BYTES: u64 = 64 << 20;
/// End of the physical range `map_device` can reach.
const MAX_PHYSICAL: u64 = if usize::BITS == 32 {
    0xffff_f000
} else {
    1 << 40
};

#[derive(Clone, Copy)]
struct Screen {
    base: usize,
    pitch: usize,
    scale: usize,
    swap: bool,
}

struct Console {
    text: TextScreen,
    /// What is on screen: cell, plus bit 16 for the cursor.
    drawn: [u32; CELLS],
    screen: Option<Screen>,
    /// The desktop owns the framebuffer.
    graphics: bool,
}

static mut SHADOW: [u16; CELLS] = [0; CELLS];
/// Whole framebuffer in bytes, to clear it after the desktop.
static BYTES: AtomicUsize = AtomicUsize::new(0);
// The console records text from the first byte, so the early log shows up
// once the framebuffer is mapped.
static CONSOLE: SpinLock<Console> = SpinLock::new(Console {
    // SAFETY: `SHADOW` has `CELLS` cells and only this screen writes it.
    text: unsafe { TextScreen::new((&raw mut SHADOW).cast(), 0x07) },
    drawn: [u32::MAX; CELLS],
    screen: None,
    graphics: false,
});

pub fn feed(byte: u8) {
    // Like the VGA screen: never deadlock a print from an interrupt or a panic.
    if let Some(mut console) = CONSOLE.try_lock() {
        console.text.write_byte(byte);
        console.paint();
    }
}

impl Console {
    fn paint(&mut self) {
        let Some(screen) = self.screen else { return };
        if self.graphics {
            return;
        }
        let cursor = usize::from(self.text.cursor());
        for (index, drawn) in self.drawn.iter_mut().enumerate() {
            // SAFETY: inside `SHADOW`.
            let cell = unsafe { (&raw const SHADOW).cast::<u16>().add(index).read_volatile() };
            let value = u32::from(cell) | (u32::from(index == cursor) << 16);
            if *drawn != value {
                screen.draw(index, cell, index == cursor);
                *drawn = value;
            }
        }
    }
}

/// VGA colour index to 0x00RRGGBB.
fn colour(index: u16) -> u32 {
    let level = if index & 8 != 0 { 0xff } else { 0xaa };
    let low = if index & 8 != 0 { 0x55 } else { 0 };
    let channel = |bit: u16| if index & bit != 0 { level } else { low };
    (channel(4) << 16) | (channel(2) << 8) | channel(1)
}

/// Code page 437 glyph back to the character the font knows.
fn character(glyph: u8) -> char {
    match glyph {
        0 => ' ',
        0x20..=0x7e => char::from(glyph),
        _ => ('\u{a0}'..='\u{ff}')
            .chain(['│', '─', '█', '▀', '▄'])
            .find(|&c| cp437(c) == glyph)
            .unwrap_or('\u{fffd}'),
    }
}

impl Screen {
    fn draw(&self, index: usize, cell: u16, cursor: bool) {
        let rows = font::glyph(character(cell as u8));
        let native = |c: u32| {
            if self.swap {
                (c & 0x00ff00) | (c >> 16) | ((c & 0xff) << 16)
            } else {
                c
            }
        };
        let foreground = native(colour((cell >> 8) & 0x0f));
        let background = native(colour((cell >> 12) & 0x07));
        let (width, height) = (CELL_WIDTH * self.scale, CELL_HEIGHT * self.scale);
        let origin =
            self.base + (index / COLUMNS) * height * self.pitch + (index % COLUMNS) * width * 4;
        for y in 0..height {
            let row = y / self.scale;
            let bits = rows.get(row).copied().unwrap_or(0);
            for x in 0..width {
                let column = x / self.scale;
                let lit = (column < 5 && bits & (0x10 >> column) != 0)
                    || (cursor && row == CELL_HEIGHT - 1);
                let pixel = if lit { foreground } else { background };
                // SAFETY: `scale` keeps all cells inside the validated mode.
                unsafe {
                    ((origin + y * self.pitch + x * 4) as *mut u32).write_volatile(pixel);
                }
            }
        }
    }
}

/// Gives the screen to the desktop, or takes it back and repaints it.
fn set_graphics(on: bool) {
    let mut console = CONSOLE.lock();
    console.graphics = on;
    if let (false, Some(screen)) = (on, console.screen) {
        for offset in (0..BYTES.load(Ordering::Relaxed)).step_by(4) {
            // SAFETY: inside the mapped framebuffer.
            unsafe { ((screen.base + offset) as *mut u32).write_volatile(0) };
        }
        console.drawn = [u32::MAX; CELLS];
        console.paint();
    }
}

// i386 takes the answer from `register` itself.
#[cfg(target_arch = "x86_64")]
pub fn registered() -> bool {
    REGISTERED.load(Ordering::Relaxed)
}

static REGISTERED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Registers the loader's framebuffer as `/dev/fb0` and moves the text console
/// onto it. `Ok(false)` when the loader gave none.
///
/// # Safety
/// `info` must point to the Multiboot2 information structure.
pub unsafe fn register(
    info: *const u8,
    map: fn(u64, u64) -> Option<u64>,
) -> Result<bool, &'static str> {
    // SAFETY: caller contract.
    let Some(fb) = (unsafe { iron_core::boot_info::multiboot2_framebuffer(info) }) else {
        return Ok(false);
    };
    let swap = match (fb.red_position, fb.green_position, fb.blue_position) {
        (16, 8, 0) => false,
        (0, 8, 16) => true,
        _ => return Err("unsupported pixel format"),
    };
    if fb.bits_per_pixel != 32 {
        return Err("only 32 bits per pixel are supported");
    }
    if !(1..=8192).contains(&fb.width)
        || !(1..=8192).contains(&fb.height)
        || u64::from(fb.pitch) < u64::from(fb.width) * 4
        || !fb.pitch.is_multiple_of(4)
    {
        return Err("invalid mode");
    }
    let size = u64::from(fb.pitch) * u64::from(fb.height);
    if size > MAX_BYTES
        || fb.address == 0
        || !fb.address.is_multiple_of(4)
        || fb
            .address
            .checked_add(size)
            .is_none_or(|end| end > MAX_PHYSICAL)
    {
        return Err("invalid address range");
    }
    let base = map(fb.address, size).ok_or("cannot map video memory")? as usize;
    let scale =
        (fb.width as usize / (COLUMNS * CELL_WIDTH)).min(fb.height as usize / (ROWS * CELL_HEIGHT));
    if swap {
        iron_core::fb::set_red_blue_swapped();
    }
    iron_core::fb::register(iron_core::fb::Adapter {
        base,
        info: iron_core::fb::Info {
            width: fb.width,
            height: fb.height,
            pitch: fb.pitch,
        },
        set_graphics,
        show_row: None,
    });
    // Too small for 80x25: the desktop still works, the text stays on serial.
    if scale > 0 {
        BYTES.store(size as usize, Ordering::Relaxed);
        CONSOLE.lock().screen = Some(Screen {
            base,
            pitch: fb.pitch as usize,
            scale,
            swap,
        });
        set_graphics(false);
    }
    REGISTERED.store(true, Ordering::Relaxed);
    Ok(true)
}

/// UEFI firmware may leave the 8042 keyboard port without IRQ 1 or scancode
/// translation, which a BIOS sets up. The caller masks IRQ 1 meanwhile.
pub fn keyboard_defaults() {
    use iron_core::port::{inb, outb};
    // SAFETY: 8042 ports with bounded waits; 0xff means there is no controller.
    unsafe {
        let wait = |mask: u8, value: u8| (0..100_000).any(|_| inb(0x64) & mask == value);
        if inb(0x64) == 0xff || !wait(2, 0) {
            return;
        }
        outb(0x64, 0xae); // enable the keyboard port
        for _ in 0..16 {
            if inb(0x64) & 1 == 0 {
                break;
            }
            let _ = inb(0x60);
        }
        if !wait(2, 0) {
            return;
        }
        outb(0x64, 0x20);
        if !wait(1, 1) {
            return;
        }
        let config = inb(0x60);
        if !wait(2, 0) {
            return;
        }
        outb(0x64, 0x60);
        if wait(2, 0) {
            outb(0x60, (config | 0x41) & !0x10);
        }
    }
}
