//! A mutex lock that ignores poisoning.

use std::sync::{Mutex, MutexGuard};

pub(crate) trait Locked<T: ?Sized> {
    /// Lock, even if the mutex is poisoned.
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> Locked<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
