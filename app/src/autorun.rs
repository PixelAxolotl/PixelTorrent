//! Worker-side automation: the watch folder and post-completion actions.
//!
//! These take the engine mutex themselves so file moves and process spawns
//! happen with no lock held (see the lock-order note in `main.rs`).

use crate::automation::{self, Automation, ScriptVars};
use crate::engine::{Backend, Engine, RememberSource};
use crate::store::Store;
use std::path::Path;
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
        out.push(WatchOutcome { file: name, added, error });
    }
    out
}

/// Run the configured post-completion actions for every download that just
/// finished: first move the files (the torrent keeps seeding from the new
/// place), then run the script against the final location. Returns one
/// human-readable line per problem or action worth showing.
pub fn handle_completions<B: Backend>(
    engine: &Mutex<Engine<B>>,
    auto: &Automation,
) -> Vec<String> {
    let done = lock(engine).take_completions();
    let mut notes = Vec::new();
    for job in done {
        let mut dir = job.dir.clone();
        if auto.move_enabled && !auto.move_dir.trim().is_empty() {
            let began = lock(engine).relocate_begin(&job.id, auto.move_dir.trim());
            match began {
                Ok(plan) => {
                    let moved =
                        automation::move_files(&plan.old_base, &plan.new_base, &plan.files)
                            .map(|_| ())
                            .map_err(|e| e.to_string());
                    let ok = moved.is_ok();
                    let failure = lock(engine).relocate_finish(&plan, moved);
                    match failure {
                        None if ok => {
                            dir = plan.new_base.to_string_lossy().into_owned();
                            notes.push(format!("moved {} to {}", job.name, dir));
                        }
                        failure => notes.push(format!(
                            "move of {} failed: {}",
                            job.name,
                            failure.unwrap_or_default()
                        )),
                    }
                }
                Err(e) => notes.push(format!("move of {} skipped: {e}", job.name)),
            }
        }
        if auto.script_enabled && !auto.script_cmd.trim().is_empty() {
            let vars = ScriptVars {
                name: &job.name,
                path: &dir,
                infohash: &job.id,
                size_bytes: job.size_bytes,
            };
            if let Err(e) =
                automation::spawn_script(&auto.script_cmd, &vars, Some(Path::new(&dir)))
            {
                notes.push(format!("script for {} failed to start: {e}", job.name));
            }
        }
    }
    notes
}
