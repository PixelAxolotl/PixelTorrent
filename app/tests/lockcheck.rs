#![cfg(debug_assertions)]

use pixeltorrent::lockcheck::{lock, Lock};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

fn panic_text(run: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(run)).expect_err("expected a lock panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn same_lock_twice_panics_with_name_and_caller() {
    let store = Mutex::new(());
    let text = panic_text(|| {
        let _first = lock(Lock::Store, &store);
        let _second = lock(Lock::Store, &store);
    });
    assert!(text.contains("Store taken again"), "{text}");
    assert!(text.contains(file!()), "{text}");
}

#[test]
fn wrong_order_panics() {
    let (engine, store, files, view) = (
        Mutex::new(()),
        Mutex::new(()),
        Mutex::new(()),
        Mutex::new(()),
    );
    let text = panic_text(|| {
        let _store = lock(Lock::Store, &store);
        let _engine = lock(Lock::Engine, &engine);
    });
    assert!(text.contains("Engine taken"), "{text}");
    assert!(text.contains("Store is held"), "{text}");
    let text = panic_text(|| {
        let _view = lock(Lock::View, &view);
        let _files = lock(Lock::Files, &files);
    });
    assert!(text.contains("View is held"), "{text}");
}

#[test]
fn documented_order_and_retake_after_drop_are_allowed() {
    let (engine, store, view) = (Mutex::new(0), Mutex::new(0), Mutex::new(0));
    for _ in 0..2 {
        let _engine = lock(Lock::Engine, &engine);
        let _store = lock(Lock::Store, &store);
        *lock(Lock::View, &view) += 1;
        *lock(Lock::View, &view) += 1;
    }
    let first = lock(Lock::Engine, &engine);
    let second = lock(Lock::Store, &store);
    drop(first);
    drop(second);
    let _store = lock(Lock::Store, &store);
    assert_eq!(*lock(Lock::View, &view), 4);
}

#[test]
fn each_thread_is_tracked_on_its_own() {
    let engine = Mutex::new(0);
    std::thread::scope(|scope| {
        let mut held = lock(Lock::Engine, &engine);
        let other = scope.spawn(|| *lock(Lock::Engine, &engine) += 1);
        *held += 1;
        drop(held);
        other
            .join()
            .expect("another thread may wait for the same lock");
    });
    assert_eq!(*lock(Lock::Engine, &engine), 2);
}

#[test]
fn the_episodes_dialog_guard_is_a_checked_leaf_lock() {
    let (guard, store) = (Mutex::new(()), Mutex::new(()));
    let text = panic_text(|| {
        let _guard = lock(Lock::DialogGuard, &guard);
        let _store = lock(Lock::Store, &store);
    });
    assert!(text.contains("DialogGuard is held"), "{text}");
    for source in [
        include_str!("../src/main.rs"),
        include_str!("../src/wiring/downloader.rs"),
    ] {
        assert!(!source.contains("dialog_guard.lock()"), "taken unchecked");
    }
}
