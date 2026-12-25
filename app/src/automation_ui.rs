//! Settings UI glue for automation, schedule, groups, peer profiles and
//! torrent creation. All logic lives in the lib modules; this file only
//! moves values between the window and them.

use crate::{lock_engine, lock_store, GroupAssignRow, GroupRow, Main, SchedRow, Shared};
use pixeltorrent::automation::{self, Automation, GroupQueue, ScheduleRule, ThrottleGroup};
use pixeltorrent::commands;
use pixeltorrent::create::{self, CreateInput};
use pixeltorrent::engine::{Backend, Engine, EngineCaps, Job};
use pixeltorrent::library_folders::{self, LibraryFolders};
use pixeltorrent::lockcheck::{self, Lock, Tracked};
use pixeltorrent::store::Store;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

const NO_GROUP: &str = "None";

#[track_caller]
fn lock_auto(shared: &Arc<Shared>) -> Tracked<'_, Automation> {
    lockcheck::lock(Lock::Automation, &shared.automation)
}

fn lock_groups(shared: &Arc<Shared>) -> std::sync::MutexGuard<'_, GroupQueue> {
    shared
        .pending_groups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Remember the speed group chosen in the Add torrent window for `id`,
/// including "None" as empty; the UI sync tick applies it once the job exists.
pub fn queue_group(shared: &Arc<Shared>, id: &str, group: &str) {
    let choice = if group == NO_GROUP || group.is_empty() {
        ""
    } else {
        group
    };
    lock_groups(shared).push(id, choice);
}

/// Queue clearing the speed group of every torrent removed since the last
/// call; `apply_pending_groups` saves it. Call with the engine lock held.
pub fn queue_removed<B: Backend>(shared: &Arc<Shared>, engine: &mut Engine<B>) {
    for id in engine.take_removed() {
        queue_group(shared, &id, "");
    }
}

/// Group names offered in the Add torrent window (first entry is "none").
pub fn group_choices(shared: &Arc<Shared>) -> Vec<SharedString> {
    let auto = current(shared);
    let mut choices: Vec<SharedString> = vec![NO_GROUP.into()];
    choices.extend(
        auto.groups
            .iter()
            .map(|g| SharedString::from(g.name.as_str())),
    );
    choices
}

/// Apply queued add-window speed choices for jobs that exist now.
pub fn apply_pending_groups(shared: &Arc<Shared>, window: Option<&Main>) {
    let Some(queued) = lock_groups(shared).due(Instant::now()) else {
        return;
    };
    let job_ids: std::collections::HashSet<String> = lock_engine(shared)
        .jobs()
        .into_iter()
        .map(|j| j.id)
        .collect();
    let auto = current(shared);
    let result = automation::apply_group_choices(&auto, &mut queued.clone(), &job_ids, |next| {
        persist(shared, next.clone())
    });
    match result {
        Ok(sync) => {
            lock_groups(shared).saved(&queued);
            if sync.updated.is_some() {
                if let Some(w) = window {
                    let engine = lock_engine(shared);
                    let store = lock_store(shared);
                    crate::refresh(w, shared, &engine, &store);
                }
            }
            for message in sync.rejected {
                report_group_error(shared, window, &message);
            }
        }
        Err(e) => {
            if lock_groups(shared).failed(Instant::now()) {
                report_group_error(shared, window, &e);
            }
        }
    }
}

/// Last attempt before the app quits: one small file write, no waiting.
pub fn save_groups_on_exit(shared: &Arc<Shared>) {
    lock_groups(shared).retry_now();
    apply_pending_groups(shared, None);
}

fn report_group_error(shared: &Arc<Shared>, window: Option<&Main>, message: &str) {
    log::error!("automation: speed group not saved: {message}");
    let text = format!("Speed group not saved: {message}");
    if let Some(w) = window {
        crate::say(w, shared, text);
    } else {
        crate::post_status(shared, text);
    }
}

/// Cached automation settings (leaf lock, never held with engine or store).
pub fn current(shared: &Arc<Shared>) -> Automation {
    lock_auto(shared).clone()
}

/// Read the saved settings again, after another thread changed the file.
pub fn reload(shared: &Arc<Shared>) {
    let loaded = lock_store(shared).load_automation();
    match loaded {
        Ok(auto) => *lock_auto(shared) = auto,
        Err(e) => log::warn!("automation: cannot read the settings again: {e}"),
    }
}

/// Validate, persist and cache `next`. On success the live speed caps are
/// re-derived so a schedule change takes effect straight away.
fn commit(shared: &Arc<Shared>, next: Automation) -> Result<(), String> {
    next.validate().map_err(|e| e.to_string())?;
    let move_dir = next.move_dir.trim();
    if !move_dir.is_empty() && move_dir != current(shared).move_dir.trim() {
        let store = lock_store(shared).clone();
        library_folders::refuse(&store, &[move_dir.into()], &[])?;
    }
    persist(shared, next)
}

/// Save settings without full validation, so an unrelated stale value (for
/// example an unplugged watch folder) cannot block a group change.
fn persist(shared: &Arc<Shared>, next: Automation) -> Result<(), String> {
    let settings = {
        let store = lock_store(shared);
        store.save_automation(&next).map_err(|e| e.to_string())?;
        store.load_settings().ok()
    };
    *lock_auto(shared) = next.clone();
    shared.backend.set_sequential(next.sequential);
    shared.backend.set_super_seed(next.super_seed);
    shared.backend.set_encryption(next.encryption);
    shared.backend.set_web_seeds(next.web_seeds);
    if let Some(settings) = settings {
        let (weekday, minute) = automation::local_time_now();
        let (down, up) = automation::effective_caps_at(&settings, &next, weekday, minute);
        shared.backend.apply_caps(down, up);
    }
    Ok(())
}

fn rows<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(Rc::new(VecModel::from(items)))
}

fn set_schedule_rows(w: &Main, auto: &Automation) {
    w.set_sched_enabled(auto.schedule_enabled);
    w.set_sched_rows(rows(
        auto.schedule
            .iter()
            .map(|r| SchedRow {
                when: automation::describe_window(r).into(),
                caps: automation::describe_caps(r.down_kbps, r.up_kbps).into(),
            })
            .collect(),
    ));
}

fn set_group_rows(w: &Main, auto: &Automation, jobs: &[Job]) {
    w.set_group_rows(rows(
        auto.groups
            .iter()
            .map(|g| {
                let members = auto
                    .group_of
                    .iter()
                    .filter(|(id, name)| **name == g.name && jobs.iter().any(|j| &j.id == *id))
                    .count();
                GroupRow {
                    name: g.name.clone().into(),
                    caps: automation::describe_caps(g.down_kbps, g.up_kbps).into(),
                    members: format!("{members} torrent{}", if members == 1 { "" } else { "s" })
                        .into(),
                }
            })
            .collect(),
    ));
    let mut choices: Vec<SharedString> = vec![NO_GROUP.into()];
    choices.extend(
        auto.groups
            .iter()
            .map(|g| SharedString::from(g.name.as_str())),
    );
    w.set_group_choices(rows(choices));
    w.set_group_assign_rows(rows(
        jobs.iter()
            .map(|j| GroupAssignRow {
                id: j.id.clone().into(),
                name: j.name.clone().into(),
                group: auto
                    .group_of
                    .get(&j.id)
                    .cloned()
                    .unwrap_or_else(|| NO_GROUP.to_owned())
                    .into(),
            })
            .collect(),
    ));
}

fn set_profile(w: &Main, store: &Store) {
    w.set_profile_options(rows(
        automation::PEER_PROFILES
            .iter()
            .map(|p| SharedString::from(p.label))
            .collect(),
    ));
    let Ok(settings) = store.load_settings() else {
        return;
    };
    match automation::matching_profile(&settings) {
        Some(p) => {
            w.set_profile_value(p.label.into());
            w.set_profile_blurb(p.blurb.into());
        }
        None => {
            w.set_profile_value("Custom".into());
            w.set_profile_blurb("Your own numbers; pick a profile to replace them.".into());
        }
    }
    w.set_profile_numbers(
        format!(
            "Peers per torrent {} · Peers in total {} · Active torrents {} · DHT {} · Local discovery {}",
            settings.per_torrent_cap,
            settings.total_cap,
            settings.max_active,
            if settings.dht_enabled { "on" } else { "off" },
            if settings.lsd_enabled { "on" } else { "off" },
        )
        .into(),
    );
}

/// Push the stored automation state into the window. Called from the main
/// refresh, so it only reads: the caller already holds engine and store.
pub fn refresh(w: &Main, shared: &Arc<Shared>, store: &Store, jobs: &[Job]) {
    let auto = current(shared);
    w.set_auto_watch_enabled(auto.watch_enabled);
    w.set_auto_watch_dir(auto.watch_dir.clone().into());
    w.set_auto_move_enabled(auto.move_enabled);
    w.set_auto_move_dir(auto.move_dir.clone().into());
    w.set_auto_script_enabled(auto.script_enabled);
    w.set_auto_script_cmd(auto.script_cmd.clone().into());
    match LibraryFolders::load(store) {
        Ok(library) => {
            let dir = library.current.map_or(String::new(), |f| f.path);
            w.set_library_enabled(library.enabled);
            w.set_library_dir(dir.into());
            w.set_library_copy(library.copy);
        }
        Err(e) => w.set_auto_status(e.into()),
    }
    w.set_xfer_sequential(auto.sequential);
    w.set_xfer_superseed(auto.super_seed);
    w.set_xfer_webseeds(auto.web_seeds);
    w.set_xfer_encryption(auto.encryption.label().into());
    set_schedule_rows(w, &auto);
    set_group_rows(w, &auto, jobs);
    set_profile(w, store);
}

fn parse_kbps(text: &str, what: &str) -> Result<u32, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    text.parse::<u32>()
        .ok()
        .filter(|v| *v <= 1_000_000)
        .ok_or_else(|| format!("{what} must be a number from 0 to 1000000"))
}

/// Register every callback of the new Settings sections.
pub fn wire(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        window.on_auto_browse_watch(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_auto_watch_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_library_browse(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_library_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_auto_browse_move(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_auto_move_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_auto_save(move || {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let mut next = current(&shared);
            next.watch_enabled = w.get_auto_watch_enabled();
            next.watch_dir = w.get_auto_watch_dir().trim().to_owned();
            next.move_enabled = w.get_auto_move_enabled();
            next.move_dir = w.get_auto_move_dir().trim().to_owned();
            next.script_enabled = w.get_auto_script_enabled();
            next.script_cmd = w.get_auto_script_cmd().trim().to_owned();
            let saved = commit(&shared, next).and_then(|()| {
                let engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let (on, dir) = (w.get_library_enabled(), w.get_library_dir());
                let before = LibraryFolders::load(&store)
                    .ok()
                    .and_then(|f| f.current.filter(|_| f.enabled));
                // First, so that what goes in because of this save is placed so.
                library_folders::set_copy(&store, w.get_library_copy())?;
                let after = library_folders::choose(&engine, &store, on, &dir)?;
                let after = after.current.filter(|_| after.enabled);
                // Newly on, or a new folder: what already finished goes in too.
                if after.is_some() && before.map(|f| f.path) != after.map(|f| f.path) {
                    shared.library_backfill.store(true, Ordering::SeqCst);
                }
                Ok(())
            });
            match saved {
                Ok(()) => {
                    w.set_auto_status("Saved.".into());
                    true
                }
                Err(e) => {
                    log::error!("automation: cannot save general settings: {e}");
                    w.set_auto_status(format!("Not saved: {e}").into());
                    w.set_status(format!("Automation settings not saved: {e}").into());
                    false
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_xfer_save(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut next = current(&shared);
            next.sequential = w.get_xfer_sequential();
            next.super_seed = w.get_xfer_superseed();
            next.web_seeds = w.get_xfer_webseeds();
            next.encryption =
                automation::EncryptionMode::from_key(w.get_xfer_encryption().as_str());
            match commit(&shared, next) {
                Ok(()) => w.set_xfer_status("Saved.".into()),
                Err(e) => {
                    log::error!("automation: cannot save transfer settings: {e}");
                    w.set_xfer_status(format!("Not saved: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sched_toggle(move |on| {
            let Some(w) = weak.upgrade() else { return };
            let mut next = current(&shared);
            next.schedule_enabled = on;
            match commit(&shared, next) {
                Ok(()) => w.set_sched_status("".into()),
                Err(e) => {
                    log::error!("automation: cannot save schedule toggle: {e}");
                    w.set_sched_status(format!("Not saved: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sched_add(move || {
            let Some(w) = weak.upgrade() else { return };
            let result = (|| -> Result<Automation, String> {
                let flags: Vec<bool> = w.get_sched_new_days().iter().collect();
                let days = automation::days_mask(&flags);
                if days == 0 {
                    return Err("pick at least one day".to_owned());
                }
                let start = automation::parse_hhmm(w.get_sched_new_start().as_str())
                    .ok_or("start time must look like 22:00")?;
                let end = automation::parse_hhmm(w.get_sched_new_end().as_str())
                    .ok_or("end time must look like 06:00")?;
                if start == end {
                    return Err("start and end must differ".to_owned());
                }
                let mut next = current(&shared);
                next.schedule.push(ScheduleRule {
                    days,
                    start_min: start,
                    end_min: end,
                    down_kbps: parse_kbps(w.get_sched_new_down().as_str(), "download limit")?,
                    up_kbps: parse_kbps(w.get_sched_new_up().as_str(), "upload limit")?,
                });
                // Windows is the point of the list: adding one turns the
                // schedule on so it is not silently ignored.
                next.schedule_enabled = true;
                commit(&shared, next.clone())?;
                Ok(next)
            })();
            match result {
                Ok(auto) => {
                    set_schedule_rows(&w, &auto);
                    w.set_sched_status("Window added.".into());
                }
                Err(e) => {
                    log::error!("automation: cannot add schedule window: {e}");
                    w.set_sched_status(format!("Not added: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sched_remove(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let mut next = current(&shared);
            if i < 0 || i as usize >= next.schedule.len() {
                return;
            }
            next.schedule.remove(i as usize);
            match commit(&shared, next.clone()) {
                Ok(()) => {
                    set_schedule_rows(&w, &next);
                    w.set_sched_status("".into());
                }
                Err(e) => {
                    log::error!("automation: cannot remove schedule window: {e}");
                    w.set_sched_status(format!("Not saved: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_group_add(move || {
            let Some(w) = weak.upgrade() else { return };
            let result = (|| -> Result<Automation, String> {
                let mut next = current(&shared);
                next.groups.push(ThrottleGroup {
                    name: w.get_group_new_name().trim().to_owned(),
                    down_kbps: parse_kbps(w.get_group_new_down().as_str(), "download limit")?,
                    up_kbps: parse_kbps(w.get_group_new_up().as_str(), "upload limit")?,
                });
                commit(&shared, next.clone())?;
                Ok(next)
            })();
            match result {
                Ok(auto) => {
                    w.set_group_new_name("".into());
                    let jobs = lock_engine(&shared).jobs();
                    set_group_rows(&w, &auto, &jobs);
                    w.set_group_status("Group added.".into());
                }
                Err(e) => {
                    log::error!("automation: cannot add throttle group: {e}");
                    w.set_group_status(format!("Not added: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_group_remove(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let mut next = current(&shared);
            if i < 0 || i as usize >= next.groups.len() {
                return;
            }
            next.groups.remove(i as usize);
            next.prune_assignments();
            match commit(&shared, next.clone()) {
                Ok(()) => {
                    let jobs = lock_engine(&shared).jobs();
                    set_group_rows(&w, &next, &jobs);
                    w.set_group_status("".into());
                }
                Err(e) => {
                    log::error!("automation: cannot remove throttle group: {e}");
                    w.set_group_status(format!("Not saved: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_group_assign(move |id, group| {
            let Some(w) = weak.upgrade() else { return };
            let mut next = current(&shared);
            if group.as_str() == NO_GROUP {
                next.group_of.remove(id.as_str());
            } else if next.group(group.as_str()).is_some() {
                next.group_of.insert(id.to_string(), group.to_string());
            } else {
                return;
            }
            match commit(&shared, next.clone()) {
                Ok(()) => {
                    lock_groups(&shared).superseded(id.as_str());
                    let jobs = lock_engine(&shared).jobs();
                    set_group_rows(&w, &next, &jobs);
                }
                Err(e) => {
                    log::error!("automation: cannot assign throttle group: {e}");
                    w.set_group_status(format!("Not saved: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_profile_apply(move |label| {
            let Some(w) = weak.upgrade() else { return };
            let Some(profile) = automation::PEER_PROFILES
                .iter()
                .find(|p| p.label == label.as_str())
            else {
                return;
            };
            // Lock order: engine, then store.
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let applied =
                store
                    .load_settings()
                    .map_err(|e| e.to_string())
                    .and_then(|mut settings| {
                        automation::apply_profile(&mut settings, profile);
                        commands::save_settings(&store, &settings).map_err(|e| e.message)?;
                        Ok(settings)
                    });
            match applied {
                Ok(settings) => {
                    engine.set_caps(EngineCaps {
                        per_torrent: settings.per_torrent_cap,
                        total: settings.total_cap,
                        max_active: settings.max_active,
                    });
                    set_profile(&w, &store);
                    w.set_status(
                        format!(
                            "{} profile applied; discovery changes need a restart",
                            profile.label
                        )
                        .into(),
                    );
                }
                Err(e) => {
                    log::error!(
                        "automation: cannot apply peer profile {}: {e}",
                        profile.label
                    );
                    w.set_status(format!("profile not applied: {e}").into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_create_pick_file(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(p) = rfd::FileDialog::new().pick_file() {
                w.set_create_source(p.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_create_pick_folder(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(p) = rfd::FileDialog::new().pick_folder() {
                w.set_create_source(p.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_create_run(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_create_busy() {
                return;
            }
            let input = CreateInput {
                source: w.get_create_source().to_string(),
                trackers: w.get_create_trackers().to_string(),
                comment: w.get_create_comment().to_string(),
                web_seeds: w.get_create_webseeds().to_string(),
                piece: w.get_create_piece().to_string(),
                private: w.get_create_private(),
                format: create::Format::parse(&w.get_create_format()),
            };
            w.set_create_busy(true);
            w.set_create_status("Hashing files…".into());
            let weak = weak.clone();
            std::thread::spawn(move || {
                let result = create::create(&input);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_create_busy(false);
                    match result {
                        Ok(made) => w.set_create_status(
                            format!(
                                "Saved {} ({} pieces of {} KiB)",
                                made.path.display(),
                                made.pieces,
                                made.piece_length / 1024
                            )
                            .into(),
                        ),
                        Err(e) => {
                            log::error!("create: [{}] {}", e.code, e.message);
                            w.set_create_status(format!("Not created: {}", e.message).into());
                        }
                    }
                });
            });
        });
    }
}
