//! The RSS Downloader window: rules, episodes and quality presets.

use crate::*;

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    wire_rules(window, shared);
    wire_episodes(window, shared);
    wire_presets(window, shared);
    wire_preset_repair(window, shared);
}

/// The rule list and its editor.
fn wire_rules(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_downloader(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = commands::migrate_feed_rules(&store) {
                report_cmd_error_prefixed(&w, "rule migration failed", &e);
                return;
            }
            let _ = following::clean_series_titles(&store);
            if let Err(e) = refresh_dl_rules(&w, &store) {
                report_error(&w, "rules unreadable", e);
                return;
            }
            // Keep the previous selection when it still exists.
            if w.get_dl_selected_id().is_empty() || w.get_dl_selected_id() == DL_NEW_RULE_ID {
                w.set_dl_selected_id("".into());
                if let Ok(rules) = commands::list_rules(&store) {
                    if let Some(first) = rules.first() {
                        w.set_dl_selected_id(first.id.clone().into());
                    }
                }
            }
            let selected = w.get_dl_selected_id().to_string();
            if !selected.is_empty() {
                if let Err(e) = load_dl_editor(&w, &store, &selected) {
                    report_error(&w, "rules unreadable", e);
                    return;
                }
                if let Some(sid) = selected.strip_prefix(DL_SERIES_PREFIX) {
                    spawn_missing_count(weak.clone(), shared.clone(), sid.to_owned());
                }
            }
            w.set_dl_error("".into());
            w.set_dl_open(true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_downloader(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_dl_open(false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_add_rule(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = load_new_dl_editor(&w, &store) {
                w.set_status(format!("rule draft failed: {e}").into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_select_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = load_dl_editor(&w, &store, id.as_ref()) {
                report_error(&w, "rules unreadable", e);
            } else if let Some(sid) = id.as_str().strip_prefix(DL_SERIES_PREFIX) {
                spawn_missing_count(weak.clone(), shared.clone(), sid.to_owned());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_toggle_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let enabled = !w
                .get_dl_rules()
                .iter()
                .find(|r| r.id == id)
                .is_some_and(|r| r.enabled);
            let toggled = match id.strip_prefix(DL_SERIES_PREFIX) {
                Some(series_id) => following::set_monitored(&store, series_id, enabled),
                None => commands::toggle_rule(&store, id.as_ref(), enabled),
            };
            match toggled {
                Ok(()) => {
                    if let Err(e) = refresh_dl_rules(&w, &store) {
                        report_error(&w, "rules unreadable", e);
                    }
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_delete_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if id.is_empty() || id == DL_NEW_RULE_ID {
                return;
            }
            let store = lock_store(&shared);
            let removed = match id.strip_prefix(DL_SERIES_PREFIX) {
                // Deleting a followed show removes it from the app's list;
                // what it already downloaded stays on disk.
                Some(series_id) => commands::remove_series(&store, series_id),
                None => commands::remove_rule(&store, id.as_ref()),
            };
            match removed {
                Ok(_) => {
                    w.set_dl_selected_id("".into());
                    if let Err(e) = refresh_dl_rules(&w, &store) {
                        report_error(&w, "rules unreadable", e);
                        return;
                    }
                    if let Ok(rules) = commands::list_rules(&store) {
                        if let Some(first) = rules.first() {
                            let first_id = first.id.clone();
                            w.set_dl_selected_id(first_id.clone().into());
                            if let Err(e) = load_dl_editor(&w, &store, &first_id) {
                                report_error(&w, "rules unreadable", e);
                            }
                        }
                    }
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_duplicate_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if id.is_empty() || id == DL_NEW_RULE_ID {
                return;
            }
            if id.starts_with(DL_SERIES_PREFIX) {
                w.set_status("A followed show cannot be duplicated.".into());
                return;
            }
            let store = lock_store(&shared);
            match commands::duplicate_rule(&store, id.as_ref()) {
                Ok(new_id) => {
                    w.set_dl_selected_id(new_id.clone().into());
                    if let Err(e) = refresh_dl_rules(&w, &store)
                        .and_then(|()| load_dl_editor(&w, &store, &new_id))
                    {
                        report_error(&w, "rules unreadable", e);
                    }
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_save_rule(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let saved = if w.get_dl_selected_id().starts_with(DL_SERIES_PREFIX) {
                save_series_editor(&w, &store)
            } else {
                save_dl_editor(&w, &store)
            };
            match saved {
                Ok(id) => {
                    w.set_dl_selected_id(id.clone().into());
                    w.set_dl_error("".into());
                    if let Err(e) =
                        refresh_dl_rules(&w, &store).and_then(|()| load_dl_editor(&w, &store, &id))
                    {
                        report_error(&w, "rules unreadable", e);
                    }
                }
                Err(e) => {
                    w.set_dl_error(e.message.clone().into());
                    report_cmd_error(&w, "command failed", &e);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_field_changed(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = refresh_dl_preview(&w, &store) {
                report_error(&w, "preview failed", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_toggle_facet(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let rows: Vec<FacetRow> = w
                .get_dl_facets()
                .iter()
                .map(|mut r| {
                    if r.index == index {
                        r.checked = !r.checked;
                    }
                    r
                })
                .collect();
            set_dl_facet_rows(&w, rows);
            let store = lock_store(&shared);
            apply_simple_facets(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_toggle_dl_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let rows: Vec<DlFeedRow> = w
                .get_dl_feeds()
                .iter()
                .map(|mut r| {
                    if r.id == id {
                        r.checked = !r.checked;
                    }
                    r
                })
                .collect();
            w.set_dl_feeds(ModelRc::new(Rc::new(VecModel::from(rows))));
            let store = lock_store(&shared);
            // New feed scope means new facet options (ticks preserved).
            if let Err(e) =
                rebuild_dl_facets(&w, &store).and_then(|()| refresh_dl_preview(&w, &store))
            {
                report_error(&w, "rules unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_suggest_pick(move |text| {
            let Some(w) = weak.upgrade() else { return };
            w.set_dl_show(text);
            let store = lock_store(&shared);
            if let Err(e) = refresh_dl_preview(&w, &store) {
                report_error(&w, "preview failed", e);
            }
        });
    }
}

/// The Episodes dialog of a followed show.
fn wire_episodes(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_episode_history(move |prefixed_id| {
            let series_id = prefixed_id
                .strip_prefix(DL_SERIES_PREFIX)
                .unwrap_or(prefixed_id.as_str())
                .to_owned();
            spawn_episode_dialog(weak.clone(), shared.clone(), series_id, true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_episode_history_show_in_folder(move |path, reveal| {
            let Some(w) = weak.upgrade() else { return };
            let path = PathBuf::from(path.as_str());
            if path.exists() {
                let reveal_file = reveal && path.is_file();
                if let Err(e) = platform::open(&path, reveal_file) {
                    report_error(&w, "cannot open folder", e);
                }
            } else {
                w.set_status("The file is no longer there".into());
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_episode_dialog_closed(move || {
            let _ = lock_dialog_guard(&shared).closed();
        });
    }

    {
        // Missing-list actions do their disk work on a worker thread with
        // the buttons disabled meanwhile (episode-action-busy), then
        // refresh the dialog without reopening a closed one.
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_download(move |episode_key, feed_id, entry_key| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let episode_key = episode_key.to_string();
            let feed_id = feed_id.to_string();
            let entry_key = entry_key.to_string();
            std::thread::spawn(move || {
                let result = {
                    // One lock scope (engine, then store): the job
                    // snapshot and the shows are read consistently.
                    let engine = lock_engine(&shared);
                    let jobs = jobs_snapshot(&engine);
                    let store = lock_store(&shared);
                    pixeltorrent::missing::queue_explicit_download(
                        &store,
                        &series_id,
                        &feed_id,
                        &entry_key,
                        &episode_key,
                        &jobs,
                    )
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(true) => {
                            say(
                                &w,
                                &shared,
                                "Queued — the next poll will download it.".to_owned(),
                            );
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Ok(false) => say(&w, &shared, "Already queued.".to_owned()),
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_toggle_skip(move |episode_key, skipped| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let episode_key = episode_key.to_string();
            std::thread::spawn(move || {
                let result = {
                    let engine = lock_engine(&shared);
                    let jobs = jobs_snapshot(&engine);
                    let store = lock_store(&shared);
                    pixeltorrent::missing::set_episode_skipped(
                        &store,
                        &series_id,
                        &episode_key,
                        skipped,
                        &jobs,
                    )
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(()) => {
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_retry(move |episode_key| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let episode_key = episode_key.to_string();
            std::thread::spawn(move || {
                let result = {
                    let store = lock_store(&shared);
                    pixeltorrent::missing::retry_explicit_request(&store, &series_id, &episode_key)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(true) => {
                            say(
                                &w,
                                &shared,
                                "Queued — the next poll will download it.".to_owned(),
                            );
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Ok(false) => say(&w, &shared, "Nothing to retry.".to_owned()),
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_resume_job(move |job_id| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let job_id = job_id.to_string();
            std::thread::spawn(move || {
                let result = {
                    let mut engine = lock_engine(&shared);
                    commands::resume_job(&mut engine, &job_id)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(()) => {
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }
}

/// The quality preset manager, and presets in the show editor.
fn wire_presets(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_open_manager(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_qp_close_ask(false);
            let store = lock_store(&shared);
            match refresh_quality_presets(&w, &store) {
                Ok(()) => {
                    let current = w.get_dl_preset_id().to_string();
                    let first = store
                        .load_quality_presets()
                        .unwrap_or_default()
                        .into_iter()
                        .next()
                        .map(|p| p.id);
                    if !current.is_empty() {
                        if let Err(e) = qp_select_preset(&w, &store, &current) {
                            qp_report(&w, &e);
                        }
                    } else if let Some(id) = first {
                        if let Err(e) = qp_select_preset(&w, &store, &id) {
                            qp_report(&w, &e);
                        }
                    } else {
                        qp_new_form(&w);
                    }
                    w.set_qp_note("".into());
                }
                Err(e) => qp_report(&w, &e),
            }
            w.set_qp_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_close(move || {
            let Some(w) = weak.upgrade() else { return };
            let dirty = {
                let store = lock_store(&shared);
                qp_dirty(&w, &store)
            };
            if dirty {
                w.set_qp_close_ask(true);
                return;
            }
            w.set_qp_close_ask(false);
            w.set_qp_open(false);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_discard_close(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_qp_close_ask(false);
            w.set_qp_open(false);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_keep_open(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_qp_close_ask(false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_save_as(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match qp_profile_from_dl_editor(&w, &store) {
                Ok(profile) => {
                    qp_new_form(&w);
                    qp_set_fields(&w, &profile);
                    w.set_qp_note(
                        "These are the current show's quality values (including unsaved editor changes). Name the preset, choose Create preset, then tick shows below to assign it."
                            .into(),
                    );
                }
                Err(e) => qp_report(&w, &e),
            }
            w.set_qp_open(true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_new(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            qp_new_form(&w);
            w.set_qp_note("".into());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_select(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            if let Err(e) = qp_select_preset(&w, &store, &id) {
                qp_report(&w, &e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_create(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            let profile = match qp_profile_from_window(&w) {
                Ok(p) => p,
                Err(e) => return qp_report(&w, &e),
            };
            match commands::create_quality_preset(&store, w.get_qp_name().as_str(), &profile) {
                Ok(preset) => {
                    if let Err(e) = qp_select_preset(&w, &store, &preset.id) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_note(
                        format!(
                            "Preset \"{}\" created. Tick shows below to assign it to them.",
                            preset.name
                        )
                        .into(),
                    );
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_save(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            let id = w.get_qp_selected_id().to_string();
            if w.get_qp_custom() || id.is_empty() {
                return qp_report(&w, "Choose a preset first, or create a new one.");
            }
            let profile = match qp_profile_from_window(&w) {
                Ok(p) => p,
                Err(e) => return qp_report(&w, &e),
            };
            let presets = match commands::list_quality_presets(&store) {
                Ok(p) => p,
                Err(e) => return qp_report(&w, &e.message),
            };
            let Some(stored) = presets.iter().find(|p| p.id == id) else {
                let _ = refresh_quality_presets(&w, &store);
                return qp_report(&w, "That preset no longer exists.");
            };
            // Value edits name every affected show and wait for confirmation;
            // a rename alone applies straight away.
            if profile != stored.profile {
                match commands::preview_quality_preset_change(
                    &store,
                    &id,
                    w.get_qp_name().as_str(),
                    &profile,
                ) {
                    Ok(pending) if !pending.affected_ids.is_empty() => {
                        w.set_qp_confirm_text(pending.confirm_text().into());
                        w.set_qp_confirm_delete(false);
                        *lock_qp_pending(&shared) = Some(pending);
                        w.set_qp_error("".into());
                        return;
                    }
                    Ok(_) => {}
                    Err(e) => return qp_report(&w, &e.message),
                }
            }
            match commands::update_quality_preset(&store, &id, w.get_qp_name().as_str(), &profile) {
                Ok(preset) => {
                    w.set_qp_note(format!("Preset \"{}\" saved.", preset.name).into());
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_delete(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            let id = w.get_qp_selected_id().to_string();
            if w.get_qp_custom() || id.is_empty() {
                return qp_report(&w, "Choose a preset first.");
            }
            match commands::preview_quality_preset_delete(&store, &id) {
                Ok(pending) => {
                    w.set_qp_confirm_text(pending.confirm_text().into());
                    w.set_qp_confirm_delete(true);
                    *lock_qp_pending(&shared) = Some(pending);
                    w.set_qp_error("".into());
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let pending = lock_qp_pending(&shared).clone();
            let Some(pending) = pending else {
                w.set_qp_confirm_text("".into());
                return;
            };
            match commands::confirm_quality_preset_change(&store, &pending) {
                Ok(pixeltorrent::quality_presets::ConfirmResult::Applied(titles)) => {
                    *lock_qp_pending(&shared) = None;
                    w.set_qp_confirm_text("".into());
                    w.set_qp_confirm_ids("".into());
                    w.set_qp_confirm_delete(false);
                    if pending.is_delete() {
                        let note = if titles.is_empty() {
                            "Preset deleted.".to_owned()
                        } else {
                            format!(
                                "Preset deleted. These shows keep their current quality values: {}.",
                                titles.join(", ")
                            )
                        };
                        qp_new_form(&w);
                        w.set_qp_note(note.into());
                    } else {
                        w.set_qp_note(format!("Preset \"{}\" saved.", pending.name).into());
                    }
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Ok(pixeltorrent::quality_presets::ConfirmResult::Changed {
                    kind,
                    pending: None,
                }) => {
                    let _ = kind;
                    *lock_qp_pending(&shared) = None;
                    w.set_qp_confirm_text("".into());
                    w.set_qp_confirm_ids("".into());
                    w.set_qp_confirm_delete(false);
                    w.set_qp_note(
                        "That preset was deleted meanwhile. Nothing was changed.".into(),
                    );
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Ok(pixeltorrent::quality_presets::ConfirmResult::Changed {
                    kind,
                    pending: Some(new_pending),
                }) => {
                    let text = pixeltorrent::quality_presets::changed_confirm_text(
                        &kind,
                        &new_pending,
                    );
                    w.set_qp_confirm_delete(new_pending.is_delete());
                    w.set_qp_confirm_text(text.into());
                    *lock_qp_pending(&shared) = Some(*new_pending);
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_cancel_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            *lock_qp_pending(&shared) = None;
            w.set_qp_confirm_text("".into());
            w.set_qp_confirm_ids("".into());
            w.set_qp_confirm_delete(false);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_stage_show(move |series_id, on| {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            if !w.get_qp_damaged_text().is_empty() {
                return;
            }
            if w.get_qp_custom() || w.get_qp_selected_id().is_empty() {
                return;
            }
            qp_stage_show(&w, &series_id, on);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_apply_shows(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let preset_id = w.get_qp_selected_id().to_string();
            if w.get_qp_custom() || preset_id.is_empty() {
                return;
            }
            let desired: Vec<(String, bool)> = w
                .get_qp_shows()
                .iter()
                .filter(|r| r.pending != r.linked)
                .map(|r| (r.id.to_string(), r.pending))
                .collect();
            if desired.is_empty() {
                return;
            }
            let store = lock_store(&shared);
            let count = desired.len();
            match commands::apply_quality_preset_shows(&store, &preset_id, &desired) {
                Ok(_) => {
                    w.set_qp_note(format!("Shows updated ({count} change(s) applied).").into());
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Err(e) => {
                    let _ = refresh_quality_presets(&w, &store);
                    qp_report(&w, &e.message);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_cancel_staged(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = refresh_quality_presets(&w, &store) {
                qp_report(&w, &e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_assign_preset(move |preset_id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let selected = w.get_dl_selected_id().to_string();
            let series_id = selected
                .strip_prefix(DL_SERIES_PREFIX)
                .unwrap_or_default()
                .to_owned();
            if series_id.is_empty() {
                return;
            }
            // Assigning copies the preset's values into the editor, so ask
            // first when the editor holds unsaved quality edits; unlinking
            // (Custom) never discards them and needs no ask.
            if !preset_id.is_empty() {
                let stored = store
                    .load_series()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|s| s.id == series_id);
                if let Some(s) = stored {
                    if dl_quality_edited(&w, &s.profile) {
                        w.set_dl_preset_pending(preset_id.to_string().into());
                        w.set_dl_preset_ask(true);
                        return;
                    }
                }
            }
            if let Err(e) = dl_do_assign(&w, &store, &series_id, &preset_id) {
                w.set_dl_error(e.into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_assign_preset_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let selected = w.get_dl_selected_id().to_string();
            let series_id = selected
                .strip_prefix(DL_SERIES_PREFIX)
                .unwrap_or_default()
                .to_owned();
            let preset_id = w.get_dl_preset_pending().to_string();
            w.set_dl_preset_pending("".into());
            w.set_dl_preset_ask(false);
            if series_id.is_empty() || preset_id.is_empty() {
                return;
            }
            if let Err(e) = dl_do_assign(&w, &store, &series_id, &preset_id) {
                w.set_dl_error(e.into());
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_dl_assign_preset_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_dl_preset_pending("".into());
            w.set_dl_preset_ask(false);
        });
    }
}

/// Repairing shows whose preset is gone.
fn wire_preset_repair(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_repair_ask(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match commands::preview_repair(&store) {
                Ok(pending) => {
                    w.set_qp_repair_text(pending.confirm_text().into());
                    *lock_qp_repair_pending(&shared) = Some(pending);
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_repair_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let pending = lock_qp_repair_pending(&shared).clone();
            let Some(pending) = pending else {
                w.set_qp_repair_text("".into());
                return;
            };
            match commands::confirm_repair(&store, &pending) {
                Ok(pixeltorrent::quality_presets::RepairConfirmResult::Applied(outcome)) => {
                    *lock_qp_repair_pending(&shared) = None;
                    w.set_qp_repair_text("".into());
                    let mut note = if outcome.unlinked_titles.is_empty() {
                        "Presets repaired. No shows were unlinked.".to_owned()
                    } else {
                        format!(
                            "Presets repaired. These shows became Custom and kept their values: {}.",
                            outcome.unlinked_titles.join(", ")
                        )
                    };
                    if let Some(p) = &outcome.preserved {
                        note.push_str(&format!(
                            " A copy of the damaged file is at {}.",
                            p.display()
                        ));
                    }
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_note(note.into());
                    if let Some(first) = outcome.presets.first() {
                        if let Err(e) = qp_select_preset(&w, &store, &first.id) {
                            qp_report(&w, &e);
                        }
                    } else {
                        qp_new_form(&w);
                    }
                }
                Ok(pixeltorrent::quality_presets::RepairConfirmResult::NotNeeded(_)) => {
                    *lock_qp_repair_pending(&shared) = None;
                    w.set_qp_repair_text("".into());
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_note(
                        "No repair is needed any more — the preset file is healthy again."
                            .into(),
                    );
                }
                Ok(pixeltorrent::quality_presets::RepairConfirmResult::Changed(new_pending)) => {
                    let text = format!(
                        "The preset file changed while you were deciding. {}",
                        new_pending.confirm_text()
                    );
                    *lock_qp_repair_pending(&shared) = Some(*new_pending);
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_repair_text(text.into());
                }
                Err(e) => {
                    let _ = refresh_quality_presets(&w, &store);
                    qp_report(&w, &e.message);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_repair_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            *lock_qp_repair_pending(&shared) = None;
            w.set_qp_repair_text("".into());
        });
    }
}
