//! Starting a finished torrent again after a restart, with a real librqbit
//! session and real folders.

use std::path::PathBuf;

use pixeltorrent::commands::toggle_pause_all;
use pixeltorrent::engine::{AddOptions, Backend, Engine, EngineCaps, Job, JobState};
use pixeltorrent::peersession::{encode_source, PeerSession, SessionConfig, Source};
use pixeltorrent::store::{ContentLayout, Store};

#[path = "common/disk.rs"]
mod disk;
use disk::{torrent_in_order, wait_until};
#[path = "common/temp.rs"]
mod temp;

struct World {
    base: PathBuf,
    torrent: Vec<u8>,
    hash: String,
}

const FILES: [(&str, usize); 2] = [("a.bin", 32_768), ("b.bin", 16_384)];

impl World {
    /// Two whole files in `save/Show`.
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!("pt-reseed-{tag}-{}", std::process::id()));
        temp::prepare(&base);
        let files: Vec<(&str, Vec<u8>)> = FILES
            .iter()
            .map(|(name, len)| (*name, (0..*len).map(|i| (i % 251) as u8).collect()))
            .collect();
        for (name, data) in &files {
            let path = base.join("save/Show").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        let (torrent, hash) = torrent_in_order(&files, None);
        Self {
            base,
            torrent,
            hash,
        }
    }

    fn engine(&self, max_active: u32) -> Engine<PeerSession> {
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(self.base.join("default"), config).unwrap();
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active,
        };
        Engine::new(backend, Store::open(self.base.join("store")).unwrap(), caps)
    }

    fn magnet(&self) -> Source {
        Source::Magnet {
            link: format!("magnet:?xt=urn:btih:{}", self.hash),
        }
    }

    /// Save a torrent that completed and was then paused, as `source`, and
    /// change the file before anything loads it.
    fn saved(&self, source: Source, change: impl Fn(&mut serde_json::Value)) {
        let mut engine = self.engine(5);
        engine.backend().remember_source(&self.hash, source);
        let save = self.base.join("save").to_string_lossy().into_owned();
        let paused = AddOptions {
            paused: true,
            layout: ContentLayout::Subfolder,
            ..Default::default()
        };
        engine
            .add_with_options(self.hash.clone(), "Show".to_owned(), save, paused)
            .unwrap();
        engine.save_all().unwrap();
        drop(engine);
        let path = self
            .base
            .join("store/resumes")
            .join(format!("{}.json", self.hash));
        let mut resume: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        resume["completed_at"] = 1.into();
        resume["finished"] = true.into();
        change(&mut resume);
        std::fs::write(path, serde_json::to_vec(&resume).unwrap()).unwrap();
    }

    fn load(&self, max_active: u32) -> Engine<PeerSession> {
        let mut engine = self.engine(max_active);
        engine.load_resumes().unwrap();
        engine
    }

    fn job(&self, engine: &Engine<PeerSession>) -> Job {
        engine
            .jobs()
            .into_iter()
            .find(|j| j.id == self.hash)
            .unwrap()
    }

    /// Tick like the app until the job reads `want`.
    fn until(&self, engine: &mut Engine<PeerSession>, want: JobState) {
        wait_until(&format!("{want:?}"), || {
            engine.tick_elapsed(1);
            self.job(engine).state == want
        });
    }
}

#[test]
fn a_finished_magnet_resumed_before_its_metadata_is_known_starts_once_it_is() {
    for force in [false, true] {
        let world = World::new(if force { "magnet-force" } else { "magnet" });
        // As saved by a version that did not keep the metadata.
        world.saved(world.magnet(), |_| {});
        let mut engine = world.load(5);

        if force {
            engine.force_start(&world.hash).unwrap();
        } else {
            engine.resume(&world.hash).unwrap();
        }
        assert_eq!(world.job(&engine).state, JobState::Queued);
        let wanted: Vec<String> = engine.queued_sources().into_iter().map(|q| q.0).collect();
        assert_eq!(wanted, [world.hash.as_str()]);

        // The app resolves it and hands the metadata to the backend.
        let source = encode_source(&world.magnet());
        engine
            .backend_mut()
            .remember_restored(&world.hash, &source, Some(&world.torrent));
        world.until(&mut engine, JobState::Done);
        assert!(engine.take_completions().iter().all(|c| c.history_only));
    }
}

fn torrent(world: &World) -> Source {
    Source::TorrentBytes {
        bytes: world.torrent.clone(),
    }
}

#[test]
fn a_finished_torrent_whose_files_are_gone_is_held_not_downloaded() {
    for force in [false, true] {
        let world = World::new(if force { "gone-force" } else { "gone" });
        // Saved without per-file progress, so only `finished` says what was there.
        world.saved(torrent(&world), |resume| {
            resume["progress"] = Vec::<u64>::new().into()
        });
        std::fs::remove_dir_all(world.base.join("save/Show")).unwrap();
        let mut engine = world.load(5);

        if force {
            engine.force_start(&world.hash).unwrap();
        } else {
            engine.resume(&world.hash).unwrap();
        }
        world.until(&mut engine, JobState::Missing);
        assert!(!world.base.join("save/Show").exists());
    }
}

#[test]
fn a_finished_torrent_not_open_yet_waits_for_the_disk_guard_like_any_other() {
    let world = World::new("guard");
    world.saved(torrent(&world), |_| {});
    let mut engine = world.load(5);
    engine.set_disk_block(Some("disk full".to_owned()));

    engine.resume(&world.hash).unwrap();
    for _ in 0..3 {
        engine.tick_elapsed(1);
    }
    wait_until("the file check", || {
        engine.tick_elapsed(1);
        world.job(&engine).state != JobState::Checking
    });
    assert_eq!(world.job(&engine).state, JobState::Queued);

    engine.set_disk_block(None);
    world.until(&mut engine, JobState::Done);
    assert!(engine.take_completions().iter().all(|c| c.history_only));
}

#[test]
fn a_finished_torrent_saved_without_the_finished_mark_is_not_bulk_resumed() {
    for (gone, mark) in [(false, None), (true, None), (false, Some(false))] {
        let world = World::new(&format!("old-{gone}-{}", mark.is_some()));
        // As saved when a seeding goal stopped it, before `finished` and
        // per-file progress.
        world.saved(torrent(&world), |resume| {
            let fields = resume.as_object_mut().unwrap();
            fields.remove("progress");
            fields.remove("finished");
            if let Some(mark) = mark {
                fields.insert("finished".to_owned(), mark.into());
            }
        });
        if gone {
            std::fs::remove_dir_all(world.base.join("save/Show")).unwrap();
        }
        let mut engine = world.load(5);
        // Something for "Resume all" to resume.
        let other = "0123456789abcdef0123456789abcdef01234567";
        let paused = AddOptions {
            paused: true,
            ..Default::default()
        };
        let link = format!("magnet:?xt=urn:btih:{other}");
        engine
            .backend()
            .remember_source(other, Source::Magnet { link });
        engine
            .add_with_options(other.to_owned(), "other".to_owned(), String::new(), paused)
            .unwrap();
        // A paused job reads "Paused" while its files are looked at.
        if gone {
            world.until(&mut engine, JobState::Missing);
        }
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            engine.tick_elapsed(1);
        }
        let finished = !gone && mark.is_none();
        assert_eq!(world.job(&engine).is_finished(), finished, "{mark:?}");

        toggle_pause_all(&mut engine).unwrap();

        let job = world.job(&engine);
        match (gone, mark) {
            (true, _) => assert_eq!(job.state, JobState::Missing),
            (false, None) => assert_eq!((job.state, job.progress), (JobState::Paused, 100.0)),
            (false, Some(_)) => assert_ne!(job.state, JobState::Paused),
        }
    }
}
