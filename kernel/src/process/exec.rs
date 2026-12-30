//! `execve` support: ELF image loading, shebang handling and program lookup.

use super::*;

pub(super) fn read_user_cstr(
    user: &mut dyn UserSpace,
    mut address: u64,
    limit: usize,
) -> Result<String, i64> {
    if address == 0 {
        return Err(EFAULT);
    }
    let mut bytes = Vec::new();
    loop {
        let chunk = (PAGE - address % PAGE).min(64) as usize;
        let mut buffer = [0u8; 64];
        if !user.copy_from_user(address, &mut buffer[..chunk]) {
            return Err(EFAULT);
        }
        if let Some(end) = buffer[..chunk].iter().position(|&b| b == 0) {
            if bytes.len() + end > limit {
                return Err(E2BIG);
            }
            bytes.extend_from_slice(&buffer[..end]);
            break;
        }
        if bytes.len() + chunk > limit {
            return Err(E2BIG);
        }
        bytes.extend_from_slice(&buffer[..chunk]);
        address += chunk as u64;
    }
    String::from_utf8(bytes).map_err(|_| EINVAL)
}

pub(super) fn read_user_str_array(
    user: &mut dyn UserSpace,
    array_ptr: u64,
    max_items: usize,
) -> Result<Vec<String>, i64> {
    if array_ptr == 0 {
        return Ok(Vec::new());
    }
    let word = user.word();
    let mut items = Vec::new();
    let mut raw = [0u8; 8];
    let mut total_bytes = 0usize;
    loop {
        let slot = array_ptr
            .checked_add((items.len() * word) as u64)
            .ok_or(EFAULT)?;
        if !user.copy_from_user(slot, &mut raw[..word]) {
            return Err(EFAULT);
        }
        let ptr = if word == 8 {
            u64::from_le_bytes(raw)
        } else {
            u32::from_le_bytes(raw[..4].try_into().unwrap()) as u64
        };
        if ptr == 0 {
            break;
        }
        if items.len() >= max_items {
            return Err(E2BIG);
        }
        let text = read_user_cstr(user, ptr, MAX_EXEC_STR)?;
        total_bytes += text.len() + 1;
        if total_bytes > MAX_EXEC_BYTES {
            return Err(E2BIG);
        }
        items.push(text);
    }
    Ok(items)
}

pub(super) struct LoadedImage {
    pub(super) root: u64,
    pub(super) entry: u64,
    pub(super) stack_pointer: u64,
    pub(super) brk: u64,
    pub(super) mmap_top: u64,
    /// User pages mapped by the load: reported as major faults and as the
    /// initial resident set.
    pub(super) mapped_pages: u64,
}

pub(super) fn map_elf_image(root: u64, image: &[u8], executable: &elf::Executable) -> bool {
    for segment in executable.segments() {
        let Some(start) = usize::try_from(segment.file_offset).ok() else {
            return false;
        };
        let Some(length) = usize::try_from(segment.file_size).ok() else {
            return false;
        };
        let Some(end) = start.checked_add(length) else {
            return false;
        };
        let Some(file) = image.get(start..end) else {
            return false;
        };
        if !map_zeroed_in(
            root,
            segment.virtual_address,
            segment.memory_size,
            segment.writable(),
            segment.executable(),
        ) || !fill_in(root, segment.virtual_address, file)
        {
            return false;
        }
    }
    true
}

pub(super) fn elf_images_overlap(left: &elf::Executable, right: &elf::Executable) -> bool {
    left.segments().iter().any(|a| {
        let a_start = a.virtual_address / PAGE * PAGE;
        let a_end = a
            .virtual_address
            .saturating_add(a.memory_size)
            .div_ceil(PAGE)
            .saturating_mul(PAGE);
        right.segments().iter().any(|b| {
            let b_start = b.virtual_address / PAGE * PAGE;
            let b_end = b
                .virtual_address
                .saturating_add(b.memory_size)
                .div_ceil(PAGE)
                .saturating_mul(PAGE);
            a_start < b_end && b_start < a_end
        })
    })
}

pub(super) fn elf_image_overlaps_range(
    image: &elf::Executable,
    range_start: u64,
    range_end: u64,
) -> bool {
    image.segments().iter().any(|segment| {
        let start = segment.virtual_address / PAGE * PAGE;
        let end = segment
            .virtual_address
            .saturating_add(segment.memory_size)
            .div_ceil(PAGE)
            .saturating_mul(PAGE);
        start < range_end && range_start < end
    })
}

pub(super) fn load_elf_into_space(
    abi: &Abi,
    image: &[u8],
    args: &[&str],
    envs: &[&str],
    seed: &mut u64,
    cwd: Ino,
    who: &Arc<Cred>,
    cred: &Cred,
) -> Result<LoadedImage, i64> {
    const INTERPRETER_RESERVATION: u64 = 256 * 1024 * 1024;

    let arch = platform();
    let executable = elf::parse(
        image,
        abi.elf_machine,
        abi.elf_64,
        abi.pie_base,
        abi.user_end,
    )
    .map_err(|_| ENOEXEC)?;
    let stack_start = abi.stack_top.checked_sub(abi.stack_size).ok_or(ENOEXEC)?;
    if elf_image_overlaps_range(&executable, stack_start, abi.stack_top) {
        return Err(ENOEXEC);
    }

    // Linux starts a PT_INTERP executable at the interpreter entry point.
    // Keep the main executable's AT_ENTRY/PHDR metadata in the initial stack
    // so the dynamic linker can relocate it and transfer control afterwards.
    let interpreter = if let Some(path) = executable.interpreter() {
        let (_, interpreter_image) = load_executable(path, cwd, who)?;
        let interpreter_base = abi
            .mmap_top
            .checked_sub(INTERPRETER_RESERVATION)
            .ok_or(ENOEXEC)?;
        let parsed = elf::parse(
            &interpreter_image,
            abi.elf_machine,
            abi.elf_64,
            interpreter_base,
            abi.user_end,
        )
        .map_err(|_| ENOEXEC)?;
        if parsed.interpreter().is_some()
            || parsed.image_end() > abi.mmap_top
            || elf_images_overlap(&executable, &parsed)
            || elf_image_overlaps_range(&parsed, stack_start, abi.stack_top)
        {
            return Err(ENOEXEC);
        }
        let mmap_top = interpreter_base
            .checked_sub(INTERPRETER_RESERVATION)
            .filter(|top| *top > abi.user_start)
            .ok_or(ENOEXEC)?;
        Some((interpreter_image, parsed, mmap_top))
    } else {
        None
    };

    let root = arch.create_address_space().ok_or(ENOMEM)?;
    let pages_for = |address: u64, length: u64| -> u64 {
        let start = address / PAGE;
        let end = address.saturating_add(length).div_ceil(PAGE);
        end.saturating_sub(start)
    };
    let mut mapped_pages = executable
        .segments()
        .iter()
        .map(|segment| pages_for(segment.virtual_address, segment.memory_size))
        .sum::<u64>();
    let mut loaded = map_elf_image(root, image, &executable);
    if let Some((ref interpreter_image, ref parsed, _)) = interpreter {
        mapped_pages += parsed
            .segments()
            .iter()
            .map(|segment| pages_for(segment.virtual_address, segment.memory_size))
            .sum::<u64>();
        loaded = loaded && map_elf_image(root, interpreter_image, parsed);
    }
    loaded = loaded && arch.reserve_user(root, stack_start, abi.stack_size, true, true, false);

    let mut random = [0u8; 16];
    random[..8].copy_from_slice(&next_random(seed).to_le_bytes());
    random[8..].copy_from_slice(&next_random(seed).to_le_bytes());
    let interpreter_base = interpreter.as_ref().map_or(0, |(_, parsed, _)| parsed.bias);
    let initial_entry = interpreter
        .as_ref()
        .map_or(executable.entry, |(_, parsed, _)| parsed.entry);
    let mmap_top = interpreter
        .as_ref()
        .map_or(abi.mmap_top, |(_, _, mmap_top)| *mmap_top);
    let stack = crate::exec::build(
        abi.stack_top,
        abi.word,
        args,
        envs,
        &[
            (crate::exec::AT_PHDR, executable.program_headers),
            (crate::exec::AT_PHENT, executable.program_header_size as u64),
            (
                crate::exec::AT_PHNUM,
                executable.program_header_count as u64,
            ),
            (crate::exec::AT_PAGESZ, PAGE),
            (crate::exec::AT_BASE, interpreter_base),
            (crate::exec::AT_FLAGS, 0),
            (crate::exec::AT_ENTRY, executable.entry),
            (crate::exec::AT_UID, cred.ruid.into()),
            (crate::exec::AT_EUID, cred.euid.into()),
            (crate::exec::AT_GID, cred.rgid.into()),
            (crate::exec::AT_EGID, cred.egid.into()),
            (crate::exec::AT_HWCAP, abi.hwcap),
            (crate::exec::AT_CLKTCK, 100),
            (crate::exec::AT_SECURE, cred.secure().into()),
        ],
        abi.platform,
        random,
    );
    loaded = loaded && fill_in(root, stack.base, &stack.bytes);
    if !loaded {
        arch.destroy_address_space(root);
        return Err(ENOMEM);
    }
    // Only the stack pages that already have a frame; the rest count on fault.
    mapped_pages += resident_in(root, stack_start, abi.stack_size);
    Ok(LoadedImage {
        root,
        entry: initial_entry,
        stack_pointer: stack.stack_pointer,
        brk: executable.image_end().next_multiple_of(PAGE),
        mmap_top,
        mapped_pages,
    })
}

/// Parses `#!interpreter [optional-arg]` from the first line of a script.
pub(super) fn parse_shebang(image: &[u8]) -> Option<(&str, Option<&str>)> {
    let rest = image.strip_prefix(b"#!")?;
    let line_end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
    let raw = core::str::from_utf8(&rest[..line_end.min(256)]).ok()?;
    let trimmed = raw.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\r');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find([' ', '\t']) {
        Some(split) => {
            let interp = &trimmed[..split];
            let arg = trimmed[split..].trim_matches(|c: char| c == ' ' || c == '\t');
            Some((interp, if arg.is_empty() { None } else { Some(arg) }))
        }
        None => Some((trimmed, None)),
    }
}

pub(super) fn resolve_program(
    cwd: Ino,
    path: &str,
    initial_args: &[String],
    who: &Arc<Cred>,
) -> Result<(String, Vec<String>, Vec<u8>), i64> {
    let (mut resolved, mut image) = load_executable(path, cwd, who)?;
    let mut args = initial_args.to_vec();
    for _ in 0..MAX_SHEBANG_DEPTH {
        if !image.starts_with(b"#!") {
            return Ok((resolved, args, image));
        }
        let Some((interp, opt_arg)) = parse_shebang(&image) else {
            return Err(ENOEXEC);
        };
        let interp_owned = String::from(interp);
        let opt_owned = opt_arg.map(String::from);
        let script_path = resolved;
        let (next_resolved, next_image) = load_executable(&interp_owned, cwd, who)?;
        let mut rebuilt = Vec::with_capacity(args.len() + 3);
        rebuilt.push(interp_owned);
        if let Some(arg) = opt_owned {
            rebuilt.push(arg);
        }
        rebuilt.push(script_path);
        if args.len() > 1 {
            rebuilt.extend(args.into_iter().skip(1));
        }
        resolved = next_resolved;
        image = next_image;
        args = rebuilt;
    }
    Err(ELOOP)
}

pub(super) fn sys_execve(
    context: &mut Context,
    regs: &mut UserRegs,
    args: [u64; 6],
) -> SyscallResult {
    let fail_exec = |errno: i64| SyscallResult {
        value: -errno,
        exec: false,
    };
    let path = match read_user_cstr(context, args[0], vfs::PATH_MAX) {
        Ok(p) => p,
        Err(e) => return fail_exec(e),
    };
    let raw_args = match read_user_str_array(context, args[1], MAX_EXEC_ARGS) {
        Ok(mut a) => {
            if a.is_empty() {
                a.push(path.clone());
            }
            a
        }
        Err(e) => return fail_exec(e),
    };
    let envs = match read_user_str_array(context, args[2], MAX_EXEC_ARGS) {
        Ok(e) => e,
        Err(e) => return fail_exec(e),
    };
    let who = context.process.cred.clone();
    let cwd = context.process.fs.lock().cwd;
    let (resolved, final_args, image) = match resolve_program(cwd, &path, &raw_args, &who) {
        Ok(res) => res,
        Err(e) => return fail_exec(e),
    };
    let arch = platform();
    let abi = arch.abi();
    let arg_refs: Vec<&str> = final_args.iter().map(String::as_str).collect();
    let env_refs: Vec<&str> = envs.iter().map(String::as_str).collect();
    // The final binary's bits count: a script's own set-id bits do not.
    let (mode, uid, gid) = vfs::with(|fs| {
        let ino = fs.lookup(cwd, &resolved, true)?;
        fs.stat(ino).map(|stat| (stat.mode, stat.uid, stat.gid))
    })
    .and_then(Result::ok)
    .unwrap_or_default();
    let sandbox = crate::sandbox::Sandbox::for_program(&resolved);
    let trusted = !context.process.sandbox.is_active() && !sandbox.is_active();
    let cred = Arc::new(who.exec(mode, uid, gid, trusted));
    let loaded = match load_elf_into_space(
        &abi,
        &image,
        &arg_refs,
        &env_refs,
        &mut context.random,
        cwd,
        &who,
        &cred,
    ) {
        Ok(l) => l,
        Err(e) => return fail_exec(e),
    };

    let new_space = Arc::new(SharedAddressSpace { root: loaded.root });
    let old_space = sched::without_interrupts(|| {
        // Keep the process metadata and hardware page-table switch atomic with
        // respect to timer preemption. Otherwise a scheduler switch could see
        // a new Arc owner paired with the old `context.root` value.
        let old = core::mem::replace(&mut context.address_space, new_space);
        context.root = loaded.root;
        context.tls = 0;
        arch.switch_address_space(loaded.root, 0);
        old
    });
    // Dropping the old reference frees its page tables only if this was the
    // last vfork participant; otherwise the parent still owns the old space.
    drop(old_space);

    context.process.majflt = context.process.majflt.saturating_add(loaded.mapped_pages);
    context.process.resident_pages = loaded.mapped_pages;
    context.process.peak_pages = context.process.peak_pages.max(loaded.mapped_pages);
    context.process.files.lock().close_on_exec();
    context.process.signals.reset_caught_on_exec();
    // POSIX: execve() disables the alternate signal stack.
    context.process.signals.alt_stack = None;
    context.process.signals.alt_stack_depth = 0;
    context.process.clear_child_tid = 0;
    context.signal_frames.clear();
    // A new cursor, not a store: a vfork child still shares its parent's.
    context.process.mm = Arc::new(SpinLock::new(linux::Mm {
        brk_start: loaded.brk,
        brk_end: loaded.brk,
        mmap_top: loaded.mmap_top,
    }));
    context.process.executable = resolved.clone();
    // H7.6: the policy follows the executable, not the parent process.
    context.process.sandbox = sandbox;
    context.process.cred = cred;
    crate::process::set_cred(context.process.pid, &context.process.cred);
    {
        let mut table = PROC_TABLE.lock();
        table.set_image(context.process.pid, &resolved, &arg_refs);
        table.mark_exec(context.process.pid);
    }
    sched::wake(vfork_channel());
    let short = resolved.rsplit('/').next().unwrap_or(&resolved);
    context.name = String::from(short);
    sched::rename_current(short);
    *regs = arch.fresh_regs(loaded.entry, loaded.stack_pointer);
    SyscallResult {
        value: 0,
        exec: true,
    }
}
