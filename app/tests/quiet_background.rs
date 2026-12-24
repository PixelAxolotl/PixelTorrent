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
        Claim::Forwarded => panic!("nothing was running"),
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
        Claim::Primary(_) => panic!("a second primary started"),
    }
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), args);
}

#[test]
fn forwarding_rejects_a_wrong_token() {
    use std::io::{Read, Write};
    let dir = fresh_dir();
    let primary = match instance::claim(&dir, &[]).unwrap() {
        Claim::Primary(l) => l,
        Claim::Forwarded => panic!(),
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
