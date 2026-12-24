//! Minimal spin lock for early kernel state.
//!
//! Interrupts are still disabled on every architecture, so a lock can never
//! be re-entered from an interrupt handler. Once interrupts are enabled (H3)
//! the holders must disable them while locked.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Number of spin locks currently held. The scheduler never preempts a
/// thread while this is non-zero: on a single CPU, switching away from a lock
/// holder would make the next thread that wants the lock spin forever.
static LOCKS_HELD: AtomicUsize = AtomicUsize::new(0);

/// True when no spin lock is held, so preemption is safe.
pub fn preemption_allowed() -> bool {
    LOCKS_HELD.load(Ordering::Acquire) == 0
}

pub struct SpinLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: access to `value` is serialized by `locked`.
unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLock<T> {}

impl<T: Default> Default for SpinLock<T> {
    fn default() -> Self {
        SpinLock::new(T::default())
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for SpinLock<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Best effort: lock and debug the inner value.
        f.debug_tuple("SpinLock").field(&*self.lock()).finish()
    }
}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        LOCKS_HELD.fetch_add(1, Ordering::AcqRel);
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
        SpinLockGuard { lock: self }
    }

    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        LOCKS_HELD.fetch_add(1, Ordering::AcqRel);
        let acquired = self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        if acquired {
            Some(SpinLockGuard { lock: self })
        } else {
            LOCKS_HELD.fetch_sub(1, Ordering::AcqRel);
            None
        }
    }
}

pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard proves exclusive ownership of the lock.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard proves exclusive ownership of the lock.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        LOCKS_HELD.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::SpinLock;

    #[test]
    fn guards_are_exclusive_and_released() {
        let lock = SpinLock::new(5u32);
        {
            let mut guard = lock.lock();
            *guard += 1;
            assert!(lock.try_lock().is_none());
        }
        assert_eq!(*lock.try_lock().unwrap(), 6);
        // The counter is global: other tests may hold their own locks now, but
        // a leaked one never lets it reach zero.
        assert!((0..1_000_000).any(|_| {
            std::thread::yield_now();
            super::preemption_allowed()
        }));
    }
}
