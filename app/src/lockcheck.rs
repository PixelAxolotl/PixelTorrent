//! Mutex guards that, in debug builds, panic instead of deadlocking when a
//! thread takes a lock it already holds or breaks the order in `main.rs`.
//! Not checked: `autorun.rs` locks engine and store itself, as does the tray slot.

use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard};

/// Engine, then store, then one leaf (every other lock).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    Engine,
    Store,
    Files,
    Add,
    AddWindow,
    FilesWindow,
    MainWindow,
    View,
    Selected,
    PendingRemove,
    Requests,
    Tags,
    Stats,
    Automation,
    PresetPending,
    PresetRepair,
    Refresh,
    Held,
    DialogGuard,
    Launched,
}

pub struct Tracked<'a, T> {
    guard: MutexGuard<'a, T>,
    _held: held::Held,
}

/// Lock `mutex`, recovering from poisoning. The check runs before blocking.
#[track_caller]
pub fn lock<T>(name: Lock, mutex: &Mutex<T>) -> Tracked<'_, T> {
    let held = held::Held::new(name);
    Tracked {
        guard: mutex.lock().unwrap_or_else(|e| e.into_inner()),
        _held: held,
    }
}

impl<T> Deref for Tracked<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for Tracked<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

/// Before work that can wait on a drive: this thread may hold no lock.
#[track_caller]
pub fn none_held() {
    held::none();
}

#[cfg(debug_assertions)]
mod held {
    use super::Lock;
    use std::cell::RefCell;
    use std::panic::Location;

    type Entry = (Lock, &'static Location<'static>);

    thread_local! {
        static HELD: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    }

    fn rank(lock: Lock) -> u8 {
        match lock {
            Lock::Engine => 0,
            Lock::Store => 1,
            _ => 2,
        }
    }

    #[track_caller]
    pub fn none() {
        let caller = Location::caller();
        if let Some((h, at)) = HELD.with_borrow(|held| held.first().copied()) {
            panic!("slow work at {caller} while {h:?} is held (taken at {at})");
        }
    }

    pub struct Held(Lock);

    impl Held {
        #[track_caller]
        pub fn new(name: Lock) -> Self {
            let caller = Location::caller();
            let clash = HELD.with_borrow(|held| {
                held.iter()
                    .find(|(h, _)| *h == name || rank(*h) >= rank(name))
                    .copied()
            });
            // The borrow has ended: unwinding drops guards, which borrow again.
            match clash {
                Some((h, at)) if h == name => {
                    panic!("lock {name:?} taken again at {caller}, already held since {at}")
                }
                Some((h, at)) => panic!(
                    "lock order: {name:?} taken at {caller} while {h:?} is held (taken at {at})"
                ),
                None => HELD.with_borrow_mut(|held| held.push((name, caller))),
            }
            Held(name)
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            // try_with: a guard may be dropped while the thread is shutting down.
            let _ = HELD.try_with(|held| {
                let mut held = held.borrow_mut();
                if let Some(i) = held.iter().rposition(|(h, _)| *h == self.0) {
                    held.remove(i);
                }
            });
        }
    }
}

#[cfg(not(debug_assertions))]
mod held {
    pub fn none() {}

    pub struct Held;

    impl Held {
        pub fn new(_: super::Lock) -> Self {
            Held
        }
    }
}
