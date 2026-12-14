use pixeltorrent::commands::{
    add_feed, add_file, add_magnet, get_settings, list_jobs, pause_job, remove_feed, remove_job,
    resume_job, save_settings, CmdError,
};
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, TorrentStats};
use pixeltorrent::store::{Settings, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-commands-test-{}-{}",
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default)]
struct TinyBackend {
    next: usize,
}

impl Backend for TinyBackend {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        let h = self.next;
        self.next += 1;
        Ok(h)
    }

    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }

    fn pause_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}
    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}
    fn source_data(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }
    fn file_list(&self, _handle: &usize) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
        None
    }
    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _handle: &usize, _only: &std::collections::HashSet<usize>) {}
    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats::default()
    }
    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

fn caps() -> EngineCaps {
    EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    }
}

fn setup() -> (Engine<TinyBackend>, Store) {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    (
        Engine::new(TinyBackend::default(), store, caps()),
        Store::open(&dir).unwrap(),
    )
}

fn code_of<T: std::fmt::Debug>(r: Result<T, CmdError>) -> String {
    r.unwrap_err().code
}

const GOOD_HASH: &str = "0123456789abcdef0123456789abcdef01234567";

fn good_magnet() -> String {
    format!("magnet:?xt=urn:btih:{GOOD_HASH}&dn=Show%20S01E01")
}

#[test]
fn rejects_bad_magnet() {
    let (mut engine, _) = setup();
    for link in [
        "http://example.com/x.torrent",
        "magnet:",
        "magnet:?xt=foo",
        "magnet:?xt=urn:btih:short",
        "magnet:?xt=urn:btih:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "",
    ] {
        assert_eq!(
            code_of(add_magnet(&mut engine, link, "")),
            "bad_magnet",
            "{link}"
        );
    }
    for suffix in ["&dn=.", "&dn=.."] {
        let link = format!("magnet:?xt=urn:btih:{GOOD_HASH}{suffix}");
        assert_eq!(
            code_of(add_magnet(&mut engine, link.as_str(), "")),
            "bad_magnet",
            "{suffix}"
        );
    }
}

#[test]
fn accepts_valid_magnet_with_decoded_name() {
    let (mut engine, _) = setup();
    let id = add_magnet(&mut engine, &good_magnet(), "").unwrap();
    assert_eq!(id, GOOD_HASH);
    let jobs = list_jobs(&engine).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "Show S01E01");
    let again = add_magnet(&mut engine, &good_magnet(), "").unwrap();
    assert_eq!(again, GOOD_HASH);
    assert_eq!(list_jobs(&engine).unwrap().len(), 1);
}

#[test]
fn rejects_bad_file_suffix_or_unreadable_file() {
    let (mut engine, _) = setup();
    assert_eq!(code_of(add_file(&mut engine, "x.txt", "")), "bad_file");
    assert_eq!(
        code_of(add_file(&mut engine, "x.torrent.bak", "")),
        "bad_file"
    );
    assert_eq!(
        code_of(add_file(&mut engine, "no-such-file.torrent", "")),
        "bad_file"
    );
}

#[test]
fn rejects_bad_feed_url() {
    let (_, store) = setup();
    for url in ["ftp://example.com/rss", "notaurl", "", "https://"] {
        assert_eq!(code_of(add_feed(&store, url, "show")), "bad_url", "{url}");
    }
    let id = add_feed(&store, "https://example.com/rss", "show").unwrap();
    assert!(!id.is_empty());
    add_feed(&store, "http://nas/rss", "lan").unwrap();
    assert!(remove_feed(&store, &id).unwrap());
}

#[test]
fn rejects_out_of_range_settings() {
    let (_, store) = setup();
    let bad = Settings {
        per_torrent_cap: 0,
        ..Default::default()
    };
    let err = save_settings(&store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("per_torrent_cap"), "{}", err.message);

    let bad = Settings {
        total_cap: 10,
        ..Default::default()
    };
    let err = save_settings(&store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("total_cap"), "{}", err.message);

    let bad = Settings {
        max_active: 51,
        ..Default::default()
    };
    let err = save_settings(&store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("max_active"), "{}", err.message);

    let bad = Settings {
        save_path: String::new(),
        ..Default::default()
    };
    let err = save_settings(&store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("save_path"), "{}", err.message);

    let bad = Settings {
        save_path: "x".into(),
        poll_secs: 30,
        ..Default::default()
    };
    let err = save_settings(&store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("poll_secs"), "{}", err.message);

    let good = Settings {
        save_path: fresh_dir().to_string_lossy().into_owned(),
        last_used_dir: fresh_dir().to_string_lossy().into_owned(),
        ..Default::default()
    };
    save_settings(&store, &good).unwrap();
    assert_eq!(get_settings(&store).unwrap(), good);
}

#[test]
fn unknown_ids_return_not_found() {
    let (mut engine, store) = setup();
    assert_eq!(code_of(pause_job(&mut engine, "zz")), "not_found");
    assert_eq!(code_of(resume_job(&mut engine, "zz")), "not_found");
    assert_eq!(code_of(remove_job(&mut engine, "zz", false)), "not_found");
    assert!(!remove_feed(&store, "nope").unwrap());
}

#[test]
fn add_with_dir_then_pause_composes() {
    let (mut engine, _) = setup();
    let id = add_magnet(&mut engine, &good_magnet(), "somedir").unwrap();
    pause_job(&mut engine, &id).unwrap();
    let job = list_jobs(&engine)
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap();
    assert!(matches!(job.state, pixeltorrent::engine::JobState::Paused));
}

#[test]
fn list_files_unknown_job_is_not_found() {
    let (mut engine, _store) = setup();
    let err = pixeltorrent::commands::list_files(&engine, "nope").unwrap_err();
    assert_eq!(err.code, "not_found");
    let _ = &mut engine;
}

#[test]
fn list_files_empty_without_metadata_and_set_only_ok() {
    let (mut engine, _store) = setup();
    engine
        .add("ab".to_owned(), "job".to_owned(), String::new())
        .unwrap();
    assert!(pixeltorrent::commands::list_files(&engine, "ab")
        .unwrap()
        .is_empty());
    pixeltorrent::commands::set_only_files(&mut engine, "ab", vec![0]).unwrap();
    let err = pixeltorrent::commands::set_only_files(&mut engine, "nope", vec![0]).unwrap_err();
    assert_eq!(err.code, "not_found");
}
