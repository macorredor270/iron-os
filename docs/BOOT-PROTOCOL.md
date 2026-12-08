# IRON OS boot protocol

IRON OS currently has three boot paths. The native BIOS loader and the full-disk Guardian image are x86 paths; ARM bring-up uses the firmware/QEMU kernel hand-off.

## Native x86 BIOS path (`tools/build.sh`)

1. Legacy BIOS loads the 512-byte IRON boot sector at physical address `0x7C00`.
2. The MBR checks BIOS EDD/LBA support (`INT 13h`, `AH=41h`) and collects up to 128 E820 memory-map entries at physical `0x1000`.
3. It enables A20, then reads the kernel payload starting at LBA 1 in chunks of at most 32 sectors into a low-memory bounce buffer at `0x20000`.
4. For each chunk, the boot sector briefly enters 16-bit protected mode and copies the data to physical `0x100000`. It returns to real mode for the next BIOS disk read.
5. The MBR enters 32-bit protected mode, passes the native magic `0x49524F4E` in EAX and the E820 pointer (`0x1000`) in EBX, then jumps to `0x100000`.
6. `platforms/x86_64/boot/entry.asm` (`_start32`) installs its own GDT, clears BSS, creates temporary page tables that identity-map the first 4 GiB with 2 MiB pages, enables PAE and long mode, and enters 64-bit mode.
7. The 64-bit entry establishes the kernel stack and calls `kernel_main` with the saved boot magic and information pointer. The kernel then builds its own address-space layout and later drops the temporary identity mapping.

The native `build/iron.img` is a simple raw BIOS image: one MBR sector followed by the flat kernel payload. It is not a partitioned general-purpose disk and the bootloader does not load a kernel through a filesystem.

The x86-32 native build uses the same MBR loading scheme but enters its own 32-bit protected-mode kernel entry; it does not switch to long mode.

## Full disk with IRON Guardian (`guardian/build.sh`)

This path inserts IRON Guardian between the MBR and the operating-system kernel.

1. The MBR is assembled with `LOAD_LOW=1`: it reads the Guardian payload from LBA 1 to physical `0x10000` and jumps to `0x1000:0000` in real mode.
2. Guardian initializes its own console and disk access, obtains the BIOS E820 map, and presents the boot/rescue choices. Pressing `G` enters the password-gated rescue terminal.
3. The disk layout is defined jointly by `tools/make-disk.py` and `guardian/src/store.rs`:
   - LBA 0: MBR.
   - LBA 1 onward: Guardian image.
   - LBA 2048: Guardian zone, including the `IRONGRD1` table, password record and known-good kernel copies.
   - LBA 34816: system area, including the `IRONSYS1` table and active kernel copies.
4. Before starting an active kernel, Guardian checks its SHA-256 against the digest stored in the system-area table. If it is missing or does not match, Guardian tries the known-good copy in its zone. `restore` copies verified protected images back into the system area.
5. Guardian transfers the selected ELF to the kernel through the Multiboot2 hand-off. The shared x86 entry then establishes long mode for x86-64 or continues in protected mode for x86-32.

The SHA-256 tables detect accidental corruption and mismatches against the stored digest. They are not signed, and the disk layout does not provide a cryptographic root of trust against an attacker who can rewrite the disk and its tables. The Guardian zone is not yet enforced as read-only by an IRON OS disk driver; that is part of H8/G2.

## Optional GRUB / Multiboot2 path

1. GRUB loads the x86-64 or x86-32 ELF and enters `_start32` in 32-bit protected mode.
2. GRUB passes the Multiboot2 magic in EAX and its information pointer in EBX.
3. The kernel validates the magic and bounds-checks the information tags before using the memory map and optional modules.

GRUB is a test/compatibility loader. It is not embedded in the native IRON OS image.

## ARM bring-up path

- AArch64 starts from the platform firmware or QEMU `virt` `-kernel` loader. The entry receives the Device Tree Blob (DTB) in `x0`, parks secondary CPUs, normalizes EL2 entry to EL1, builds its initial identity map, and enters Rust.
- ARMv7 uses its separate AArch32 `qemu-system-arm -machine virt` bring-up image. It is frozen at the boot/serial-console stage and is not a supported Raspberry Pi image.
- Neither ARM path uses the x86 MBR or IRON Guardian disk layout today.

## Current scope and omissions

- x86 native firmware: Legacy BIOS with EDD/LBA extensions.
- x86 compatibility loader: GRUB 2 / Multiboot2.
- ARM bring-up: QEMU `virt` / firmware hand-off with Device Tree where applicable.
- Not implemented: native UEFI loader, Secure Boot, signed image chain, partition/filesystem loading in the native MBR, authenticated Guardian metadata, SMP startup, or Raspberry Pi board-specific boot support.

## Specification material used

The implementation follows published architectural/protocol contracts. These documents are specifications, not source-code dependencies:

- Multiboot2 specification: https://www.gnu.org/software/grub/manual/multiboot2/
- Intel 64 and IA-32 Software Developer Manuals: https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html
- Rust bare-metal target documentation: https://doc.rust-lang.org/rustc/platform-support/x86_64-unknown-none.html
