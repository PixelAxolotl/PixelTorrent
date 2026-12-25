//! Real-disk helpers shared by the guarded-open tests.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Torrent over `<dir>/Show` with 16 KiB pieces; returns (bytes, info hash).
pub fn torrent_of(show: &Path, web_seed: Option<&str>) -> (Vec<u8>, String) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let made = rt
        .block_on(async {
            librqbit::create_torrent(
                show,
                librqbit::CreateTorrentOptions {
                    name: Some("Show"),
                    trackers: vec![],
                    piece_length: Some(16384),
                    ..Default::default()
                },
                &librqbit::spawn_utils::BlockingSpawner::new(2),
            )
            .await
        })
        .unwrap();
    let mut bytes = made.as_bytes().unwrap().to_vec();
    if let Some(seed) = web_seed {
        bytes = pixeltorrent::create::append_url_list(bytes, &[seed.to_owned()]);
    }
    let hash = librqbit::torrent_from_bytes(&bytes)
        .unwrap()
        .info_hash
        .as_string();
    (bytes, hash)
}

/// Torrent "Show" over `files` in the given order, 16 KiB pieces; returns
/// (bytes, info hash). `walkdir` order differs between filesystems.
pub fn torrent_in_order(files: &[(&str, Vec<u8>)], web_seed: Option<&str>) -> (Vec<u8>, String) {
    let mut out = b"d4:infod5:filesl".to_vec();
    let mut data = Vec::new();
    for (name, content) in files {
        out.extend(format!("d6:lengthi{}e4:pathl", content.len()).bytes());
        for part in name.split('/') {
            out.extend(format!("{}:{part}", part.len()).bytes());
        }
        out.extend(b"ee");
        data.extend_from_slice(content);
    }
    let hashes: Vec<u8> = data
        .chunks(16384)
        .flat_map(pixeltorrent::verification::sha1)
        .collect();
    out.extend(
        format!(
            "e4:name4:Show12:piece lengthi16384e6:pieces{}:",
            hashes.len()
        )
        .bytes(),
    );
    out.extend(hashes);
    out.extend(b"ee");
    if let Some(seed) = web_seed {
        out = pixeltorrent::create::append_url_list(out, &[seed.to_owned()]);
    }
    let hash = librqbit::torrent_from_bytes(&out)
        .unwrap()
        .info_hash
        .as_string();
    (out, hash)
}

/// Makes `path` unopenable while the returned value lives.
pub fn make_unreadable(path: &Path) -> impl Drop {
    struct Guard(PathBuf, Option<std::fs::File>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.1.take();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
            }
        }
    }
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        Some(
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(path)
                .unwrap(),
        )
    };
    #[cfg(unix)]
    let held = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        None
    };
    Guard(path.to_path_buf(), held)
}

/// Length, checksum and modification time of one file.
pub type Print = (usize, [u8; 20], SystemTime);

/// Every file under `root`.
pub fn snapshot(root: &Path) -> BTreeMap<PathBuf, Print> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Print>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else if meta.is_file() {
                let data = std::fs::read(&path).unwrap();
                let sum = pixeltorrent::verification::sha1(&data);
                out.insert(path.clone(), (data.len(), sum, meta.modified().unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

/// A directory junction on Windows, a symlink elsewhere.
pub fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            // cmd reads a forward slash as the start of a switch.
            .arg(link.components().collect::<std::path::PathBuf>())
            .arg(target.components().collect::<std::path::PathBuf>())
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }
}

/// Removes the link that `link_dir` made, not what it leads to.
pub fn unlink_dir(link: &Path) {
    #[cfg(unix)]
    std::fs::remove_file(link).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(link).unwrap();
}

pub fn wait_until(what: &str, done: impl FnMut() -> bool) {
    wait_or(what, done, String::new);
}

/// `wait_until` that says with `last` how things stood when time ran out.
pub fn wait_or(what: &str, mut done: impl FnMut() -> bool, last: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut tries = 0;
    while !done() {
        tries += 1;
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what} after {tries} tries; {}",
            last()
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Local web seed serving files under `root` with `Range` support.
pub fn serve(root: PathBuf) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let root = root.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let Ok(n) = conn.read(&mut buf) else { return };
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .replace("%20", " ");
                let range = req.lines().find_map(|l| {
                    let v = l.to_lowercase();
                    let (a, b) = v.strip_prefix("range: bytes=")?.split_once('-')?;
                    Some((a.parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?))
                });
                let Ok(data) = std::fs::read(root.join(&path)) else {
                    let _ = conn.write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    );
                    return;
                };
                let (status, body) = match range {
                    Some((a, b)) if b < data.len() => ("206 Partial Content", data[a..=b].to_vec()),
                    _ => ("200 OK", data),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(&body);
            });
        }
    });
    port
}
