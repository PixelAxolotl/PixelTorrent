//! The Add window's final confirmation. Paused adds never start a torrent, so
//! nothing here touches the network.

mod common;

use common::{fresh_dir, make_torrent, pattern};
use pixeltorrent::add_flow::{
    add_single, apply_resolved, commit_staged, confirm_torrent, next_generation, AddDestination,
    Confirmed, FileDialogKind, FileDialogState, Resolved,
};
use pixeltorrent::commands::add_magnet_with;
use pixeltorrent::engine::{AddOptions, Backend, Engine, EngineCaps, JobState};
use pixeltorrent::peersession::{decode_source, PeerSession, Source};
use pixeltorrent::store::{ContentLayout, Store};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

struct Fixture {
    base: PathBuf,
    engine: Mutex<Engine<PeerSession>>,
    store: Mutex<Store>,
    files: Mutex<Option<FileDialogState>>,
}

fn fixture(tag: &str) -> Fixture {
    let base = fresh_dir(tag);
    let session = PeerSession::new_ephemeral(base.join("session")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let data = base.join("data");
    Fixture {
        engine: Mutex::new(Engine::new(session, Store::open(&data).unwrap(), caps)),
        store: Mutex::new(Store::open(&data).unwrap()),
        files: Mutex::new(None),
        base,
    }
}

fn two_files(base: &Path) -> Vec<u8> {
    let content = base.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("a.bin"), pattern(100, 1)).unwrap();
    std::fs::write(content.join("b.bin"), pattern(100, 2)).unwrap();
    make_torrent(&content)
}

/// The first confirmation of a two-file .torrent, then untick its second file.
fn stage(f: &Fixture) {
    let bytes = two_files(&f.base);
    let dest = AddDestination {
        dir: f.base.join("staged").to_string_lossy().into_owned(),
        paused: false,
        layout: ContentLayout::Subfolder,
    };
    let staged = confirm_torrent(&f.engine, &f.store, &f.files, &bytes, &dest).unwrap();
    assert_eq!(staged, Confirmed::PickFiles);
    f.files.lock().unwrap().as_mut().unwrap().checked[1] = false;
}

fn page(dir: &Path) -> Option<AddDestination> {
    Some(AddDestination {
        dir: dir.to_string_lossy().into_owned(),
        paused: true,
        layout: ContentLayout::Subfolder,
    })
}

fn commit(f: &Fixture, page: Option<AddDestination>) -> Result<Option<String>, String> {
    commit_staged(&f.engine, &f.store, &f.files, page).map_err(|e| e.message)
}

#[test]
fn final_confirmation_uses_the_page_as_it_reads_now() {
    let f = fixture("add-live");
    stage(&f);
    let live = f.base.join("live");
    let added = commit(&f, page(&live)).unwrap();
    assert_eq!(added, Some(live.to_string_lossy().into_owned()));
    let engine = f.engine.lock().unwrap();
    let job = engine.jobs().pop().unwrap();
    assert_eq!(job.state, JobState::Paused);
    assert!(engine.content_dir(&job.id).starts_with(&live));
    assert!(f.files.lock().unwrap().is_none());
}

#[test]
fn a_bad_folder_keeps_the_staged_selection() {
    let f = fixture("add-baddir");
    stage(&f);
    let blocker = f.base.join("a-file");
    std::fs::write(&blocker, b"x").unwrap();
    let empty = commit(&f, page(Path::new(""))).unwrap_err();
    assert_eq!(empty, "download folder must be non-empty");
    let uncreatable = commit(&f, page(&blocker.join("sub"))).unwrap_err();
    assert!(
        uncreatable.starts_with("cannot create folder"),
        "{uncreatable}"
    );
    assert!(f.engine.lock().unwrap().jobs().is_empty());
    {
        let staged = f.files.lock().unwrap();
        assert_eq!(staged.as_ref().unwrap().checked, [true, false]);
    }
    // The same selection goes through once the folder is fixed.
    commit(&f, page(&f.base.join("good"))).unwrap();
    assert_eq!(f.engine.lock().unwrap().jobs().len(), 1);
}

#[test]
fn a_staged_magnet_survives_a_bad_folder() {
    let f = fixture("add-baddir-magnet");
    let id = "0123456789abcdef0123456789abcdef01234567";
    *f.files.lock().unwrap() = Some(FileDialogState {
        kind: FileDialogKind::NewMagnet {
            id: id.to_owned(),
            link: format!("magnet:?xt=urn:btih:{id}"),
            dir: String::new(),
            paused: true,
            tries: 1,
            generation: 1,
        },
        files: Vec::new(),
        checked: Vec::new(),
        priority: Vec::new(),
        fetching: false,
    });
    commit(&f, None).unwrap_err();
    assert!(f.files.lock().unwrap().is_some());
    commit(&f, page(&f.base.join("good"))).unwrap();
    assert_eq!(f.engine.lock().unwrap().jobs()[0].id, id);
}

fn waiting_magnet(generation: u64, tries: u8) -> FileDialogState {
    FileDialogState {
        kind: FileDialogKind::NewMagnet {
            id: "aa".into(),
            link: "magnet:?xt=urn:btih:aa".into(),
            dir: String::new(),
            paused: false,
            tries,
            generation,
        },
        files: Vec::new(),
        checked: Vec::new(),
        priority: Vec::new(),
        fetching: true,
    }
}

#[test]
fn a_cancelled_magnets_file_list_never_reaches_the_next_one() {
    let cancelled = next_generation();
    let current = next_generation();
    assert_ne!(cancelled, current);
    let listed = || {
        Ok(vec![pixeltorrent::peersession::ListedFile {
            index: 0,
            path: "a.bin".into(),
            len: 1,
        }])
    };
    let mut staged = waiting_magnet(current, 8);
    for late in [listed(), Err("timed out".to_owned())] {
        let got = apply_resolved(Some(&mut staged), cancelled, late, true);
        assert_eq!(got, Resolved::Ignored);
        assert!(staged.fetching && staged.files.is_empty());
    }
    let got = apply_resolved(Some(&mut staged), current, listed(), true);
    assert_eq!(got, Resolved::Listed);
    assert_eq!(staged.checked, [true]);
}

/// A feed adds the torrent by magnet while the Add window is still open.
fn added_by_a_feed(f: &Fixture, bytes: &[u8]) -> String {
    let id = librqbit::torrent_from_bytes(bytes)
        .unwrap()
        .info_hash
        .as_string();
    let link = format!("magnet:?xt=urn:btih:{id}");
    let dir = f.base.join("feed").to_string_lossy().into_owned();
    let mut engine = f.engine.lock().unwrap();
    engine
        .backend()
        .remember_source(&id, Source::Magnet { link: link.clone() });
    let opts = AddOptions {
        paused: true,
        ..Default::default()
    };
    add_magnet_with(&mut engine, &link, &dir, opts).unwrap();
    id
}

fn assert_the_feeds_add_is_untouched(f: &Fixture, id: &str) {
    let engine = f.engine.lock().unwrap();
    assert_eq!(engine.jobs().len(), 1);
    assert!(engine.content_dir(id).starts_with(f.base.join("feed")));
    let source = decode_source(&engine.backend().source_data(id).unwrap()).unwrap();
    assert!(matches!(source, Source::Magnet { .. }), "source replaced");
}

#[test]
fn a_file_added_by_a_feed_after_staging_is_reported_not_added() {
    let f = fixture("add-race-staged");
    stage(&f);
    let bytes = two_files(&f.base);
    let id = added_by_a_feed(&f, &bytes);

    let err = commit(&f, page(&f.base.join("mine"))).unwrap_err();

    assert_eq!(err, "already in list");
    assert!(f.files.lock().unwrap().is_some());
    assert_the_feeds_add_is_untouched(&f, &id);
}

#[test]
fn a_single_file_added_by_a_feed_is_reported_not_added() {
    let f = fixture("add-race-single");
    let file = f.base.join("x.bin");
    std::fs::write(&file, pattern(100, 3)).unwrap();
    let bytes = make_torrent(&file);
    let id = added_by_a_feed(&f, &bytes);
    let dest = page(&f.base.join("mine")).unwrap();

    let err = add_single(&f.engine, &id, &bytes, &dest).unwrap_err();

    assert_eq!(err.message, "already in list");
    assert_the_feeds_add_is_untouched(&f, &id);
}

#[test]
fn confirming_a_single_file_torrent_adds_it_at_once() {
    let f = fixture("add-single");
    let file = f.base.join("x.bin");
    std::fs::write(&file, pattern(100, 3)).unwrap();
    let bytes = make_torrent(&file);
    let dest = page(&f.base.join("mine")).unwrap();

    let confirmed = confirm_torrent(&f.engine, &f.store, &f.files, &bytes, &dest).unwrap();

    assert_eq!(confirmed, Confirmed::Added);
    assert_eq!(f.engine.lock().unwrap().jobs().len(), 1);
    assert!(f.files.lock().unwrap().is_none());
}
