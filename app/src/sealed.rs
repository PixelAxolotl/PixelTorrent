//! Small files that must not lie around as plain text.
//!
//! Like the app lock this is privacy, not protection: the key is a file next to
//! the data, readable by this user only. It keeps the text out of a file search
//! or a glance, not from someone who has the whole data folder. The PIN cannot
//! be the key: links arrive, and have to be saved, before it was entered.

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use std::io::{self, Write};
use std::path::Path;

/// No JSON starts like this.
const MAGIC: &[u8] = b"PTSEALED1";
const KEY_LEN: usize = 32;

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    let filled = SystemRandom::new().fill(&mut bytes);
    filled.map_err(|_| io::Error::other("random number generator unavailable"))?;
    Ok(bytes)
}

fn cipher(key: &[u8]) -> io::Result<LessSafeKey> {
    let key = UnboundKey::new(&CHACHA20_POLY1305, key);
    let key = key.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the key is damaged"))?;
    Ok(LessSafeKey::new(key))
}

/// The key in `path`; a new one when there is none or it is unusable.
pub fn key(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(key) if key.len() == KEY_LEN => return Ok(key),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let key = random::<KEY_LEN>()?;
    let tmp = path.with_extension("key.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(&key)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(key.to_vec())
}

pub fn is_sealed(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

pub fn seal(key: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
    let nonce = random::<NONCE_LEN>()?;
    let mut data = plain.to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(MAGIC),
            &mut data,
        )
        .map_err(|_| io::Error::other("cannot seal"))?;
    Ok([MAGIC, &nonce, &data].concat())
}

pub fn open(key: &[u8], sealed: &[u8]) -> io::Result<Vec<u8>> {
    let damaged = || io::Error::new(io::ErrorKind::InvalidData, "wrong key or damaged");
    let rest = sealed.strip_prefix(MAGIC).ok_or_else(damaged)?;
    let (nonce, data) = rest.split_at_checked(NONCE_LEN).ok_or_else(damaged)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| damaged())?;
    let mut data = data.to_vec();
    let plain = cipher(key)?.open_in_place(nonce, Aad::from(MAGIC), &mut data);
    Ok(plain.map_err(|_| damaged())?.to_vec())
}
