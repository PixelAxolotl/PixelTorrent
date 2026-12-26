//! Fast resume: the have-pieces list is kept in `fastresume_dir` so a restart
//! skips the full re-hash, and a missing data file still forces a re-check.
//! No network: DHT, trackers and the listener are all off.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pixeltorrent::engine::{AddOptions, AddSpec, Backend, Engine, EngineCaps};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::store::Store;

#[path = "common/disk.rs"]
mod disk;

struct Fixture {
    base: PathBuf,
    hash: String,
    torrent: Vec<u8>,
}

fn session(base: &Path) -> PeerSession {
    let config = SessionConfig {
        enable_incoming: false,
        upnp: false,
        natpmp: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        fastresume_dir: Some(base.join("fastresume")),
        ..SessionConfig::default()
    };
    PeerSession::new_with_config(base.join("out"), config).unwrap()
}

fn fixture(name: &str) -> Fixture {
    let base = std::env::temp_dir().join(format!("pixeltorrent-fr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let show = base.join("out").join("Show");
    std::fs::create_dir_all(&show).unwrap();
    std::fs::write(show.join("a.bin"), vec![7u8; 100_000]).unwrap();
    std::fs::write(show.join("b.bin"), vec![9u8; 70_000]).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let made = rt
        .block_on(async {
            librqbit::create_torrent(
                &show,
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
    let torrent = made.as_bytes().unwrap().to_vec();
    let hash = librqbit::torrent_from_bytes(&torrent)
        .unwrap()
        .info_hash
        .as_string();
    Fixture {
        base,
        hash,
        torrent,
    }
}

/// Add the torrent and wait for the initial check to settle; returns
/// (finished, progress_bytes, total_bytes).
fn add_and_check(backend: &mut PeerSession, f: &Fixture) -> (bool, u64, u64) {
    backend.remember_source(
        &f.hash,
        Source::TorrentBytes {
            bytes: f.torrent.clone(),
        },
    );
    backend.configure_add(
        &f.hash,
        &AddSpec {
            output_dir: f.base.join("out").to_string_lossy().into_owned(),
            folder: "Show".to_owned(),
            only_files: None,
            file_priorities: None,
            sequential: None,
        },
    );
    backend.set_import_overwrite(&f.hash, true);
    let handle = backend.add_torrent(&f.hash).unwrap().expect("handle");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let s = handle.stats();
        if matches!(s.state, librqbit::TorrentStatsState::Live) {
            return (s.finished, s.progress_bytes, s.total_bytes);
        }
        assert!(Instant::now() < deadline, "check did not finish: {s}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn bitv(f: &Fixture) -> PathBuf {
    f.base.join("fastresume").join(format!("{}.bitv", f.hash))
}

#[test]
fn restart_reuses_bitfield_and_seeds() {
    let f = fixture("reuse");
    {
        let mut s = session(&f.base);
        let (finished, progress, total) = add_and_check(&mut s, &f);
        assert!(finished, "complete data should check as finished");
        assert_eq!(progress, total);
        assert!(bitv(&f).exists(), ".bitv written after first check");
    }
    let stamp = std::fs::metadata(bitv(&f)).unwrap().modified().unwrap();
    {
        let mut s = session(&f.base);
        let (finished, progress, total) = add_and_check(&mut s, &f);
        assert!(finished, "second start reaches seeding");
        assert_eq!(progress, total);
    }
    // A reused bitfield is not rewritten by the initial check.
    assert_eq!(
        std::fs::metadata(bitv(&f)).unwrap().modified().unwrap(),
        stamp
    );
    let _ = std::fs::remove_dir_all(&f.base);
}

/// Backup programs and media libraries go by that time.
#[test]
fn opening_complete_files_keeps_their_modified_time() {
    let f = fixture("mtime");
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    let files = ["a.bin", "b.bin"].map(|name| f.base.join("out").join("Show").join(name));
    for file in &files {
        let file = std::fs::File::options().write(true).open(file).unwrap();
        file.set_modified(old).unwrap();
    }
    // The first look at imported files, then a normal start.
    for _ in 0..2 {
        let mut s = session(&f.base);
        assert!(add_and_check(&mut s, &f).0);
        drop(s);
        for file in &files {
            assert_eq!(std::fs::metadata(file).unwrap().modified().unwrap(), old);
        }
    }
    let _ = std::fs::remove_dir_all(&f.base);
}

/// Edited at the same length while the app was closed.
#[test]
fn an_edited_file_forces_a_full_recheck() {
    let f = fixture("edited");
    assert!(add_and_check(&mut session(&f.base), &f).0);
    let path = f.base.join("out").join("Show").join("a.bin");
    let mut data = std::fs::read(&path).unwrap();
    // One piece that is always looked at, and one that is not.
    for at in [0, 60_000] {
        data[at] ^= 1;
    }
    std::fs::write(&path, data).unwrap();
    let (finished, progress, total) = add_and_check(&mut session(&f.base), &f);
    assert!(!finished);
    assert_eq!(progress, total - 2 * 16_384);
    let _ = std::fs::remove_dir_all(&f.base);
}

#[test]
fn deleted_data_file_forces_full_recheck() {
    let f = fixture("deleted");
    {
        let mut s = session(&f.base);
        assert!(add_and_check(&mut s, &f).0);
        assert!(bitv(&f).exists());
    }
    // Deleted while the app is closed.
    std::fs::remove_file(f.base.join("out").join("Show").join("b.bin")).unwrap();
    {
        let mut s = session(&f.base);
        let (finished, progress, total) = add_and_check(&mut s, &f);
        assert!(!finished, "missing file must not count as complete");
        assert!(progress < total, "progress {progress} of {total}");
        // The piece straddling a.bin/b.bin fails too, so a bit under a.bin.
        assert!(
            progress > 0 && progress <= 100_000,
            "only the surviving file counts, got {progress}"
        );
    }
    let _ = std::fs::remove_dir_all(&f.base);
}

/// Less than the 16 MB after which librqbit saves its list by itself.
#[test]
fn an_unfinished_download_keeps_its_pieces() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Then {
        Pause,
        Quit,
        Crash,
    }
    for then in [Then::Pause, Then::Quit, Then::Crash] {
        let base = std::env::temp_dir().join(format!(
            "pixeltorrent-fr-unfinished-{then:?}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let part: Vec<u8> = (0..3 << 20).map(|i: u32| (i >> 7) as u8).collect();
        // The web seed does not have the second file.
        let host = base.join("host");
        std::fs::create_dir_all(host.join("Show")).unwrap();
        std::fs::write(host.join("Show/a.bin"), &part).unwrap();
        let url = format!("http://127.0.0.1:{}/", disk::serve(host));
        let files = [("a.bin", part.clone()), ("b.bin", part)];
        let (torrent, hash) = disk::torrent_in_order(&files, Some(&url));
        let f = Fixture {
            base: base.clone(),
            hash: hash.clone(),
            torrent,
        };

        let backend = session(&base);
        backend.set_web_seeds(true);
        let bytes = f.torrent.clone();
        backend.remember_source(&hash, Source::TorrentBytes { bytes });
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        let store = Store::open(base.join("store")).unwrap();
        let mut engine = Engine::new(backend, store, caps);
        let out = base.join("out").to_string_lossy().into_owned();
        engine
            .add_with_options(hash.clone(), "Show".to_owned(), out, AddOptions::default())
            .unwrap();
        disk::wait_until("the first file", || {
            engine.tick_elapsed(1);
            engine.jobs()[0].downloaded_bytes == 3 << 20
        });
        match then {
            Then::Pause => engine.pause(&hash).unwrap(),
            Then::Quit => engine.save_all().unwrap(),
            Then::Crash => (0..10).for_each(|_| engine.tick_elapsed(1)),
        }

        // What is on disk now is what the next start gets.
        let saved: u32 = std::fs::read(bitv(&f))
            .unwrap()
            .iter()
            .map(|b| b.count_ones())
            .sum();
        assert_eq!(saved, 3 << 6, "{then:?}");
        let next = Fixture {
            base: base.join("next"),
            ..f
        };
        std::fs::create_dir_all(next.base.join("out/Show")).unwrap();
        std::fs::create_dir_all(next.base.join("fastresume")).unwrap();
        std::fs::copy(
            base.join("fastresume").join(format!("{hash}.bitv")),
            bitv(&next),
        )
        .unwrap();
        for name in ["out/Show/a.bin", "out/Show/b.bin"] {
            std::fs::copy(base.join(name), next.base.join(name)).unwrap();
        }
        let (finished, progress, _) = add_and_check(&mut session(&next.base), &next);
        assert!(!finished);
        assert_eq!(progress, 3 << 20, "{then:?}");
        drop(engine);
        let _ = std::fs::remove_dir_all(&base);
    }
}
