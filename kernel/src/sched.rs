//! Preemptive round-robin scheduler for kernel threads (single CPU).
//!
//! The policy and bookkeeping live here; each architecture supplies the
//! low-level pieces through [`ArchOps`]: the context switch, the initial
//! stack of a new thread, and interrupt masking.
//!
//! Rules:
//! - Scheduler state is only touched with interrupts disabled.
//! - The timer interrupt calls [`tick`]; it preempts the current thread only
//!   when no spin lock is held (see `sync::preemption_allowed`).
//! - A thread that returns from its entry function exits; its stack is freed
//!   later by another thread (a thread can never free the stack it runs on).

extern crate alloc;

use crate::sync::{SpinLock, preemption_allowed};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub type ThreadId = u32;

/// Architecture hooks.
#[derive(Clone, Copy)]
pub struct ArchOps {
    /// Saves the callee-saved state on the current stack, stores the stack
    /// pointer through `save`, switches to `load` and restores from there.
    pub switch: unsafe fn(save: *mut usize, load: usize),
    /// Builds the first frame of a new thread on a stack ending at `top` so
    /// that the first switch to it calls `entry(argument)` with interrupts
    /// enabled, and then `exit_current()`. Returns the initial stack pointer.
    pub prepare: fn(top: usize, entry: fn(usize), argument: usize) -> usize,
    /// Disables interrupts, returning whether they were enabled.
    pub disable_interrupts: fn() -> bool,
    pub restore_interrupts: fn(bool),
    /// Waits for the next interrupt (used by the idle thread).
    pub wait_for_interrupt: fn(),
    /// Called (interrupts off) before switching to a thread: installs its
    /// address space (0 = kernel only) and the top of its kernel stack, used
    /// when it traps from user mode.
    pub activate: fn(kernel_stack_top: usize, address_space: usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Ready,
    Running,
    Sleeping {
        until: u64,
    },
    /// Waiting for [`wake`] on `channel` (any stable address works as one),
    /// optionally until a tick `deadline`. `bits` is the futex bitset the
    /// waiter accepts; `u64::MAX` means "any wake".
    Blocked {
        channel: usize,
        deadline: Option<u64>,
        bits: u64,
    },
    Dead,
}

impl State {
    pub const fn name(self) -> &'static str {
        match self {
            State::Ready => "ready",
            State::Running => "running",
            State::Sleeping { .. } => "sleeping",
            State::Blocked { .. } => "blocked",
            State::Dead => "dead",
        }
    }
}

const STACK_SIZE: usize = 64 * 1024;

/// 16-byte aligned stack storage.
#[repr(C, align(16))]
struct StackChunk([u8; 16]);

struct Thread {
    id: ThreadId,
    name: String,
    state: State,
    stack_pointer: usize,
    /// Owns the thread's stack (freed when the thread is reaped). `None` for
    /// the boot thread, which keeps the boot stack.
    #[allow(dead_code)]
    stack: Option<Box<[StackChunk]>>,
    ticks: u64,
    user_ticks: u64,
    system_ticks: u64,
    idle: bool,
    /// Ticks run since the thread last woke up; below [`BURST_MS`] it goes
    /// before threads that only compute (unless it is nice).
    burst: u64,
    /// Ticks run since the thread was last switched to.
    slice: u64,
    /// As in Linux; above 0 the thread never goes first.
    nice: i8,
    kernel_stack_top: usize,
    address_space: usize,
}

/// How long a thread that just woke up keeps going first.
const BURST_MS: u64 = 12;
/// Turn of a thread when others compute too.
const SLICE_MS: u64 = 4;

impl Thread {
    /// Ends a wait.
    fn rouse(&mut self) {
        self.state = State::Ready;
        self.burst = 0;
    }

    fn expired(&self, ticks: u64) -> bool {
        matches!(self.state, State::Sleeping { until } if until <= ticks)
            || matches!(self.state, State::Blocked { deadline: Some(until), .. } if until <= ticks)
    }

    fn urgent(&self, hz: u64) -> bool {
        !self.idle && self.nice <= 0 && self.burst * 1000 < BURST_MS * hz
    }
}

struct Scheduler {
    /// Boxed so `stack_pointer` addresses stay stable while the vector grows.
    #[allow(clippy::vec_box)] // the boxes are what keep the addresses stable
    threads: Vec<Box<Thread>>,
    current: usize,
    next_id: ThreadId,
    ticks: u64,
    hz: u64,
    /// System-wide ticks as `[user, system, idle]`, for `/proc/stat`.
    cpu_ticks: [u64; 3],
}

/// Snapshot of one thread for `ps`.
#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub id: ThreadId,
    pub name: String,
    pub state: State,
    pub ticks: u64,
    pub current: bool,
}

static SCHEDULER: SpinLock<Option<Scheduler>> = SpinLock::new(None);
/// Written once by `init` before `INITIALIZED` is published; read-only
/// afterwards, so interrupt handlers can use it without a lock.
static mut OPS: Option<ArchOps> = None;
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static SWITCHES: AtomicU64 = AtomicU64::new(0);

fn ops() -> ArchOps {
    assert!(is_initialized(), "scheduler not initialized");
    // SAFETY: published before INITIALIZED and never written again.
    unsafe { OPS.expect("scheduler not initialized") }
}

/// Runs `body` with interrupts disabled and the scheduler locked.
fn with_scheduler<R>(body: impl FnOnce(&mut Scheduler) -> R) -> R {
    let ops = ops();
    let enabled = (ops.disable_interrupts)();
    let result = {
        let mut guard = SCHEDULER.lock();
        body(guard.as_mut().expect("scheduler not initialized"))
    };
    (ops.restore_interrupts)(enabled);
    result
}

fn idle_thread(_: usize) {
    let wait = ops().wait_for_interrupt;
    loop {
        wait();
    }
}

/// Turns the running boot context into thread 0 ("main") and starts the
/// idle thread. `hz` is the timer frequency.
pub fn init(arch: ArchOps, hz: u64) {
    assert!(!is_initialized(), "scheduler initialized twice");
    // SAFETY: single-threaded boot; nobody reads OPS before INITIALIZED.
    unsafe { OPS = Some(arch) };
    let main = Box::new(Thread {
        id: 0,
        name: String::from("main"),
        state: State::Running,
        stack_pointer: 0,
        stack: None,
        ticks: 0,
        user_ticks: 0,
        system_ticks: 0,
        idle: false,
        burst: 0,
        slice: 0,
        nice: 0,
        kernel_stack_top: 0,
        address_space: 0,
    });
    let threads = alloc::vec![main];
    *SCHEDULER.lock() = Some(Scheduler {
        threads,
        current: 0,
        next_id: 1,
        ticks: 0,
        hz,
        cpu_ticks: [0; 3],
    });
    INITIALIZED.store(true, Ordering::Release);
    let id = spawn("idle", idle_thread, 0);
    with_scheduler(|scheduler| {
        if let Some(thread) = scheduler.threads.iter_mut().find(|thread| thread.id == id) {
            thread.idle = true;
        }
    });
}

pub fn is_initialized() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

/// Creates a ready thread that runs `entry(argument)`.
pub fn spawn(name: &str, entry: fn(usize), argument: usize) -> ThreadId {
    let chunks = STACK_SIZE / size_of::<StackChunk>();
    let mut stack: Box<[StackChunk]> = (0..chunks).map(|_| StackChunk([0; 16])).collect();
    let top = stack.as_mut_ptr() as usize + STACK_SIZE;
    let stack_pointer = (ops().prepare)(top, entry, argument);
    with_scheduler(|scheduler| {
        let id = scheduler.next_id;
        let nice = scheduler.threads[scheduler.current].nice; // inherited
        scheduler.next_id += 1;
        scheduler.threads.push(Box::new(Thread {
            id,
            name: String::from(name),
            state: State::Ready,
            stack_pointer,
            stack: Some(stack),
            ticks: 0,
            user_ticks: 0,
            system_ticks: 0,
            idle: false,
            burst: 0,
            slice: 0,
            nice,
            kernel_stack_top: top,
            address_space: 0,
        }));
        id
    })
}

impl Scheduler {
    /// Picks the next thread and returns the switch addresses, or `None` to
    /// keep running the current one.
    fn pick_next(&mut self) -> Option<(*mut usize, usize, usize, usize)> {
        // Free threads that died earlier (never the current one).
        let current_id = self.threads[self.current].id;
        self.threads
            .retain(|thread| thread.state != State::Dead || thread.id == current_id);
        self.current = self
            .threads
            .iter()
            .position(|thread| thread.id == current_id)
            .unwrap_or(0);

        let ticks = self.ticks;
        for thread in self.threads.iter_mut() {
            if thread.expired(ticks) {
                thread.rouse();
            }
        }

        let count = self.threads.len();
        let runnable = |thread: &Thread| matches!(thread.state, State::Ready | State::Running);
        let turn = || (1..=count).map(|offset| (self.current + offset) % count);
        // Every fourth tick everyone has a turn, so that threads which keep
        // waking up cannot starve the others.
        let fair = ticks % 4 == 0;
        let next = turn()
            .find(|&index| {
                let thread = &self.threads[index];
                !fair && runnable(thread) && thread.urgent(self.hz)
            })
            .or_else(|| {
                turn().find(|&index| runnable(&self.threads[index]) && !self.threads[index].idle)
            })
            .or_else(|| {
                (0..count).find(|&index| runnable(&self.threads[index]) && self.threads[index].idle)
            })?;
        if next == self.current {
            return None;
        }
        if self.threads[self.current].state == State::Running {
            self.threads[self.current].state = State::Ready;
        }
        self.threads[next].state = State::Running;
        self.threads[next].slice = 0;
        let save: *mut usize = &mut self.threads[self.current].stack_pointer;
        let load = self.threads[next].stack_pointer;
        let (stack_top, space) = (
            self.threads[next].kernel_stack_top,
            self.threads[next].address_space,
        );
        self.current = next;
        Some((save, load, stack_top, space))
    }
}

/// Niceness of the current thread, -20..=19.
pub fn nice() -> i8 {
    with_scheduler(|scheduler| scheduler.threads[scheduler.current].nice)
}

pub fn set_nice(nice: i8) {
    with_scheduler(|scheduler| {
        let current = scheduler.current;
        scheduler.threads[current].nice = nice.clamp(-20, 19);
    });
}

/// Gives up the CPU if another thread is ready.
pub fn schedule() {
    let ops = ops();
    let enabled = (ops.disable_interrupts)();
    let switch = SCHEDULER.lock().as_mut().and_then(Scheduler::pick_next);
    if let Some((save, load, stack_top, space)) = switch {
        SWITCHES.fetch_add(1, Ordering::Relaxed);
        (ops.activate)(stack_top, space);
        // SAFETY: both stack pointers belong to live threads; interrupts are
        // off and the scheduler lock was released above.
        unsafe { (ops.switch)(save, load) };
    }
    (ops.restore_interrupts)(enabled);
}

pub fn yield_now() {
    schedule();
}

/// Timer interrupt hook: counts the tick, wakes sleepers and preempts.
/// Must be called with interrupts disabled, after the interrupt EOI.
fn account_tick(user_mode: bool) {
    let Some(mut guard) = SCHEDULER.try_lock() else {
        return;
    };
    let Some(scheduler) = guard.as_mut() else {
        return;
    };
    scheduler.ticks += 1;
    let current = scheduler.current;
    let thread = &mut scheduler.threads[current];
    thread.ticks += 1;
    let kind = if thread.idle {
        2
    } else if user_mode {
        0
    } else {
        1
    };
    if user_mode {
        thread.user_ticks += 1;
    } else {
        thread.system_ticks += 1;
    }
    scheduler.cpu_ticks[kind] += 1;
    thread.burst += 1;
    thread.slice += 1;
    let over = thread.idle || thread.slice * 1000 >= SLICE_MS * scheduler.hz;
    let (ticks, hz) = (scheduler.ticks, scheduler.hz);
    // Someone who waited goes first, now and not at the end of the turn.
    let called = scheduler.threads.iter().enumerate().any(|(i, t)| {
        i != current && (t.expired(ticks) || t.state == State::Ready && t.urgent(hz))
    });
    drop(guard);
    if (over || called) && preemption_allowed() {
        schedule();
    }
}

/// Timer interrupt while the interrupted context was executing user code.
pub fn tick_user() {
    account_tick(true);
}

/// Timer interrupt while the interrupted context was executing kernel code.
pub fn tick_system() {
    account_tick(false);
}

/// Compatibility hook for architectures not yet passing the interrupted
/// privilege level. Until they switch to `tick_user`/`tick_system`, charge the
/// tick to user time rather than silently reporting zero CPU usage.
pub fn tick() {
    tick_user();
}

/// Sets the address space of the current thread and activates it now.
/// Returns the top of the current thread's kernel stack.
pub fn set_address_space(space: usize) -> usize {
    let ops = ops();
    let enabled = (ops.disable_interrupts)();
    let stack_top = {
        let mut guard = SCHEDULER.lock();
        let scheduler = guard.as_mut().expect("scheduler not initialized");
        let current = scheduler.current;
        scheduler.threads[current].address_space = space;
        scheduler.threads[current].kernel_stack_top
    };
    (ops.activate)(stack_top, space);
    (ops.restore_interrupts)(enabled);
    stack_top
}

pub fn current_id() -> ThreadId {
    with_scheduler(|scheduler| scheduler.threads[scheduler.current].id)
}

/// (user CPU ticks, kernel CPU ticks) charged to a process thread.
pub fn thread_usage(id: ThreadId) -> (u64, u64) {
    with_scheduler(|scheduler| {
        scheduler
            .threads
            .iter()
            .find(|thread| thread.id == id)
            .map_or((0, 0), |thread| (thread.user_ticks, thread.system_ticks))
    })
}

/// Ticks since boot as `[user, system, idle]` (one CPU is scheduled).
pub fn cpu_ticks() -> [u64; 3] {
    if !is_initialized() {
        return [0; 3];
    }
    with_scheduler(|scheduler| scheduler.cpu_ticks)
}

/// (user, kernel) ticks of the running process: the live threads sharing its
/// address space.
// shortcut: threads that already exited are not counted; keep a per-group total
// if thread pools that come and go need to be measured.
pub fn process_usage() -> (u64, u64) {
    if !is_initialized() {
        return (0, 0);
    }
    with_scheduler(|scheduler| {
        let current = &scheduler.threads[scheduler.current];
        let (id, space) = (current.id, current.address_space);
        scheduler
            .threads
            .iter()
            .filter(|thread| thread.id == id || (space != 0 && thread.address_space == space))
            .fold((0, 0), |(user, system), thread| {
                (user + thread.user_ticks, system + thread.system_ticks)
            })
    })
}

/// CPU time consumed by the running thread, in nanoseconds, or `None` before
/// the scheduler exists (early boot and unit tests).
pub fn try_current_thread_cpu_ns() -> Option<u64> {
    if !is_initialized() {
        return None;
    }
    let (user_ticks, system_ticks) = thread_usage(current_id());
    Some((user_ticks + system_ticks).saturating_mul(1_000_000_000) / ticks_per_second())
}

/// Scheduler tick frequency used to convert CPU accounting to timeval.
pub fn ticks_per_second() -> u64 {
    with_scheduler(|scheduler| scheduler.hz.max(1))
}

/// Updates the current thread's display name (used after `execve`).
pub fn rename_current(name: &str) {
    with_scheduler(|scheduler| {
        let current = scheduler.current;
        scheduler.threads[current].name.clear();
        scheduler.threads[current].name.push_str(name);
    });
}

/// Sleeps for at least `milliseconds` (rounded up to whole ticks).
pub fn sleep_ms(milliseconds: u64) {
    with_scheduler(|scheduler| {
        let ticks = (milliseconds * scheduler.hz).div_ceil(1000).max(1);
        let until = scheduler.ticks + ticks;
        let current = scheduler.current;
        scheduler.threads[current].state = State::Sleeping { until };
    });
    schedule();
}

/// Runs `body` with interrupts disabled (directly if the scheduler is not
/// running yet). Data shared with interrupt handlers must be locked inside.
pub fn without_interrupts<R>(body: impl FnOnce() -> R) -> R {
    if !is_initialized() {
        return body();
    }
    let ops = ops();
    let enabled = (ops.disable_interrupts)();
    let result = body();
    (ops.restore_interrupts)(enabled);
    result
}

/// Blocks the current thread until `ready()` returns true. `ready` is
/// evaluated with interrupts disabled, so a [`wake`] from an interrupt
/// handler cannot slip in between the check and the block (no lost
/// wake-ups). `ready` must not use the scheduler.
pub fn wait_until(channel: usize, ready: impl Fn() -> bool) {
    let _ = wait_until_timeout(channel, None, ready);
}

/// Blocks until `ready()` returns true or `timeout_ms` milliseconds elapse.
/// Returns `true` if `ready()` became true, or `false` on timeout.
pub fn wait_until_timeout(
    channel: usize,
    timeout_ms: Option<u64>,
    ready: impl FnMut() -> bool,
) -> bool {
    wait_until_timeout_bits(channel, u64::MAX, timeout_ms, ready)
}

/// Like [`wait_until_timeout`], accepting only futex wakes that intersect
/// `bits`. `FUTEX_WAIT_BITSET` waiters that a plain `FUTEX_WAKE` targets are
/// woken too, because a plain wake matches every bit.
pub fn wait_until_timeout_bits(
    channel: usize,
    bits: u64,
    timeout_ms: Option<u64>,
    mut ready: impl FnMut() -> bool,
) -> bool {
    if timeout_ms == Some(0) {
        return ready();
    }
    let deadline = timeout_ms.map(|ms| {
        with_scheduler(|scheduler| {
            let ticks = (ms.saturating_mul(scheduler.hz)).div_ceil(1000).max(1);
            scheduler.ticks.saturating_add(ticks)
        })
    });
    loop {
        let done = with_scheduler(|scheduler| {
            if ready() {
                return Some(true);
            }
            if deadline.is_some_and(|until| scheduler.ticks >= until) {
                return Some(false);
            }
            let current = scheduler.current;
            scheduler.threads[current].state = State::Blocked {
                channel,
                deadline,
                bits,
            };
            None
        });
        if let Some(result) = done {
            return result;
        }
        schedule();
    }
}

/// Blocks until `ready()` is true or an unblocked signal is pending.
/// Returns `true` for readiness and `false` for signal interruption.
pub fn wait_until_interruptible(
    channel: usize,
    ready: impl Fn() -> bool,
    interrupted: impl Fn() -> bool,
) -> bool {
    loop {
        let done = with_scheduler(|scheduler| {
            if ready() {
                return Some(true);
            }
            if interrupted() {
                return Some(false);
            }
            let current = scheduler.current;
            scheduler.threads[current].state = State::Blocked {
                channel,
                deadline: None,
                bits: u64::MAX,
            };
            None
        });
        if let Some(result) = done {
            return result;
        }
        schedule();
    }
}

/// Makes a specific thread ready, including a thread blocked on another wait
/// channel. Used to deliver process-directed signals.
pub fn wake_thread(id: ThreadId) {
    if !is_initialized() {
        return;
    }
    with_scheduler(|scheduler| {
        if let Some(thread) = scheduler.threads.iter_mut().find(|thread| thread.id == id)
            && matches!(thread.state, State::Blocked { .. })
        {
            thread.rouse();
        }
    });
}

/// Makes every thread blocked on `channel` ready. Safe from interrupt
/// handlers.
pub fn wake(channel: usize) {
    let _ = wake_count(channel);
}

/// Wakes up to `limit` threads waiting on `channel` and returns the number
/// made ready. A zero limit is a no-op, matching FUTEX_WAKE semantics.
pub fn wake_limit(channel: usize, limit: usize) -> usize {
    wake_limit_bits(channel, limit, u64::MAX)
}

/// Wakes up to `limit` threads waiting on `channel` whose futex bitset
/// intersects `mask`, and returns the number made ready.
pub fn wake_limit_bits(channel: usize, limit: usize, mask: u64) -> usize {
    if !is_initialized() || limit == 0 || mask == 0 {
        return 0;
    }
    with_scheduler(|scheduler| {
        let mut count = 0;
        for thread in scheduler.threads.iter_mut() {
            if count == limit {
                break;
            }
            if let State::Blocked {
                channel: waiting,
                bits,
                ..
            } = thread.state
                && waiting == channel
                && bits & mask != 0
            {
                thread.rouse();
                count += 1;
            }
        }
        count
    })
}

/// `FUTEX_REQUEUE`: makes up to `wake` waiters of `from` ready and moves up to
/// `move_count` more to `to` without waking them. Returns `(woken, moved)`.
pub fn requeue(from: usize, to: usize, wake: usize, move_count: usize) -> (usize, usize) {
    if !is_initialized() || from == to {
        return (0, 0);
    }
    with_scheduler(|scheduler| {
        let mut woken = 0;
        let mut moved = 0;
        for thread in scheduler.threads.iter_mut() {
            let State::Blocked {
                channel,
                deadline,
                bits,
            } = thread.state
            else {
                continue;
            };
            if channel != from {
                continue;
            }
            if woken < wake {
                thread.rouse();
                woken += 1;
            } else if moved < move_count {
                thread.state = State::Blocked {
                    channel: to,
                    deadline,
                    bits,
                };
                moved += 1;
            } else {
                break;
            }
        }
        (woken, moved)
    })
}

/// Wakes every thread waiting on `channel` and returns the number made ready.
pub fn wake_count(channel: usize) -> usize {
    wake_limit(channel, usize::MAX)
}

/// Ends the current thread. Called when an entry function returns.
pub fn exit_current() -> ! {
    with_scheduler(|scheduler| {
        let current = scheduler.current;
        scheduler.threads[current].state = State::Dead;
    });
    schedule();
    unreachable!("a dead thread was scheduled again");
}

/// Waits until thread `id` has finished.
pub fn join(id: ThreadId) {
    loop {
        let alive = with_scheduler(|scheduler| {
            scheduler
                .threads
                .iter()
                .any(|thread| thread.id == id && thread.state != State::Dead)
        });
        if !alive {
            return;
        }
        sleep_ms(1);
    }
}

pub fn context_switches() -> u64 {
    SWITCHES.load(Ordering::Relaxed)
}

/// Calls `visit` for every thread (for `ps`).
pub fn for_each_thread(mut visit: impl FnMut(ThreadInfo)) {
    let snapshot: Vec<ThreadInfo> = with_scheduler(|scheduler| {
        scheduler
            .threads
            .iter()
            .enumerate()
            .map(|(index, thread)| ThreadInfo {
                id: thread.id,
                name: thread.name.clone(),
                state: thread.state,
                ticks: thread.ticks,
                current: index == scheduler.current,
            })
            .collect()
    });
    for info in snapshot {
        visit(info);
    }
}

/// Boot self-test: two threads that never yield must both make progress
/// (proves timer preemption), two preempted floating-point threads must get
/// bit-exact results (FP/SIMD state preserved), a sleeper must wake on time,
/// and every thread must exit and be reaped.
pub fn self_test(uptime_ms: fn() -> u64) -> Result<u64, &'static str> {
    static BUSY: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    static WAKEUPS: AtomicU64 = AtomicU64::new(0);
    static STOP: AtomicU64 = AtomicU64::new(0);
    static FLOAT_RESULTS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    const FLOAT_STEPS: u32 = 2_000_000;

    /// Long floating-point computation whose intermediate values live in
    /// FP/SIMD registers; any register corruption by an interrupt or a
    /// context switch changes the final bits.
    fn float_work(seed: usize) -> u64 {
        let mut accumulator = core::hint::black_box(seed as f64 + 0.25);
        let mut other = core::hint::black_box(1.0f64 / (seed as f64 + 3.0));
        for step in 0..FLOAT_STEPS {
            accumulator = accumulator * 0.999_999 + other * (step as f64);
            other = other * 1.000_001 - accumulator * 1e-12;
        }
        (accumulator + other).to_bits()
    }
    fn float_thread(slot: usize) {
        FLOAT_RESULTS[slot].store(float_work(slot + 1), Ordering::Relaxed);
    }

    fn busy(slot: usize) {
        while STOP.load(Ordering::Relaxed) == 0 {
            BUSY[slot].fetch_add(1, Ordering::Relaxed);
            core::hint::spin_loop();
        }
    }
    fn sleeper(_: usize) {
        for _ in 0..3 {
            sleep_ms(50);
            WAKEUPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Reference values, computed before any other thread exists.
    let expected = [float_work(1), float_work(2)];

    let start = uptime_ms();
    let f0 = spawn("float-0", float_thread, 0);
    let f1 = spawn("float-1", float_thread, 1);
    let a = spawn("busy-a", busy, 0);
    let b = spawn("busy-b", busy, 1);
    let c = spawn("sleeper", sleeper, 0);
    sleep_ms(300);
    STOP.store(1, Ordering::Relaxed);
    join(a);
    join(b);
    join(c);
    join(f0);
    join(f1);
    let elapsed = uptime_ms() - start;
    if BUSY[0].load(Ordering::Relaxed) == 0 || BUSY[1].load(Ordering::Relaxed) == 0 {
        return Err("a busy thread never ran: no preemption");
    }
    for (slot, value) in expected.iter().enumerate() {
        if FLOAT_RESULTS[slot].load(Ordering::Relaxed) != *value {
            return Err("FP/SIMD state was corrupted across preemption");
        }
    }
    if WAKEUPS.load(Ordering::Relaxed) != 3 {
        return Err("the sleeping thread did not wake three times");
    }
    if elapsed < 150 {
        return Err("sleeps returned too early");
    }
    // Let the reaper run once more, then only main and idle may remain.
    yield_now();
    let mut remaining = 0;
    for_each_thread(|_| remaining += 1);
    if remaining != 2 {
        return Err("finished threads were not reaped");
    }
    Ok(context_switches())
}

#[cfg(test)]
mod tests {
    use super::{Scheduler, StackChunk, State, Thread};
    extern crate std;
    use std::boxed::Box;
    use std::string::String;
    use std::vec::Vec;

    fn thread(id: u32, state: State, idle: bool) -> Box<Thread> {
        Box::new(Thread {
            id,
            name: String::from("t"),
            state,
            stack_pointer: 0x1000 * id as usize,
            stack: Some(Box::new([StackChunk([0; 16])])),
            ticks: 0,
            user_ticks: 0,
            system_ticks: 0,
            idle,
            // Plain round robin unless a test says otherwise.
            burst: u64::MAX / 1000,
            slice: 0,
            nice: 0,
            kernel_stack_top: 0,
            address_space: 0,
        })
    }

    #[allow(clippy::vec_box)] // same layout as `Scheduler::threads`
    fn scheduler(threads: Vec<Box<Thread>>) -> Scheduler {
        Scheduler {
            threads,
            current: 0,
            next_id: 10,
            ticks: 0,
            hz: 100,
            cpu_ticks: [0; 3],
        }
    }

    #[test]
    fn round_robin_skips_idle_while_work_exists() {
        let mut s = scheduler(std::vec![
            thread(0, State::Running, false),
            thread(1, State::Ready, true),
            thread(2, State::Ready, false),
            thread(3, State::Ready, false),
        ]);
        let order: Vec<u32> = (0..4)
            .map(|_| {
                let (_, load, _, _) = s.pick_next().unwrap();
                (load / 0x1000) as u32
            })
            .collect();
        assert_eq!(order, [2, 3, 0, 2]);
        assert_eq!(
            s.threads
                .iter()
                .filter(|t| t.state == State::Running)
                .count(),
            1
        );
    }

    #[test]
    fn who_waited_goes_before_who_computes() {
        let mut s = scheduler(std::vec![
            thread(0, State::Running, false),
            thread(1, State::Ready, true),
            thread(2, State::Ready, false),
            thread(3, State::Sleeping { until: 1 }, false),
            thread(4, State::Sleeping { until: 1 }, false),
        ]);
        s.hz = 1000;
        s.threads[3].nice = 5;
        s.ticks = 1;
        let (_, load, _, _) = s.pick_next().unwrap();
        assert_eq!(load, 0x4000);
        // Its burst is over: round robin again.
        s.threads[4].burst = super::BURST_MS;
        let (_, load, _, _) = s.pick_next().unwrap();
        assert_eq!(load, 0);
        // And a fair tick ignores who is urgent.
        s.threads[4].rouse();
        s.ticks = 4;
        let (_, load, _, _) = s.pick_next().unwrap();
        assert_eq!(load, 0x2000);
    }

    #[test]
    fn idle_runs_only_when_nothing_else_can() {
        let mut s = scheduler(std::vec![
            thread(0, State::Running, false),
            thread(1, State::Ready, true),
        ]);
        // Current is runnable and is the only real thread: keep running.
        assert!(s.pick_next().is_none());
        s.threads[0].state = State::Sleeping { until: 5 };
        let (_, load, _, _) = s.pick_next().unwrap();
        assert_eq!(load, 0x1000);
        // Wake-up happens once the tick count reaches the deadline.
        s.ticks = 5;
        let (_, load, _, _) = s.pick_next().unwrap();
        assert_eq!(load, 0);
    }

    #[test]
    fn dead_threads_are_reaped_but_never_the_current_one() {
        let mut s = scheduler(std::vec![
            thread(0, State::Running, false),
            thread(1, State::Ready, true),
            thread(2, State::Dead, false),
        ]);
        s.threads[0].state = State::Dead;
        let (_, load, _, _) = s.pick_next().unwrap(); // switches to idle
        assert_eq!(load, 0x1000);
        // Thread 2 was reaped; thread 0 survives until it is no longer current.
        assert_eq!(s.threads.iter().map(|t| t.id).collect::<Vec<_>>(), [0, 1]);
        assert!(s.pick_next().is_none());
        assert_eq!(s.threads.iter().map(|t| t.id).collect::<Vec<_>>(), [1]);
    }
}
