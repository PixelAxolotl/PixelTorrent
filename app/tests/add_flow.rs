//! The Add window's final confirmation. Paused adds never start a torrent, so
//! nothing here touches the network.

mod common;

use common::{fresh_dir, make_torrent, pattern};
use pixeltorrent::add_flow::{
    add_single, apply_resolved, commit_staged, confirm_torrent, next_generation, refused_text,
    AddChoices, AddDestination, AddItem, AddQueue, Confirmed, FileDialogKind, FileDialogState,
    PendingSource, Resolved, MAX_WAITING,
};
use pixeltorrent::commands::add_magnet_with;
use pixeltorrent::engine::{AddOptions, Backend, Engine, EngineCaps, JobState};
use pixeltorrent::instance::LaunchItem;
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

fn magnet(n: u8) -> AddItem {
    AddItem {
        source: PendingSource::Magnet(format!("magnet:?xt=urn:btih:{n}")),
        layout: None,
    }
}

#[test]
fn links_opened_while_locked_all_come_after_unlocking_one_at_a_time() {
    let mut queue = AddQueue::default();
    for n in [1, 2, 2, 3] {
        queue.offer(magnet(n));
        assert!(queue.open_next(true).is_none(), "nothing opens unseen");
    }
    for n in 1..=3 {
        assert_eq!(queue.open_next(false).unwrap().0, magnet(n));
        assert!(queue.open_next(false).is_none(), "one Add window at a time");
        queue.close();
    }
    assert!(queue.open_next(false).is_none(), "none comes twice");
}

#[test]
fn locking_puts_the_open_link_back_in_front() {
    let mut queue = AddQueue::default();
    queue.offer(magnet(1));
    queue.offer(magnet(2));
    assert_eq!(queue.open_next(false).unwrap().0, magnet(1));
    queue.put_back(None);
    assert_eq!(queue.open(), None);
    // The same link once more, and a download that finished while locked.
    queue.offer(magnet(1));
    queue.offer(magnet(3));
    assert_eq!(queue.waiting(), 3);
    let mut seen = Vec::new();
    while let Some((item, _)) = queue.open_next(false) {
        seen.push(item);
        queue.close();
    }
    assert_eq!(seen, [magnet(1), magnet(2), magnet(3)]);
}

#[test]
fn links_that_still_wait_when_the_app_closes_open_once_at_the_next_start() {
    let dir = fresh_dir("add-waiting");
    let store = Store::open(&dir).unwrap();
    let start = || AddQueue::restored(Store::open(&dir).unwrap().load_waiting_adds());
    let gone = AddItem {
        source: PendingSource::File(dir.join("gone.torrent").to_string_lossy().into_owned()),
        layout: None,
    };
    let feed = AddItem {
        source: PendingSource::Torrent {
            name: "Show".to_owned(),
            bytes: vec![1, 2, 3],
        },
        layout: Some(ContentLayout::NoSubfolder),
    };

    let mut queue = start();
    assert!(queue.to_save().is_none(), "nothing changed");
    for item in [magnet(1), gone.clone(), feed.clone()] {
        assert!(queue.offer(item));
        store.save_waiting_adds(&queue.to_save().unwrap()).unwrap();
    }
    drop(queue);
    let backup = pixeltorrent::backup::create(&store, 0).unwrap();
    let backup = serde_json::to_string(&backup).unwrap();
    assert!(!backup.contains("urn:btih"), "not part of a backup");

    let mut queue = start();
    for want in [magnet(1), gone, feed] {
        let (next, _) = queue.open_next(false).unwrap();
        assert_eq!(next, want);
        let there = !matches!(next.source, PendingSource::File(_));
        assert_eq!(next.source.check().is_ok(), there);
        store.save_waiting_adds(&queue.to_save().unwrap()).unwrap();
        assert_eq!(start().waiting(), queue.waiting(), "each opens once");
        queue.close();
    }
    assert!(!dir.join("waiting-adds.json").exists());

    std::fs::write(dir.join("waiting-adds.json"), b"[{").unwrap();
    assert_eq!(start().waiting(), 0, "damaged");
    assert_eq!(start().waiting(), 0);
}

#[test]
fn locking_keeps_what_was_chosen_for_the_open_link() {
    let f = fixture("add-choices");
    stage(&f);
    let mut queue = AddQueue::default();
    queue.offer(magnet(1));
    queue.offer(magnet(2));
    queue.open_next(false).unwrap();
    let mine = f.base.join("mine");
    queue.put_back(Some(AddChoices {
        dest: page(&mine).unwrap(),
        group: "Night".to_owned(),
        files: f.files.lock().unwrap().take(),
    }));
    queue.offer(magnet(3));
    assert!(queue.open_next(true).is_none());

    let (item, choices) = queue.open_next(false).unwrap();
    assert_eq!(item, magnet(1));
    let choices = choices.unwrap();
    assert_eq!(choices.group, "Night");
    assert_eq!(choices.files.as_ref().unwrap().checked, [true, false]);
    // It is added as it was chosen.
    *f.files.lock().unwrap() = choices.files;
    let added = commit(&f, Some(choices.dest)).unwrap();
    assert_eq!(added, Some(mine.to_string_lossy().into_owned()));

    queue.close();
    let (item, choices) = queue.open_next(false).unwrap();
    assert!(
        item == magnet(2) && choices.is_none(),
        "not for the next one"
    );
}

/// Locked and closed, or closed with the Add window open.
#[test]
fn what_was_chosen_for_the_open_link_is_there_at_the_next_start() {
    for locked in [true, false] {
        let f = fixture("add-choices-restart");
        stage(&f);
        let store = Store::open(f.base.join("data")).unwrap();
        let mut queue = AddQueue::default();
        queue.offer(magnet(1));
        queue.offer(magnet(2));
        queue.open_next(false).unwrap();
        let mine = f.base.join("mine");
        let choices = Some(AddChoices {
            dest: page(&mine).unwrap(),
            group: "Night".to_owned(),
            files: f.files.lock().unwrap().take(),
        });
        if locked {
            queue.put_back(choices);
            queue.keep(Vec::new(), None);
        } else {
            queue.keep(Vec::new(), choices);
        }
        store.save_waiting_adds(&queue.to_save().unwrap()).unwrap();

        let mut queue = AddQueue::restored(store.load_waiting_adds());
        let (item, choices) = queue.open_next(false).unwrap();
        assert_eq!(item, magnet(1));
        let choices = choices.expect("the choices");
        assert_eq!(choices.group, "Night");
        assert_eq!(choices.files.as_ref().unwrap().checked, [true, false]);
        *f.files.lock().unwrap() = choices.files;
        let added = commit(&f, Some(choices.dest)).unwrap();
        assert_eq!(added, Some(mine.to_string_lossy().into_owned()));
        queue.close();
        let (item, choices) = queue.open_next(false).unwrap();
        assert!(item == magnet(2) && choices.is_none());
    }
}

/// The answer to a fetch of the run before must not reach the new one, and a
/// list nobody fetches any more must not be waited for.
#[test]
fn a_file_list_that_was_being_fetched_is_asked_for_again_after_a_restart() {
    let state = |fetching| FileDialogState {
        kind: FileDialogKind::NewMagnet {
            id: "1".to_owned(),
            link: "magnet:?xt=urn:btih:1".to_owned(),
            dir: "d".to_owned(),
            paused: false,
            tries: 0,
            generation: next_generation(),
        },
        files: Vec::new(),
        checked: Vec::new(),
        priority: Vec::new(),
        fetching,
    };
    for fetching in [true, false] {
        let store = Store::open(fresh_dir("add-fetching")).unwrap();
        let mut queue = AddQueue::default();
        queue.offer(magnet(1));
        queue.open_next(false).unwrap();
        let before = state(fetching);
        queue.put_back(Some(AddChoices {
            dest: page(Path::new("mine")).unwrap(),
            group: String::new(),
            files: Some(before.clone()),
        }));
        store.save_waiting_adds(&queue.to_save().unwrap()).unwrap();
        let mut queue = AddQueue::restored(store.load_waiting_adds());
        let choices = queue.open_next(false).unwrap().1.unwrap();
        assert_eq!(choices.dest.dir, "mine");
        assert_eq!(choices.files.is_none(), fetching);
        assert!(choices.files.is_none_or(|files| files != before));
    }
}

#[test]
fn waiting_links_are_not_saved_as_plain_text() {
    let dir = fresh_dir("add-sealed");
    let file = dir.join("waiting-adds.json");
    let store = Store::open(&dir).unwrap();
    let contains = |text: &str| {
        let bytes = std::fs::read(&file).unwrap();
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    };
    // Written by the version before.
    let old = vec![magnet(1), magnet(2)];
    std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
    assert!(contains("btih"));

    assert_eq!(store.load_waiting_adds().items, old);
    assert!(!contains("btih"), "replaced at the first start");
    assert_eq!(store.load_waiting_adds().items, old);
    let mut more = old.clone();
    more.push(magnet(3));
    store.save_waiting_adds(&more.clone().into()).unwrap();
    assert!(!contains("btih"));
    assert_eq!(store.load_waiting_adds().items, more);
    let key = dir.join("waiting-adds.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Without its key it opens nothing, but is not thrown away.
    std::fs::remove_file(&key).unwrap();
    assert!(store.load_waiting_adds().items.is_empty());
    assert!(!file.exists() && dir.join("waiting-adds.damaged").exists());
    store.save_waiting_adds(&old.clone().into()).unwrap();
    assert_eq!(store.load_waiting_adds().items, old);
}

/// When the sealed file cannot be written, the links stay as they were.
#[test]
fn old_plain_links_survive_when_they_cannot_be_sealed() {
    let dir = fresh_dir("add-unsealed");
    let file = dir.join("waiting-adds.json");
    let store = Store::open(&dir).unwrap();
    let old = vec![magnet(1)];
    std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
    // No file can be made where a folder is.
    std::fs::create_dir(dir.join("waiting-adds.key")).unwrap();
    for _ in 0..2 {
        assert_eq!(store.load_waiting_adds().items, old);
    }
}

#[test]
fn only_so_many_links_wait() {
    let mut queue = AddQueue::default();
    let link = |n| AddItem {
        source: PendingSource::Magnet(format!("magnet:?xt=urn:btih:{n}")),
        layout: None,
    };
    for n in 0..MAX_WAITING {
        assert!(queue.offer(link(n)));
    }
    assert!(queue.offer(link(0)), "it waits already");
    assert!(
        !queue.offer(link(MAX_WAITING)),
        "said, not dropped silently"
    );
}

/// What was taken is never dropped: not by locking, nor by the restart after.
#[test]
fn the_open_link_counts_so_that_locking_and_restarting_lose_none() {
    let link = |n| AddItem {
        source: PendingSource::Magnet(format!("magnet:?xt=urn:btih:{n}")),
        layout: None,
    };
    let mut queue = AddQueue::default();
    let mut taken = vec![link(0)];
    assert!(queue.offer(link(0)));
    queue.open_next(false).unwrap();
    for n in 1..=MAX_WAITING {
        if queue.offer(link(n)) {
            taken.push(link(n));
        }
    }
    assert_eq!(taken.len(), MAX_WAITING, "the last one was refused");
    queue.put_back(None);
    assert!(!queue.offer(link(MAX_WAITING)));

    let mut next = AddQueue::restored(queue.to_save().unwrap());
    let mut back = Vec::new();
    while let Some((item, _)) = next.open_next(false) {
        back.push(item);
        next.close();
    }
    assert_eq!(back, taken);
    // Saved by a version that let one more in.
    taken.push(link(MAX_WAITING));
    let more = AddQueue::restored(taken);
    assert_eq!(more.waiting(), MAX_WAITING + 1);
}

/// The app quits with one link open, and before its window got to links that
/// another launch handed over.
#[test]
fn links_accepted_just_before_quitting_are_saved_for_the_next_start() {
    let mut queue = AddQueue::default();
    queue.offer(magnet(1));
    queue.open_next(false).unwrap();
    let link = |n: usize| format!("magnet:?xt=urn:btih:{n}");
    let path = PathBuf::from("gone.torrent");
    let mut items = vec![LaunchItem::TorrentFile(path), LaunchItem::Magnet(link(2))];
    assert_eq!(queue.keep(items.clone(), None), 0);
    let sources = queue.to_save().unwrap().items;
    let sources: Vec<_> = sources.into_iter().map(|item| item.source).collect();
    let file = PendingSource::File("gone.torrent".to_owned());
    let open = magnet(1).source;
    assert_eq!(sources, [open, file, PendingSource::Magnet(link(2))]);

    items.extend((3..MAX_WAITING + 3).map(|n| LaunchItem::Magnet(link(n))));
    assert_eq!(queue.keep(items, None), 3, "said at the next start");
    assert!(refused_text(3).ends_with("so 3 more were not kept"));
}

/// The first confirmation of a two-file .torrent, then untick its second file.
fn stage(f: &Fixture) {
    let bytes = two_files(&f.base);
    let dest = AddDestination {
        dir: f.base.join("staged").to_string_lossy().into_owned(),
        paused: false,
        layout: ContentLayout::Subfolder,
        extras: Default::default(),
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
        extras: Default::default(),
    })
}

fn commit(f: &Fixture, page: Option<AddDestination>) -> Result<Option<String>, String> {
    commit_staged(&f.engine, &f.store, &f.files, page).map_err(|e| e.message)
}

#[test]
fn fetch_status_clears_only_its_own_message() {
    use pixeltorrent::add_flow::{cleared_fetch_status, FETCHING_FILE_LIST};
    assert_eq!(cleared_fetch_status(FETCHING_FILE_LIST), Some(""));
    assert_eq!(cleared_fetch_status("Settings saved"), None);
    assert_eq!(cleared_fetch_status(""), None);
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

#[test]
fn confirming_before_the_file_list_arrives_is_refused_and_stays_staged() {
    let f = fixture("add-still-fetching");
    *f.files.lock().unwrap() = Some(waiting_magnet(next_generation(), 0));
    let err = commit(&f, page(&f.base.join("x"))).unwrap_err();
    assert_eq!(err, "still fetching file list…");
    assert!(f.files.lock().unwrap().is_some());
    assert!(f.engine.lock().unwrap().jobs().is_empty());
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

    let Confirmed::Added(id) = confirmed else {
        panic!("expected the single-file torrent to be added");
    };
    assert_eq!(f.engine.lock().unwrap().jobs()[0].id, id);
    assert_eq!(f.engine.lock().unwrap().jobs().len(), 1);
    assert!(f.files.lock().unwrap().is_none());
}

#[test]
fn several_links_are_added_together_and_a_bad_one_does_not_stop_the_rest() {
    let f = fixture("batch");
    let link = |n: u8| {
        format!(
            "magnet:?xt=urn:btih:{}&dn=Item{n}",
            format!("{n:02x}").repeat(20)
        )
    };
    let dest = AddDestination {
        dir: f.base.join("downloads").to_string_lossy().into_owned(),
        paused: true,
        layout: ContentLayout::default(),
        extras: Default::default(),
    };
    pixeltorrent::add_flow::prepare_folder(&dest).unwrap();
    let links = [link(1), "not a link".to_owned(), link(1), link(2)];
    let done = pixeltorrent::add_flow::add_batch(&f.engine, &links, &dest);
    assert_eq!(done.added.len(), 2);
    assert_eq!(done.failed.len(), 2);
    assert!(done
        .summary()
        .starts_with("Added 2 torrents; 2 were not added"));
    let jobs = f.engine.lock().unwrap().jobs();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|j| j.state == JobState::Paused));
    let no_dir = AddDestination {
        dir: "  ".into(),
        ..dest
    };
    assert!(pixeltorrent::add_flow::prepare_folder(&no_dir).is_err());
}

#[test]
fn a_single_file_torrent_is_listed_on_opening_and_added_with_the_chosen_options() {
    use pixeltorrent::add_flow::{stage_on_open, AddExtras};
    use pixeltorrent::engine::{Priority, TorrentLimits};

    let f = fixture("add-options");
    let file = f.base.join("x.bin");
    std::fs::write(&file, pattern(100, 3)).unwrap();
    let bytes = make_torrent(&file);
    let mut dest = page(&f.base.join("mine")).unwrap();

    assert!(stage_on_open(&f.engine, &f.store, &f.files, &bytes, &dest));
    let listed = f.files.lock().unwrap().clone().unwrap();
    assert_eq!((listed.files.len(), listed.checked), (1, vec![true]));
    assert!(
        f.engine.lock().unwrap().jobs().is_empty(),
        "nothing added yet"
    );

    dest.extras = AddExtras {
        priority: Priority::High,
        ratio: "1.5".to_owned(),
        seed_minutes: " 90 ".to_owned(),
        sequential: Some(false),
        ..Default::default()
    };
    commit(&f, Some(dest)).unwrap().expect("added");

    let engine = f.engine.lock().unwrap();
    let id = engine.jobs()[0].id.clone();
    assert_eq!(engine.priority(&id), Priority::High);
    let wanted = TorrentLimits {
        ratio: 1.5,
        seed_minutes: 90,
        ..Default::default()
    };
    assert_eq!(engine.torrent_limits(&id), wanted);
    assert_eq!(engine.sequential(&id), Some(false));
}

#[test]
fn an_unusable_seeding_goal_adds_nothing_and_keeps_the_list() {
    let f = fixture("add-bad-goal");
    stage(&f);
    let mut dest = page(&f.base.join("mine")).unwrap();
    dest.extras.ratio = "lots".to_owned();

    let err = commit(&f, Some(dest)).unwrap_err();

    assert_eq!(err, "seeding ratio must be a number from 0 to 1000");
    assert!(f.engine.lock().unwrap().jobs().is_empty());
    assert!(f.files.lock().unwrap().is_some());
}

#[test]
fn typed_and_ticked_tags_are_merged_once() {
    let extras = pixeltorrent::add_flow::AddExtras {
        tags: vec!["Anime".to_owned()],
        new_tag: " anime, Weekly ,, ".to_owned(),
        ..Default::default()
    };
    assert_eq!(extras.tag_names(), ["Anime", "Weekly"]);
}
