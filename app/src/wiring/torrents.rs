//! The torrent list: adding, controlling, selecting, tagging and sorting.

use super::magnets;
use crate::*;

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    wire_adding(window, shared);
    wire_actions(window, shared);
    wire_location(window, shared);
    wire_selection(window, shared);
    wire_tags(window, shared);
    wire_list_view(window, shared);
}

/// Adding torrents from the control bar.
fn wire_adding(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_magnet(move |link| {
            let Some(w) = weak.upgrade() else { return };
            let link = link.to_string();
            if link.trim().is_empty() {
                w.set_status("magnet link is empty".into());
                return;
            }
            if pixeltorrent::magnets::split_links(&link).len() > 1 {
                w.set_magnet_link("".into());
                magnets::open_review(&w, &shared, &link);
                return;
            }
            let link = match commands::read_add_input(&link) {
                commands::AddInput::Magnet(link) => link,
                // The worker fetches it and opens the Add window.
                commands::AddInput::Web(link) => {
                    let request = WorkerRequest::FetchHit { link, layout: None };
                    let sent = lock_requests(&shared)
                        .as_ref()
                        .is_some_and(|tx| tx.send(request).is_ok());
                    if sent {
                        w.set_magnet_link("".into());
                        w.set_status(commands::FETCHING_TORRENT.into());
                    } else {
                        w.set_status("download failed: worker unavailable".into());
                    }
                    return;
                }
            };
            let source = PendingSource::Magnet(link.clone());
            if offer_trackers(&shared, &w, &source) {
                w.set_magnet_link("".into());
                return;
            }
            // A bad link stays in the box, to be corrected.
            if let Err(e) = commands::check_magnet_new(&*lock_engine(&shared), &link) {
                report_cmd_error(&w, "command failed", &e);
                return;
            }
            w.set_magnet_link("".into());
            offer_add(&shared, PendingSource::Magnet(link), None);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_file(move || {
            let Some(_) = weak.upgrade() else { return };
            pick_and_open_add_file(&shared);
        });
    }

    {
        let weak = window.as_weak();
        window.on_browse_save_dir(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_save_path(dir.to_string_lossy().into_owned().into());
            }
        });
    }
}

/// What can be done with one torrent.
fn wire_actions(window: &Main, shared: &Arc<Shared>) {
    macro_rules! action {
        ($register:ident, $run:expr) => {{
            let weak = window.as_weak();
            let shared = shared.clone();
            window.$register(move |id| {
                let Some(w) = weak.upgrade() else { return };
                let mut engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let id = id.to_string();
                match $run(&mut engine, &store, &id) {
                    Ok(()) => {
                        w.set_status("".into());
                        refresh(&w, &shared, &engine, &store);
                    }
                    Err(e) => report_cmd_error(
                        &w,
                        concat!("action ", stringify!($register), " failed"),
                        &e,
                    ),
                }
            });
        }};
    }

    action!(on_pause_job, |engine: &mut Engine<PeerSession>,
                           _: &Store,
                           id: &str| {
        commands::pause_job(engine, id)
    });

    action!(on_resume_job, |engine: &mut Engine<PeerSession>,
                            _: &Store,
                            id: &str| {
        commands::resume_job(engine, id)
    });

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_request_remove(move |id, delete_files| {
            let Some(w) = weak.upgrade() else { return };
            if id.is_empty() {
                return;
            }
            request_remove(&w, &shared, vec![id.to_string()], delete_files);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_confirm_remove(move || {
            let Some(w) = weak.upgrade() else { return };
            confirm_remove(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_cancel_remove(move || {
            let Some(w) = weak.upgrade() else { return };
            cancel_remove(&w, &shared);
        });
    }

    action!(on_move_job_up, |engine: &mut Engine<PeerSession>,
                             _: &Store,
                             id: &str| {
        commands::move_job_up(engine, id)
    });

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_move_selection_to_end(move |top| {
            let Some(w) = weak.upgrade() else { return };
            let ids = selected_ids(&w);
            if shared.is_locked() || ids.is_empty() {
                return;
            }
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::move_jobs_to_end(&mut engine, &ids, top) {
                Ok(()) => {
                    refresh(&w, &shared, &engine, &store);
                    let end = if top { "top" } else { "bottom" };
                    w.set_status(format!("Moved to the {end} of the queue").into());
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_torrent_file(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let made = commands::torrent_file(&*lock_engine(&shared), id.as_ref());
            let (name, bytes) = match made {
                Ok(file) => file,
                Err(e) => return report_cmd_error(&w, "command failed", &e),
            };
            let picked = rfd::FileDialog::new()
                .add_filter("Torrent", &["torrent"])
                .set_file_name(name)
                .save_file();
            let Some(mut path) = picked else { return };
            // Not every dialog adds the ending to a typed name. One that is
            // added here may name a file the dialog did not ask about.
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
            {
                let mut name = path.into_os_string();
                name.push(".torrent");
                path = name.into();
                if path.exists() {
                    let text = format!("{} exists already", path.display());
                    return report_error(&w, "could not save the torrent file", text);
                }
            }
            match std::fs::write(&path, bytes) {
                Ok(()) => w.set_status(format!("Saved {}", path.display()).into()),
                Err(e) => report_error(&w, "could not save the torrent file", e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_priority_selection(move |label| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let Some(priority) = Priority::ALL.into_iter().find(|p| label == p.label()) else {
                return;
            };
            let ids = selected_ids(&w);
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::set_jobs_priority(&mut engine, &ids, priority) {
                Ok(()) => {
                    w.set_menu_priority(priority.label().into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_dismiss_offered_trackers(move || next_add_later(&shared));
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_offered_trackers(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let id = w.get_offer_id().to_string();
            let trackers: Vec<String> = w.get_offer_trackers().iter().map(Into::into).collect();
            w.set_offer_id("".into());
            next_add_later(&shared);
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match engine.add_trackers(&id, &trackers) {
                Ok(added) => {
                    w.set_status(format!("{added} tracker(s) added").into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &CmdError::from(e)),
            }
        });
    }

    action!(on_move_job_down, |engine: &mut Engine<PeerSession>,
                               _: &Store,
                               id: &str| {
        commands::move_job_down(engine, id)
    });

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_files(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let id = id.to_string();
            let engine = lock_engine(&shared);
            match engine.file_list(&id) {
                Err(e) => {
                    let msg: CmdError = e.into();
                    report_cmd_error(&w, "command failed", &msg);
                }
                Ok(None) => w.set_status("file list not available yet".into()),
                Ok(Some(files)) => {
                    if files.len() <= 1 {
                        w.set_status("single-file torrent: nothing to choose".into());
                        return;
                    }
                    let checked: Vec<bool> = match engine.selected_files(&id) {
                        Ok(Some(only)) => (0..files.len()).map(|i| only.contains(&i)).collect(),
                        _ => vec![true; files.len()],
                    };
                    *lock_files(&shared) = Some(FileDialogState {
                        kind: FileDialogKind::Edit {
                            generation: engine.generation(&id).unwrap_or_default(),
                            id,
                        },
                        checked,
                        priority: vec![1; files.len()],
                        files,
                        fetching: false,
                    });
                    open_files_window(&shared);
                }
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_locate_files(move |id| reattach_job(&shared, id.to_string(), true));
    }

    {
        let shared = shared.clone();
        window.on_download_again(move |id| reattach_job(&shared, id.to_string(), false));
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_job_smart(move |id| {
            let Some(w) = weak.upgrade() else { return };
            open_job_smart(&w, &shared, id.as_ref());
        });
    }

    {
        let weak = window.as_weak();
        window.on_open_file_path(move |path| {
            let Some(w) = weak.upgrade() else { return };
            let path = PathBuf::from(path.as_str());
            if path.is_file() {
                open_file(&w, &path);
            } else {
                w.set_status("The file is no longer there".into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_job(move |id| {
            let Some(w) = weak.upgrade() else { return };
            open_or_reveal_job(&w, &shared, id.as_ref(), false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_show_in_folder(move |id| {
            let Some(w) = weak.upgrade() else { return };
            open_or_reveal_job(&w, &shared, id.as_ref(), true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_copy(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let fields = {
                let engine = lock_engine(&shared);
                commands::copy_fields(&engine, id.as_ref())
            };
            let f = fields.unwrap_or_default();
            w.set_copy_name(f.name.into());
            w.set_copy_hash(f.info_hash.into());
            w.set_copy_magnet(f.magnet.into());
            w.set_copy_path(f.content_path.into());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_copy_field(move |id, field| {
            let Some(w) = weak.upgrade() else { return };
            let fields = {
                let engine = lock_engine(&shared);
                commands::copy_fields(&engine, id.as_ref())
            };
            let fields = match fields {
                Ok(f) => f,
                Err(e) => {
                    report_cmd_error(&w, "copy failed", &e);
                    return;
                }
            };
            let (label, text) = match field.as_ref() {
                "name" => ("name", fields.name),
                "hash" => ("info hash", fields.info_hash),
                "magnet" => ("magnet link", fields.magnet),
                "path" => ("content path", fields.content_path),
                _ => return,
            };
            if text.is_empty() {
                w.set_status("Nothing to copy".into());
                return;
            }
            #[cfg(windows)]
            let copied = pixeltorrent::clipboard::set_text(&text);
            #[cfg(unix)]
            let copied = platform::copy_text(&text);
            match copied {
                Ok(()) => w.set_status(format!("Copied {label}").into()),
                Err(e) => w.set_status(format!("Clipboard unavailable: {e}").into()),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_file(move |id, index, enabled| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            match commands::set_file_enabled(&mut engine, id.as_ref(), index as usize, enabled) {
                Ok(()) => {
                    w.set_status("".into());
                    push_details(&w, &shared, &engine, id.as_ref());
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }
}

/// The "Set location" dialog.
fn wire_location(window: &Main, shared: &Arc<Shared>) {
    // `Engine::generation` of the torrent the location dialog is about.
    let location_job = Rc::new(std::cell::Cell::new(0));

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let location_job = location_job.clone();
        window.on_open_location(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            match engine.details(id.as_ref()) {
                Ok(details) => {
                    location_job.set(engine.generation(&id).unwrap_or_default());
                    w.set_location_job_id(id);
                    w.set_location_name(details.job.name.into());
                    w.set_location_dir(details.save_dir.into());
                }
                Err(e) => report_error(&w, "set location", e),
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_location_browse(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut dialog = rfd::FileDialog::new();
            let current = w.get_location_dir().to_string();
            if !current.trim().is_empty() {
                dialog = dialog.set_directory(current);
            }
            if let Some(dir) = dialog.pick_folder() {
                w.set_location_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_set_location(move |job_id, dir, already_there| {
            let id = job_id.to_string();
            let dir = dir.to_string();
            let generation = location_job.get();
            let store = lock_store(&shared).clone();
            let shared = shared.clone();
            let mode = if already_there {
                commands::LocationMode::AlreadyThere
            } else {
                commands::LocationMode::Move
            };
            post_progress(
                &shared,
                if already_there {
                    format!("Verifying files at {dir}…")
                } else {
                    format!("Moving files to {dir}…")
                },
            );
            std::thread::spawn(move || {
                let result =
                    commands::set_location(&shared.engine, &store, &id, generation, &dir, mode);
                let status = match result {
                    Ok(outcome) => outcome.message,
                    Err(e) => format!("Set location failed: {}", e.message),
                };
                let main = lock_main(&shared).clone();
                let shared = shared.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = main.and_then(|m| m.upgrade()) {
                        let engine = lock_engine(&shared);
                        let store = lock_store(&shared);
                        refresh(&w, &shared, &engine, &store);
                        say(&w, &shared, status);
                    }
                });
            });
        });
    }
}

/// Selected torrents and what is done with all of them.
fn wire_selection(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_job(move |id, toggle, range| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let mut sel = lock_selected(&shared).clone();
            sel.click(&shown_job_ids(&w), &id, toggle, range);
            apply_selection(&w, &shared, sel);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_for_menu(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let mut sel = lock_selected(&shared).clone();
            sel.menu(&id);
            apply_selection(&w, &shared, sel);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_all_shown(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let mut sel = lock_selected(&shared).clone();
            sel.all(&shown_job_ids(&w));
            apply_selection(&w, &shared, sel);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_job_menu(move || {
            let Some(w) = weak.upgrade() else { return };
            refresh_selection_tag_menu(&w, &shared);
            // Ticked in the menu when every selected torrent has it.
            let ids = selected_ids(&w);
            let engine = lock_engine(&shared);
            let mut shared_one = ids.iter().map(|id| engine.priority(id));
            let first = shared_one.next();
            let same = first.filter(|first| shared_one.all(|p| p == *first));
            w.set_menu_priority(same.map_or("", Priority::label).into());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_pause_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            run_selection_pause_resume(&w, &shared, true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_resume_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            run_selection_pause_resume(&w, &shared, false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_request_remove_selection(move |delete_files| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            request_remove(&w, &shared, selected_ids(&w), delete_files);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_force_recheck_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            run_selection_recheck(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_clear_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            *lock_selected(&shared) = Selection::default();
            clear_details(&w);
            recompute_jobs(&w, &shared);
            refresh_selection_tag_menu(&w, &shared);
        });
    }
}

/// Tags of torrents.
fn wire_tags(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_tag_selection(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let ids = selected_ids(&w);
            if ids.is_empty() {
                return;
            }
            let assign = {
                let tags = lock_tags(&shared);
                !ids.iter().all(|id| tags.is_assigned(id, tag.as_ref()))
            };
            let outcome = {
                let store = lock_store(&shared);
                let outcome = commands::set_jobs_tag(&store, &ids, tag.as_ref(), assign);
                if let Ok(tags) = store.load_tags() {
                    *lock_tags(&shared) = tags;
                }
                outcome
            };
            for e in &outcome.errors {
                log::error!("tag update failed: [{}] {}", e.code, e.message);
            }
            let summary = commands::bulk_summary(
                if assign { "Tagged" } else { "Untagged" },
                outcome.changed,
                &outcome.errors,
            );
            w.set_status(summary.into());
            refresh_selection_tag_menu(&w, &shared);
            refresh_shows(&w, &lock_store(&shared));
            set_search_tag_options(&w, &lock_store(&shared));
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_create_tag_selection(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let ids = selected_ids(&w);
            if ids.is_empty() {
                return;
            }
            let result = {
                let store = lock_store(&shared);
                let result = commands::create_jobs_tag(&store, &ids, tag.as_ref());
                if result.is_ok() {
                    if let Ok(tags) = store.load_tags() {
                        *lock_tags(&shared) = tags;
                    }
                }
                result
            };
            match result {
                Ok((name, count)) => {
                    w.set_tag_input("".into());
                    w.set_status(
                        format!(
                            "Tagged {count} torrent{} with {name}",
                            if count == 1 { "" } else { "s" }
                        )
                        .into(),
                    );
                    refresh_selection_tag_menu(&w, &shared);
                    refresh_shows(&w, &lock_store(&shared));
                    set_search_tag_options(&w, &lock_store(&shared));
                    recompute_jobs(&w, &shared);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_tag(move |id, tag| {
            let Some(w) = weak.upgrade() else { return };
            let result = {
                let store = lock_store(&shared);
                let result = commands::toggle_job_tag(&store, id.as_ref(), tag.as_ref());
                if result.is_ok() {
                    if let Ok(tags) = store.load_tags() {
                        *lock_tags(&shared) = tags;
                    }
                }
                result
            };
            match result {
                Ok(_) => {
                    w.set_status("".into());
                    refresh_tag_menu(&w, &shared, id.as_ref());
                    refresh_shows(&w, &lock_store(&shared));
                    set_search_tag_options(&w, &lock_store(&shared));
                    recompute_jobs(&w, &shared);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_create_tag(move |id, tag| {
            let Some(w) = weak.upgrade() else { return };
            let result = {
                let store = lock_store(&shared);
                let result = commands::create_job_tag(&store, id.as_ref(), tag.as_ref());
                if result.is_ok() {
                    if let Ok(tags) = store.load_tags() {
                        *lock_tags(&shared) = tags;
                    }
                }
                result
            };
            match result {
                Ok(_) => {
                    w.set_tag_input("".into());
                    w.set_status("".into());
                    refresh_tag_menu(&w, &shared, id.as_ref());
                    refresh_shows(&w, &lock_store(&shared));
                    set_search_tag_options(&w, &lock_store(&shared));
                    recompute_jobs(&w, &shared);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }
}

/// Filters, sorting and columns of the torrent list.
fn wire_list_view(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_changed(move |text| {
            let Some(w) = weak.upgrade() else { return };
            {
                let mut view = lock_view(&shared);
                view.filter = text.to_string();
            }
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_filter_changed(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let key = StatusFilter::from_key(key.as_ref()).as_key().to_owned();
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.status_filter = key;
                view.prefs.active_filter.clear();
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_status_menu(move |key| {
            let Some(w) = weak.upgrade() else { return };
            prepare_status_menu(&w, &shared, key.as_ref());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_bulk_start(move |key| {
            let Some(w) = weak.upgrade() else { return };
            run_status_bulk(&w, &shared, key.as_ref(), true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_bulk_stop(move |key| {
            let Some(w) = weak.upgrade() else { return };
            run_status_bulk(&w, &shared, key.as_ref(), false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_bulk_remove_request(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let ids = status_visible_ids(&shared, key.as_ref());
            request_remove(&w, &shared, ids, false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sort_field_selected(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let field = SortField::from_key(key.as_ref());
            let prefs = {
                let mut view = lock_view(&shared);
                if view.prefs.sort_by == field.as_key() {
                    view.prefs.sort_desc = !view.prefs.sort_desc;
                } else {
                    view.prefs.sort_by = field.as_key().to_owned();
                    view.prefs.sort_desc = field.default_desc();
                }
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sort_direction_toggled(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.sort_desc = !view.prefs.sort_desc;
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_compact_view(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.compact_view = !view.prefs.compact_view;
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_column_toggled(move |key, visible| {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                if !commands::set_column_visible(&mut view.prefs, key.as_ref(), visible) {
                    return;
                }
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_column_dropped(move |source, x, name_width| {
            let Some(w) = weak.upgrade() else { return };
            let columns = w.get_torrent_columns();
            let Some(target) = columns
                .iter()
                .find(|column| {
                    let start =
                        column.fixed_offset + if column.after_name { name_width } else { 0.0 };
                    let width = if column.key == "name" {
                        name_width
                    } else {
                        column.fixed_width
                    };
                    x < start + width + 3.0
                })
                .or_else(|| columns.iter().last())
            else {
                return;
            };
            let prefs = {
                let mut view = lock_view(&shared);
                if !commands::move_column(&mut view.prefs, source.as_ref(), target.key.as_ref()) {
                    return;
                }
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_resize_columns(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let jobs = lock_engine(&shared).jobs();
                let mut view = lock_view(&shared);
                view.prefs.col_widths = commands::autofit_column_widths(&jobs);
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_reset_columns(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                commands::reset_columns(&mut view.prefs);
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_tag_filter_changed(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.tag = tag.to_string();
                view.prefs.active_filter.clear();
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }
}

/// Go on with what waited behind the tracker question.
fn next_add_later(shared: &Arc<Shared>) {
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || open_next_add(&shared));
}
