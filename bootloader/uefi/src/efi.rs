//! The part of the UEFI Specification (2.x) this loader calls. Table members it
//! never uses are padded with `usize`, keeping the specified order.

use core::ffi::c_void;

pub type Handle = *mut c_void;
pub type Status = usize;
pub const SUCCESS: Status = 0;

#[repr(C)]
#[derive(PartialEq, Eq)]
pub struct Guid(u32, u16, u16, [u8; 8]);

pub const LOADED_IMAGE: Guid = Guid(
    0x5b1b31a1,
    0x9562,
    0x11d2,
    [0x8e, 0x3f, 0, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
);
pub const SIMPLE_FILE_SYSTEM: Guid = Guid(
    0x964e5b22,
    0x6459,
    0x11d2,
    [0x8e, 0x39, 0, 0xa0, 0xc9, 0x69, 0x72, 0x3b],
);
#[cfg(target_arch = "x86_64")]
pub const GRAPHICS_OUTPUT: Guid = Guid(
    0x9042a9de,
    0x23dc,
    0x4a38,
    [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a],
);
#[cfg(target_arch = "x86_64")]
pub const ACPI_20: Guid = Guid(
    0x8868e871,
    0xe4f1,
    0x11d3,
    [0xbc, 0x22, 0, 0x80, 0xc7, 0x3c, 0x88, 0x81],
);
#[cfg(target_arch = "x86_64")]
pub const ACPI_10: Guid = Guid(
    0xeb9d2d30,
    0x2d88,
    0x11d3,
    [0x9a, 0x16, 0, 0x90, 0x27, 0x3f, 0xc1, 0x4d],
);
#[cfg(target_arch = "aarch64")]
pub const DEVICE_TREE: Guid = Guid(
    0xb1b621d5,
    0xf19c,
    0x41a5,
    [0x83, 0x0b, 0xd9, 0x15, 0x2c, 0x69, 0xaa, 0xe0],
);

// EFI_ALLOCATE_TYPE and EFI_MEMORY_TYPE values.
#[cfg(target_arch = "x86_64")]
pub const ALLOCATE_MAX_ADDRESS: u32 = 1;
pub const ALLOCATE_ADDRESS: u32 = 2;
#[cfg(target_arch = "x86_64")]
pub const LOADER_CODE: u32 = 1;
pub const LOADER_DATA: u32 = 2;

#[repr(C)]
pub struct SystemTable {
    pub header: [u64; 3],
    pub firmware_vendor: *const u16,
    pub firmware_revision: u32,
    pub console_in_handle: Handle,
    pub con_in: *mut c_void,
    pub console_out_handle: Handle,
    pub con_out: *mut TextOutput,
    pub standard_error_handle: Handle,
    pub std_err: *mut TextOutput,
    pub runtime_services: *mut c_void,
    pub boot_services: *mut BootServices,
    pub table_entries: usize,
    pub configuration_table: *const ConfigurationTable,
}

#[repr(C)]
pub struct ConfigurationTable {
    pub guid: Guid,
    pub table: *const u8,
}

#[repr(C)]
pub struct TextOutput {
    pub reset: usize,
    pub output_string: unsafe extern "efiapi" fn(*mut TextOutput, *const u16) -> Status,
}

#[repr(C)]
pub struct BootServices {
    pub header: [u64; 3],
    _tpl: [usize; 2],
    pub allocate_pages: unsafe extern "efiapi" fn(u32, u32, usize, *mut u64) -> Status,
    _free_pages: usize,
    pub get_memory_map:
        unsafe extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> Status,
    pub allocate_pool: unsafe extern "efiapi" fn(u32, usize, *mut *mut u8) -> Status,
    _events: [usize; 10],
    pub handle_protocol: unsafe extern "efiapi" fn(Handle, *const Guid, *mut *mut c_void) -> Status,
    _images: [usize; 9],
    pub exit_boot_services: unsafe extern "efiapi" fn(Handle, usize) -> Status,
    _misc: [usize; 10],
    pub locate_protocol:
        unsafe extern "efiapi" fn(*const Guid, *mut c_void, *mut *mut c_void) -> Status,
}

#[repr(C)]
pub struct LoadedImage {
    pub revision: u32,
    pub parent: Handle,
    pub system_table: *mut SystemTable,
    pub device: Handle,
}

#[repr(C)]
pub struct SimpleFileSystem {
    pub revision: u64,
    pub open_volume: unsafe extern "efiapi" fn(*mut SimpleFileSystem, *mut *mut File) -> Status,
}

#[repr(C)]
pub struct File {
    pub revision: u64,
    pub open: unsafe extern "efiapi" fn(*mut File, *mut *mut File, *const u16, u64, u64) -> Status,
    _close_delete: [usize; 2],
    pub read: unsafe extern "efiapi" fn(*mut File, *mut usize, *mut u8) -> Status,
    _write: usize,
    pub get_position: unsafe extern "efiapi" fn(*mut File, *mut u64) -> Status,
    pub set_position: unsafe extern "efiapi" fn(*mut File, u64) -> Status,
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
pub struct GraphicsOutput {
    _functions: [usize; 3],
    pub mode: *const GraphicsMode,
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
pub struct GraphicsMode {
    pub max_mode: u32,
    pub mode: u32,
    pub info: *const GraphicsInfo,
    pub size_of_info: usize,
    pub framebuffer_base: u64,
    pub framebuffer_size: usize,
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
pub struct GraphicsInfo {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    /// 0 = RGBx, 1 = BGRx, 2 = bit mask, 3 = no linear framebuffer.
    pub format: u32,
    pub masks: [u32; 4],
    pub pixels_per_scan_line: u32,
}
