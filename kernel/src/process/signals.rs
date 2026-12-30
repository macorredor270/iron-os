//! Foreground process groups, controlling terminals and signal delivery.

use super::*;

/// Changes the console's foreground process group. The requested group must
/// exist in the caller's session, matching the important `tcsetpgrp` rule.
pub fn set_terminal_foreground_group(caller_pid: u32, pgid: u32) -> Result<(), i64> {
    let table = PROC_TABLE.lock();
    table.foreground_group_allowed(caller_pid, pgid)?;
    // The console has no owning session: while another session's job holds it,
    // taking it (and so its keystrokes) is refused.
    let (_, _, sid) = table.ids(caller_pid);
    if table
        .group_session(crate::tty::foreground_group())
        .is_some_and(|holder| holder != sid)
    {
        return Err(EPERM);
    }
    crate::tty::set_foreground_group(pgid);
    Ok(())
}

/// Sends a terminal-generated signal to every live process in its foreground
/// process group. The scheduler wakeups happen after dropping the process lock.
pub fn signal_terminal_foreground_group(signal: u32) -> Result<(), i64> {
    let pgid = crate::tty::foreground_group();
    let targets = PROC_TABLE
        .lock()
        .signal_group(pgid, signal, kernel_signal_info(signal))?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    if signal == 18 {
        sched::wake(wait_channel());
        sched::wake(process_state_channel());
    }
    Ok(())
}

/// `siginfo` for signals the kernel generates itself (terminal keys, PTY
/// job control): `SI_KERNEL` with no sender.
fn kernel_signal_info(signal: u32) -> linux::SignalInfo {
    linux::SignalInfo {
        signal,
        code: 0x80,
        pid: 0,
        uid: 0,
    }
}

/// Sends a terminal-generated signal to a specific process group.
pub fn signal_process_group(pgid: u32, signal: u32) -> Result<(), i64> {
    let targets = PROC_TABLE
        .lock()
        .signal_group(pgid, signal, kernel_signal_info(signal))?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    if signal == 18 {
        sched::wake(wait_channel());
        sched::wake(process_state_channel());
    }
    Ok(())
}

/// Sets the foreground group of a PTY slave, enforcing the caller's session.
pub fn set_pty_foreground_group(
    caller_pid: u32,
    pty: &crate::pty::Pty,
    pgid: u32,
    blocked: u64,
    ignored: u64,
) -> Result<(), i64> {
    let (_, caller_group, sid) = PROC_TABLE.lock().ids(caller_pid);
    if pty.session_id() == 0 {
        return Err(ENOTTY);
    }
    if pty.session_id() != sid {
        return Err(EPERM);
    }
    let bit = 1u64 << (22 - 1);
    // Linux: a background caller that blocks or ignores SIGTTOU may change
    // the foreground group (job-control shells ignore it to do just that);
    // otherwise its group is stopped with SIGTTOU.
    if caller_group != pty.foreground_group() && blocked & bit == 0 && ignored & bit == 0 {
        let targets = PROC_TABLE
            .lock()
            .signal_group(caller_group, 22, kernel_signal_info(22))?; // SIGTTOU
        for tid in targets {
            if tid != 0 {
                sched::wake_thread(tid);
            }
        }
        return Err(EINTR);
    }
    PROC_TABLE
        .lock()
        .foreground_group_allowed(caller_pid, pgid)?;
    pty.set_foreground_group(pgid)
}

/// Enforces SIGTTIN for reads from a background PTY process group.
pub fn check_pty_read_foreground(
    pid: u32,
    foreground: u32,
    blocked: u64,
    ignored: u64,
) -> Result<(), i64> {
    let (_, pgid, _) = PROC_TABLE.lock().ids(pid);
    if foreground == 0 || pgid == foreground {
        return Ok(());
    }
    let bit = 1u64 << (21 - 1);
    if blocked & bit != 0 || ignored & bit != 0 {
        return Err(EIO);
    }
    let targets = PROC_TABLE
        .lock()
        .signal_group(pgid, 21, kernel_signal_info(21))?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    Err(EINTR)
}

/// Enforces TOSTOP/SIGTTOU for writes from a background PTY process group.
pub fn check_pty_write_foreground(
    pid: u32,
    foreground: u32,
    blocked: u64,
    ignored: u64,
    tostop: bool,
) -> Result<(), i64> {
    let (_, pgid, _) = PROC_TABLE.lock().ids(pid);
    if !tostop || foreground == 0 || pgid == foreground {
        return Ok(());
    }
    let bit = 1u64 << (22 - 1);
    // As in Linux, TOSTOP does not stop a writer that blocks or ignores
    // SIGTTOU: the write simply goes through.
    if blocked & bit != 0 || ignored & bit != 0 {
        return Ok(());
    }
    let targets = PROC_TABLE
        .lock()
        .signal_group(pgid, 22, kernel_signal_info(22))?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    Err(EINTR)
}

/// Acquires a PTY slave as the caller's controlling terminal (`TIOCSCTTY`).
pub fn attach_controlling_tty(
    process: &mut linux::Process,
    pty: &crate::pty::Pty,
) -> Result<(), i64> {
    let (_, _, sid) = PROC_TABLE.lock().ids(process.pid);
    if sid != process.pid {
        return Err(EPERM);
    }
    if process.controlling_tty.is_some() {
        return Err(EPERM);
    }
    let owner = pty.session_id();
    if owner != 0 && owner != sid {
        return Err(EPERM);
    }
    pty.set_session_id(sid);
    let (_, pgid, _) = PROC_TABLE.lock().ids(process.pid);
    pty.set_foreground_group(pgid)?;
    process.controlling_tty = Some(pty.id());
    Ok(())
}

/// True when a generated signal is neither blocked nor ignored by this task.
/// TTY reads use this to distinguish EINTR from an ignored/blocked VINTR byte.
/// True when a blocking user syscall must return to the syscall boundary so
/// `deliver_pending` can process a queued unblocked signal.
pub fn current_has_unblocked_signal() -> bool {
    let Some((pid, blocked, ignored)) = current_signal_state() else {
        return false;
    };
    PROC_TABLE
        .lock()
        .has_unblocked_signals(pid, blocked, ignored)
}

/// `(pid, blocked, ignored)` of the running process, also while a generic
/// syscall has moved `Context::process` out (see `Context::signal_view`).
fn current_signal_state() -> Option<(u32, u64, u64)> {
    let context = current()?;
    Some(context.signal_view.unwrap_or((
        context.process.pid,
        context.process.signals.blocked,
        context.process.signals.ignored_mask(),
    )))
}

pub fn current_signal_interrupts(signal: u32) -> bool {
    if !(1..=64).contains(&signal) {
        return false;
    }
    let Some((_, blocked, ignored)) = current_signal_state() else {
        return false;
    };
    let bit = 1u64 << (signal - 1);
    blocked & bit == 0 && ignored & bit == 0
}

/// Enforces the terminal job-control rule for a blocking read from the
/// controlling console. A background process group receives SIGTTIN; if that
/// signal is blocked or ignored, Linux reports EIO instead.
pub fn check_tty_read_foreground(
    pid: u32,
    blocked_signals: u64,
    ignored_signals: u64,
) -> Result<(), i64> {
    const SIGTTIN: u32 = 21;
    let (_, pgid, _) = PROC_TABLE.lock().ids(pid);
    if pgid == crate::tty::foreground_group() {
        return Ok(());
    }
    let bit = 1u64 << (SIGTTIN - 1);
    if blocked_signals & bit != 0 || ignored_signals & bit != 0 {
        return Err(EIO);
    }
    let targets = PROC_TABLE
        .lock()
        .signal_group(pgid, SIGTTIN, kernel_signal_info(SIGTTIN))?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    Err(EINTR)
}

pub(super) fn queue_signal(context: &Context, target: i32, signal: u32, code: i32) -> i64 {
    if signal > 64 {
        return -EINVAL;
    }
    let info = linux::SignalInfo {
        signal,
        code,
        pid: context.process.pid,
        uid: 0,
    };
    let targets = match PROC_TABLE
        .lock()
        .signal_targets(context.process.pid, target, signal, info)
    {
        Ok(targets) => targets,
        Err(error) => return -error,
    };
    if signal != 0 {
        for tid in targets {
            if tid != 0 {
                sched::wake_thread(tid);
            }
        }
        if signal == 18 {
            sched::wake(wait_channel());
            sched::wake(process_state_channel());
        }
    }
    0
}

/// Queues a signal at one thread (`tkill`) or at `tid` inside `tgid`
/// (`tgkill`). Fatal signals are handled per group, so killing one thread
/// still ends the process, as Linux does.
pub(super) fn queue_thread_signal(
    context: &Context,
    tgid: Option<u32>,
    tid: u32,
    signal: u32,
    code: i32,
) -> i64 {
    if tid == 0 {
        return -EINVAL;
    }
    let info = linux::SignalInfo {
        signal,
        code,
        pid: context.process.tgid,
        // Both ids are filled in by the table, from the sender's entry.
        uid: 0,
    };
    let target = match PROC_TABLE.lock().signal_thread(tid, tgid, signal, info) {
        Ok(thread_id) => thread_id,
        Err(error) => return -error,
    };
    sched::wake_thread(target);
    0
}

/// `rt_sigsuspend`: waits with a temporary mask until a handler is entered,
/// whose return restores the caller's own mask.
pub(super) fn suspend_until_signal(
    context: &mut Context,
    regs: &mut UserRegs,
    sys: Sys,
    args: [u64; 6],
) -> i64 {
    const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
    let mut mask = [0u8; 8];
    if args[1] != 8 {
        return -EINVAL;
    }
    if !context.copy_from_user(args[0], &mut mask) {
        return -EFAULT;
    }
    let caller_mask = context.process.signals.blocked;
    context.process.signals.blocked = u64::from_le_bytes(mask) & !UNBLOCKABLE;
    platform().set_syscall_return(regs, -EINTR);
    let pid = context.process.pid;
    loop {
        sched::wait_until_interruptible(
            process_state_channel(),
            || false,
            || {
                PROC_TABLE.lock().has_unblocked_signals(
                    pid,
                    context.process.signals.blocked,
                    context.process.signals.ignored_mask(),
                )
            },
        );
        // The result 0 keeps SA_RESTART from restarting this call.
        if deliver_pending(context, regs, 0, sys, args) {
            if let Some(frame) = context.signal_frames.last_mut() {
                frame.blocked_mask = caller_mask;
            }
            return -EINTR;
        }
    }
}

/// Delivers one pending signal before returning to user mode. Caught handlers
/// use a kernel-owned register frame plus an ABI return trampoline; SA_SIGINFO
/// and alternate stacks remain unsupported.
pub(super) fn deliver_pending(
    context: &mut Context,
    regs: &mut UserRegs,
    syscall_result: i64,
    sys: Sys,
    args: [u64; 6],
) -> bool {
    const SA_NODEFER: u64 = 0x4000_0000;
    const SA_RESETHAND: u64 = 0x8000_0000;
    const SA_SIGINFO: u64 = 0x0000_0004;
    const SA_ONSTACK: u64 = 0x0800_0000;
    const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
    let blocked = context.process.signals.blocked;
    let pending = PROC_TABLE
        .lock()
        .take_unblocked_signals(context.process.pid, blocked);
    for (signal, info) in pending {
        let action = context.process.signals.actions.lock()[signal as usize - 1];
        if action.handler == 1 {
            continue; // SIG_IGN
        }
        // SA_NOCLDSTOP: no SIGCHLD for a child that stopped or continued.
        if signal == 17 && matches!(info.code, 5 | 6) && action.flags & 1 != 0 {
            continue;
        }
        if action.handler == 0 {
            // Linux's default-ignored signals.
            if matches!(signal, 17 | 18 | 23 | 28 | 29) {
                continue;
            }
            if matches!(signal, 19..=22) {
                // A background TTY read is stopped by SIGTTIN. Once the shell
                // foregrounds the job and sends SIGCONT, restart that read so
                // it can consume input instead of surfacing a spurious EINTR.
                // A stop signal interrupts a blocking syscall. If the ABI can
                // restart it, the saved register frame must be applied after
                // SIGCONT; otherwise the wrapper would overwrite the rewound
                // PC/syscall number with EINTR and the child would exit early.
                let restart =
                    syscall_result == -EINTR && platform().restart_syscall(regs, sys, args);
                let pid = context.process.pid;
                let (stopped, parent) = {
                    let mut table = PROC_TABLE.lock();
                    let stopped = table.stop(pid, signal);
                    let parent = if stopped {
                        table.notify_parent(pid, 5) // CLD_STOPPED
                    } else {
                        None
                    };
                    (stopped, parent)
                };
                if stopped {
                    super::wake_parent(parent);
                    // Notify wait4(WUNTRACED), then sleep until SIGCONT or
                    // SIGKILL changes the process state and wakes this task.
                    sched::wake(wait_channel());
                    sched::wait_until(process_state_channel(), || {
                        !PROC_TABLE.lock().is_stopped(pid)
                    });
                }
                if restart {
                    // `SyscallResult.exec` tells the architecture entry stub
                    // to apply this modified register frame rather than write
                    // the original EINTR result back into the syscall-number
                    // register. The rewound instruction then retries read().
                    return true;
                }
                continue;
            }
            finish_group(128 + signal as i32, signal as i32);
        }

        let arch = platform();
        if super::translate_or_fault(context.root, action.handler, false).is_none()
            || super::translate_or_fault(context.root, action.restorer, false).is_none()
        {
            finish(128 + 11, 11); // SIGSEGV: invalid handler or restorer address.
        }
        // SA_RESTART is meaningful only for syscalls which report EINTR.
        // Rewind the actual syscall instruction and restore its number before
        // saving the interrupted register set for rt_sigreturn.
        if syscall_result == -EINTR && action.flags & 0x1000_0000 != 0 {
            // Architectures may opt into restart for an individual syscall.
            // Otherwise retain EINTR; never turn an unsupported restart into
            // a fabricated fault.
            let _ = arch.restart_syscall(regs, sys, args);
        }
        let siginfo = (action.flags & SA_SIGINFO != 0).then_some(info);
        // SA_ONSTACK switches stacks only when the handler is not already
        // running on the alternate stack (nested signals keep using it).
        let alt_stack =
            if action.flags & SA_ONSTACK != 0 && context.process.signals.alt_stack_depth == 0 {
                context.process.signals.alt_stack
            } else {
                None
            };
        let Some(frame) =
            arch.signal_frame(regs, signal as u64, action.restorer, siginfo, alt_stack)
        else {
            crate::process::log("[sig] frame build failed\n");
            finish(128 + 11, 11);
        };
        if !frame.bytes.is_empty() && !context.copy_to_user(frame.stack, &frame.bytes) {
            crate::process::log("[sig] frame copy failed\n");
            finish(128 + 11, 11);
        }
        context.signal_frames.push(SavedSignalFrame {
            regs: *regs,
            blocked_mask: context.process.signals.blocked,
            alt_stack: alt_stack.is_some(),
        });
        if alt_stack.is_some() {
            context.process.signals.alt_stack_depth += 1;
        }
        context.process.signals.blocked |= action.mask;
        if action.flags & SA_NODEFER == 0 {
            context.process.signals.blocked |= 1u64 << (signal - 1);
        }
        context.process.signals.blocked &= !UNBLOCKABLE;
        if action.flags & SA_RESETHAND != 0 {
            context.process.signals.actions.lock()[signal as usize - 1] =
                linux::SignalAction::default();
        }
        arch.setup_signal_handler(regs, signal as u64, action.handler, action.restorer, &frame);
        return true; // Linux delivers one handler per return-to-user boundary.
    }
    false
}
