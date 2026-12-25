#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{self, ExtrasInput};
use pixeltorrent::create::{self, CreateInput};
use pixeltorrent::engine::{
    AddOptions, AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, TorrentStats,
    METERED_WAITING,
};
use pixeltorrent::file_presets::FileSkip;
use pixeltorrent::metered::{self, Action};
use pixeltorrent::notices::{Center, Kind, MAX_ENTRIES};
use pixeltorrent::peersession::{encode_source, ListedFile, Source};
use pixeltorrent::portable;
use pixeltorrent::store::{Settings, Store};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-extras-{}-{id}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct FakeBackend {
    next: usize,
    sources: std::collections::HashMap<String, Vec<u8>>,
    specs: Arc<Mutex<Vec<AddSpec>>>,
}

impl Backend for FakeBackend {
    type Handle = usize;
    fn add_torrent(&mut self, _: &str) -> Result<usize, EngineError> {
        self.next += 1;
        Ok(self.next)
    }
    fn restore_torrent(&mut self, infohash: &str, _: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }
    fn pause_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _: &usize, _: u32) {}
    fn set_output_dir(&mut self, _: &str, _: String) {}
    fn source_data(&self, id: &str) -> Option<Vec<u8>> {
        self.sources.get(id).cloned()
    }
    fn file_list(&self, _: &usize) -> Option<Vec<ListedFile>> {
        None
    }
    fn current_only(&self, _: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _: &usize, _: &HashSet<usize>) {}
    fn current_priorities(&self, _: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _: &usize, _: &[usize]) {}
    fn resolve_files(&self, _: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn peer_rows(&self, _: &usize) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _: &usize) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _: &usize) -> u64 {
        0
    }
    fn stats(&self, _: &usize) -> TorrentStats {
        TorrentStats::default()
    }
    fn resume_data(&self, _: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
    fn configure_add(&mut self, _: &str, spec: &AddSpec) {
        self.specs.lock().unwrap().push(spec.clone());
    }
}

fn engine(store: Store) -> Engine<FakeBackend> {
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    Engine::new(FakeBackend::default(), store, caps)
}

fn add(e: &mut Engine<FakeBackend>, id: &str) {
    e.add(id.into(), id.to_owned(), String::new()).unwrap();
}

fn job(e: &Engine<FakeBackend>, id: &str) -> pixeltorrent::engine::Job {
    e.jobs().into_iter().find(|j| j.id == id).unwrap()
}

fn files(paths: &[(&str, u64)]) -> Vec<ListedFile> {
    paths
        .iter()
        .enumerate()
        .map(|(index, (path, len))| ListedFile {
            index,
            path: (*path).to_owned(),
            len: *len,
        })
        .collect()
}

#[test]
fn samples_extras_and_types_are_recognised() {
    let all = FileSkip {
        samples: true,
        extras: true,
        extensions: "nfo, .TXT;url".to_owned(),
    };
    for path in [
        "Sample/movie.mkv",
        "movie-sample.mkv",
        "sample.movie.mp4",
        "Featurettes/making of.mkv",
        "Show/NC/opening.mkv",
        "[Group] Show - NCOP1 [1080p].mkv",
        "[Group] Show NCED02v2.mkv",
        "movie-trailer.mp4",
        "info.nfo",
        "readme.txt",
    ] {
        assert!(all.skips(path, 1000), "{path}");
    }
    for path in [
        "movie.mkv",
        "The Sample Size Episode.mkv",
        "Extras S01E01.mkv",
        "Trailer Park Boys S01E01.mkv",
        "Specials/S00E01.mkv",
        "Encounter.mkv",
        "movie.srt",
    ] {
        assert!(!all.skips(path, 1000), "{path}");
    }
    // A large video named "sample" is kept.
    assert!(!all.skips("show-sample.mkv", 900 * 1024 * 1024));
    let off = FileSkip::default();
    assert!(!off.is_active());
    assert!(!off.skips("Sample/movie.mkv", 1));
}

#[test]
fn a_preset_never_leaves_nothing_to_download() {
    let skip = FileSkip {
        extensions: "txt".to_owned(),
        ..Default::default()
    };
    assert_eq!(skip.selection(&files(&[("a.txt", 1), ("b.txt", 1)])), None);
    assert_eq!(
        skip.selection(&files(&[("a.mkv", 9), ("b.txt", 1)])),
        Some(HashSet::from([0]))
    );
    let mut checked = vec![true, true];
    skip.untick(&files(&[("a.mkv", 9), ("b.txt", 1)]), &mut checked);
    assert_eq!(checked, [true, false]);
}

/// A torrent of a video and a text file, and the engine that knows its bytes.
fn with_torrent(skip_txt: bool) -> (Engine<FakeBackend>, Store, String, Arc<Mutex<Vec<AddSpec>>>) {
    let store = Store::open(fresh_dir()).unwrap();
    let mut settings = store.load_settings().unwrap();
    if skip_txt {
        settings.file_skip.extensions = "txt".to_owned();
    }
    store.save_settings(&settings).unwrap();
    let root = fresh_dir().join("pack");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.mkv"), vec![1; 40_000]).unwrap();
    std::fs::write(root.join("b.txt"), b"notes").unwrap();
    let made = create::create(&CreateInput {
        source: root.to_string_lossy().into_owned(),
        ..Default::default()
    })
    .unwrap();
    let id = made.info_hash;
    let mut backend = FakeBackend::default();
    let bytes = std::fs::read(made.path).unwrap();
    backend
        .sources
        .insert(id.clone(), encode_source(&Source::TorrentBytes { bytes }));
    let specs = backend.specs.clone();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    (Engine::new(backend, store.clone(), caps), store, id, specs)
}

#[test]
fn a_torrent_added_without_a_choice_skips_the_preset_files() {
    let (mut e, _, id, specs) = with_torrent(true);
    add(&mut e, &id);
    assert_eq!(specs.lock().unwrap()[0].only_files, Some(vec![0]));
}

#[test]
fn a_chosen_selection_and_an_off_preset_take_everything() {
    let (mut e, _, id, specs) = with_torrent(true);
    e.files_chosen(&id);
    add(&mut e, &id);
    assert_eq!(specs.lock().unwrap()[0].only_files, None);
    let (mut e, _, id, specs) = with_torrent(false);
    add(&mut e, &id);
    assert_eq!(specs.lock().unwrap()[0].only_files, None);
}

#[test]
fn a_paused_add_shows_the_skip_and_starts_with_it() {
    let (mut e, _, id, specs) = with_torrent(true);
    let paused = AddOptions {
        paused: true,
        ..Default::default()
    };
    e.add_with_options(id.clone(), id.clone(), String::new(), paused)
        .unwrap();
    assert!(specs.lock().unwrap().is_empty());
    e.resume(&id).unwrap();
    assert_eq!(specs.lock().unwrap()[0].only_files, Some(vec![0]));
}

#[test]
fn metered_pause_resumes_only_what_it_paused() {
    let mut e = engine(Store::open(fresh_dir()).unwrap());
    add(&mut e, "aa");
    add(&mut e, "bb");
    e.pause("bb").unwrap();
    e.set_metered_hold(true);
    assert_eq!(job(&e, "aa").state, JobState::Paused);
    e.tick();
    assert_eq!(job(&e, "aa").error.as_deref(), Some(METERED_WAITING));
    assert!(job(&e, "aa").waits_for_vpn());
    let timeline = e.details("aa").unwrap().activity;
    let pause = timeline.iter().find(|a| !a.note.is_empty()).unwrap();
    assert_eq!(pause.note, METERED_WAITING);
    assert!(job(&e, "bb").is_user_paused());
    // Added while metered: waits too.
    add(&mut e, "cc");
    e.tick();
    assert_eq!(job(&e, "cc").state, JobState::Paused);
    e.set_metered_hold(false);
    assert_eq!(job(&e, "aa").state, JobState::Active);
    assert_eq!(job(&e, "cc").state, JobState::Active);
    assert_eq!(job(&e, "bb").state, JobState::Paused);
}

#[test]
fn a_torrent_the_user_resumes_runs_on_a_metered_network() {
    let mut e = engine(Store::open(fresh_dir()).unwrap());
    add(&mut e, "aa");
    add(&mut e, "bb");
    e.set_metered_hold(true);
    commands::resume_job(&mut e, "aa").unwrap();
    e.tick();
    assert_eq!(job(&e, "aa").state, JobState::Active);
    assert_eq!(job(&e, "bb").state, JobState::Paused);
}

#[test]
fn reduced_limits_only_ever_lower_the_limits() {
    assert_eq!(metered::lower((0, 500), (100, 0)), (100, 500));
    assert_eq!(metered::lower((50, 20), (100, 10)), (50, 10));
    assert_eq!(metered::parse_nm("u 1\n"), Some(true));
    assert_eq!(metered::parse_nm("u 4\n"), Some(false));
    assert_eq!(metered::parse_nm("u 0\n"), None);
    assert_eq!(metered::parse_nm(""), None);
}

#[test]
fn extras_are_saved_and_reduce_needs_a_limit() {
    let store = Store::open(fresh_dir()).unwrap();
    let mut input = ExtrasInput {
        skip_samples: true,
        skip_extras: false,
        skip_extensions: " nfo ".to_owned(),
        metered: Action::Reduce,
        alt_down_cap: "0".to_owned(),
        alt_up_cap: "0".to_owned(),
    };
    assert!(commands::apply_extras(&store, &input).is_err());
    input.alt_down_cap = "100".to_owned();
    commands::apply_extras(&store, &input).unwrap();
    let saved = store.load_settings().unwrap();
    assert!(saved.file_skip.samples);
    assert_eq!(saved.file_skip.extensions, "nfo");
    assert_eq!(saved.metered_action, "reduce");
}

#[test]
fn settings_from_before_have_everything_off() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    let map = value.as_object_mut().unwrap();
    map.remove("file_skip");
    map.remove("metered_action");
    let old: Settings = serde_json::from_value(value).unwrap();
    assert!(!old.file_skip.is_active());
    assert_eq!(Action::from_key(&old.metered_action), Action::Nothing);
}

#[test]
fn the_notification_center_counts_reads_clears_and_stays_short() {
    let store = Store::open(fresh_dir()).unwrap();
    let mut center = store.load_notices();
    center.push(10, Kind::Error, "Download failed", "a");
    center.push(11, Kind::Done, "Download complete", "b");
    center.push(12, Kind::Error, "Download failed", "a");
    assert_eq!(center.entries.len(), 2, "a repeat moves up");
    assert_eq!(center.entries[0].body, "a");
    assert_eq!(center.unread(), 2);
    center.mark_read(center.entries[0].id);
    center.push(13, Kind::Error, "Download failed", "a");
    assert_eq!(center.unread(), 1, "a read repeat stays read");
    store.save_notices(&center).unwrap();
    assert_eq!(store.load_notices(), center);
    center.mark_all_read();
    assert_eq!(center.unread(), 0);
    for n in 0..MAX_ENTRIES + 5 {
        center.push(20, Kind::Warning, "Problem", &n.to_string());
    }
    assert_eq!(center.entries.len(), MAX_ENTRIES);
    center.clear();
    assert_eq!(center, {
        let mut empty: Center = center.clone();
        empty.clear();
        empty
    });
    assert!(center.entries.is_empty());
}

#[test]
fn portable_mode_copies_the_profile_and_leaves_it() {
    let program = fresh_dir();
    let normal = fresh_dir();
    std::fs::create_dir_all(normal.join("resumes")).unwrap();
    std::fs::create_dir_all(normal.join("logs")).unwrap();
    std::fs::write(normal.join("settings.json"), "{}").unwrap();
    std::fs::write(normal.join("resumes/a.json"), "1").unwrap();
    std::fs::write(normal.join("instance.token"), "t").unwrap();
    assert_eq!(portable::choose(&program, &normal, 1).unwrap(), normal);

    portable::enable(&program).unwrap();
    let data = portable::choose(&program, &normal, 2).unwrap();
    assert_eq!(data, program.join(portable::DATA_FOLDER));
    assert_eq!(
        std::fs::read_to_string(data.join("resumes/a.json")).unwrap(),
        "1"
    );
    assert!(!data.join("instance.token").exists());
    assert!(!data.join("logs").exists());
    assert!(normal.join("settings.json").exists());

    // The next start does not copy again.
    std::fs::write(data.join("settings.json"), "portable").unwrap();
    portable::choose(&program, &normal, 3).unwrap();
    assert_eq!(
        std::fs::read_to_string(data.join("settings.json")).unwrap(),
        "portable"
    );

    portable::disable(&program).unwrap();
    assert_eq!(portable::choose(&program, &normal, 4).unwrap(), normal);
    // Turned on again: the older portable profile is kept aside.
    portable::enable(&program).unwrap();
    portable::choose(&program, &normal, 5).unwrap();
    assert_eq!(
        std::fs::read_to_string(data.join("settings.json")).unwrap(),
        "{}"
    );
    let kept = program.join(format!("{}.old-5", portable::DATA_FOLDER));
    assert_eq!(
        std::fs::read_to_string(kept.join("settings.json")).unwrap(),
        "portable"
    );
}

#[test]
fn portable_mode_reports_a_place_it_cannot_write() {
    let missing = fresh_dir().join("not-there");
    let error = portable::enable(&missing).unwrap_err();
    assert!(error.to_string().starts_with("cannot write to "), "{error}");
}
