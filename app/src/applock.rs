//! Optional app lock: a PIN or password screen that hides the window's contents.
//! It is a privacy screen, not encryption. Only a random salt and a salted
//! PBKDF2-HMAC-SHA256 hash are stored; the PIN itself is never written.

use ring::pbkdf2::{derive, PBKDF2_HMAC_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const LOCK_FILE: &str = "lock.json";
pub const DEFAULT_ITERATIONS: u32 = 600_000;
pub const SALT_LEN: usize = 16;
pub const HASH_LEN: usize = 32;
const VERSION: u32 = 1;
const MAX_ITERATIONS: u32 = 5_000_000;
const FREE_TRIES: u32 = 3;
const MAX_DELAY_SECS: u64 = 30;

pub const DAMAGED_MESSAGE: &str =
    "The lock file is damaged, so PixelTorrent stays locked. Close the app and delete lock.json in the data folder to turn the lock off.";
pub const SCREENSHOTS_LOCKED_MESSAGE: &str =
    "Screenshots are unavailable while PixelTorrent is locked. Unlock first.";
pub const NOTICE_TITLE: &str = "PixelTorrent is locked";
pub const NOTICE_BODY: &str = "A notice is waiting. Unlock PixelTorrent to see it.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockFile {
    pub version: u32,
    pub salt: String,
    pub hash: String,
    pub iterations: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockStatus {
    Absent,
    Locked(LockFile),
    Damaged,
}

impl LockStatus {
    /// A damaged file fails closed: it counts as locked.
    pub fn enabled(&self) -> bool {
        !matches!(self, LockStatus::Absent)
    }

    pub fn damaged(&self) -> bool {
        matches!(self, LockStatus::Damaged)
    }
}

#[derive(Debug)]
pub enum LockError {
    PinEmpty,
    PinMismatch,
    AlreadyEnabled,
    NotEnabled,
    WrongPin,
    Damaged(PathBuf),
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::PinEmpty => write!(f, "Enter a PIN or password."),
            LockError::PinMismatch => write!(f, "The two PIN or password entries do not match."),
            LockError::AlreadyEnabled => {
                write!(
                    f,
                    "App lock is already on. Enter the current PIN to change it."
                )
            }
            LockError::NotEnabled => write!(f, "App lock is not on."),
            LockError::WrongPin => write!(f, "Current PIN or password is wrong."),
            LockError::Damaged(_) => write!(f, "{DAMAGED_MESSAGE}"),
            LockError::Io(e) => write!(f, "Cannot save app lock: {e}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        LockError::Io(e)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn valid_rounds(iterations: u32) -> bool {
    (1..=MAX_ITERATIONS).contains(&iterations)
}

/// Salted slow hash; the salt is stored beside the hash, never the PIN.
pub fn hash_pin(pin: &str, salt: &[u8], iterations: u32) -> Result<Vec<u8>, LockError> {
    let rounds = NonZeroU32::new(iterations)
        .filter(|_| valid_rounds(iterations))
        .ok_or_else(|| LockError::Io(io::Error::other("bad iteration count")))?;
    let mut hash = [0u8; HASH_LEN];
    derive(PBKDF2_HMAC_SHA256, rounds, salt, pin.as_bytes(), &mut hash);
    Ok(hash.to_vec())
}

fn make_record(pin: &str, iterations: u32) -> Result<LockFile, LockError> {
    if pin.trim().is_empty() {
        return Err(LockError::PinEmpty);
    }
    if !valid_rounds(iterations) {
        return Err(LockError::Io(io::Error::other("bad iteration count")));
    }
    let mut salt = [0u8; SALT_LEN];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| LockError::Io(io::Error::other("random number generator unavailable")))?;
    let hash = hash_pin(pin, &salt, iterations)?;
    Ok(LockFile {
        version: VERSION,
        salt: hex_encode(&salt),
        hash: hex_encode(&hash),
        iterations,
    })
}

fn record_valid(rec: &LockFile) -> bool {
    rec.version == VERSION
        && valid_rounds(rec.iterations)
        && hex_decode(&rec.salt).is_some_and(|b| b.len() == SALT_LEN)
        && hex_decode(&rec.hash).is_some_and(|b| b.len() == HASH_LEN)
}

/// Read the lock file. Missing is absent; unreadable or invalid is damaged.
pub fn read_status(path: &Path) -> LockStatus {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return LockStatus::Absent,
        Err(e) => {
            log::warn!("app lock: cannot read {}: {e}", path.display());
            return LockStatus::Damaged;
        }
    };
    match serde_json::from_slice::<LockFile>(&bytes) {
        Ok(rec) if record_valid(&rec) => LockStatus::Locked(rec),
        Ok(_) => {
            log::warn!("app lock: {} has an invalid record", path.display());
            LockStatus::Damaged
        }
        Err(e) => {
            log::warn!("app lock: {} is damaged: {e}", path.display());
            LockStatus::Damaged
        }
    }
}

pub fn verify(rec: &LockFile, pin: &str) -> bool {
    if !record_valid(rec) {
        return false;
    }
    let (Some(salt), Some(stored)) = (hex_decode(&rec.salt), hex_decode(&rec.hash)) else {
        return false;
    };
    let Ok(derived) = hash_pin(pin, &salt, rec.iterations) else {
        return false;
    };
    if derived.len() != stored.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in derived.iter().zip(&stored) {
        diff |= a ^ b;
    }
    diff == 0
}

fn write_record(path: &Path, rec: &LockFile) -> Result<(), LockError> {
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| LockError::Io(io::Error::other(e.to_string())))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn enable(path: &Path, pin: &str, confirm: &str) -> Result<(), LockError> {
    enable_with(path, pin, confirm, DEFAULT_ITERATIONS)
}

pub fn enable_with(
    path: &Path,
    pin: &str,
    confirm: &str,
    iterations: u32,
) -> Result<(), LockError> {
    match read_status(path) {
        LockStatus::Absent => {}
        LockStatus::Locked(_) => return Err(LockError::AlreadyEnabled),
        LockStatus::Damaged => return Err(LockError::Damaged(path.to_path_buf())),
    }
    if pin.trim().is_empty() {
        return Err(LockError::PinEmpty);
    }
    if pin != confirm {
        return Err(LockError::PinMismatch);
    }
    let rec = make_record(pin, iterations)?;
    write_record(path, &rec)
}

pub fn change(path: &Path, current: &str, new: &str, confirm: &str) -> Result<(), LockError> {
    change_with(path, current, new, confirm, DEFAULT_ITERATIONS)
}

pub fn change_with(
    path: &Path,
    current: &str,
    new: &str,
    confirm: &str,
    iterations: u32,
) -> Result<(), LockError> {
    let rec = match read_status(path) {
        LockStatus::Locked(rec) => rec,
        LockStatus::Absent => return Err(LockError::NotEnabled),
        LockStatus::Damaged => return Err(LockError::Damaged(path.to_path_buf())),
    };
    if !verify(&rec, current) {
        return Err(LockError::WrongPin);
    }
    if new.trim().is_empty() {
        return Err(LockError::PinEmpty);
    }
    if new != confirm {
        return Err(LockError::PinMismatch);
    }
    let rec = make_record(new, iterations)?;
    write_record(path, &rec)
}

pub fn disable(path: &Path, current: &str) -> Result<(), LockError> {
    let rec = match read_status(path) {
        LockStatus::Locked(rec) => rec,
        LockStatus::Absent => return Err(LockError::NotEnabled),
        LockStatus::Damaged => return Err(LockError::Damaged(path.to_path_buf())),
    };
    if !verify(&rec, current) {
        return Err(LockError::WrongPin);
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Whether the window must be covered. Starts locked when the lock is on.
pub struct Gate {
    enabled: AtomicBool,
    locked: AtomicBool,
}

impl Gate {
    pub fn new(enabled: bool) -> Self {
        Gate {
            enabled: enabled.into(),
            locked: enabled.into(),
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// Lock if the lock is on. True when that is new: cover the window now.
    pub fn lock(&self) -> bool {
        self.enabled.load(Ordering::SeqCst) && !self.locked.swap(true, Ordering::SeqCst)
    }

    /// The PIN was right. It can come after the window went to the tray while it
    /// was checked: then the window stays locked. True when it is unlocked.
    pub fn unlock(&self, on_screen: bool) -> bool {
        if on_screen || !self.enabled.load(Ordering::SeqCst) {
            self.locked.store(false, Ordering::SeqCst);
        }
        !self.is_locked()
    }
}

pub fn wrong_try_text(delay: Duration) -> String {
    match delay.as_secs() {
        0 => "Wrong PIN or password.".to_owned(),
        1 => "Wrong PIN or password. Try again in 1 second.".to_owned(),
        n => format!("Wrong PIN or password. Try again in {n} seconds."),
    }
}

/// Delay after consecutive wrong tries: none for the first few, then growing
/// by powers of two up to the cap.
pub fn unlock_delay(failures: u32) -> Duration {
    if failures < FREE_TRIES {
        return Duration::ZERO;
    }
    let secs = 1u64
        .checked_shl((failures - FREE_TRIES).min(5))
        .unwrap_or(MAX_DELAY_SECS)
        .min(MAX_DELAY_SECS);
    Duration::from_secs(secs)
}
