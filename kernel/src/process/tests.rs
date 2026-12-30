//! Unit tests for the process table and process helpers.

use super::*;

#[test]
fn dynamic_interpreter_and_main_image_ranges_must_not_overlap() {
    let main_image = crate::elf::tests::tiny(crate::elf::EM_X86_64, true, 2);
    let loader_image = crate::elf::tests::tiny(crate::elf::EM_X86_64, true, 3);
    let main = elf::parse(&main_image, elf::EM_X86_64, true, 0, 1 << 47).unwrap();
    let loader_same = elf::parse(&loader_image, elf::EM_X86_64, true, 0, 1 << 47).unwrap();
    let loader_separate =
        elf::parse(&loader_image, elf::EM_X86_64, true, 0x20_0000, 1 << 47).unwrap();

    assert!(elf_images_overlap(&main, &loader_same));
    assert!(!elf_images_overlap(&main, &loader_separate));
    assert!(elf_image_overlaps_range(&main, 0x40_0000, 0x40_3000));
    assert!(!elf_image_overlaps_range(&main, 0x50_0000, 0x51_0000));
}

#[test]
fn splits_words_and_quotes() {
    assert_eq!(split_words(""), Vec::<String>::new());
    assert_eq!(split_words("  -l   /etc "), ["-l", "/etc"]);
    assert_eq!(
        split_words(r#"echo "hola mundo" 'ñ €'"#),
        ["echo", "hola mundo", "ñ €"]
    );
}

#[test]
fn loads_executables_from_vfs() {
    vfs::init(|| 0);
    vfs::with(|fs| {
        fs.write_file("/bin/real", b"\x7fELF", 0o755).unwrap();
        fs.write_file("/bin/plain", b"txt", 0o644).unwrap();
        fs.symlink(ROOT, "real", "/bin/alias").unwrap();
    });
    assert_eq!(
        load_executable("/bin/alias", ROOT, &Default::default())
            .unwrap()
            .0,
        "/bin/alias"
    );
    assert_eq!(
        load_executable("/bin/plain", ROOT, &Default::default()).err(),
        Some(EACCES)
    );
    assert_eq!(
        load_executable("/bin", ROOT, &Default::default()).err(),
        Some(EISDIR)
    );
    assert_eq!(
        load_executable("/bin/nope", ROOT, &Default::default()).err(),
        Some(ENOENT)
    );
}

#[test]
fn parses_shebangs_and_resolves_scripts() {
    assert_eq!(
        parse_shebang(b"#!/bin/sh\necho hi"),
        Some(("/bin/sh", None))
    );
    assert_eq!(
        parse_shebang(b"#! /bin/ironbox echo \r\n"),
        Some(("/bin/ironbox", Some("echo")))
    );
    assert_eq!(parse_shebang(b"#!   \n"), None);
    assert_eq!(parse_shebang(b"\x7fELF"), None);

    vfs::init(|| 0);
    vfs::with(|fs| {
        fs.write_file("/bin/interp", b"\x7fELF", 0o755).unwrap();
        fs.write_file("/tmp/run.sh", b"#!/bin/interp -x\n", 0o755)
            .unwrap();
    });
    let (path, argv, bin) = resolve_program(
        ROOT,
        "/tmp/run.sh",
        &[String::from("s"), String::from("a1")],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(path, "/bin/interp");
    assert_eq!(argv, ["/bin/interp", "-x", "/tmp/run.sh", "a1"]);
    assert_eq!(bin, b"\x7fELF");
}

#[test]
fn wait_options_accept_exit_stop_continue_and_nohang_events() {
    assert_eq!(validate_wait_options(0), Ok(()));
    assert_eq!(validate_wait_options(1), Ok(()));
    assert_eq!(validate_wait_options(2), Ok(()));
    assert_eq!(validate_wait_options(8), Ok(()));
    assert_eq!(validate_wait_options(1 | 2 | 8), Ok(()));
    assert_eq!(validate_wait_options(0x4000_0000), Err(ENOSYS));
    assert_eq!(validate_wait_options(4), Err(EINVAL));
}

#[test]
fn waitid_reports_how_a_child_ended() {
    let exited = |status| WaitEvent::Exited {
        pid: 11,
        status,
        tid: 2,
        rusage: RUsage::default(),
    };
    assert_eq!(exited(3 << 8).child_info(), (1, 3));
    assert_eq!(exited(15).child_info(), (2, 15));
    assert_eq!(exited(0x80 | 11).child_info(), (3, 11));
    let stopped = WaitEvent::Stopped {
        pid: 11,
        signal: 20,
    };
    assert_eq!(stopped.child_info(), (5, 20));
    assert_eq!(WaitEvent::Continued { pid: 11 }.child_info(), (6, 18));
}

#[test]
fn process_table_reports_stopped_and_continued_wait_events_once() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register(11, 10, 10, 10, 2, false, true);

    assert!(table.stop(11, 20));
    assert_eq!(
        table.find_wait_event(10, 10, -1, 2),
        Ok(Some(WaitEvent::Stopped {
            pid: 11,
            signal: 20
        }))
    );
    assert_eq!(
        table.consume_wait_event(
            10,
            WaitEvent::Stopped {
                pid: 11,
                signal: 20
            }
        ),
        Some(0)
    );
    assert_eq!(table.find_wait_event(10, 10, -1, 2), Ok(None));

    // `kill %1` on a stopped job: accepted, delivered after SIGCONT.
    let term = linux::SignalInfo::default();
    assert!(table.signal_targets(10, 11, 15, term).is_ok());
    assert!(table.signal_group(10, 15, term).is_ok());
    assert!(table.is_stopped(11));
    let tids = table
        .signal_targets(10, 11, 18, linux::SignalInfo::default())
        .unwrap();
    assert_eq!(tids, alloc::vec![2]);
    assert!(!table.is_stopped(11));
    assert!(table.has_unblocked_signals(11, 0, 0));
    assert_eq!(
        table.find_wait_event(10, 10, -1, 8),
        Ok(Some(WaitEvent::Continued { pid: 11 }))
    );
    assert_eq!(
        table.consume_wait_event(10, WaitEvent::Continued { pid: 11 }),
        Some(0)
    );
    assert_eq!(table.find_wait_event(10, 10, -1, 8), Ok(None));
}

#[test]
fn rusage_serializes_timeval_for_32_and_64_bit_abis() {
    let usage = RUsage {
        user_ticks: 125,
        system_ticks: 25,
        max_rss_kb: 8,
        minflt: 3,
        majflt: 1,
    };
    let bytes64 = encode_rusage(usage, 8, 100);
    assert_eq!(bytes64.len(), 144);
    assert_eq!(u64::from_le_bytes(bytes64[0..8].try_into().unwrap()), 1);
    assert_eq!(
        u64::from_le_bytes(bytes64[8..16].try_into().unwrap()),
        250_000
    );
    assert_eq!(u64::from_le_bytes(bytes64[16..24].try_into().unwrap()), 0);
    assert_eq!(
        u64::from_le_bytes(bytes64[24..32].try_into().unwrap()),
        250_000
    );
    assert_eq!(u64::from_le_bytes(bytes64[32..40].try_into().unwrap()), 8);
    assert_eq!(u64::from_le_bytes(bytes64[64..72].try_into().unwrap()), 3);
    assert_eq!(u64::from_le_bytes(bytes64[72..80].try_into().unwrap()), 1);
    let bytes32 = encode_rusage(usage, 4, 100);
    assert_eq!(bytes32.len(), 72);
    assert_eq!(u32::from_le_bytes(bytes32[0..4].try_into().unwrap()), 1);
    assert_eq!(
        u32::from_le_bytes(bytes32[4..8].try_into().unwrap()),
        250_000
    );
    assert_eq!(u32::from_le_bytes(bytes32[8..12].try_into().unwrap()), 0);
    assert_eq!(
        u32::from_le_bytes(bytes32[12..16].try_into().unwrap()),
        250_000
    );
    assert_eq!(u32::from_le_bytes(bytes32[16..20].try_into().unwrap()), 8);
    assert_eq!(u32::from_le_bytes(bytes32[32..36].try_into().unwrap()), 3);
    assert_eq!(u32::from_le_bytes(bytes32[36..40].try_into().unwrap()), 1);
}

#[test]
fn wait_event_status_matches_linux_stop_continue_encoding() {
    assert_eq!(
        WaitEvent::Stopped { pid: 9, signal: 20 }.status(),
        (20 << 8) | 0x7f
    );
    assert_eq!(WaitEvent::Continued { pid: 9 }.status(), 0xffff);
    assert_eq!(
        WaitEvent::Exited {
            pid: 9,
            status: 7 << 8,
            tid: 4,
            rusage: RUsage::default(),
        }
        .status(),
        7 << 8
    );
}

#[test]
fn process_groups_and_sessions_enforce_parent_and_session_rules() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register(11, 10, 10, 10, 2, false, true);
    table.register(12, 10, 10, 10, 3, false, true);

    assert_eq!(table.getpgid(10, 0), Ok(10));
    assert_eq!(table.getsid(10, 0), Ok(10));
    assert_eq!(table.getpgid(10, 999), Err(ESRCH));
    assert_eq!(table.getpgid(10, -1), Err(EINVAL));
    assert_eq!(table.getsid(10, -1), Err(EINVAL));

    // The parent can move an un-execed child to a new group or an
    // existing group in the same session.
    assert_eq!(table.setpgid(10, 11, 11), Ok(()));
    assert_eq!(table.getpgid(10, 11), Ok(11));
    assert_eq!(table.setpgid(10, 12, 11), Ok(()));
    assert_eq!(table.getpgid(10, 12), Ok(11));

    // Once the child has execed, its parent can no longer move it.
    table.mark_exec(11);
    assert_eq!(table.setpgid(10, 11, 0), Err(EACCES));

    // A session leader cannot change its process group.
    assert_eq!(table.setpgid(10, 10, 11), Err(EPERM));

    // A process that is not a group leader can start a new session.
    assert_eq!(table.setsid(12), Ok(12));
    assert_eq!(table.setsid(12), Err(EPERM));
    assert_eq!(table.setpgid(10, 12, 11), Err(EPERM));
    assert_eq!(table.getpgid(10, 12), Err(EPERM));
    assert_eq!(table.getsid(10, 12), Err(EPERM));
    assert_eq!(table.setsid(10), Err(EPERM));
}

#[test]
fn vfork_parent_is_released_only_after_exec_or_exit() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register(11, 10, 10, 10, 2, false, false);
    assert!(!table.vfork_done(11));
    table.mark_exec(11);
    assert!(table.vfork_done(11));

    table.register(12, 10, 10, 10, 3, false, false);
    assert!(!table.vfork_done(12));
    table.mark_exit(12, 0, 0, RUsage::default());
    assert!(table.vfork_done(12));

    // Unknown/removed children no longer keep a parent asleep.
    assert!(table.vfork_done(999));
}

#[test]
fn foreground_terminal_group_must_be_live_and_in_callers_session() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register(11, 10, 11, 10, 2, false, true);
    table.register(20, 0, 20, 20, 3, true, true);
    assert_eq!(table.foreground_group_allowed(10, 11), Ok(()));
    assert_eq!(table.foreground_group_allowed(10, 20), Err(EPERM));
    assert_eq!(table.foreground_group_allowed(10, 99), Err(EPERM));
    assert_eq!(table.foreground_group_allowed(10, 0), Err(EINVAL));
    table.entries[1].state = ProcState::Zombie {
        exit_code: 0,
        wait_status: 0,
        rusage: RUsage::default(),
    };
    assert_eq!(table.foreground_group_allowed(10, 11), Err(EPERM));
}

#[test]
fn process_table_queues_process_group_signals_and_respects_masks() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register(11, 10, 10, 10, 2, false, true);
    table.register(12, 10, 20, 10, 3, false, true);

    let info = linux::SignalInfo::default();
    let tids = table.signal_targets(10, 0, 10, info).unwrap();
    assert_eq!(tids, alloc::vec![1, 2]);
    assert!(table.has_unblocked_signals(10, 0, 0));
    assert!(!table.has_unblocked_signals(11, 1 << 9, 0));
    assert!(table.has_unblocked_signals(11, 0, 0));
    assert!(table.take_unblocked_signals(11, 1 << 9).is_empty());
    let pending = table.take_unblocked_signals(11, 0);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, 10);
    assert!(!table.has_unblocked_signals(11, 0, 0));
    assert_eq!(table.take_unblocked_signals(10, 0).len(), 1);

    assert_eq!(
        table.signal_targets(10, -20, 12, info).unwrap(),
        alloc::vec![3]
    );
    let pending = table.take_unblocked_signals(12, 0);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, 12);
    assert_eq!(table.signal_targets(10, 99, 12, info), Err(ESRCH));
    assert_eq!(table.signal_targets(10, 11, 65, info), Err(EINVAL));
}

#[test]
fn process_table_waits_and_reparents_orphans() {
    let mut t = ProcTable::new();
    t.register(10, 0, 10, 10, 1, true, true);
    t.register(11, 10, 10, 10, 2, false, true);
    t.register(12, 10, 20, 10, 3, false, true);
    assert_eq!(t.ids(11), (10, 10, 10));
    assert_eq!(t.find_waitable(10, 10, -1), Ok(None));
    assert_eq!(t.find_waitable(11, 10, -1), Err(ECHILD));

    t.mark_exit(
        11,
        7,
        7 << 8,
        RUsage {
            user_ticks: 25,
            system_ticks: 3,
            ..RUsage::default()
        },
    );
    assert_eq!(t.find_waitable(10, 10, 12), Ok(None));
    assert_eq!(t.find_waitable(10, 10, 11), Ok(Some((11, 7 << 8, 2))));
    assert_eq!(
        t.find_wait_event(10, 10, 11, 0),
        Ok(Some(WaitEvent::Exited {
            pid: 11,
            status: 7 << 8,
            tid: 2,
            rusage: RUsage {
                user_ticks: 25,
                system_ticks: 3,
                ..RUsage::default()
            },
        }))
    );
    // The exit queued SIGCHLD (CLD_EXITED) at the parent, which ignores it by default.
    let default_ignored = linux::SignalState::default().ignored_mask();
    assert!(!t.has_unblocked_signals(10, 0, default_ignored));
    let queued = t.take_unblocked_signals(10, 0);
    assert_eq!(queued.len(), 1);
    assert_eq!(
        (queued[0].0, queued[0].1.code, queued[0].1.pid),
        (17, 1, 11)
    );
    // Looking at the zombie does not consume it; only a successful wait reaps it.
    assert_eq!(t.find_waitable(10, 10, 11), Ok(Some((11, 7 << 8, 2))));
    assert_eq!(t.reap(10, 11), Some(2));
    assert_eq!(t.find_waitable(10, 10, 11), Err(ECHILD));
    // Only child 12 remains, in pgid 20.
    assert_eq!(t.find_waitable(10, 10, -20), Ok(None));
    // If parent 10 exits while child 12 is still running, 12 becomes auto-reap orphan.
    t.mark_exit(10, 0, 0, RUsage::default());
    assert_eq!(t.take_run_exit(10), Some((0, 1)));
    t.mark_exit(12, 3, 3 << 8, RUsage::default());
    assert!(t.entries.is_empty());
}

#[test]
fn thread_group_entries_share_the_leader_and_are_not_waitable() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register_thread(11, 10, 0, 10, 10, 2);
    assert_eq!(table.tgid_of(11), Some(10));
    // A sibling thread is not a child of anyone, so it never reports a wait
    // event and the leader is still running.
    assert_eq!(table.find_waitable(0, 10, -1), Ok(None));

    let info = linux::SignalInfo {
        signal: 12,
        code: -6,
        pid: 1,
        uid: 0,
    };
    // kill(10) targets the group leader once, not every thread.
    assert_eq!(
        table.signal_targets(10, 10, 12, info).unwrap(),
        alloc::vec![1]
    );
    // tgkill reaches one thread and validates the group it belongs to.
    assert_eq!(table.signal_thread(11, Some(10), 12, info).unwrap(), 2);
    assert_eq!(table.signal_thread(11, Some(99), 12, info), Err(ESRCH));

    // exit() on a thread removes its entry; the leader keeps its own.
    assert!(!table.exit_thread(11));
    assert_eq!(table.tgid_of(11), None);
    assert_eq!(table.find_waitable(0, 10, -1), Ok(None));
    table.mark_exit(10, 0, 0, RUsage::default());
    assert_eq!(table.take_run_exit(10), Some((0, 1)));
}

#[test]
fn signals_do_not_cross_users_and_carry_the_real_uid() {
    let user = |id| {
        Arc::new(crate::cred::Cred {
            ruid: id,
            euid: id,
            suid: id,
            ..Default::default()
        })
    };
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    table.register(11, 0, 11, 11, 2, true, true);
    table.set_cred(10, &user(1000));
    table.set_cred(11, &user(1001));
    let info = linux::SignalInfo {
        signal: 15,
        code: 0,
        pid: 10,
        uid: 0,
    };
    assert_eq!(table.signal_targets(10, 11, 15, info), Err(EPERM));
    assert_eq!(table.signal_thread(11, None, 15, info), Err(EPERM));
    assert!(table.signal_thread(10, None, 15, info).is_ok());
}

#[test]
fn a_leader_still_running_after_the_group_exit_is_killed() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    assert!(!table.has_unblocked_signals(10, 0, 0));
    // Another thread's `exit_group` records the leader's status before the
    // leader has run again, and the parent may reap it first.
    table.mark_exit(10, 0, 0, RUsage::default());
    assert!(table.has_unblocked_signals(10, !0, 0));
    assert_eq!(table.take_run_exit(10), Some((0, 1)));
    assert!(table.has_unblocked_signals(10, !0, 0));
    assert_eq!(table.take_unblocked_signals(10, !0)[0].0, 9);
}

#[test]
fn a_group_reports_its_session_only_while_alive() {
    let mut table = ProcTable::new();
    table.register(10, 0, 10, 10, 1, true, true);
    assert_eq!(table.group_session(10), Some(10));
    assert_eq!(table.group_session(11), None);
}
