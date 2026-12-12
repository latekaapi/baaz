//! [`LockOrRecover`]: take a mutex even after a panic poisoned it.
//!
//! A mutex is poisoned when a thread panics while holding it. Every later
//! `.lock().expect(..)` then panics too, so one panic (in a caller's
//! closure, say) takes the whole shared object down with it. The state a
//! panic leaves is no worse than a half-applied update, and the guarded
//! values here are maps and handles that stay valid; so the lock is taken
//! anyway and the event logged, with the caller's location.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// `.lock_or_recover()` on a [`Mutex`]: the guard, poisoned or not.
pub trait LockOrRecover<T> {
    /// Lock, recovering the guard from a poisoned mutex (and logging that it
    /// was poisoned, with the caller's location).
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> LockOrRecover<T> for Mutex<T> {
    #[track_caller]
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned: PoisonError<MutexGuard<'_, T>>| {
            let at = std::panic::Location::caller();
            eprintln!(
                "baaz: a panic poisoned the {} lock; recovered at {}:{}",
                std::any::type_name::<T>(),
                at.file(),
                at.line()
            );
            poisoned.into_inner()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poisoned_lock_still_gives_its_value() {
        let shared = std::sync::Arc::new(Mutex::new(vec![1]));
        let inside = std::sync::Arc::clone(&shared);
        let _ = std::thread::spawn(move || {
            let mut held = inside.lock().unwrap();
            held.push(2);
            panic!("a panic while holding the lock");
        })
        .join();
        assert!(shared.is_poisoned());
        assert_eq!(*shared.lock_or_recover(), vec![1, 2]);
    }
}
