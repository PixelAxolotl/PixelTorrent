//! Worker-side automation: the watch folder and post-completion actions.
//!
//! These take the engine mutex themselves so file moves and process spawns
//! happen with no lock held (see the lock-order note in `main.rs`).

use crate::automation::{self, Automation, ScriptVars};
use crate::engine::{Backend, Engine, Job, RememberSource};
use crate::library_folders::{self, LibraryFolders};
use crate::organize::{self, Finished};
use crate::store::Store;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What happened to one watch-folder file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchOutcome {
    pub file: String,
    pub added: Option<String>,
    pub error: Option<String>,
}

/// Add every waiting `.torrent` in the watch folder, then mark each file
/// `.added` (or `.failed`) so it is only handled once. New torrents use the
/// default save folder, the saved content layout, and respect "start new
/// downloads paused".
pub fn scan_watch_folder<B: Backend + RememberSource>(
    engine: &Mutex<Engine<B>>,
    store: &Mutex<Store>,
    dir: &Path,
) -> Vec<WatchOutcome> {
    let files = automation::scan_watch_dir(dir);
    if files.is_empty() {
        return Vec::new();
    }
    let (save_dir, layout, paused) = match lock(store).load_settings() {
        Ok(s) => (s.save_path.clone(), s.ui.layout(), s.start_paused),
        Err(e) => {
            return vec![WatchOutcome {
                file: dir.display().to_string(),
                added: None,
                error: Some(format!("settings: {e}")),
            }]
        }
    };
    let mut out = Vec::new();
    for path in files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A file still being written (a browser download in progress) can be
        // empty or truncated; leave it for the next pass if it is brand new.
        let settled = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_none_or(|age| age.as_secs() >= 2);
        if !settled {
            continue;
        }
        let result: Result<String, String> = (|| {
            let bytes = std::fs::read(&path).map_err(|e| format!("unreadable: {e}"))?;
            let id = librqbit::torrent_from_bytes(&bytes)
                .map(|m| m.info_hash.as_string())
                .map_err(|_| "not a valid .torrent file".to_owned())?;
            let mut engine = lock(engine);
            engine.backend().remember_torrent_bytes(&id, bytes.clone());
            crate::commands::commit_torrent_bytes_with(
                &mut engine,
                &bytes,
                &save_dir,
                crate::engine::AddOptions {
                    paused,
                    layout,
                    ..Default::default()
                },
            )
            .map(|_| id)
            .map_err(|e| e.message)
        })();
        let (added, error) = match result {
            Ok(id) => (Some(id), None),
            Err(e) => (None, Some(e)),
        };
        if let Err(e) = automation::mark_watch_file(&path, added.is_some()) {
            // Could not rename (read-only share): remember nothing, but the
            // duplicate check in the engine keeps a re-add harmless.
            out.push(WatchOutcome {
                file: name,
                added,
                error: Some(format!("could not mark file: {e}")),
            });
            continue;
        }
        out.push(WatchOutcome {
            file: name,
            added,
            error,
        });
    }
    out
}

/// Run the configured post-completion actions for every download that just
/// finished: first move the files (the torrent keeps seeding from the new
/// place), then run the script against the final location. Returns one
/// human-readable line per problem or action worth showing.
pub fn handle_completions<B: Backend>(
    engine: &Mutex<Engine<B>>,
    store: &Store,
    auto: &Automation,
) -> Vec<String> {
    let done = lock(engine).take_completions();
    let mut notes = Vec::new();
    for job in done {
        let moves = !job.history_only && auto.move_enabled && !auto.move_dir.trim().is_empty();
        // Moves share one recovery journal. One started by the user can take
        // hours, so this thread tries again on the next tick instead of waiting.
        let guard = crate::relocation::try_move_guard().filter(|_| moves);
        {
            let mut e = lock(engine);
            if e.is_moving(&job.id) || (moves && guard.is_none()) {
                e.retry_completion(job);
                continue;
            }
        }
        let mut dir = job.dir.clone();
        // Snapshot the job's file names before any move so history can point
        // at the actual video files in the final folder.
        let video_names: Vec<String> = {
            let e = lock(engine);
            let same = e.generation(&job.id) == Some(job.generation);
            match e.location_context(&job.id) {
                Ok(loc) if same => {
                    dir = loc.content_dir.to_string_lossy().into_owned();
                    // Not open since a restart: the list made with the completion.
                    let files = if loc.files.is_empty() {
                        &job.video_files
                    } else {
                        &loc.files
                    };
                    crate::history::video_file_paths(&loc.content_dir, files)
                        .iter()
                        .filter_map(|p| {
                            std::path::Path::new(p)
                                .strip_prefix(&loc.content_dir)
                                .ok()
                                .map(|r| r.to_string_lossy().into_owned())
                        })
                        .collect()
                }
                // Job already removed (seed goal), or added again since: what
                // was captured then.
                _ => job
                    .video_files
                    .iter()
                    .filter(|p| crate::history::is_video_file(Path::new(p)))
                    .cloned()
                    .collect(),
            }
        };
        if moves {
            // Snapshot the torrent metadata and take the job offline under a
            // single short engine lock, then copy/verify/journal without any
            // lock held, then reattach under a short lock.
            crate::reattach::settle_deletes(engine, &job.id, auto.move_dir.trim());
            let prepared = {
                let mut e = lock(engine);
                match e.location_context(&job.id) {
                    Ok(loc) => match loc.bytes {
                        Some(bytes) => match e.relocate_begin(&job.id, auto.move_dir.trim()) {
                            Ok(plan) => Ok((plan, bytes, loc.selected)),
                            Err(err) => Err(err.to_string()),
                        },
                        None => {
                            Err("torrent metadata is not available to verify the move".to_owned())
                        }
                    },
                    Err(err) => Err(err.to_string()),
                }
            };
            match prepared {
                Ok((plan, bytes, selected)) => {
                    let source = crate::relocation::VerifySource {
                        bytes: &bytes,
                        selected: selected.as_ref(),
                        kept: &plan.kept,
                        had: None,
                    };
                    let copied = crate::relocation::copy_and_verify(
                        store,
                        &job.id,
                        &plan.old_base,
                        &plan.new_base,
                        &plan.files,
                        Some(&source),
                        &plan.new_output_dir,
                    );
                    match copied {
                        Ok(mut journal) => {
                            if let Err(e) = crate::relocation::mark_committing(store, &mut journal)
                            {
                                let failure = lock(engine).relocate_finish(&plan, Err(e.clone()));
                                crate::relocation::roll_back(store, &journal);
                                notes.push(format!(
                                    "move of {} failed: {}",
                                    job.name,
                                    failure.unwrap_or(e)
                                ));
                            } else {
                                let finish = lock(engine).relocate_finish(&plan, Ok(()));
                                match finish {
                                    None => {
                                        // The engine committed to the new folder;
                                        // history and the script must use it even
                                        // if deleting the old copies fails.
                                        dir = plan.new_base.to_string_lossy().into_owned();
                                        match crate::relocation::commit_and_cleanup(store, journal)
                                        {
                                            Ok(()) => {
                                                notes
                                                    .push(format!("moved {} to {}", job.name, dir));
                                            }
                                            Err(e) => notes.push(format!(
                                                "move of {} committed but cleanup failed: {}",
                                                job.name, e
                                            )),
                                        }
                                    }
                                    Some(e) => {
                                        // Engine could not reattach at the new
                                        // folder: roll back staged copies,
                                        // keep originals.
                                        crate::relocation::roll_back(store, &journal);
                                        notes.push(format!("move of {} failed: {}", job.name, e));
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            let failure = lock(engine).relocate_finish(&plan, Err(e.clone()));
                            notes.push(format!(
                                "move of {} failed: {}",
                                job.name,
                                failure.unwrap_or(e)
                            ));
                        }
                    }
                }
                Err(e) => notes.push(format!("move of {} skipped: {e}", job.name)),
            }
        }
        let video_files = crate::history::video_file_paths(Path::new(&dir), &video_names);
        let video_ref = if video_files.is_empty() {
            None
        } else {
            Some(video_files.as_slice())
        };
        if let Err(e) = crate::history::EpisodeHistory::note_completion(
            store,
            &job.id,
            job.completed_at,
            Some(&dir),
            video_ref,
        ) {
            notes.push(format!("history for {} failed: {e}", job.name));
        }
        // Noted, not added here: a copy would hold up everything else.
        if !job.history_only {
            if let Err(e) = library_folders::queue(store, [job.id.as_str()]) {
                notes.push(format!("{} was not added to the library: {e}", job.name));
            }
        }
        // Before the command starts: it must never run twice.
        let handled = lock(engine).completion_handled(&job);
        if let Err(e) = &handled {
            log::error!("autorun: cannot save that {} is dealt with: {e}", job.id);
        }
        if !job.history_only && auto.script_enabled && !auto.script_cmd.trim().is_empty() {
            if let Err(e) = handled {
                notes.push(format!(
                    "the command for {} was not started, because it could run twice ({e}); \
                     the next start tries again",
                    job.name
                ));
                continue;
            }
            let vars = ScriptVars {
                name: &job.name,
                path: &dir,
                infohash: &job.id,
                size_bytes: job.size_bytes,
            };
            if let Err(e) = automation::spawn_script(&auto.script_cmd, &vars, Some(Path::new(&dir)))
            {
                notes.push(format!("script for {} failed to start: {e}", job.name));
            }
        }
    }
    notes
}

/// Note the episodes that were already finished when the library was turned on,
/// or moved, for `run_library`. Adding one that is there already does nothing.
pub fn backfill_library<B: Backend>(engine: &Mutex<Engine<B>>, store: &Store) -> Vec<String> {
    let finished: Vec<String> = {
        let engine = lock(engine);
        let jobs = engine.jobs().into_iter();
        jobs.filter(Job::is_finished).map(|job| job.id).collect()
    };
    let queued = library_folders::queue(store, finished.iter().map(String::as_str));
    queued.err().into_iter().collect()
}

/// Put the episodes of the noted torrents into the library. While the library
/// folder is not there they stay noted, and `waiting` keeps that from being said
/// each time. A copy can take long: run this on a thread of its own, with no
/// lock held.
pub fn run_library<B: Backend>(
    engine: &Mutex<Engine<B>>,
    store: &Store,
    waiting: &AtomicBool,
) -> Vec<String> {
    let folders = match LibraryFolders::load(store) {
        Ok(folders) => folders,
        Err(e) => return vec![e],
    };
    let Some(folder) = folders.current.filter(|_| folders.enabled) else {
        return Vec::new();
    };
    let there = || Path::new(&folder.path).is_dir();
    let mut notes = Vec::new();
    for id in &folders.pending {
        if !there() {
            if !waiting.swap(true, Ordering::SeqCst) {
                notes.push(format!(
                    "the library folder {} is not there; finished episodes are added when it is back",
                    folder.path
                ));
            }
            return notes;
        }
        waiting.store(false, Ordering::SeqCst);
        let found = {
            let engine = lock(engine);
            let job = engine.jobs().into_iter().find(|job| job.id == *id);
            match job {
                // Later: its files are on their way, or being checked.
                Some(job) if engine.is_moving(id) || !job.is_finished() => continue,
                Some(job) => Some((job.name, engine.location_context(id))),
                None => None,
            }
        };
        match found {
            Some((name, Ok(place))) => notes.extend(organize::add_finished(
                store,
                &Finished {
                    id,
                    name: &name,
                    dir: &place.content_dir,
                    torrent: place.bytes.as_deref(),
                    selected: place.selected.as_ref(),
                },
            )),
            Some((name, Err(e))) => {
                notes.push(format!("{name} was not added to the library: {e}"));
            }
            None => log::warn!("library: {id} left the list before it was added"),
        }
        // The folder can go away in the middle.
        if there() {
            if let Err(e) = library_folders::unqueue(store, id) {
                notes.push(e);
                return notes;
            }
        }
    }
    notes
}
