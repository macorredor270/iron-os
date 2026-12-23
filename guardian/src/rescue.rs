//! Rescue terminal: reachable only at boot, behind the Guardian password.

use crate::console::{self, Screen, put, put_dec, put_hex_bytes, puts};
use crate::store::{self, Entry};
use crate::{E820, disk, launch, snapshot};
use alloc::string::String;
use alloc::vec::Vec;
use iron_core::terminal::LineEditor;

/// Rescue prompt: "guardian ❯ " in yellow and red, unlike IRON Shell.
const GUARDIAN_PROMPT: &str = "\x1b[1;93mguardian\x1b[0m \x1b[1;91m❯\x1b[0m ";
const OFFER_SECONDS: u32 = 3;
const MIN_PASSWORD: usize = 6;
const ATTEMPTS: u32 = 3;

/// Gives the operator a few seconds to press G. True if they did.
pub fn offer() -> bool {
    for remaining in (1..=OFFER_SECONDS).rev() {
        puts("\r[guardian] press G to enter the Guardian (");
        put_dec(remaining as u64);
        puts(")  ");
        for _ in 0..20 {
            if let Some(byte) = console::read_byte()
                && (byte == b'g' || byte == b'G')
            {
                puts("\n");
                return true;
            }
            console::sleep_ms(50);
        }
    }
    puts("\n");
    false
}

/// Reads a line without echoing it (one '*' per character).
fn read_secret(prompt: &str) -> String {
    puts(prompt);
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let Some(byte) = console::read_byte() else {
            core::hint::spin_loop();
            continue;
        };
        match byte {
            b'\r' | b'\n' => break,
            0x08 | 0x7f => {
                // Drop a whole UTF-8 character.
                while let Some(last) = bytes.pop() {
                    if last & 0xc0 != 0x80 {
                        puts("\x08 \x08");
                        break;
                    }
                }
            }
            0x03 => {
                bytes.clear();
                break;
            }
            byte if byte < 0x20 => {}
            byte => {
                if byte & 0xc0 != 0x80 {
                    put(b'*');
                }
                if bytes.len() < 256 {
                    bytes.push(byte);
                }
            }
        }
    }
    puts("\n");
    String::from_utf8(bytes).unwrap_or_default()
}

fn create_password() -> bool {
    loop {
        let first = read_secret("New Guardian password: ");
        if first.chars().count() < MIN_PASSWORD {
            puts("At least 6 characters.\n");
            continue;
        }
        let second = read_secret("Repeat it: ");
        if first != second {
            puts("They do not match.\n");
            continue;
        }
        return match store::write_password(first.as_bytes()) {
            Ok(()) => {
                puts("[guardian] password saved in the protected zone\n");
                true
            }
            Err(message) => {
                puts("[guardian] cannot save the password: ");
                puts(message);
                puts("\n");
                false
            }
        };
    }
}

fn authenticate() -> bool {
    match store::read_password() {
        Ok(Some(stored)) => {
            for attempt in 1..=ATTEMPTS {
                let password = read_secret("Guardian password: ");
                if store::check_password(&stored, password.as_bytes()) {
                    return true;
                }
                puts("Wrong password.\n");
                // Growing delay against guessing at the console.
                console::sleep_ms(1000 * attempt);
            }
            puts("[guardian] too many attempts\n");
            false
        }
        Ok(None) => {
            puts("[guardian] first use: create the Guardian password\n");
            create_password()
        }
        Err(message) => {
            // Without a readable zone there is nothing to protect: allow
            // rescue so the disk can be inspected.
            puts("[guardian] protected zone unreadable (");
            puts(message);
            puts("); entering without password\n");
            true
        }
    }
}

/// Opens the rescue terminal; never returns (it ends by booting or reset).
pub fn enter(memory: &[E820]) -> ! {
    if !authenticate() {
        puts("[guardian] continuing with a normal boot\n");
        if let Err(message) = launch::boot_default(memory) {
            puts("[guardian] cannot start IRON OS: ");
            puts(message);
            puts("\n");
        }
        halt();
    }
    puts("\nIRON Guardian rescue terminal | type 'help'\n");
    let mut screen = Screen;
    let mut editor = LineEditor::new();
    loop {
        console::puts_raw(GUARDIAN_PROMPT);
        loop {
            let Some(byte) = console::read_byte() else {
                core::hint::spin_loop();
                continue;
            };
            if editor.feed(&mut screen, byte) {
                break;
            }
        }
        let line = String::from(editor.line().trim());
        editor.clear();
        let (command, argument) = line.split_once(' ').unwrap_or((&line, ""));
        execute(command, argument.trim(), memory);
    }
}

fn show_entries(title: &str, entries: Result<Vec<Entry>, &'static str>) {
    puts(title);
    match entries {
        Err(message) => {
            puts(": ");
            puts(message);
            puts("\n");
        }
        Ok(entries) => {
            puts(":\n");
            for entry in &entries {
                puts("  ");
                puts(&entry.name);
                puts("  ");
                put_dec(entry.bytes as u64);
                puts(" bytes  sha256 ");
                put_hex_bytes(&entry.sha256[..8]);
                puts("...  ");
                match store::load(entry) {
                    Ok(_) => puts("OK\n"),
                    Err(message) => {
                        puts(message);
                        puts("\n");
                    }
                }
            }
        }
    }
}

fn status(memory: &[E820]) {
    let ram: u64 = memory
        .iter()
        .filter(|entry| entry.kind == 1)
        .map(|entry| entry.length)
        .sum();
    puts("CPU: ");
    puts(if launch::long_mode() {
        "64-bit (boots kernel-x86_64)\n"
    } else {
        "32-bit (boots kernel-x86_32)\n"
    });
    puts("RAM: ");
    put_dec(ram >> 20);
    puts(" MiB   disk: ");
    put_dec(disk::sectors() / 2048);
    puts(" MiB\n");
    puts("Password: ");
    puts(match store::read_password() {
        Ok(Some(_)) => "set\n",
        Ok(None) => "not set\n",
        Err(_) => "unreadable\n",
    });
    show_entries(
        "Protected zone (Guardian only)",
        store::read_table(store::ZONE_LBA, store::ZONE_MAGIC),
    );
    show_entries(
        "System area (IRON OS)",
        store::read_table(store::SYSTEM_LBA, store::SYSTEM_MAGIC),
    );
}

fn halt() -> ! {
    loop {
        // SAFETY: stop for good.
        unsafe { core::arch::asm!("cli; hlt", options(nomem, nostack)) };
    }
}

fn reboot() -> ! {
    puts("[guardian] rebooting\n");
    // SAFETY: pulse the reset line through the keyboard controller.
    unsafe {
        for _ in 0..100_000 {
            if console::inb(0x64) & 0x02 == 0 {
                break;
            }
        }
        console::outb(0x64, 0xfe);
    }
    halt()
}

fn snapshot_command(argument: &str) {
    let mut words = argument.split_whitespace();
    let result = match (words.next(), words.next(), words.next()) {
        (None, ..) => {
            snapshot::list();
            Ok(())
        }
        (Some("create"), None, _) => snapshot::create().map(|number| {
            puts("[guardian] snapshot ");
            put_dec(number as u64);
            puts(" created and verified\n");
        }),
        (Some("restore"), Some(number), confirm @ (None | Some("confirm"))) => number
            .parse()
            .map_err(|_| "not a snapshot number")
            .and_then(|number| snapshot::restore(number, confirm.is_some())),
        _ => Err("usage: snapshot [create | restore N [confirm]]"),
    };
    if let Err(message) = result {
        puts("[guardian] snapshot: ");
        puts(message);
        puts("\n");
    }
}

fn execute(command: &str, argument: &str, memory: &[E820]) {
    match command {
        "" => {}
        "help" => puts(
            "status          CPU, RAM, disk and integrity of every kernel\n\
             restore         copy the protected kernels back to the system area\n\
             boot            start IRON OS (active kernel, protected copy if damaged)\n\
             boot protected  start the protected copy directly\n\
             boot lba S N    start a Multiboot2 ELF of N sectors at LBA S (unverified)\n\
             snapshot        list the snapshots and check their integrity\n\
             snapshot create save the system and the data partitions\n\
             snapshot restore N  verify N and list what it overwrites (add confirm)\n\
             passwd          change the Guardian password\n\
             reboot          restart the machine\n",
        ),
        "status" => status(memory),
        "restore" => match store::restore_system() {
            Ok(count) => {
                puts("[guardian] restored ");
                put_dec(count as u64);
                puts(" kernel(s) from the protected zone\n");
            }
            Err(message) => {
                puts("[guardian] restore failed: ");
                puts(message);
                puts("\n");
            }
        },
        "snapshot" => snapshot_command(argument),
        "boot" => {
            let result = if let Some(place) = argument.strip_prefix("lba ") {
                let mut words = place.split_whitespace().map(str::parse::<u64>);
                match (words.next(), words.next(), words.next()) {
                    (Some(Ok(lba)), Some(Ok(sectors)), None) => {
                        launch::boot_sectors(lba, sectors, memory)
                    }
                    _ => Err("usage: boot lba START SECTORS"),
                }
            } else if argument == "protected" {
                launch::boot_protected(launch::kernel_name(), memory)
            } else {
                launch::boot_default(memory)
            };
            if let Err(message) = result {
                puts("[guardian] cannot start IRON OS: ");
                puts(message);
                puts("\n");
            }
        }
        "passwd" => {
            create_password();
        }
        "reboot" => reboot(),
        other => {
            puts("Unknown command: ");
            puts(other);
            puts(" (type 'help')\n");
        }
    }
}
