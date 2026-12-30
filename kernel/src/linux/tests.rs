//! Unit tests of the Linux system-call layer (`super`).

use super::*;
extern crate std;
use std::collections::BTreeMap;
use std::vec::Vec;

/// Held by the tests that read or change the mode of the one console.
static CONSOLE_MODE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Fake user space: a sparse page map plus a captured console.
#[derive(Default)]
struct Fake {
    pages: BTreeMap<u64, [u8; 4096]>,
    console: Vec<u8>,
    word: usize,
    /// A page another thread takes between the free-range check and the claim.
    raced: Option<u64>,
}

impl Fake {
    fn new(word: usize) -> Self {
        Self {
            word,
            ..Default::default()
        }
    }
    fn poke(&mut self, address: u64, data: &[u8]) {
        assert!(self.copy_to_user(address, data));
    }
}

impl UserSpace for Fake {
    fn copy_from_user(&mut self, address: u64, buffer: &mut [u8]) -> bool {
        for (index, byte) in buffer.iter_mut().enumerate() {
            let at = address + index as u64;
            match self.pages.get(&(at & !4095)) {
                Some(page) => *byte = page[(at & 4095) as usize],
                None => return false,
            }
        }
        true
    }
    fn copy_to_user(&mut self, address: u64, data: &[u8]) -> bool {
        for (index, byte) in data.iter().enumerate() {
            let at = address + index as u64;
            match self.pages.get_mut(&(at & !4095)) {
                Some(page) => page[(at & 4095) as usize] = *byte,
                None => return false,
            }
        }
        true
    }
    fn map_anonymous(&mut self, address: u64, length: u64, _: bool, _: bool) -> bool {
        // Like the kernel: pages that are already mapped stay as they are.
        for page in (address..address + length).step_by(4096) {
            self.pages.entry(page).or_insert([0; 4096]);
        }
        true
    }
    fn reserve_anonymous(&mut self, address: u64, length: u64, _: bool, _: bool, _: bool) -> bool {
        if let Some(page) = self.raced.take() {
            self.pages.insert(page, [7; 4096]);
        }
        let taken = (address..address + length)
            .step_by(4096)
            .any(|page| self.pages.contains_key(&page));
        !taken && self.map_anonymous(address, length, true, false)
    }
    fn unmap(&mut self, address: u64, length: u64) {
        for page in (address..address + length).step_by(4096) {
            self.pages.remove(&page);
        }
    }
    fn protect(&mut self, address: u64, length: u64, _: bool, _: bool, _: bool) -> bool {
        for page in (address..address + length).step_by(4096) {
            if !self.pages.contains_key(&page) {
                return false;
            }
        }
        true
    }
    fn user_mapped(&self, address: u64) -> bool {
        self.pages.contains_key(&(address & !4095))
    }
    fn console_write(&mut self, bytes: &[u8]) {
        self.console.extend_from_slice(bytes);
    }
    fn console_read(&mut self, _: &Process, _: &mut [u8], _: bool) -> Result<usize, i64> {
        Ok(0)
    }
    fn uptime_ns(&self) -> u64 {
        1_500_000_000
    }
    fn random(&mut self) -> u64 {
        0x0123_4567_89ab_cdef
    }
    fn machine(&self) -> &'static str {
        "x86_64"
    }
    fn word(&self) -> usize {
        self.word
    }
    fn stack_size(&self) -> u64 {
        8 << 20
    }
    fn user_range(&self) -> (u64, u64) {
        (0x1000, 0x7fff_ffff_f000)
    }
    fn stat_layout(&self) -> StatLayout {
        if self.word == 8 {
            StatLayout::X86_64
        } else {
            StatLayout::I386Stat64
        }
    }
    fn physical_address(&self, address: u64) -> Option<u64> {
        // The fake maps identity, so a mapped page has a physical address.
        self.pages
            .contains_key(&(address & !4095))
            .then_some(address)
    }
}

fn process() -> Process {
    Process {
        mm: Arc::new(SpinLock::new(Mm {
            brk_start: 0x60_0000,
            brk_end: 0x60_0000,
            mmap_top: 0x7f00_0000_0000,
        })),
        ..Process::new(7, "/bin/test")
    }
}

fn call(p: &mut Process, user: &mut Fake, sys: Sys, args: [u64; 6]) -> i64 {
    match dispatch(p, user, sys, args) {
        Outcome::Return(value) => value,
        Outcome::Exit(_) => panic!("unexpected exit"),
    }
}

fn timespec_poke(user: &mut Fake, address: u64, seconds: i64, nanoseconds: i64) {
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&seconds.to_le_bytes());
    raw[8..16].copy_from_slice(&nanoseconds.to_le_bytes());
    user.poke(address, &raw);
}

fn itimerspec_poke(user: &mut Fake, address: u64, interval: (i64, i64), value: (i64, i64)) {
    timespec_poke(user, address, interval.0, interval.1);
    timespec_poke(user, address + 16, value.0, value.1);
}

fn itimerspec_read(user: &mut Fake, address: u64) -> ((i64, i64), (i64, i64)) {
    let mut raw = [0u8; 32];
    assert!(user.copy_from_user(address, &mut raw));
    let read = |offset: usize| {
        (
            i64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap()),
            i64::from_le_bytes(raw[offset + 8..offset + 16].try_into().unwrap()),
        )
    };
    (read(0), read(16))
}

#[test]
fn nanosleep_rejects_bad_requests_without_sleeping() {
    let mut user = Fake::new(8);
    let mut process = process();
    assert!(user.map_anonymous(0x1000, 4096, true, false));
    timespec_poke(&mut user, 0x1000, 0, 1_000_000_000);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Nanosleep,
            [0x1000, 0, 0, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(&mut process, &mut user, Sys::Nanosleep, [0, 0, 0, 0, 0, 0]),
        -EFAULT
    );

    timespec_poke(&mut user, 0x1000, 0, 10);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::ClockNanosleep,
            [8, 0, 0x1000, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::ClockNanosleep,
            [1, 2, 0x1000, 0, 0, 0]
        ),
        -EINVAL
    );
}

#[test]
fn clock_nanosleep_accepts_deadlines_already_in_the_past() {
    let mut user = Fake::new(8);
    let mut process = process();
    assert!(user.map_anonymous(0x1000, 4096, true, false));
    // Uptime is 1.5 s: an absolute deadline of 1 s needs no sleep.
    timespec_poke(&mut user, 0x1000, 1, 0);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::ClockNanosleep,
            [1, 1, 0x1000, 0, 0, 0]
        ),
        0
    );
}

/// i386 `timerfd_settime64`/`timerfd_gettime64`: each `timespec` is 16
/// bytes even though the ABI word is 4, so `it_value` starts at offset 16.
#[test]
fn timerfd_time64_on_a_32_bit_abi_uses_16_byte_timespecs() {
    let mut user = Fake::new(4);
    let mut process = process();
    assert!(user.map_anonymous(0x1000, 4096, true, false));
    assert!(user.map_anonymous(0x2000, 4096, true, false));
    let fd = call(
        &mut process,
        &mut user,
        Sys::TimerfdCreate,
        [1, 0, 0, 0, 0, 0],
    );
    assert!(fd >= 0);
    let fd = fd as u64;

    itimerspec_poke(&mut user, 0x1000, (0, 10_000_000), (0, 20_000_000));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdSettime64,
            [fd, 0, 0x1000, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdGettime64,
            [fd, 0x2000, 0, 0, 0, 0]
        ),
        0
    );
    let (interval, remaining) = itimerspec_read(&mut user, 0x2000);
    assert_eq!(interval, (0, 10_000_000));
    assert_eq!(remaining, (0, 20_000_000));
}

#[test]
fn timerfd_reports_interval_and_remaining_time() {
    let mut user = Fake::new(8);
    let mut process = process();
    assert!(user.map_anonymous(0x1000, 4096, true, false));
    let fd = call(
        &mut process,
        &mut user,
        Sys::TimerfdCreate,
        [1, 0, 0, 0, 0, 0],
    );
    assert!(fd >= 0);
    let fd = fd as u64;

    itimerspec_poke(&mut user, 0x1000, (0, 10_000_000), (0, 20_000_000));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdSettime,
            [fd, 0, 0x1000, 0, 0, 0]
        ),
        0
    );
    assert!(user.map_anonymous(0x2000, 4096, true, false));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdGettime,
            [fd, 0x2000, 0, 0, 0, 0]
        ),
        0
    );
    let (interval, remaining) = itimerspec_read(&mut user, 0x2000);
    assert_eq!(interval, (0, 10_000_000));
    assert_eq!(remaining, (0, 20_000_000));

    // Disarm.
    itimerspec_poke(&mut user, 0x1000, (0, 10_000_000), (0, 0));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdSettime,
            [fd, 0, 0x1000, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdGettime,
            [fd, 0x2000, 0, 0, 0, 0]
        ),
        0
    );
    assert_eq!(itimerspec_read(&mut user, 0x2000).1, (0, 0));
}

#[test]
fn timerfd_read_reports_due_expirations() {
    let mut user = Fake::new(8);
    let mut process = process();
    assert!(user.map_anonymous(0x1000, 4096, true, false));
    // TFD_NONBLOCK so the disarmed read reports EAGAIN instead of sleeping.
    let fd = call(
        &mut process,
        &mut user,
        Sys::TimerfdCreate,
        [1, 2048, 0, 0, 0, 0],
    );
    assert!(fd >= 0);
    let fd = fd as u64;

    // Absolute MONOTONIC deadline of 1 s, already behind the 1.5 s uptime.
    itimerspec_poke(&mut user, 0x1000, (0, 0), (1, 0));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::TimerfdSettime,
            [fd, 1, 0x1000, 0, 0, 0]
        ),
        0
    );
    assert!(user.map_anonymous(0x2000, 4096, true, false));
    assert_eq!(
        call(&mut process, &mut user, Sys::Read, [fd, 0x2000, 8, 0, 0, 0]),
        8
    );
    let mut count = [0u8; 8];
    assert!(user.copy_from_user(0x2000, &mut count));
    assert_eq!(u64::from_le_bytes(count), 1);
    // The one-shot timer is disarmed after firing.
    assert_eq!(
        call(&mut process, &mut user, Sys::Read, [fd, 0x2000, 8, 0, 0, 0]),
        -EAGAIN
    );
}

#[test]
fn eventfd_supports_counter_and_semaphore_modes() {
    let mut user = Fake::new(8);
    let mut process = process();
    user.map_anonymous(0x40_0000, 4096, true, false);
    let counter = call(
        &mut process,
        &mut user,
        Sys::Eventfd2,
        [5, 0x800, 0, 0, 0, 0],
    );
    assert!(counter >= 3);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [counter as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        8
    );
    let mut bytes = [0u8; 8];
    assert!(user.copy_from_user(0x40_0000, &mut bytes));
    assert_eq!(u64::from_le_bytes(bytes), 5);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [counter as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        -EAGAIN
    );
    user.poke(0x40_0000, &9u64.to_le_bytes());
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Write,
            [counter as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        8
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [counter as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        8
    );
    assert!(user.copy_from_user(0x40_0000, &mut bytes));
    assert_eq!(u64::from_le_bytes(bytes), 9);

    let semaphore = call(
        &mut process,
        &mut user,
        Sys::Eventfd2,
        [2, 0x801, 0, 0, 0, 0],
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [semaphore as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        8
    );
    assert!(user.copy_from_user(0x40_0000, &mut bytes));
    assert_eq!(u64::from_le_bytes(bytes), 1);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [semaphore as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        8
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [semaphore as u64, 0x40_0000, 8, 0, 0, 0]
        ),
        -EAGAIN
    );
}

#[test]
fn clock_getres_reports_native_and_time64_timespec_layouts() {
    for (word, sys, expected_size) in [
        (8usize, Sys::ClockGetres, 16usize),
        (4usize, Sys::ClockGetres, 8usize),
        (4usize, Sys::ClockGetres64, 16usize),
    ] {
        let mut user = Fake::new(word);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        assert_eq!(
            call(&mut process, &mut user, sys, [1, 0x40_0100, 0, 0, 0, 0]),
            0
        );
        let mut raw = [0u8; 16];
        assert!(user.copy_from_user(0x40_0100, &mut raw[..expected_size]));
        if expected_size == 8 {
            assert_eq!(i32::from_le_bytes(raw[..4].try_into().unwrap()), 0);
            assert_eq!(i32::from_le_bytes(raw[4..8].try_into().unwrap()), 1);
        } else {
            assert_eq!(i64::from_le_bytes(raw[..8].try_into().unwrap()), 0);
            assert_eq!(i64::from_le_bytes(raw[8..16].try_into().unwrap()), 1);
        }
        assert_eq!(
            call(&mut process, &mut user, sys, [2, 0x40_0100, 0, 0, 0, 0]),
            -EINVAL
        );
        assert_eq!(call(&mut process, &mut user, sys, [1, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(&mut process, &mut user, sys, [1, 0x50_0000, 0, 0, 0, 0]),
            -EFAULT
        );
    }
}

#[test]
fn epoll_level_triggered_repeats_until_descriptor_is_drained() {
    const EPOLLIN: u32 = 0x001;
    let mut user = Fake::new(8);
    let mut process = process();
    user.map_anonymous(0x40_0000, 4096, true, false);
    let epfd = call(&mut process, &mut user, Sys::EpollCreate1, [0; 6]);
    let eventfd = call(&mut process, &mut user, Sys::Eventfd2, [0; 6]);
    let mut event = [0u8; 12];
    event[..4].copy_from_slice(&EPOLLIN.to_le_bytes());
    event[4..].copy_from_slice(&0x55aa_u64.to_le_bytes());
    user.poke(0x40_0100, &event);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollCtl,
            [epfd as u64, 1, eventfd as u64, 0x40_0100, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 1, 0, 0, 0]
        ),
        0
    );
    user.poke(0x40_0300, &5u64.to_le_bytes());
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Write,
            [eventfd as u64, 0x40_0300, 8, 0, 0, 0]
        ),
        8
    );
    for _ in 0..2 {
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 1, 0, 0, 0]
            ),
            1
        );
        let mut returned = [0u8; 12];
        assert!(user.copy_from_user(0x40_0200, &mut returned));
        assert_eq!(
            u32::from_le_bytes(returned[..4].try_into().unwrap()),
            EPOLLIN
        );
        assert_eq!(
            u64::from_le_bytes(returned[4..].try_into().unwrap()),
            0x55aa
        );
    }
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [eventfd as u64, 0x40_0300, 8, 0, 0, 0]
        ),
        8
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 1, 0, 0, 0]
        ),
        0
    );
}

#[test]
fn epoll_ctl_wait_edge_triggered_and_oneshot() {
    const EPOLLIN: u32 = 0x001;
    const EPOLLET: u32 = 1 << 31;
    const EPOLLONESHOT: u32 = 1 << 30;
    const ADD: u64 = 1;
    const DEL: u64 = 2;
    const MOD: u64 = 3;

    let mut user = Fake::new(8);
    let mut process = process();
    user.map_anonymous(0x40_0000, 4096, true, false);
    let epfd = call(&mut process, &mut user, Sys::EpollCreate1, [0; 6]);
    let eventfd = call(&mut process, &mut user, Sys::Eventfd2, [0; 6]);
    assert!(epfd >= 3);
    assert!(eventfd >= 3);

    let make_event = |events: u32, data: u64| {
        let mut raw = [0u8; 12];
        raw[..4].copy_from_slice(&events.to_le_bytes());
        raw[4..].copy_from_slice(&data.to_le_bytes());
        raw
    };
    let edge_data = 0x1122_3344_5566_7788;
    user.poke(0x40_0100, &make_event(EPOLLIN | EPOLLET, edge_data));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollCtl,
            [epfd as u64, ADD, eventfd as u64, 0x40_0100, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 4, 0, 0, 0]
        ),
        0
    );

    user.poke(0x40_0300, &7u64.to_le_bytes());
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Write,
            [eventfd as u64, 0x40_0300, 8, 0, 0, 0]
        ),
        8
    );
    let epoch = crate::files::poll_epoch();
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 4, 0, 0, 0]
        ),
        1
    );
    let mut returned = [0u8; 12];
    user.copy_from_user(0x40_0200, &mut returned);
    assert_eq!(
        u32::from_le_bytes(returned[..4].try_into().unwrap()),
        EPOLLIN
    );
    assert_eq!(
        u64::from_le_bytes(returned[4..].try_into().unwrap()),
        edge_data
    );
    // Edge-triggered readiness is delivered once until a new wake epoch.
    let again = call(
        &mut process,
        &mut user,
        Sys::EpollWait,
        [epfd as u64, 0x40_0200, 4, 0, 0, 0],
    );
    // The epoch is global, so tests running in parallel may legitimately bump it.
    assert!(again == 0 || crate::files::poll_epoch() != epoch);

    // MOD rearms one-shot even while the target remains ready.
    user.poke(0x40_0100, &make_event(EPOLLIN | EPOLLONESHOT, 0xaabb_ccdd));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollCtl,
            [epfd as u64, MOD, eventfd as u64, 0x40_0100, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 4, 0, 0, 0]
        ),
        1
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 4, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollCtl,
            [epfd as u64, MOD, eventfd as u64, 0x40_0100, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 4, 0, 0, 0]
        ),
        1
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollCtl,
            [epfd as u64, DEL, eventfd as u64, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollWait,
            [epfd as u64, 0x40_0200, 4, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [epfd as u64, 0x40_0400, 8, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::EpollCtl,
            [eventfd as u64, ADD, eventfd as u64, 0x40_0100, 0, 0]
        ),
        -EINVAL
    );
}

#[test]
fn private_file_mmap_copies_vfs_data_and_zero_fills_the_tail() {
    let (mut user, mut p) = file_setup(8);
    let contents = b"ELF-DYNAMIC-SEGMENT";
    crate::vfs::with(|fs| fs.write_file("/libmap.so", contents, 0o755))
        .unwrap()
        .unwrap();
    let path = put_path(&mut user, 0x40_0000, "/libmap.so");
    let fd = call(&mut p, &mut user, Sys::Openat, [CWD, path, 0, 0, 0, 0]);
    assert_eq!(fd, 3);
    let address = call(
        &mut p,
        &mut user,
        Sys::Mmap,
        [0, 4096, 1, 0x02, fd as u64, 0],
    );
    assert!(address > 0);
    let mut mapped = [0xffu8; 64];
    assert!(user.copy_from_user(address as u64, &mut mapped));
    assert_eq!(&mapped[..contents.len()], contents);
    assert!(mapped[contents.len()..].iter().all(|byte| *byte == 0));
    assert_eq!(
        call(&mut p, &mut user, Sys::Close, [fd as u64, 0, 0, 0, 0, 0]),
        0
    );
}

#[test]
fn futex_validates_words_bitsets_and_shared_keys() {
    let mut user = Fake::new(8);
    let mut process = process();
    user.map_anonymous(0x40_0000, 4096, true, false);
    user.poke(0x40_0000, &7u32.to_le_bytes());
    const PRIVATE: u64 = 128;
    const WAIT: u64 = 0;
    const WAKE: u64 = 1;
    const CMP_REQUEUE: u64 = 4;
    const WAIT_BITSET: u64 = 9;
    const WAKE_BITSET: u64 = 10;
    // A value mismatch returns EAGAIN for private (tgid-keyed) and shared
    // (physically keyed) futexes alike, so no thread ever sleeps needlessly.
    for operation in [PRIVATE | WAIT, WAIT] {
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Futex,
                [0x40_0000, operation, 8, 0, 0, 0]
            ),
            -EAGAIN
        );
    }
    // Wakes without waiters are no-ops, including the bitset form.
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, PRIVATE | WAKE, 1, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, PRIVATE | WAKE_BITSET, 1, 0, 0, 1]
        ),
        0
    );
    // Unaligned addresses and empty bitsets are invalid.
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0001, PRIVATE | WAKE, 1, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, WAIT_BITSET, 7, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, PRIVATE | WAKE_BITSET, 1, 0, 0, 0]
        ),
        -EINVAL
    );
    // Requeue needs a mapped second address, and the compare variant checks
    // the word before moving anybody.
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, PRIVATE | CMP_REQUEUE, 0, 0, 0x50_0000, 7]
        ),
        -EFAULT
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, PRIVATE | CMP_REQUEUE, 0, 0, 0x40_0000, 9]
        ),
        -EAGAIN
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Futex,
            [0x40_0000, PRIVATE | CMP_REQUEUE, 0, 0, 0x40_0000, 7]
        ),
        0
    );
}

#[test]
fn termios_get_set_supports_canonical_and_minimal_raw_modes() {
    let _mode = CONSOLE_MODE.lock().unwrap_or_else(|e| e.into_inner());
    // The test process is in no process group, so the console must have no owner.
    crate::tty::set_foreground_group(0);
    let mut user = Fake::new(8);
    let mut process = process();
    user.map_anonymous(0x40_0000, 4096, true, false);

    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [0, 0x5401, 0x40_0000, 0, 0, 0]
        ),
        0
    );
    let mut raw = [0u8; 36];
    assert!(user.copy_from_user(0x40_0000, &mut raw));
    let lflag = u32::from_le_bytes(raw[12..16].try_into().unwrap());
    assert_eq!(lflag & crate::tty::ICANON, crate::tty::ICANON);
    assert_eq!(lflag & crate::tty::ECHO, crate::tty::ECHO);

    // Toggle only supported local flags: noncanonical read, no echo.
    raw[12..16].copy_from_slice(&0u32.to_le_bytes());
    assert!(user.copy_to_user(0x40_0000, &raw));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [0, 0x5402, 0x40_0000, 0, 0, 0]
        ),
        0
    );
    assert_eq!(crate::tty::get_termios().lflag, 0);

    // ISIG is supported for the controlling foreground process group.
    raw[12..16].copy_from_slice(&crate::tty::ISIG.to_le_bytes());
    assert!(user.copy_to_user(0x40_0000, &raw));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [0, 0x5402, 0x40_0000, 0, 0, 0]
        ),
        0
    );
    assert_eq!(crate::tty::get_termios().lflag, crate::tty::ISIG);
    raw[12..16].copy_from_slice(&0u32.to_le_bytes());
    raw[22] = 1; // VTIME
    assert!(user.copy_to_user(0x40_0000, &raw));
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [0, 0x5402, 0x40_0000, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [0, 0x5401, 0x90_0000, 0, 0, 0]
        ),
        -EFAULT
    );

    // Reset the global console state for other tests.
    let defaults = crate::tty::Termios::default_console();
    crate::tty::set_termios(defaults).unwrap();
}

#[test]
fn signal_state_distinguishes_ignored_default_and_caught_actions() {
    let mut state = SignalState::default();
    let default_ignored = (1 << (17 - 1)) | (1 << (18 - 1)) | (1 << (23 - 1));
    assert_eq!(state.ignored_mask() & default_ignored, default_ignored);
    state.actions.lock()[9].handler = 1; // SIGUSR1 explicitly ignored.
    state.actions.lock()[11].handler = 0x1234; // SIGUSR2 caught.
    state.actions.lock()[12].handler = 2; // SIGPIPE caught.
    let ignored = state.ignored_mask();
    assert_ne!(ignored & (1 << 9), 0);
    assert_eq!(ignored & (1 << 11), 0);
    assert_eq!(ignored & (1 << 12), 0);
    // The threads of a group see one table; exec leaves them theirs.
    let sibling = state.clone();
    state.reset_caught_on_exec();
    assert_eq!(state.actions.lock()[9].handler, 1);
    assert_eq!(state.actions.lock()[11].handler, 0);
    assert_eq!(state.actions.lock()[12].handler, 0);
    assert_eq!(sibling.actions.lock()[11].handler, 0x1234);
}

#[test]
fn signal_actions_and_masks_round_trip_for_64_and_32_bit_abis() {
    const SA_RESTORER: u64 = 0x0400_0000;
    const SA_SIGINFO: u64 = 0x0000_0004;
    const SA_ONSTACK: u64 = 0x0800_0000;
    const SIGKILL_BIT: u64 = 1 << (9 - 1);
    const SIGSTOP_BIT: u64 = 1 << (19 - 1);

    for word in [8usize, 4] {
        let mut user = Fake::new(word);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);

        let encode_word = |value: u64| {
            if word == 8 {
                value.to_le_bytes().to_vec()
            } else {
                (value as u32).to_le_bytes().to_vec()
            }
        };
        let mut action = Vec::new();
        action.extend_from_slice(&encode_word(1)); // SIG_IGN
        action.extend_from_slice(&encode_word(0));
        action.extend_from_slice(&encode_word(0));
        action.extend_from_slice(&0u64.to_le_bytes());
        user.poke(0x40_0000, &action);

        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigaction,
                [13, 0x40_0000, 0x40_0100, 8, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals.actions.lock()[12].handler, 1);
        let mut previous_handler = [0u8; 8];
        assert!(user.copy_from_user(0x40_0100, &mut previous_handler));
        assert_eq!(u64::from_le_bytes(previous_handler), 0);

        // Install a one-argument user handler with an explicit restorer.
        let mut action = Vec::new();
        action.extend_from_slice(&encode_word(0x40_0200));
        action.extend_from_slice(&encode_word(SA_RESTORER));
        action.extend_from_slice(&encode_word(0x40_0300));
        action.extend_from_slice(&(1u64 << 11).to_le_bytes());
        user.poke(0x40_0000, &action);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigaction,
                [10, 0x40_0000, 0, 8, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals.actions.lock()[9].handler, 0x40_0200);
        assert_eq!(process.signals.actions.lock()[9].restorer, 0x40_0300);
        assert_eq!(process.signals.actions.lock()[9].mask, 1 << 11);

        // SA_SIGINFO and SA_ONSTACK are accepted now that delivery supports them.
        let mut advanced = action.clone();
        let flag_offset = word;
        advanced[flag_offset..flag_offset + word]
            .copy_from_slice(&encode_word(SA_RESTORER | SA_SIGINFO | SA_ONSTACK));
        user.poke(0x40_0000, &advanced);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigaction,
                [10, 0x40_0000, 0, 8, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals.actions.lock()[9].handler, 0x40_0200);
        assert_ne!(process.signals.actions.lock()[9].flags & SA_SIGINFO, 0);

        // Block SIGUSR1 while ensuring SIGKILL and SIGSTOP stay unblockable.
        let requested = (1u64 << 9) | SIGKILL_BIT | SIGSTOP_BIT;
        user.poke(0x40_0080, &requested.to_le_bytes());
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigprocmask,
                [0, 0x40_0080, 0x40_0090, 8, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals.blocked, 1 << 9);
        let mut old_mask = [0u8; 8];
        assert!(user.copy_from_user(0x40_0090, &mut old_mask));
        assert_eq!(u64::from_le_bytes(old_mask), 0);

        // Querying returns the new mask; invalid size/how are rejected.
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigprocmask,
                [2, 0, 0x40_0090, 8, 0, 0]
            ),
            0
        );
        assert!(user.copy_from_user(0x40_0090, &mut old_mask));
        assert_eq!(u64::from_le_bytes(old_mask), 1 << 9);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigprocmask,
                [3, 0x40_0080, 0, 8, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigprocmask,
                [0, 0, 0, 4, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::RtSigaction,
                [9, 0x40_0000, 0, 8, 0, 0]
            ),
            -EINVAL
        );
    }
}

#[test]
fn write_and_writev_reach_the_console_and_validate_memory() {
    for word in [8usize, 4] {
        let mut user = Fake::new(word);
        let mut p = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        user.poke(0x40_0000, "hola ñ\n".as_bytes());
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [1, 0x40_0000, 8, 0, 0, 0]),
            8
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [5, 0x40_0000, 8, 0, 0, 0]),
            -EBADF
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [1, 0x90_0000, 8, 0, 0, 0]),
            -EFAULT
        );
        // iovec[2] = {base, len} pairs of `word` bytes each.
        let mut iov = Vec::new();
        for (base, length) in [(0x40_0000u64, 4u64), (0x40_0004, 4)] {
            iov.extend_from_slice(&base.to_le_bytes()[..word]);
            iov.extend_from_slice(&length.to_le_bytes()[..word]);
        }
        user.poke(0x40_0100, &iov);
        assert_eq!(
            call(&mut p, &mut user, Sys::Writev, [1, 0x40_0100, 2, 0, 0, 0]),
            8
        );
        assert_eq!(user.console, "hola ñ\r\nhola ñ\r\n".as_bytes());
    }
}

#[test]
fn brk_and_mmap_manage_memory() {
    let mut user = Fake::new(8);
    let mut p = process();
    assert_eq!(call(&mut p, &mut user, Sys::Brk, [0; 6]), 0x60_0000);
    assert_eq!(
        call(&mut p, &mut user, Sys::Brk, [0x60_2001, 0, 0, 0, 0, 0]),
        0x60_2001
    );
    assert!(user.copy_to_user(0x60_2000, b"x"));
    assert_eq!(
        call(&mut p, &mut user, Sys::Brk, [0x60_1000, 0, 0, 0, 0, 0]),
        0x60_1000
    );
    assert!(!user.copy_to_user(0x60_2000, b"x"));

    let anonymous = [0, 10_000, 3, 0x22, u64::MAX, 0];
    let first = call(&mut p, &mut user, Sys::Mmap, anonymous);
    assert_eq!(first, 0x7f00_0000_0000 - 3 * 4096);
    let second = call(&mut p, &mut user, Sys::Mmap, anonymous);
    assert_eq!(second, first - 3 * 4096);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Mprotect,
            [first as u64, 4096, 1, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Mprotect,
            [first as u64 + 1, 4096, 1, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Munmap,
            [first as u64, 10_000, 0, 0, 0, 0]
        ),
        0
    );
    assert!(!user.copy_to_user(first as u64, b"x"));
    assert_eq!(
        call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x2, 3, 0]),
        -EBADF
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Mmap, [0, 0, 3, 0x22, 0, 0]),
        -EINVAL
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x21, 0, 0]),
        -ENOSYS // MAP_SHARED is not a private mapping
    );
    assert!(
        call(&mut p, &mut user, Sys::Mmap, [0, 4096, 0, 0x22, 0, 0]) >= 0 // PROT_NONE guard page
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x22, 0, PAGE]),
        -EINVAL // anonymous offset must be zero
    );
    // RWX is allowed: V8's JIT needs it (Linux allows it too).
    assert!(call(&mut p, &mut user, Sys::Mmap, [0, 4096, 7, 0x22, 0, 0]) >= 0);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Mprotect,
            [second as u64, 4096, 0, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Mprotect,
            [second as u64, 4096, 8, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Mprotect,
            [second as u64, 4096, 2, 0, 0, 0]
        ),
        -ENOSYS
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Mprotect,
            [second as u64, 4096, 7, 0, 0, 0]
        ),
        0 // RWX is allowed for JIT runtimes
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Madvise,
            [second as u64, 4096, 0, 0, 0, 0]
        ),
        0
    );
    // MADV_DONTNEED is a hint; not acting on it is valid, and glibc's thread
    // stacks depend on this call succeeding.
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Madvise,
            [second as u64, 4096, 4, 0, 0, 0]
        ),
        0
    );
    // MADV_GUARD_INSTALL makes the range inaccessible, MADV_GUARD_REMOVE
    // restores it (glibc uses both for thread-stack guards).
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Madvise,
            [second as u64, 4096, 102, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Madvise,
            [second as u64, 4096, 103, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Madvise, [0x1000, 4096, 0, 0, 0, 0]),
        -ENOMEM
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Madvise,
            [second as u64 + 1, 4096, 0, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Madvise, [0, 4096, 0, 0, 0, 0]),
        -ENOMEM
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Munmap,
            [first as u64, 0, 0, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Munmap,
            [!(PAGE - 1), 4096, 0, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Madvise,
            [second as u64, 4096, 104, 0, 0, 0],
        ),
        -EINVAL
    );
}

#[test]
fn clock_gettime_uses_monotonic_and_keeps_i386_time64_layout() {
    for (sys, expected_size) in [(Sys::ClockGettime, 8usize), (Sys::ClockGettime64, 16usize)] {
        let mut user = Fake::new(4);
        let mut p = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        assert_eq!(call(&mut p, &mut user, sys, [1, 0x40_0100, 0, 0, 0, 0]), 0);
        let mut time = [0u8; 16];
        user.copy_from_user(0x40_0100, &mut time[..expected_size]);
        if expected_size == 8 {
            assert_eq!(i32::from_le_bytes(time[..4].try_into().unwrap()), 1);
            assert_eq!(
                i32::from_le_bytes(time[4..8].try_into().unwrap()),
                500_000_000
            );
        } else {
            assert_eq!(i64::from_le_bytes(time[..8].try_into().unwrap()), 1);
            assert_eq!(
                i64::from_le_bytes(time[8..16].try_into().unwrap()),
                500_000_000
            );
        }
    }
}

#[test]
fn identity_time_and_exit() {
    let mut user = Fake::new(8);
    let mut p = process();
    user.map_anonymous(0x40_0000, 4096, true, false);
    assert_eq!(call(&mut p, &mut user, Sys::Getpid, [0; 6]), 7);
    assert_eq!(
        call(&mut p, &mut user, Sys::Uname, [0x40_0000, 0, 0, 0, 0, 0]),
        0
    );
    let mut field = [0u8; 5];
    user.copy_from_user(0x40_0000, &mut field);
    assert_eq!(&field, b"Linux");
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::ClockGettime,
            [1, 0x40_0100, 0, 0, 0, 0]
        ),
        0
    );
    let mut time = [0u8; 16];
    user.copy_from_user(0x40_0100, &mut time);
    assert_eq!(u64::from_le_bytes(time[..8].try_into().unwrap()), 1);
    assert_eq!(
        u64::from_le_bytes(time[8..].try_into().unwrap()),
        500_000_000
    );
    // CLOCK_REALTIME (0) is not implemented: never report uptime as epoch time.
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::ClockGettime,
            [0, 0x40_0100, 0, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::ClockGettime,
            [2, 0x40_0100, 0, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(call(&mut p, &mut user, Sys::Unknown(999), [0; 6]), -ENOSYS);
    // fstat on stdout describes a character device; other fds are bad.
    assert_eq!(
        call(&mut p, &mut user, Sys::Fstat, [1, 0x40_0200, 0, 0, 0, 0]),
        0
    );
    let mut mode = [0u8; 4];
    user.copy_from_user(0x40_0200 + 24, &mut mode);
    assert_eq!(u32::from_le_bytes(mode) & 0o170_000, 0o020_000);
    assert_eq!(
        call(&mut p, &mut user, Sys::Fstat, [9, 0x40_0200, 0, 0, 0, 0]),
        -EBADF
    );
    // fstatfs: 120 bytes on 64-bit, in 4 KiB blocks.
    assert_eq!(
        call(&mut p, &mut user, Sys::Fstatfs, [1, 0x40_0200, 0, 0, 0, 0]),
        0
    );
    let mut block = [0u8; 8];
    user.copy_from_user(0x40_0200 + 8, &mut block);
    assert_eq!(u64::from_le_bytes(block), 4096);
    assert_eq!(
        call(&mut p, &mut user, Sys::Fstatfs, [9, 0x40_0200, 0, 0, 0, 0]),
        -EBADF
    );
    // prlimit64(0, RLIMIT_STACK, NULL, &old)
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Prlimit64,
            [0, 3, 0, 0x40_0300, 0, 0]
        ),
        0
    );
    let mut limit = [0u8; 8];
    user.copy_from_user(0x40_0300, &mut limit);
    assert_eq!(u64::from_le_bytes(limit), 8 << 20);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Prlimit64,
            [0, 7, 0, 0x40_0300, 0, 0]
        ),
        -ENOSYS
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Prlimit64,
            [0, 99, 0, 0x40_0300, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Prlimit64,
            [8, 3, 0, 0x40_0300, 0, 0]
        ),
        -ENOSYS
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Prlimit64, [0, 3, 1, 0, 0, 0]),
        -ENOSYS
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::SetTidAddress,
            [0x40_0400, 0, 0, 0, 0, 0]
        ),
        7
    );
    assert_eq!(p.clear_child_tid, 0x40_0400);
    assert_eq!(call(&mut p, &mut user, Sys::SetTidAddress, [0; 6]), 7);
    assert_eq!(p.clear_child_tid, 0);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Getrandom,
            [0x40_0200, 16, 0, 0, 0, 0]
        ),
        -ENOSYS
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Getrandom,
            [0x40_0200, 16, 8, 0, 0, 0]
        ),
        -EINVAL
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Getrandom,
            [0x40_0200, 16, 4, 0, 0, 0]
        ),
        16
    );
    assert!(matches!(
        dispatch(&mut p, &mut user, Sys::ExitGroup, [300, 0, 0, 0, 0, 0]),
        Outcome::Exit(44)
    ));
    assert_eq!(p.exit_code, Some(44));
}

fn put_path(user: &mut Fake, address: u64, path: &str) -> u64 {
    let mut bytes = path.as_bytes().to_vec();
    bytes.push(0);
    user.poke(address, &bytes);
    address
}

fn file_setup(word: usize) -> (Fake, Process) {
    crate::vfs::init(|| 0);
    let mut user = Fake::new(word);
    user.map_anonymous(0x40_0000, 0x4000, true, false);
    (user, process())
}

#[test]
fn file_mmap_does_not_adopt_a_range_another_thread_took() {
    let (mut user, mut p) = file_setup(8);
    crate::vfs::with(|fs| fs.write_file("/raced.so", b"ELF", 0o755))
        .unwrap()
        .unwrap();
    let path = put_path(&mut user, 0x40_0000, "/raced.so");
    let fd = call(&mut p, &mut user, Sys::Openat, [CWD, path, 0, 0, 0, 0]);
    let taken = p.mm.lock().mmap_top - 4096;
    user.raced = Some(taken);
    let address = call(
        &mut p,
        &mut user,
        Sys::Mmap,
        [0, 4096, 1, 0x02, fd as u64, 0],
    );
    assert!(address > 0 && address as u64 != taken);
    assert_eq!(user.pages[&taken], [7; 4096]);
}

#[test]
fn unix98_pty_open_unlock_termios_and_bidirectional_io() {
    crate::vfs::init(|| 0);
    let mut user = Fake::new(8);
    let mut process = process();
    user.map_anonymous(0x40_0000, 4096, true, false);
    user.poke(0x40_0000, b"/dev/ptmx\0");
    let master = call(
        &mut process,
        &mut user,
        Sys::Openat,
        [u64::MAX - 99, 0x40_0000, 2 | 0x800, 0, 0, 0],
    );
    assert!(master >= 3);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [master as u64, 0x8004_5430, 0x40_0100, 0, 0, 0]
        ),
        0
    );
    let mut number = [0u8; 4];
    assert!(user.copy_from_user(0x40_0100, &mut number));
    let number = u32::from_le_bytes(number);
    user.poke(0x40_0104, &0i32.to_le_bytes());
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [master as u64, 0x4004_5431, 0x40_0104, 0, 0, 0]
        ),
        0
    );

    let slave_path = alloc::format!("/dev/pts/{number}");
    user.poke(0x40_0200, slave_path.as_bytes());
    user.poke(0x40_0200 + slave_path.len() as u64, &[0]);
    let slave = call(
        &mut process,
        &mut user,
        Sys::Openat,
        [u64::MAX - 99, 0x40_0200, 2 | 0x800, 0, 0, 0],
    );
    assert!(slave >= 3 && slave != master);

    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [slave as u64, 0x5401, 0x40_0300, 0, 0, 0]
        ),
        0
    );
    let mut termios = [0u8; 36];
    assert!(user.copy_from_user(0x40_0300, &mut termios));
    termios[12..16].copy_from_slice(&crate::tty::ICANON.to_le_bytes());
    user.poke(0x40_0300, &termios);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [slave as u64, 0x5402, 0x40_0300, 0, 0, 0]
        ),
        0
    );

    user.poke(0x40_0400, b"hello\n");
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Write,
            [master as u64, 0x40_0400, 6, 0, 0, 0]
        ),
        6
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [slave as u64, 0x40_0500, 32, 0, 0, 0]
        ),
        6
    );
    let mut received = [0u8; 6];
    assert!(user.copy_from_user(0x40_0500, &mut received));
    assert_eq!(&received, b"hello\n");

    // The slave's ONLCR turns the newline into CR LF.
    user.poke(0x40_0600, b"world\n");
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Write,
            [slave as u64, 0x40_0600, 6, 0, 0, 0]
        ),
        6
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Read,
            [master as u64, 0x40_0700, 32, 0, 0, 0]
        ),
        7
    );
    let mut received = [0u8; 7];
    assert!(user.copy_from_user(0x40_0700, &mut received));
    assert_eq!(&received, b"world\r\n");

    user.poke(0x40_0800, &[30, 0, 100, 0, 0, 0, 0, 0]);
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [slave as u64, 0x5414, 0x40_0800, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Ioctl,
            [master as u64, 0x5413, 0x40_0900, 0, 0, 0]
        ),
        0
    );
    let mut winsize = [0u8; 8];
    assert!(user.copy_from_user(0x40_0900, &mut winsize));
    assert_eq!(&winsize[..4], &[30, 0, 100, 0]);

    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Close,
            [master as u64, 0, 0, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut process,
            &mut user,
            Sys::Close,
            [slave as u64, 0, 0, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        crate::vfs::with(|fs| fs.lookup(crate::vfs::ROOT, &slave_path, true)),
        Some(Err(ENOENT))
    );
}

#[test]
fn files_open_write_read_seek_and_stat() {
    for word in [8usize, 4] {
        let (mut user, mut p) = file_setup(word);
        let dir = alloc::format!("/tmp/files-{word}");
        let path = put_path(&mut user, 0x40_0000, &dir);
        assert_eq!(
            call(&mut p, &mut user, Sys::Mkdir, [path, 0o755, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Chdir, [path, 0, 0, 0, 0, 0]),
            0
        );
        let name = put_path(&mut user, 0x40_0100, "nota.txt");
        // O_WRONLY|O_CREAT|O_TRUNC, relative to the working directory.
        let fd = call(
            &mut p,
            &mut user,
            Sys::Openat,
            [CWD, name, 0x241, 0o644, 0, 0],
        );
        assert_eq!(fd, 3);
        user.poke(0x40_0200, "hola ñ".as_bytes());
        let fd = fd as u64;
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [fd, 0x40_0200, 7, 0, 0, 0]),
            7
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [fd, 0x40_0300, 7, 0, 0, 0]),
            -EBADF
        );
        assert_eq!(call(&mut p, &mut user, Sys::Close, [fd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(&mut p, &mut user, Sys::Close, [fd, 0, 0, 0, 0, 0]),
            -EBADF
        );

        let fd = call(&mut p, &mut user, Sys::Open, [name, 2, 0, 0, 0, 0]) as u64;
        assert_eq!(call(&mut p, &mut user, Sys::Lseek, [fd, 5, 0, 0, 0, 0]), 5);
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [fd, 0x40_0300, 64, 0, 0, 0]),
            2
        );
        let mut got = [0u8; 2];
        user.copy_from_user(0x40_0300, &mut got);
        assert_eq!(&got, "ñ".as_bytes());
        // pread does not move the offset; the next read hits end of file.
        assert_eq!(
            call(&mut p, &mut user, Sys::Pread64, [fd, 0x40_0300, 4, 0, 0, 0]),
            4
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [fd, 0x40_0300, 64, 0, 0, 0]),
            0
        );
        // preadv fills its buffers one after another, also without moving it.
        let mut iov = Vec::new();
        for (base, length) in [(0x40_0300u64, 3u64), (0x40_0310, 2)] {
            iov.extend_from_slice(&base.to_le_bytes()[..word]);
            iov.extend_from_slice(&length.to_le_bytes()[..word]);
        }
        user.poke(0x40_0400, &iov);
        assert_eq!(
            call(&mut p, &mut user, Sys::Preadv, [fd, 0x40_0400, 2, 0, 0, 0]),
            5
        );
        let mut parts = [0u8; 2];
        user.copy_from_user(0x40_0310, &mut parts);
        let mut whole = [0u8; 5];
        call(&mut p, &mut user, Sys::Pread64, [fd, 0x40_0320, 5, 0, 0, 0]);
        user.copy_from_user(0x40_0320, &mut whole);
        assert_eq!(parts, whole[3..]);
        // pwritev puts the same bytes back at the same place.
        assert_eq!(
            call(&mut p, &mut user, Sys::Pwritev, [fd, 0x40_0400, 2, 0, 0, 0]),
            5
        );
        // dup shares the offset.
        let copy = call(&mut p, &mut user, Sys::Dup, [fd, 0, 0, 0, 0, 0]) as u64;
        assert_eq!(
            call(&mut p, &mut user, Sys::Lseek, [copy, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(call(&mut p, &mut user, Sys::Lseek, [fd, 0, 1, 0, 0, 0]), 0);

        assert_eq!(
            call(&mut p, &mut user, Sys::Fstat, [fd, 0x40_1000, 0, 0, 0, 0]),
            0
        );
        let layout = user.stat_layout();
        let (mode_at, size_at) = match layout {
            StatLayout::X86_64 => (24, 48),
            _ => (16, 44),
        };
        let mut mode = [0u8; 4];
        let mut size = [0u8; 8];
        user.copy_from_user(0x40_1000 + mode_at, &mut mode);
        user.copy_from_user(0x40_1000 + size_at, &mut size);
        assert_eq!(u32::from_le_bytes(mode), 0o100_644);
        assert_eq!(u64::from_le_bytes(size), 7);

        // statx has one layout for every ABI: mode at 28, size at 40.
        let empty = put_path(&mut user, 0x40_0600, "");
        for (dirfd, path, flags) in [(CWD, name, 0), (fd, empty, 0x1000)] {
            let args = [dirfd, path, flags, 0x7ff, 0x40_1000, 0];
            assert_eq!(call(&mut p, &mut user, Sys::Statx, args), 0);
            let mut mode = [0u8; 2];
            user.copy_from_user(0x40_1000 + 28, &mut mode);
            user.copy_from_user(0x40_1000 + 40, &mut size);
            assert_eq!(u16::from_le_bytes(mode), 0o100_644);
            assert_eq!(u64::from_le_bytes(size), 7);
        }
        let reserved = [CWD, name, 0, 0x8000_0000, 0x40_1000, 0];
        assert_eq!(call(&mut p, &mut user, Sys::Statx, reserved), -EINVAL);

        let missing = put_path(&mut user, 0x40_0400, "no-existe");
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Stat,
                [missing, 0x40_1000, 0, 0, 0, 0]
            ),
            -ENOENT
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Getcwd, [0x40_0500, 256, 0, 0, 0, 0]),
            dir.len() as i64 + 1
        );
        let mut cwd = alloc::vec![0u8; dir.len()];
        user.copy_from_user(0x40_0500, &mut cwd);
        assert_eq!(cwd, dir.as_bytes());
    }
}

#[test]
fn files_directories_links_and_devices() {
    let (mut user, mut p) = file_setup(8);
    let dir = put_path(&mut user, 0x40_0000, "/tmp/arbol");
    let a = put_path(&mut user, 0x40_0100, "/tmp/arbol/a");
    let b = put_path(&mut user, 0x40_0200, "/tmp/arbol/b");
    let link = put_path(&mut user, 0x40_0300, "/tmp/arbol/l");
    assert_eq!(
        call(&mut p, &mut user, Sys::Mkdir, [dir, 0o755, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Mkdir, [dir, 0o755, 0, 0, 0, 0]),
        -EEXIST
    );
    let fd = call(&mut p, &mut user, Sys::Creat, [a, 0o600, 0, 0, 0, 0]);
    assert!(fd >= 3);
    assert_eq!(call(&mut p, &mut user, Sys::Rename, [a, b, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, &mut user, Sys::Symlink, [b, link, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Readlink,
            [link, 0x40_0400, 64, 0, 0, 0]
        ),
        12
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Rmdir, [dir, 0, 0, 0, 0, 0]),
        -ENOTEMPTY
    );

    // getdents64 lists ., .., b and l.
    let fd = call(
        &mut p,
        &mut user,
        Sys::Openat,
        [CWD, dir, 0x1_0000, 0, 0, 0],
    ) as u64;
    let length = call(
        &mut p,
        &mut user,
        Sys::Getdents64,
        [fd, 0x40_1000, 4096, 0, 0, 0],
    );
    assert!(length > 0);
    let mut raw = alloc::vec![0u8; length as usize];
    user.copy_from_user(0x40_1000, &mut raw);
    let mut names = Vec::new();
    let mut at = 0;
    while at < raw.len() {
        let record = u16::from_le_bytes([raw[at + 16], raw[at + 17]]) as usize;
        let name = &raw[at + 19..at + record];
        let end = name.iter().position(|&byte| byte == 0).unwrap();
        names.push(std::string::String::from_utf8(name[..end].to_vec()).unwrap());
        at += record;
    }
    assert_eq!(names, [".", "..", "b", "l"]);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Getdents64,
            [fd, 0x40_1000, 4096, 0, 0, 0]
        ),
        0
    );

    assert_eq!(
        call(&mut p, &mut user, Sys::Unlink, [link, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Unlinkat, [CWD, b, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, &mut user, Sys::Unlinkat, [CWD, dir, 0x200, 0, 0, 0]),
        0
    );

    // /dev/zero reads zeros, /dev/null swallows writes.
    let zero = put_path(&mut user, 0x40_0500, "/dev/zero");
    let fd = call(&mut p, &mut user, Sys::Open, [zero, 0, 0, 0, 0, 0]) as u64;
    user.poke(0x40_2000, &[7u8; 16]);
    assert_eq!(
        call(&mut p, &mut user, Sys::Read, [fd, 0x40_2000, 16, 0, 0, 0]),
        16
    );
    let mut bytes = [1u8; 16];
    user.copy_from_user(0x40_2000, &mut bytes);
    assert_eq!(bytes, [0u8; 16]);
    assert_eq!(
        call(&mut p, &mut user, Sys::Lseek, [fd, 0, 0, 0, 0, 0]),
        -ESPIPE
    );
    // Random device nodes exist, but reads are unavailable until a CSPRNG exists.
    let random = put_path(&mut user, 0x40_0580, "/dev/urandom");
    let random_fd = call(&mut p, &mut user, Sys::Open, [random, 0, 0, 0, 0, 0]);
    assert!(random_fd >= 0);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Read,
            [random_fd as u64, 0x40_2000, 16, 0, 0, 0]
        ),
        -ENOSYS
    );
    // dup2 onto stdout redirects it.
    let null = put_path(&mut user, 0x40_0600, "/dev/null");
    let fd = call(&mut p, &mut user, Sys::Open, [null, 1, 0, 0, 0, 0]) as u64;
    assert_eq!(call(&mut p, &mut user, Sys::Dup2, [fd, 1, 0, 0, 0, 0]), 1);
    assert_eq!(
        call(&mut p, &mut user, Sys::Write, [1, 0x40_2000, 16, 0, 0, 0]),
        16
    );
    assert!(user.console.is_empty());
    // The console is a terminal; files are not.
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Ioctl,
            [2, 0x5401, 0x40_3000, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Ioctl,
            [fd, 0x5401, 0x40_3000, 0, 0, 0]
        ),
        -ENOTTY
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Ioctl,
            [99, 0x5401, 0x40_3000, 0, 0, 0]
        ),
        -EBADF
    );
}

#[test]
fn pipes_poll_ioctl_stat_and_cleanup() {
    for word in [8usize, 4] {
        let (mut user, mut p) = file_setup(word);
        // Invalid flags and EFAULT do not leak descriptors (first pipe still gets fd 3).
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Pipe2,
                [0x40_0000, 0x1234, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Pipe2, [0x90_0000, 0, 0, 0, 0, 0]),
            -EFAULT
        );

        // O_NONBLOCK (0x800) | O_CLOEXEC (0x80000).
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Pipe2,
                [0x40_0000, 0x80800, 0, 0, 0, 0]
            ),
            0
        );
        let mut raw_fds = [0u8; 8];
        user.copy_from_user(0x40_0000, &mut raw_fds);
        let rfd = i32::from_le_bytes(raw_fds[..4].try_into().unwrap()) as u64;
        let wfd = i32::from_le_bytes(raw_fds[4..8].try_into().unwrap()) as u64;
        assert_eq!((rfd, wfd), (3, 4));
        assert_eq!(call(&mut p, &mut user, Sys::Fcntl, [rfd, 1, 0, 0, 0, 0]), 1);

        // Empty non-blocking read returns -EAGAIN; lseek/pread return -ESPIPE.
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0100, 8, 0, 0, 0]),
            -EAGAIN
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Lseek, [rfd, 0, 0, 0, 0, 0]),
            -ESPIPE
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Pread64,
                [rfd, 0x40_0100, 8, 0, 0, 0]
            ),
            -ESPIPE
        );

        // fstat reports S_IFIFO (0o010_600).
        assert_eq!(
            call(&mut p, &mut user, Sys::Fstat, [rfd, 0x40_1000, 0, 0, 0, 0]),
            0
        );
        let mode_at = if word == 8 { 24 } else { 16 };
        let mut mode = [0u8; 4];
        user.copy_from_user(0x40_1000 + mode_at, &mut mode);
        assert_eq!(u32::from_le_bytes(mode), 0o010_600);

        // Write 5 bytes, check FIONREAD = 5, then poll both ends + console + invalid fd.
        user.poke(0x40_0200, b"tubo!");
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [wfd, 0x40_0200, 5, 0, 0, 0]),
            5
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Ioctl,
                [rfd, 0x541b, 0x40_0300, 0, 0, 0]
            ),
            0
        );
        let mut avail = [0u8; 4];
        user.copy_from_user(0x40_0300, &mut avail);
        assert_eq!(i32::from_le_bytes(avail), 5);

        // pollfd[4]: rfd(POLLIN), wfd(POLLOUT), -1(POLLIN), 99(POLLIN).
        let mut pfds = [0u8; 32];
        for (i, (fd, ev)) in [
            (rfd as i32, 1u16),
            (wfd as i32, 4u16),
            (-1i32, 1u16),
            (99i32, 1u16),
        ]
        .into_iter()
        .enumerate()
        {
            pfds[i * 8..i * 8 + 4].copy_from_slice(&fd.to_le_bytes());
            pfds[i * 8 + 4..i * 8 + 6].copy_from_slice(&ev.to_le_bytes());
        }
        user.poke(0x40_2000, &pfds);
        let ppoll_sys = if word == 4 {
            Sys::PpollTime64
        } else {
            Sys::Ppoll
        };
        user.poke(0x40_2100, &[0u8; 16]); // zero timespec
        assert_eq!(
            call(
                &mut p,
                &mut user,
                ppoll_sys,
                [0x40_2000, 4, 0x40_2100, 0, 0, 0]
            ),
            3
        );
        user.copy_from_user(0x40_2000, &mut pfds);
        assert_eq!(u16::from_le_bytes([pfds[6], pfds[7]]), 0x0001); // POLLIN
        assert_eq!(u16::from_le_bytes([pfds[14], pfds[15]]), 0x0004); // POLLOUT
        assert_eq!(u16::from_le_bytes([pfds[22], pfds[23]]), 0x0000); // ignored
        assert_eq!(u16::from_le_bytes([pfds[30], pfds[31]]), 0x0020); // POLLNVAL

        // dup keeps write end open after closing wfd; closing last write causes EOF + POLLHUP.
        let wdup = call(&mut p, &mut user, Sys::Dup, [wfd, 0, 0, 0, 0, 0]) as u64;
        assert_eq!(call(&mut p, &mut user, Sys::Close, [wfd, 0, 0, 0, 0, 0]), 0);
        let mut out = [0u8; 8];
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0400, 5, 0, 0, 0]),
            5
        );
        user.copy_from_user(0x40_0400, &mut out[..5]);
        assert_eq!(&out[..5], b"tubo!");
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0400, 5, 0, 0, 0]),
            -EAGAIN
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Close, [wdup, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0400, 5, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Poll, [0x40_2000, 1, 0, 0, 0, 0]),
            1
        );
        user.copy_from_user(0x40_2000, &mut pfds[..8]);
        assert_eq!(u16::from_le_bytes([pfds[6], pfds[7]]), 0x0010); // POLLHUP

        // Closing read end causes POLLERR and -EPIPE on a second pipe.
        assert_eq!(call(&mut p, &mut user, Sys::Close, [rfd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(&mut p, &mut user, Sys::Pipe, [0x40_0000, 0, 0, 0, 0, 0]),
            0
        );
        user.copy_from_user(0x40_0000, &mut raw_fds);
        let r2 = i32::from_le_bytes(raw_fds[..4].try_into().unwrap()) as u64;
        let w2 = i32::from_le_bytes(raw_fds[4..8].try_into().unwrap()) as u64;
        assert_eq!(call(&mut p, &mut user, Sys::Close, [r2, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [w2, 0x40_0200, 1, 0, 0, 0]),
            -EPIPE
        );
        pfds[..4].copy_from_slice(&(w2 as i32).to_le_bytes());
        pfds[4..6].copy_from_slice(&4u16.to_le_bytes());
        user.poke(0x40_2000, &pfds[..8]);
        assert_eq!(
            call(&mut p, &mut user, Sys::Poll, [0x40_2000, 1, 0, 0, 0, 0]),
            1
        );
        user.copy_from_user(0x40_2000, &mut pfds[..8]);
        assert_eq!(u16::from_le_bytes([pfds[6], pfds[7]]), 0x0008); // POLLERR
    }
}

#[test]
fn reboot_is_refused_without_privilege_before_the_arguments() {
    let (mut p, mut user) = (process(), Fake::new(8));
    assert_eq!(call(&mut p, &mut user, Sys::Reboot, [0; 6]), -EINVAL);
    alloc::sync::Arc::make_mut(&mut p.cred).euid = 1000;
    assert_eq!(call(&mut p, &mut user, Sys::Reboot, [0; 6]), -EPERM);
}

#[test]
fn sandbox_covers_chown_and_the_16_bit_forms() {
    let (mut p, mut user) = (process(), Fake::new(4));
    p.sandbox = crate::sandbox::Sandbox::parse("[/bin/test]\nwrite = /tmp\n", "/bin/test");
    // An unreadable path fails closed or faults, but never reaches the tree.
    for sys in [Sys::Chown, Sys::Id16(182), Sys::Reboot] {
        assert!(call(&mut p, &mut user, sys, [0; 6]) < 0);
    }
    assert_eq!(
        crate::cred::widen16(164, [0xffff, 7, 0xffff, 0, 0, 0]),
        (
            Sys::Setresuid,
            [u32::MAX.into(), 7, u32::MAX.into(), 0, 0, 0]
        )
    );
}

#[test]
fn a_sandbox_refuses_chown_outside_its_paths_and_changes_nothing() {
    let (mut user, mut p) = file_setup(8);
    crate::vfs::with(|fs| fs.write_file("/etc/sandbox-chown", b"x", 0o644).unwrap());
    p.sandbox = crate::sandbox::Sandbox::parse("[/bin/test]\nwrite = /tmp\n", "/bin/test");
    let path = put_path(&mut user, 0x40_0000, "/etc/sandbox-chown");
    let chown = [path, 5, 5, 0, 0, 0];
    assert_eq!(call(&mut p, &mut user, Sys::Chown, chown), -EPERM);
    let stat = crate::vfs::with(|fs| {
        let ino = fs.lookup(crate::vfs::ROOT, "/etc/sandbox-chown", false)?;
        fs.stat(ino)
    })
    .unwrap()
    .unwrap();
    assert_eq!((stat.uid, stat.gid, stat.mode & 0o7777), (0, 0, 0o644));
}

#[test]
fn a_passed_descriptor_keeps_its_rights_and_socket_files_need_write() {
    let (mut user, mut root) = file_setup(8);
    crate::vfs::with(|fs| fs.write_file("/tmp/scm-secret", b"key", 0o600).unwrap());
    let mut other = process();
    other.files = root.files.clone();
    let cred = alloc::sync::Arc::make_mut(&mut other.cred);
    (cred.ruid, cred.euid, cred.fsuid) = (1000, 1000, 1000);
    let path = put_path(&mut user, 0x40_0000, "/tmp/scm-secret");
    let at_cwd = -100i64 as u64;
    let fd = call(
        &mut root,
        &mut user,
        Sys::Openat,
        [at_cwd, path, 0, 0, 0, 0],
    );
    assert!(fd >= 0);
    let open = call(
        &mut other,
        &mut user,
        Sys::Openat,
        [at_cwd, path, 0, 0, 0, 0],
    );
    assert_eq!(open, -EACCES);

    let (pair, header, iov, control, byte) =
        (0x40_0100, 0x40_0200, 0x40_0300, 0x40_0400, 0x40_0500);
    assert_eq!(
        call(&mut root, &mut user, Sys::Socketpair, [1, 1, 0, pair, 0, 0]),
        0
    );
    let mut ends = [0u8; 8];
    assert!(user.copy_from_user(pair, &mut ends));
    let end = |at: usize| u64::from(u32::from_le_bytes(ends[at..at + 4].try_into().unwrap()));
    let words =
        |values: &[u64]| -> Vec<u8> { values.iter().flat_map(|v| v.to_le_bytes()).collect() };
    user.poke(header, &words(&[0, 0, iov, 1, control, 24, 0]));
    user.poke(iov, &words(&[byte, 1]));
    // cmsghdr: length 20, SOL_SOCKET and SCM_RIGHTS, then the descriptor.
    user.poke(control, &words(&[20, 1 | (1 << 32), fd as u64]));
    let send = [end(0), header, 0, 0, 0, 0];
    assert_eq!(call(&mut root, &mut user, Sys::Sendmsg, send), 1);
    user.poke(control, &[0; 24]);
    let receive = [end(4), header, 0, 0, 0, 0];
    assert_eq!(call(&mut other, &mut user, Sys::Recvmsg, receive), 1);
    let mut passed = [0u8; 4];
    assert!(user.copy_from_user(control + 16, &mut passed));
    let passed = u64::from(u32::from_le_bytes(passed));
    let read = [passed, byte, 3, 0, 0, 0];
    assert_eq!(call(&mut other, &mut user, Sys::Read, read), 3);

    // A socket name made by root with mode 0755 cannot be connected to.
    let name = 0x40_0600;
    user.poke(name, b"\x01\x00/tmp/scm.sock\0");
    let server = call(&mut root, &mut user, Sys::Socket, [1, 1, 0, 0, 0, 0]) as u64;
    let client = call(&mut other, &mut user, Sys::Socket, [1, 1, 0, 0, 0, 0]) as u64;
    let bind = [server, name, 16, 0, 0, 0];
    assert_eq!(call(&mut root, &mut user, Sys::Bind, bind), 0);
    let listen = [server, 1, 0, 0, 0, 0];
    assert_eq!(call(&mut root, &mut user, Sys::Listen, listen), 0);
    let connect = [client, name, 16, 0, 0, 0];
    assert_eq!(call(&mut other, &mut user, Sys::Connect, connect), -EACCES);
    assert_eq!(
        call(
            &mut root,
            &mut user,
            Sys::Connect,
            [client, name, 16, 0, 0, 0]
        ),
        0
    );
}

#[test]
fn select_reports_only_the_requested_sets() {
    for word in [8usize, 4] {
        let (mut user, mut p) = file_setup(word);
        assert_eq!(
            call(&mut p, &mut user, Sys::Pipe2, [0x40_0000, 0, 0, 0, 0, 0]),
            0
        );
        let (rfd, wfd) = (3u64, 4u64);
        let (read, write, timeout) = (0x40_0100, 0x40_0200, 0x40_0300);
        user.poke(timeout, &[0u8; 16]);
        let sets = [wfd + 1, read, write, 0, timeout, 0];
        for sys in [Sys::Select, Sys::Pselect6] {
            // Empty pipe: only the write end is ready.
            user.poke(read, &[1 << rfd]);
            user.poke(write, &[1 << wfd]);
            assert_eq!(call(&mut p, &mut user, sys, sets), 1);
            let mut set = [0u8; 1];
            user.copy_from_user(read, &mut set);
            assert_eq!(set, [0]);
            user.copy_from_user(write, &mut set);
            assert_eq!(set, [1 << wfd]);
        }
        // With data and no writer (HUP), the read end is readable.
        user.poke(0x40_0400, b"x");
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [wfd, 0x40_0400, 1, 0, 0, 0]),
            1
        );
        user.poke(read, &[1 << rfd]);
        assert_eq!(
            call(&mut p, &mut user, Sys::Select, [wfd, read, 0, 0, 0, 0]),
            1
        );
        // Closed descriptor, negative count, bad timeout, unmapped set.
        user.poke(read, &[1 << 7]);
        assert_eq!(
            call(&mut p, &mut user, Sys::Select, [8, read, 0, 0, 0, 0]),
            -EBADF
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Select, [u64::MAX, 0, 0, 0, 0, 0]),
            -EINVAL
        );
        user.poke(timeout, &[0xff; 16]);
        assert_eq!(
            call(&mut p, &mut user, Sys::Select, [0, 0, 0, 0, timeout, 0]),
            -EINVAL
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Select, [4, 0x90_0000, 0, 0, 0, 0]),
            -EFAULT
        );
    }
}

#[test]
fn termios2_matches_termios_and_adds_the_speeds() {
    let _mode = CONSOLE_MODE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut user, mut p) = file_setup(8);
    let mut get = |request: u64| {
        user.poke(0x40_0000, &[0xaa; 44]);
        let result = call(
            &mut p,
            &mut user,
            Sys::Ioctl,
            [0, request, 0x40_0000, 0, 0, 0],
        );
        assert_eq!(result, 0);
        let mut raw = [0u8; 44];
        user.copy_from_user(0x40_0000, &mut raw);
        raw
    };
    let (old, new) = (get(0x5401), get(0x802c_542a));
    assert_eq!(old[..36], new[..36]);
    assert_eq!(old[36..], [0xaa; 8]);
    assert_eq!(new[36..40], 38_400u32.to_le_bytes());
}

#[test]
fn descriptors_take_fionbio_and_fioclex() {
    let (mut user, mut p) = file_setup(8);
    assert_eq!(
        call(&mut p, &mut user, Sys::Pipe, [0x40_0000, 0, 0, 0, 0, 0]),
        0
    );
    let flags = |p: &mut Process, user: &mut _| call(p, user, Sys::Fcntl, [3, 3, 0, 0, 0, 0]);
    for on in [1u32, 0] {
        user.poke(0x40_0100, &on.to_le_bytes());
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Ioctl,
                [3, 0x5421, 0x40_0100, 0, 0, 0]
            ),
            0
        );
        assert_eq!(flags(&mut p, &mut user) & 0x800 != 0, on == 1);
    }
    for (request, expected) in [(0x5451, 1), (0x5450, 0)] {
        assert_eq!(
            call(&mut p, &mut user, Sys::Ioctl, [3, request, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Fcntl, [3, 1, 0, 0, 0, 0]),
            expected
        );
    }
}

#[test]
fn record_locks_belong_to_the_descriptor_table() {
    for word in [8usize, 4] {
        let (mut user, mut p) = file_setup(word);
        let (_, mut other) = file_setup(word);
        let name = put_path(&mut user, 0x40_0000, &alloc::format!("/tmp/locks-{word}"));
        let open = [name, 0x42, 0o644, 0, 0, 0];
        let fd = call(&mut p, &mut user, Sys::Open, open) as u64;
        let second = call(&mut p, &mut user, Sys::Open, open) as u64;
        let theirs = call(&mut other, &mut user, Sys::Open, open) as u64;
        // F_WRLCK of bytes 10..30: struct flock64 has no padding on x86-32.
        let (at, get, set) = if word == 8 { (8, 5, 6) } else { (4, 12, 13) };
        let mut lock = [0u8; 32];
        lock[0] = 1;
        lock[at] = 10;
        lock[at + 8] = 20;
        let request = |p: &mut Process, user: &mut _, fd, command| {
            call(p, user, Sys::Fcntl, [fd, command, 0x40_0200, 0, 0, 0])
        };
        user.poke(0x40_0200, &lock);
        assert_eq!(request(&mut p, &mut user, fd, set), 0);
        assert_eq!(request(&mut other, &mut user, theirs, set), -EAGAIN);
        assert_eq!(request(&mut other, &mut user, theirs, get), 0);
        let mut got = [0u8; 32];
        assert!(user.copy_from_user(0x40_0200, &mut got[..at + 16]));
        assert_eq!((got[0], got[at], got[at + 8]), (1, 10, 20));
        // Closing any descriptor of the file drops the locks.
        user.poke(0x40_0200, &lock);
        call(&mut p, &mut user, Sys::Close, [second, 0, 0, 0, 0, 0]);
        assert_eq!(request(&mut other, &mut user, theirs, set), 0);
        assert_eq!(request(&mut p, &mut user, fd, set), -EAGAIN);
        drop(other);
        assert_eq!(request(&mut p, &mut user, fd, set), 0);
        // `flock` belongs to the open file, so two in one process conflict.
        let third = call(&mut p, &mut user, Sys::Open, open) as u64;
        for (fd, operation, expected) in
            [(fd, 6, 0), (third, 5, -EAGAIN), (fd, 8, 0), (third, 5, 0)]
        {
            assert_eq!(
                call(&mut p, &mut user, Sys::Flock, [fd, operation, 0, 0, 0, 0]),
                expected
            );
        }
    }
}

#[test]
fn copies_between_files_in_the_kernel() {
    let (mut user, mut p) = file_setup(8);
    let from = put_path(&mut user, 0x40_0000, "/tmp/copy-from");
    let to = put_path(&mut user, 0x40_0080, "/tmp/copy-to");
    let input = call(&mut p, &mut user, Sys::Open, [from, 0x42, 0o644, 0, 0, 0]) as u64;
    let output = call(&mut p, &mut user, Sys::Open, [to, 0x42, 0o644, 0, 0, 0]) as u64;
    user.poke(0x40_0200, b"0123456789");
    call(
        &mut p,
        &mut user,
        Sys::Write,
        [input, 0x40_0200, 10, 0, 0, 0],
    );
    // An explicit offset is advanced and the one of the file is not.
    user.poke(0x40_0300, &4u64.to_le_bytes());
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::CopyFileRange,
            [input, 0x40_0300, output, 0, 100, 0]
        ),
        6
    );
    let mut offset = [0u8; 8];
    assert!(user.copy_from_user(0x40_0300, &mut offset));
    assert_eq!(u64::from_le_bytes(offset), 10);
    // At the end of the file there is nothing left to send.
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Sendfile,
            [output, input, 0, 100, 0, 0]
        ),
        0
    );
    call(&mut p, &mut user, Sys::Lseek, [input, 0, 0, 0, 0, 0]);
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Sendfile,
            [output, input, 0, 3, 0, 0]
        ),
        3
    );
    // A file copied onto itself stops at the size it had.
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Sendfile,
            [input, input, 0, u64::MAX, 0, 0]
        ),
        7
    );
    assert_eq!(
        call(
            &mut p,
            &mut user,
            Sys::Pread64,
            [output, 0x40_0400, 64, 0, 0, 0]
        ),
        9
    );
    let mut got = [0u8; 9];
    assert!(user.copy_from_user(0x40_0400, &mut got));
    assert_eq!(&got, b"456789012");
}

#[test]
fn netlink_lists_the_loopback_interface() {
    let (mut user, mut p) = file_setup(8);
    let fd = call(&mut p, &mut user, Sys::Socket, [16, 3, 0, 0, 0, 0]) as u64;
    let mut request = [0u8; 20];
    request[0] = 20;
    request[4] = 22; // RTM_GETADDR
    request[8] = 7; // sequence
    request[16] = 2; // AF_INET
    user.poke(0x40_0000, &request);
    let send = [fd, 0x40_0000, 20, 0, 0, 0];
    assert_eq!(call(&mut p, &mut user, Sys::Sendto, send), 20);
    let receive = [fd, 0x40_0100, 1024, 0, 0, 0];
    let count = call(&mut p, &mut user, Sys::Recvfrom, receive);
    let mut answer = alloc::vec![0u8; count as usize];
    assert!(user.copy_from_user(0x40_0100, &mut answer));
    assert_eq!((answer[4], answer[8]), (20, 7)); // RTM_NEWADDR
    assert_eq!(&answer[16..18], &[2, 8]); // 127.0.0.1/8
    assert_eq!(&answer[28..32], &[127, 0, 0, 1]);
    assert_eq!(answer[answer.len() - 16], 3); // NLMSG_DONE
    assert_eq!(call(&mut p, &mut user, Sys::Recvfrom, receive), -EAGAIN);
}

#[test]
fn utimensat_sets_the_time_and_sockets_have_a_stat() {
    for (word, sys) in [
        (8usize, Sys::Utimensat),
        (4, Sys::Utimensat),
        (4, Sys::UtimensatTime64),
    ] {
        let (mut user, mut p) = file_setup(word);
        let path = put_path(&mut user, 0x40_0000, "/tmp/times");
        let fd = call(&mut p, &mut user, Sys::Open, [path, 0x42, 0o644, 0, 0, 0]) as u64;
        let wide = word == 8 || sys == Sys::UtimensatTime64;
        let mut set = |nanoseconds: u32| {
            if wide {
                user.poke(0x40_0110, &1_000u64.to_le_bytes());
                user.poke(0x40_0118, &(nanoseconds as u64).to_le_bytes());
            } else {
                user.poke(0x40_0108, &1_000u32.to_le_bytes());
                user.poke(0x40_010c, &nanoseconds.to_le_bytes());
            }
            call(&mut p, &mut user, sys, [CWD, path, 0x40_0100, 0, 0, 0])
        };
        let modified = || {
            crate::vfs::with(|fs| {
                let ino = fs.lookup(crate::vfs::ROOT, "/tmp/times", true)?;
                Ok::<_, i64>(fs.stat(ino)?.modified)
            })
            .unwrap()
            .unwrap()
        };
        assert_eq!(set(7), 0);
        assert_eq!(modified(), 1_000_000_000_007);
        assert_eq!(set(0x3fff_fffe), 0); // UTIME_OMIT
        assert_eq!(modified(), 1_000_000_000_007);
        assert_eq!(set(1_000_000_000), -EINVAL);
        assert_eq!(set(0x3fff_ffff), 0); // UTIME_NOW: the test clock reads 0
        assert_eq!(modified(), 0);
        call(&mut p, &mut user, Sys::Close, [fd, 0, 0, 0, 0, 0]);
    }
    let (mut user, mut p) = file_setup(8);
    let fd = call(&mut p, &mut user, Sys::Socket, [16, 3, 0, 0, 0, 0]) as u64;
    let stat = [fd, 0x40_0400, 0, 0, 0, 0];
    assert_eq!(call(&mut p, &mut user, Sys::Fstat, stat), 0);
    let mut raw = [0u8; 28];
    assert!(user.copy_from_user(0x40_0400, &mut raw));
    let mode = u32::from_le_bytes(raw[24..28].try_into().unwrap());
    assert_eq!(mode & 0o170_000, 0o140_000);
}
