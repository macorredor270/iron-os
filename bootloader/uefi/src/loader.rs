use crate::efi::*;
use crate::elf;
use core::ffi::c_void;
use core::ptr::{null_mut, write_bytes};

#[cfg(target_arch = "x86_64")]
#[path = "x86_64.rs"]
mod arch;
#[cfg(target_arch = "aarch64")]
#[path = "aarch64.rs"]
mod arch;

pub const PAGE: u64 = 4096;
const MAX_KERNEL: u64 = 64 << 20;
const MAP_BYTES: usize = 64 * 1024;
const PATH: &str = "\\iron\\iron.elf";

pub struct Firmware {
    pub image: Handle,
    pub table: &'static SystemTable,
    pub boot: &'static BootServices,
}

pub struct MemoryMap {
    pub buffer: *mut u8,
    pub size: usize,
    pub stride: usize,
}

impl MemoryMap {
    /// `(type, physical start, pages)` of every descriptor.
    #[cfg(target_arch = "x86_64")]
    pub fn descriptors(&self) -> impl Iterator<Item = (u32, u64, u64)> + '_ {
        (0..self.size / self.stride).map(|i| {
            // SAFETY: the firmware wrote `size` bytes of `stride`-sized descriptors.
            unsafe {
                let d = self.buffer.add(i * self.stride);
                (
                    d.cast::<u32>().read_unaligned(),
                    d.add(8).cast::<u64>().read_unaligned(),
                    d.add(24).cast::<u64>().read_unaligned(),
                )
            }
        })
    }
}

fn check(status: Status, what: &'static str) -> Result<(), &'static str> {
    if status == SUCCESS { Ok(()) } else { Err(what) }
}

impl Firmware {
    pub fn print(&self, text: &str) {
        for byte in text.bytes() {
            let units = [u16::from(byte), 0];
            // SAFETY: the console is valid until boot services end.
            unsafe { ((*self.table.con_out).output_string)(self.table.con_out, units.as_ptr()) };
        }
    }

    pub fn pages(
        &self,
        kind: u32,
        memory: u32,
        address: u64,
        bytes: u64,
    ) -> Result<u64, &'static str> {
        let mut at = address;
        // SAFETY: `at` is a valid in/out pointer.
        let status = unsafe {
            (self.boot.allocate_pages)(kind, memory, bytes.div_ceil(PAGE) as usize, &mut at)
        };
        check(status, "cannot allocate the required memory")?;
        Ok(at)
    }

    fn protocol<T>(&self, handle: Handle, guid: &Guid) -> Result<*mut T, &'static str> {
        let mut out: *mut c_void = null_mut();
        // SAFETY: valid handle, GUID and out pointer.
        let status = unsafe { (self.boot.handle_protocol)(handle, guid, &mut out) };
        check(status, "a required protocol is missing")?;
        Ok(out.cast())
    }

    pub fn configuration(&self, guid: &Guid) -> Option<*const u8> {
        // SAFETY: the firmware describes its own table array.
        let tables = unsafe {
            core::slice::from_raw_parts(self.table.configuration_table, self.table.table_entries)
        };
        tables.iter().find(|t| t.guid == *guid).map(|t| t.table)
    }

    /// Reads the kernel from the volume this application was loaded from.
    fn read_kernel(&self) -> Result<&'static [u8], &'static str> {
        let loaded: *mut LoadedImage = self.protocol(self.image, &LOADED_IMAGE)?;
        // SAFETY: protocol pointers returned by the firmware.
        unsafe {
            let fs: *mut SimpleFileSystem = self.protocol((*loaded).device, &SIMPLE_FILE_SYSTEM)?;
            let mut root: *mut File = null_mut();
            check(
                ((*fs).open_volume)(fs, &mut root),
                "cannot open the boot volume",
            )?;
            let mut name = [0u16; 32];
            for (slot, byte) in name.iter_mut().zip(PATH.bytes()) {
                *slot = u16::from(byte);
            }
            let mut file: *mut File = null_mut();
            check(
                ((*root).open)(root, &mut file, name.as_ptr(), 1, 0),
                "\\iron\\iron.elf not found",
            )?;
            // Seeking to all ones moves to the end of file: the position is the size.
            let mut size = 0u64;
            check(
                ((*file).set_position)(file, u64::MAX),
                "cannot seek the kernel",
            )?;
            check(
                ((*file).get_position)(file, &mut size),
                "cannot size the kernel",
            )?;
            check(((*file).set_position)(file, 0), "cannot seek the kernel")?;
            if size == 0 || size > MAX_KERNEL {
                return Err("kernel file size is out of range");
            }
            let mut buffer = null_mut();
            check(
                (self.boot.allocate_pool)(LOADER_DATA, size as usize, &mut buffer),
                "out of memory",
            )?;
            let mut done = 0usize;
            while done < size as usize {
                let mut count = size as usize - done;
                check(
                    ((*file).read)(file, &mut count, buffer.add(done)),
                    "kernel read error",
                )?;
                if count == 0 {
                    return Err("kernel file is truncated");
                }
                done += count;
            }
            Ok(core::slice::from_raw_parts(buffer, size as usize))
        }
    }

    fn load(&self) -> Result<elf::Image, &'static str> {
        let file = self.read_kernel()?;
        let image = elf::parse(file, arch::MACHINE, arch::ALLOWED)?;
        // Fails if the firmware occupies any page of the kernel's fixed range.
        self.pages(
            ALLOCATE_ADDRESS,
            LOADER_DATA,
            image.start,
            image.end - image.start,
        )?;
        for segment in &image.segments[..image.count] {
            let target = segment.address as *mut u8;
            // SAFETY: inside the span just allocated; bounds validated by `elf::parse`.
            unsafe {
                write_bytes(target, 0, segment.memory_size as usize);
                target
                    .copy_from_nonoverlapping(file.as_ptr().add(segment.offset), segment.file_size);
            }
        }
        Ok(image)
    }

    pub fn map_buffer(&self) -> Result<MemoryMap, &'static str> {
        let mut buffer = null_mut();
        // SAFETY: valid out pointer.
        let status = unsafe { (self.boot.allocate_pool)(LOADER_DATA, MAP_BYTES, &mut buffer) };
        check(status, "out of memory")?;
        Ok(MemoryMap {
            buffer,
            size: 0,
            stride: 0,
        })
    }

    /// Takes the final memory map and leaves boot services. Nothing may be
    /// printed or allocated after the first attempt.
    pub fn exit_boot_services(&self, map: &mut MemoryMap) -> Result<(), &'static str> {
        // A stale map key is expected when an event changes the map: fetch it again.
        for _ in 0..4 {
            let (mut size, mut key, mut stride, mut version) = (MAP_BYTES, 0usize, 0usize, 0u32);
            // SAFETY: the buffer holds `MAP_BYTES`.
            let status = unsafe {
                (self.boot.get_memory_map)(
                    &mut size,
                    map.buffer,
                    &mut key,
                    &mut stride,
                    &mut version,
                )
            };
            check(status, "cannot read the memory map")?;
            if stride < 40 {
                return Err("invalid memory descriptor size");
            }
            (map.size, map.stride) = (size, stride);
            // SAFETY: our image handle and the key just returned.
            if unsafe { (self.boot.exit_boot_services)(self.image, key) } == SUCCESS {
                return Ok(());
            }
        }
        Err("ExitBootServices failed")
    }
}

#[unsafe(no_mangle)]
extern "efiapi" fn efi_main(image: Handle, table: *const SystemTable) -> Status {
    // SAFETY: the firmware passes a valid system table that outlives the loader.
    let table = unsafe { &*table };
    // SAFETY: boot services are valid until `exit_boot_services`.
    let boot = unsafe { &*table.boot_services };
    let firmware = Firmware { image, table, boot };
    firmware.print("IRON OS UEFI loader\r\n");
    // `start` only returns on failure.
    let error = firmware
        .load()
        .and_then(|kernel| arch::start(&firmware, &kernel));
    if let Err(message) = error {
        firmware.print("IRON UEFI: ");
        firmware.print(message);
        firmware.print("\r\n");
    }
    1 << (usize::BITS - 1) | 1 // EFI_LOAD_ERROR
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
