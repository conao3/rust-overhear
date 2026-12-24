//! Lock helpers with one policy for poisoning.
//!
//! A panic in one worker must not disable captions for the rest of the session, so a
//! poisoned lock is recovered and its current value stays in use.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub trait MutexExt<T: ?Sized> {
    /// Lock, recovering the guard when a previous holder panicked.
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> MutexExt<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub trait RwLockExt<T: ?Sized> {
    /// Lock for reading, recovering the guard when a writer panicked.
    fn read_recover(&self) -> RwLockReadGuard<'_, T>;
    /// Lock for writing, recovering the guard when a previous writer panicked.
    fn write_recover(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T: ?Sized> RwLockExt<T> for RwLock<T> {
    fn read_recover(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_recover(&self) -> RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_locks_stay_usable() {
        let mutex = Mutex::new(1);
        let rwlock = RwLock::new(1);
        std::thread::scope(|scope| {
            let result = scope
                .spawn(|| {
                    let _mutex = mutex.lock().unwrap();
                    let _rwlock = rwlock.write().unwrap();
                    panic!("poison both locks");
                })
                .join();
            assert!(result.is_err());
        });
        assert!(mutex.is_poisoned() && rwlock.is_poisoned());

        *mutex.lock_recover() += 1;
        *rwlock.write_recover() += 1;
        assert_eq!(*mutex.lock_recover(), 2);
        assert_eq!(*rwlock.read_recover(), 2);
    }
}
