//! Preferences, disk guard, suspicious files, notices, update check,
//! single-instance forwarding and registry command strings.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::instance::{self, Claim, LaunchItem};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::quiet::{self, NoticeTracker, QuietPrefs};
use pixeltorrent::store::{Settings, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

static NEXT: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-qb-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

const MB: u64 = 1024 * 1024;

#[test]
fn disk_guard_blocks_below_the_limit_and_releases_with_headroom() {
    let prefs = QuietPrefs {
        disk_min_mb: 1000,
        ..QuietPrefs::default()
    };
    assert!(quiet::disk_block_reason(Some(2000 * MB), &prefs, false, "D:").is_none());
    let msg = quiet::disk_block_reason(Some(500 * MB), &prefs, false, "D:").unwrap();
    assert!(msg.contains("500 MB") && msg.contains("D:"), "{msg}");
    // Just above the limit is not enough to release; 10% headroom is.
    assert!(quiet::disk_block_reason(Some(1050 * MB), &prefs, true, "D:").is_some());
    assert!(quiet::disk_block_reason(Some(1101 * MB), &prefs, true, "D:").is_none());
    // Unknown free space never blocks.
    assert!(quiet::disk_block_reason(None, &prefs, true, "D:").is_none());
}

#[test]
fn disk_guard_can_be_turned_off() {
    let prefs = QuietPrefs {
        disk_guard: false,
        ..QuietPrefs::default()
    };
    assert!(quiet::disk_block_reason(Some(0), &prefs, false, "C:").is_none());
    let prefs = QuietPrefs {
        disk_min_mb: 0,
        ..QuietPrefs::default()
    };
    assert!(quiet::disk_block_reason(Some(0), &prefs, false, "C:").is_none());
}

#[test]
fn drive_label_reads_the_letter() {
    assert_eq!(quiet::drive_label(r"d:\Downloads"), "D:");
    assert_eq!(quiet::drive_label("relative"), "the save folder's drive");
}

#[cfg(windows)]
#[test]
fn free_bytes_reads_a_real_drive_even_for_a_missing_folder() {
    let dir = fresh_dir().join("not").join("created").join("yet");
    assert!(quiet::free_bytes(&dir).is_some_and(|b| b > 0));
}

fn listed(paths: &[&str]) -> Vec<ListedFile> {
    paths
        .iter()
        .enumerate()
        .map(|(index, p)| ListedFile {
            index,
            path: (*p).to_owned(),
            len: 1,
        })
        .collect()
}

#[test]
fn risky_files_start_unticked_only_when_the_warning_is_on() {
    let files = listed(&["show/ep1.mkv", "show/setup.exe", "show/readme.txt", "x.LNK"]);
    assert_eq!(
        quiet::default_checked(&files, true),
        vec![true, false, true, false]
    );
    assert_eq!(quiet::default_checked(&files, false), vec![true; 4]);
    assert_eq!(
        quiet::suspicious_among(["a.msi", "b.mkv", "c.bat", "d.scr"]),
        vec!["a.msi", "c.bat", "d.scr"]
    );
}

fn job(id: &str, state: JobState, error: Option<&str>) -> Job {
    Job {
        id: id.to_owned(),
        name: format!("Name {id}"),
        size_bytes: 10,
        progress: 0.0,
        down_speed: 0,
        up_speed: 0,
        peers: 0,
        eta_secs: None,
        state,
        error: error.map(str::to_owned),
        uploaded_total: 0,
        downloaded_bytes: 0,
        fetched_bytes: 10,
        ratio: 0.0,
        added_at: 0,
        stalled: None,
        priority: Default::default(),
    }
}

#[test]
fn notices_fire_on_transitions_but_not_on_first_sight() {
    let prefs = QuietPrefs {
        notify_complete: true,
        ..QuietPrefs::default()
    };
    let none = |_: &str| Vec::new();
    let mut t = NoticeTracker::default();
    // Already finished when the app opens: silent.
    assert!(t
        .observe(&[job("a", JobState::Done, None)], &prefs, &none)
        .is_empty());
    assert!(t
        .observe(&[job("b", JobState::Active, None)], &prefs, &none)
        .is_empty());
    let out = t.observe(
        &[
            job("a", JobState::Done, None),
            job("b", JobState::Done, None),
        ],
        &prefs,
        &none,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "Download complete");
    assert_eq!(out[0].body, "Name b");
    // Same state again: nothing new.
    assert!(t
        .observe(&[job("b", JobState::Done, None)], &prefs, &none)
        .is_empty());
}

#[test]
fn a_download_that_finishes_before_it_is_first_seen_still_notifies() {
    let prefs = QuietPrefs {
        notify_complete: true,
        ..QuietPrefs::default()
    };
    let none = |_: &str| Vec::new();
    let mut t = NoticeTracker::default();
    assert!(t.observe(&[], &prefs, &none).is_empty());
    let mut quick = job("q", JobState::Done, None);
    quick.added_at = u64::MAX;
    let out = t.observe(&[quick], &prefs, &none);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].body, "Name q");
}

#[test]
fn error_notices_carry_the_message_and_respect_the_switches() {
    let none = |_: &str| Vec::new();
    let mut t = NoticeTracker::default();
    let prefs = QuietPrefs {
        notify_complete: true,
        ..QuietPrefs::default()
    };
    t.observe(&[job("a", JobState::Active, None)], &prefs, &none);
    let out = t.observe(
        &[job("a", JobState::Error, Some("disk full"))],
        &prefs,
        &none,
    );
    assert_eq!(out.len(), 1);
    assert!(out[0].warning);
    assert!(out[0].body.contains("disk full"));

    let quiet_prefs = QuietPrefs {
        notify_errors: false,
        notify_complete: false,
        ..QuietPrefs::default()
    };
    let mut t = NoticeTracker::default();
    t.observe(
        &[
            job("a", JobState::Active, None),
            job("b", JobState::Active, None),
        ],
        &quiet_prefs,
        &none,
    );
    assert!(t
        .observe(
            &[
                job("a", JobState::Error, Some("x")),
                job("b", JobState::Done, None)
            ],
            &quiet_prefs,
            &none
        )
        .is_empty());
}

#[test]
fn completion_notice_warns_about_risky_files() {
    let prefs = QuietPrefs {
        notify_complete: true,
        ..QuietPrefs::default()
    };
    let risky = |id: &str| {
        if id == "a" {
            vec!["Pack/setup.exe".to_owned()]
        } else {
            Vec::new()
        }
    };
    let mut t = NoticeTracker::default();
    t.observe(
        &[
            job("a", JobState::Active, None),
            job("b", JobState::Active, None),
        ],
        &prefs,
        &risky,
    );
    let out = t.observe(
        &[
            job("a", JobState::Done, None),
            job("b", JobState::Done, None),
        ],
        &prefs,
        &risky,
    );
    assert_eq!(out.len(), 2);
    let a = out.iter().find(|n| n.body.contains("Name a")).unwrap();
    assert!(a.warning && a.body.contains("setup.exe"), "{a:?}");
    let b = out.iter().find(|n| n.body == "Name b").unwrap();
    assert!(!b.warning);

    // With the warning off the closure is not consulted.
    let off = QuietPrefs {
        notify_complete: true,
        warn_suspicious: false,
        ..QuietPrefs::default()
    };
    let mut t = NoticeTracker::default();
    t.observe(&[job("a", JobState::Active, None)], &off, &risky);
    let out = t.observe(&[job("a", JobState::Done, None)], &off, &risky);
    assert!(!out[0].warning);
}

#[test]
fn release_json_and_versions() {
    let json = r#"{"tag_name":"v0.3.1","html_url":"https://github.com/PixelAxolotl/PixelTorrent/releases/tag/v0.3.1"}"#;
    let r = quiet::parse_release(json).unwrap();
    assert_eq!(r.tag, "v0.3.1");
    assert!(r.url.starts_with("https://github.com/"));
    // A non-https link is replaced by the releases page.
    let r = quiet::parse_release(r#"{"tag_name":"1.0","html_url":"javascript:alert(1)"}"#).unwrap();
    assert_eq!(
        r.url,
        "https://github.com/PixelAxolotl/PixelTorrent/releases"
    );
    assert!(quiet::parse_release("{}").is_none());
    assert!(quiet::parse_release("not json").is_none());
    assert!(quiet::is_newer(env!("CARGO_PKG_VERSION"), "v99.0.0"));
    assert!(!quiet::is_newer("1.2.3", "v1.2.3"));
    assert!(quiet::is_due(0, 100, 86_400));
    assert!(!quiet::is_due(100, 200, 86_400));
    assert!(quiet::is_due(100, 100 + 86_400, 86_400));
}

#[test]
fn old_settings_files_get_quiet_defaults() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_settings(&Settings::default()).unwrap();
    // Strip the new section to look like a file from before this feature.
    let path = dir.join("settings.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("quiet");
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.quiet, QuietPrefs::default());
    assert!(!loaded.quiet.notify_complete && !loaded.quiet.minimize_to_tray);
    // A partial section keeps unspecified fields at their defaults.
    v.as_object_mut().unwrap().insert(
        "quiet".into(),
        serde_json::json!({"minimize_to_tray": true}),
    );
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let loaded = store.load_settings().unwrap();
    assert!(loaded.quiet.minimize_to_tray && loaded.quiet.disk_guard);
}

#[test]
fn launch_args_pick_out_links_files_and_the_minimized_flag() {
    let parsed = instance::parse_args([
        "--minimized",
        "magnet:?xt=urn:btih:abc",
        r"C:\dl\a.TORRENT",
        "--unknown",
        "notes.txt",
        "MAGNET:?xt=urn:btih:def",
    ]);
    assert!(parsed.minimized);
    assert_eq!(
        parsed.items,
        vec![
            LaunchItem::Magnet("magnet:?xt=urn:btih:abc".into()),
            LaunchItem::TorrentFile(PathBuf::from(r"C:\dl\a.TORRENT")),
            LaunchItem::Magnet("MAGNET:?xt=urn:btih:def".into()),
        ]
    );
    assert!(instance::parse_args(Vec::<String>::new()).items.is_empty());
}

#[test]
fn second_launch_forwards_its_arguments_to_the_first() {
    let dir = fresh_dir();
    let primary = match instance::claim(&dir, &[]).unwrap() {
        Claim::Primary(l) => l,
        _ => panic!("nothing was running"),
    };
    let (tx, rx) = mpsc::channel();
    let _guard = primary.serve(move |args| {
        let _ = tx.send(args);
    });
    let args = vec![
        "magnet:?xt=urn:btih:abc".to_owned(),
        "C:\\a.torrent".to_owned(),
    ];
    match instance::claim(&dir, &args).unwrap() {
        Claim::Forwarded => {}
        _ => panic!("a second primary started"),
    }
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), args);
}

#[test]
fn forwarding_rejects_a_wrong_token() {
    use std::io::{Read, Write};
    let dir = fresh_dir();
    let primary = match instance::claim(&dir, &[]).unwrap() {
        Claim::Primary(l) => l,
        _ => panic!(),
    };
    let (tx, rx) = mpsc::channel();
    let _guard = primary.serve(move |args| {
        let _ = tx.send(args);
    });
    let port: u16 = std::fs::read_to_string(dir.join("instance.port"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"PIXELTORRENT 1 wrong\nmagnet:?xt=urn:btih:evil\n\n")
        .unwrap();
    let mut reply = String::new();
    let _ = s.read_to_string(&mut reply);
    assert!(!reply.contains("OK"));
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}

/// Its window is gone, and it still deletes files for some seconds.
#[test]
fn a_link_opened_while_the_first_copy_closes_goes_to_the_next_one() {
    let dir = fresh_dir();
    let Claim::Primary(first) = instance::claim(&dir, &[]).unwrap() else {
        panic!();
    };
    let (tx, rx) = mpsc::channel();
    let guard = first.serve(move |args| {
        let _ = tx.send(args);
    });
    guard.close();
    let ended = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        drop(guard);
        std::time::Instant::now()
    });
    let link = ["magnet:?xt=urn:btih:abc".to_owned()];
    let next = instance::claim(&dir, &link).unwrap();
    let started = std::time::Instant::now();
    assert!(
        matches!(next, Claim::Primary(_)),
        "it opens the link itself"
    );
    assert!(ended.join().unwrap() <= started, "not beside the first");
    assert!(rx.try_recv().is_err(), "nobody would see it there");
}

/// The first copy still loads its torrents: it listens, but answers later.
#[test]
fn a_link_waits_for_a_first_copy_that_is_still_starting() {
    let dir = fresh_dir();
    let Claim::Primary(first) = instance::claim(&dir, &[]).unwrap() else {
        panic!();
    };
    let (tx, rx) = mpsc::channel();
    let started = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        first.serve(move |args| {
            let _ = tx.send(args);
        })
    });
    let link = ["magnet:?xt=urn:btih:abc".to_owned()];
    let second = instance::claim(&dir, &link);
    let _guard = started.join().unwrap();
    assert!(matches!(second.unwrap(), Claim::Forwarded));
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), link);
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_err(), "once");
}

/// It closes right after the answer: what it said OK to has to be there by then.
#[test]
fn a_link_is_passed_on_before_the_launch_that_brought_it_gets_its_ok() {
    let dir = fresh_dir();
    let Claim::Primary(first) = instance::claim(&dir, &[]).unwrap() else {
        panic!();
    };
    let inbox = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let taken = inbox.clone();
    let _guard = first.serve(move |args| {
        std::thread::sleep(Duration::from_millis(300));
        taken.lock().unwrap().extend(args);
    });
    let link = ["magnet:?xt=urn:btih:abc".to_owned()];
    let second = instance::claim(&dir, &link).unwrap();
    assert!(matches!(second, Claim::Forwarded));
    assert_eq!(*inbox.lock().unwrap(), link);
}

/// The first copy hangs. Two copies would write the same files.
#[test]
fn a_second_copy_never_starts_beside_one_that_does_not_answer() {
    let dir = fresh_dir();
    let first = instance::claim(&dir, &[]).unwrap();
    let port = std::fs::read(dir.join("instance.port")).unwrap();
    let link = ["magnet:?xt=urn:btih:abc".to_owned()];
    let refused = instance::claim(&dir, &link).err().unwrap().to_string();
    assert!(refused.contains("still starting"), "{refused}");
    assert_eq!(std::fs::read(dir.join("instance.port")).unwrap(), port);
    // It wakes up: the user was told to try again, so the link must not open now.
    let Claim::Primary(listener) = first else {
        panic!();
    };
    let (tx, rx) = mpsc::channel();
    let guard = listener.serve(move |args| {
        let _ = tx.send(args);
    });
    let late = rx.recv_timeout(Duration::from_secs(1));
    assert!(late.is_err(), "it would open twice");
    drop(guard);

    // One that cannot listen keeps others out as well.
    std::fs::create_dir(dir.join("instance.port")).unwrap();
    let first = instance::claim(&dir, &[]).unwrap();
    assert!(matches!(first, Claim::Alone(..)));
    assert!(instance::claim(&dir, &[]).is_err());
}

/// Its last threads can still save until the process is gone.
#[test]
fn the_lock_outlives_the_guard_until_the_process_ends() {
    let dir = fresh_dir();
    let Claim::Primary(first) = instance::claim(&dir, &[]).unwrap() else {
        panic!();
    };
    first.serve(|_| {}).lock_until_exit();
    assert!(!dir.join("instance.port").exists());
    let lock = std::fs::File::options()
        .write(true)
        .open(dir.join("instance.lock"))
        .unwrap();
    assert!(matches!(
        lock.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
}

/// Some network drives have no file locks. The connection still tells that a
/// copy runs there.
#[test]
fn without_file_locks_a_copy_that_took_the_message_keeps_others_out() {
    let dir = fresh_dir();
    std::fs::create_dir(dir.join("instance.lock")).unwrap();
    let first = instance::claim(&dir, &[]).unwrap();
    assert!(matches!(first, Claim::Primary(_)));
    let second = instance::claim(&dir, &[]);
    assert!(second.is_err(), "it started beside the first");
}

#[test]
fn a_stale_port_file_does_not_block_a_new_primary() {
    let dir = fresh_dir();
    // Nothing listens on port 1 and the token file is junk.
    std::fs::write(dir.join("instance.port"), "1").unwrap();
    std::fs::write(dir.join("instance.token"), "junk").unwrap();
    assert!(matches!(
        instance::claim(&dir, &[]).unwrap(),
        Claim::Primary(_)
    ));
}

#[cfg(windows)]
#[test]
fn registry_command_lines_quote_the_exe_path() {
    use pixeltorrent::winreg;
    let exe = std::path::Path::new(r"C:\Program Files\PixelTorrent\PixelTorrent.exe");
    assert_eq!(
        winreg::run_value(exe),
        r#""C:\Program Files\PixelTorrent\PixelTorrent.exe" --minimized"#
    );
    assert_eq!(
        winreg::open_command(exe),
        r#""C:\Program Files\PixelTorrent\PixelTorrent.exe" "%1""#
    );
}

#[test]
fn completion_notices_are_opt_in_even_for_files_that_saved_the_old_default() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut settings = Settings::default();
    // What an older build wrote: notices on, no record of a choice.
    settings.quiet.notify_complete = true;
    settings.quiet.notify_choice_made = false;
    store.save_settings(&settings).unwrap();
    assert!(!store.load_settings().unwrap().quiet.notify_complete);
    // Once the user has saved the form, their choice is kept.
    settings.quiet.notify_choice_made = true;
    store.save_settings(&settings).unwrap();
    assert!(store.load_settings().unwrap().quiet.notify_complete);
    assert!(!QuietPrefs::default().notify_complete);
}

#[test]
fn scripts_shortcuts_and_disguised_programs_count_as_risky() {
    let risky = [
        "a.js",
        "b.WSF",
        "c.jar",
        "d.cpl",
        "e.reg",
        "f.desktop",
        "g.AppImage",
        "h.exe.",
        "i.exe . ",
    ];
    assert_eq!(quiet::suspicious_among(risky), risky);
    let fine = ["a.json", "exe", "b.mkv.", "c.txt", "folder.exe/readme.md"];
    assert!(quiet::suspicious_among(fine).is_empty());
}

#[test]
fn small_sizes_are_not_shown_as_zero() {
    assert_eq!(quiet::fmt_bytes(0), "0 B");
    assert_eq!(quiet::fmt_bytes(200_000), "195 kB");
    assert_eq!(quiet::fmt_bytes(5 * 1024 * 1024), "5 MB");
    assert_eq!(quiet::fmt_bytes(3 << 30), "3.0 GB");
}

/// A copy that crashed leaves its port file, and another program may have the
/// port by now: it must not be sent the token and the links.
#[test]
fn a_port_file_left_by_a_crash_is_not_contacted() {
    let dir = fresh_dir();
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let port = other.local_addr().unwrap().port().to_string();
    std::fs::write(dir.join("instance.port"), port).unwrap();
    std::fs::write(dir.join("instance.token"), "old").unwrap();
    let link = ["magnet:?xt=urn:btih:abc".to_owned()];
    let claim = instance::claim(&dir, &link).unwrap();
    assert!(matches!(claim, Claim::Primary(_)));
    assert!(other.accept().is_err(), "the other program was contacted");
}
