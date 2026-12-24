//! Optional app lock: hashing, lock file handling and the command layer.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::applock::{
    self, LockError, LockStatus, DEFAULT_ITERATIONS, HASH_LEN, LOCK_FILE, SALT_LEN,
};
use pixeltorrent::backup;
use pixeltorrent::commands::{self, UnlockResult};
use pixeltorrent::store::{Settings, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-lock-test-{}-{id}",
        std::process::id()
    ));
    temp::prepare(&dir);
    dir
}

fn fast_enable(path: &std::path::Path, pin: &str) {
    applock::enable_with(path, pin, pin, 2_000).unwrap();
}

#[test]
fn pin_is_never_stored_and_hash_is_salted() {
    let dir = fresh_dir();
    let path = dir.join(LOCK_FILE);
    fast_enable(&path, "1234");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("1234"));
    let first: applock::LockFile = serde_json::from_str(&text).unwrap();
    assert_eq!(first.version, 1);
    assert_eq!(first.salt.len(), SALT_LEN * 2);
    assert_eq!(first.hash.len(), HASH_LEN * 2);
    assert!(applock::verify(&first, "1234"));
    assert!(!applock::verify(&first, "12345"));

    // The same PIN on another lock gets a fresh salt and a different hash.
    let other = fresh_dir().join(LOCK_FILE);
    fast_enable(&other, "1234");
    let second: applock::LockFile =
        serde_json::from_str(&std::fs::read_to_string(&other).unwrap()).unwrap();
    assert_ne!(first.salt, second.salt);
    assert_ne!(first.hash, second.hash);
}

#[test]
fn default_hash_is_slow_and_uses_many_rounds() {
    let dir = fresh_dir();
    let path = dir.join(LOCK_FILE);
    applock::enable(&path, "secret", "secret").unwrap();
    let rec: applock::LockFile =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(rec.iterations, DEFAULT_ITERATIONS);
    assert!(rec.iterations >= 500_000);
    assert!(applock::verify(&rec, "secret"));
}

#[test]
fn enable_requires_non_empty_matching_entries() {
    let dir = fresh_dir();
    let path = dir.join(LOCK_FILE);
    assert!(matches!(
        applock::enable_with(&path, "  ", "  ", 2_000),
        Err(LockError::PinEmpty)
    ));
    assert!(matches!(
        applock::enable_with(&path, "1234", "1235", 2_000),
        Err(LockError::PinMismatch)
    ));
    assert!(!path.exists());
    fast_enable(&path, "1234");
    assert!(matches!(
        applock::enable_with(&path, "abcd", "abcd", 2_000),
        Err(LockError::AlreadyEnabled)
    ));
}

#[test]
fn change_needs_current_and_replaces_hash() {
    let dir = fresh_dir();
    let path = dir.join(LOCK_FILE);
    fast_enable(&path, "old-pin");
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(matches!(
        applock::change_with(&path, "wrong", "new-pin", "new-pin", 2_000),
        Err(LockError::WrongPin)
    ));
    assert!(matches!(
        applock::change_with(&path, "old-pin", "new-pin", "other", 2_000),
        Err(LockError::PinMismatch)
    ));
    applock::change_with(&path, "old-pin", "new-pin", "new-pin", 2_000).unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert_ne!(before, after);
    let rec: applock::LockFile = serde_json::from_str(&after).unwrap();
    assert!(!applock::verify(&rec, "old-pin"));
    assert!(applock::verify(&rec, "new-pin"));
}

#[test]
fn disable_needs_current_and_removes_only_the_lock_file() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store
        .save_settings(&Settings {
            save_path: dir.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
    store
        .add_feed(&pixeltorrent::store::Feed::new(
            "https://example.com/rss",
            "show",
        ))
        .unwrap();
    commands::lock_enable(&store, "1234", "1234").unwrap();
    assert!(commands::lock_status(&store).enabled);
    assert_eq!(
        commands::lock_disable(&store, "nope").unwrap_err().code,
        "wrong_pin"
    );
    assert!(dir.join(LOCK_FILE).exists());
    commands::lock_disable(&store, "1234").unwrap();
    assert!(!dir.join(LOCK_FILE).exists());
    assert!(!commands::lock_status(&store).enabled);
    assert_eq!(
        store.load_settings().unwrap().save_path,
        dir.join("dl").to_string_lossy()
    );
    assert_eq!(store.load_feeds().unwrap().len(), 1);
}

#[test]
fn damaged_lock_file_fails_closed_without_losing_data() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store
        .save_settings(&Settings {
            save_path: dir.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
    store
        .add_feed(&pixeltorrent::store::Feed::new(
            "https://example.com/rss",
            "show",
        ))
        .unwrap();
    std::fs::write(dir.join(LOCK_FILE), b"{not json").unwrap();
    let status = applock::read_status(&dir.join(LOCK_FILE));
    assert_eq!(status, LockStatus::Damaged);
    assert!(status.enabled());
    assert!(status.damaged());
    let info = commands::lock_status(&store);
    assert!(info.enabled && info.damaged);
    assert_eq!(commands::lock_verify(&store, "1234"), UnlockResult::Damaged);
    assert_eq!(
        commands::lock_disable(&store, "1234").unwrap_err().code,
        "lock_damaged"
    );
    assert_eq!(
        commands::lock_enable(&store, "1", "1").unwrap_err().code,
        "lock_damaged"
    );
    // Still unreadable, but settings and feeds are intact.
    assert!(dir.join(LOCK_FILE).exists());
    assert_eq!(store.load_feeds().unwrap().len(), 1);
    assert_eq!(
        store.load_settings().unwrap().save_path,
        dir.join("dl").to_string_lossy()
    );

    // Known-value record with valid JSON but bad salt length is also damaged.
    std::fs::write(
        dir.join(LOCK_FILE),
        br#"{"version":1,"salt":"00","hash":"00","iterations":1}"#,
    )
    .unwrap();
    assert_eq!(
        applock::read_status(&dir.join(LOCK_FILE)),
        LockStatus::Damaged
    );
}

#[test]
fn wrong_tries_get_a_growing_capped_delay() {
    assert_eq!(applock::unlock_delay(0), Duration::ZERO);
    assert_eq!(applock::unlock_delay(1), Duration::ZERO);
    assert_eq!(applock::unlock_delay(2), Duration::ZERO);
    assert_eq!(applock::unlock_delay(3), Duration::from_secs(1));
    assert_eq!(applock::unlock_delay(4), Duration::from_secs(2));
    assert_eq!(applock::unlock_delay(5), Duration::from_secs(4));
    assert_eq!(applock::unlock_delay(6), Duration::from_secs(8));
    assert_eq!(applock::unlock_delay(7), Duration::from_secs(16));
    assert_eq!(applock::unlock_delay(8), Duration::from_secs(30));
    assert_eq!(applock::unlock_delay(200), Duration::from_secs(30));
}

#[test]
fn the_wait_after_wrong_tries_reads_well() {
    let text = |secs| applock::wrong_try_text(Duration::from_secs(secs));
    assert_eq!(text(0), "Wrong PIN or password.");
    assert_eq!(text(1), "Wrong PIN or password. Try again in 1 second.");
    assert_eq!(text(2), "Wrong PIN or password. Try again in 2 seconds.");
}

/// The app hides its window through `lock`, whichever way it goes to the tray.
#[test]
fn a_window_that_was_hidden_is_locked_while_the_lock_is_on() {
    let gate = applock::Gate::new(true);
    assert!(gate.is_locked(), "it starts locked");
    assert!(!gate.lock(), "already covered");
    assert!(gate.unlock(true) && !gate.is_locked());
    assert!(gate.lock() && gate.is_locked(), "hidden to the tray");

    let gate = applock::Gate::new(false);
    assert!(!gate.lock() && !gate.is_locked());
    gate.set_enabled(true);
    assert!(!gate.is_locked(), "turning it on does not lock yet");
    assert!(gate.lock());
}

/// Checking a PIN takes a moment, and the window can go to the tray meanwhile.
#[test]
fn a_right_pin_that_comes_after_the_window_was_hidden_unlocks_nothing() {
    let gate = applock::Gate::new(true);
    gate.lock();
    assert!(!gate.unlock(false) && gate.is_locked());
    // Turning the lock off always opens it.
    gate.set_enabled(false);
    assert!(gate.unlock(false) && !gate.is_locked());
}

#[test]
fn backup_never_contains_or_changes_the_lock() {
    let src_dir = fresh_dir();
    let src = Store::open(&src_dir).unwrap();
    src.save_settings(&Settings {
        save_path: src_dir.join("dl").to_string_lossy().into_owned(),
        ..Default::default()
    })
    .unwrap();
    fast_enable(&src.lock_file_path(), "source-pin");
    let json = backup::to_json(&backup::create(&src, 1).unwrap()).unwrap();
    assert!(!json.contains("salt"));
    assert!(!json.contains("hash"));
    assert!(!json.contains("source-pin"));
    assert!(!json.contains(LOCK_FILE));

    let dst_dir = fresh_dir();
    let dst = Store::open(&dst_dir).unwrap();
    fast_enable(&dst.lock_file_path(), "dest-pin");
    let before = std::fs::read_to_string(dst.lock_file_path()).unwrap();
    let parsed = backup::parse(&json).unwrap();
    backup::restore(&dst, &parsed).unwrap();
    assert_eq!(
        std::fs::read_to_string(dst.lock_file_path()).unwrap(),
        before
    );
    let rec: applock::LockFile = serde_json::from_str(&before).unwrap();
    assert!(applock::verify(&rec, "dest-pin"));
}

#[test]
fn commands_report_wrong_pin_and_unlock() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert_eq!(commands::lock_verify(&store, "x"), UnlockResult::NotEnabled);
    commands::lock_enable(&store, "2468", "2468").unwrap();
    assert!(commands::lock_status(&store).enabled);
    assert_eq!(
        commands::lock_verify(&store, "1111"),
        UnlockResult::WrongPin
    );
    assert_eq!(
        commands::lock_verify(&store, "2468"),
        UnlockResult::Unlocked
    );
    assert_eq!(
        commands::lock_enable(&store, "a", "a").unwrap_err().code,
        "lock_state"
    );
    commands::lock_change(&store, "2468", "1357", "1357").unwrap();
    assert_eq!(
        commands::lock_verify(&store, "2468"),
        UnlockResult::WrongPin
    );
    assert_eq!(
        commands::lock_verify(&store, "1357"),
        UnlockResult::Unlocked
    );
    assert_eq!(
        commands::lock_change(&store, "bad", "1", "1")
            .unwrap_err()
            .code,
        "wrong_pin"
    );
}
