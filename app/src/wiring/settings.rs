//! The Settings screen, the app lock and the speed modes.

use crate::*;

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    wire_settings(window, shared);
    wire_app_lock(window, shared);
    wire_speed(window, shared);
    wire_quiet(window, shared);
    wire_qb_import(window, shared);
    wire_settings_search(window);
}

/// Saving settings and the theme.
fn wire_settings(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let stored = store.load_settings().unwrap_or_default();
            let input = commands::SettingsInput {
                poll_secs: w.get_poll_secs().to_string(),
                save_path: w.get_save_path().to_string(),
                down_cap: w.get_down_cap().to_string(),
                up_cap: w.get_up_cap().to_string(),
                alt_down_cap: w.get_alt_down_cap().to_string(),
                alt_up_cap: w.get_alt_up_cap().to_string(),
                speed_reduced: w.get_speed_reduced(),
                per_torrent_cap: w.get_per_torrent_cap().to_string(),
                total_cap: w.get_total_cap().to_string(),
                max_active: w.get_max_active().to_string(),
                share_ratio: w.get_share_ratio().to_string(),
                seed_time_mins: w.get_seed_time().to_string(),
                seed_remove: w.get_seed_remove(),
                listen_enabled: w.get_listen_enabled(),
                listen_port: w.get_listen_port().to_string(),
                upnp: w.get_upnp_enabled(),
                ipv4_only: w.get_ipv4_only(),
                utp_enabled: w.get_utp_enabled(),
                dht_enabled: w.get_dht_enabled(),
                lsd_enabled: w.get_lsd_enabled(),
                disable_trackers: w.get_disable_trackers(),
                tracker_interval_secs: w.get_tracker_interval().to_string(),
                blocklist_url: w.get_blocklist_url().to_string(),
                natpmp_enabled: w.get_natpmp_enabled(),
                proxy_url: w.get_proxy_url().to_string(),
                proxy_all: w.get_proxy_all(),
                vpn_only: w.get_vpn_only(),
                vpn_adapter: usize::try_from(w.get_vpn_adapter_index())
                    .ok()
                    .and_then(|i| w.get_vpn_adapter_values().row_data(i))
                    .map_or(stored.vpn_adapter, |name| name.to_string()),
                vpn_pause_feeds: w.get_vpn_pause_feeds(),
                blocklist_enabled: w.get_blocklist_enabled(),
                blocklist_path: w.get_blocklist_path().to_string(),
                geoip_enabled: w.get_geoip_enabled(),
                geoip_db_path: w.get_geoip_db_path().to_string(),
                start_paused: w.get_start_paused(),
                tracker_url: w.get_tracker_url().to_string(),
                content_layout: w.get_content_layout_default().to_string(),
            };
            match commands::apply_settings(&mut engine, &store, &input) {
                Ok(saved) => {
                    push_settings_to_ui(&w, &saved);
                    let (only, adapter, feeds) = &shared.vpn_applied;
                    w.set_vpn_restart_needed(
                        saved.vpn_only != *only
                            || saved.vpn_only
                                && (saved.vpn_adapter != *adapter
                                    || saved.vpn_pause_feeds != *feeds),
                    );
                    lock_view(&shared).prefs = saved.ui;
                    w.set_status("Settings saved".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_theme(move |dark| {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.dark_theme = dark;
                view.prefs.follow_system_theme = false;
                view.prefs.clone()
            };
            wiring::system::apply_appearance(&w, &shared);
            persist_prefs(&shared, &w, &prefs);
        });
    }
}

/// The PIN lock.
fn wire_app_lock(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_unlock_app(move |pin| {
            let Some(w) = weak.upgrade() else { return };
            if !shared.is_locked() || shared.unlock_busy.swap(true, Ordering::SeqCst) {
                return;
            }
            let pin = pin.to_string();
            let store = lock_store(&shared).clone();
            w.set_unlock_busy(true);
            w.set_lock_message("Unlocking…".into());
            let weak = w.as_weak();
            let shared = shared.clone();
            std::thread::spawn(move || {
                let result = commands::lock_verify(&store, &pin);
                match result {
                    commands::UnlockResult::WrongPin => {
                        let failures = shared.lock_failures.fetch_add(1, Ordering::SeqCst) + 1;
                        let delay = applock::unlock_delay(failures);
                        let msg = applock::wrong_try_text(delay);
                        let weak_msg = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_msg.upgrade() {
                                w.set_unlock_pin("".into());
                                w.set_lock_message(msg.into());
                            }
                        });
                        if !delay.is_zero() {
                            std::thread::sleep(delay);
                        }
                        let _ = slint::invoke_from_event_loop(move || {
                            shared.unlock_busy.store(false, Ordering::SeqCst);
                            if let Some(w) = weak.upgrade() {
                                w.set_unlock_busy(false);
                                w.set_lock_message(applock::wrong_try_text(Duration::ZERO).into());
                            }
                        });
                    }
                    commands::UnlockResult::Unlocked | commands::UnlockResult::NotEnabled => {
                        let _ = slint::invoke_from_event_loop(move || {
                            shared.unlock_busy.store(false, Ordering::SeqCst);
                            let Some(w) = weak.upgrade() else { return };
                            unlock_window(&w, &shared);
                        });
                    }
                    commands::UnlockResult::Damaged => {
                        let _ = slint::invoke_from_event_loop(move || {
                            shared.unlock_busy.store(false, Ordering::SeqCst);
                            if let Some(w) = weak.upgrade() {
                                w.set_unlock_busy(false);
                                w.set_unlock_pin("".into());
                                w.set_lock_message(applock::DAMAGED_MESSAGE.into());
                            }
                        });
                    }
                }
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_enable(move |pin, confirm| {
            let Some(w) = weak.upgrade() else { return };
            change_lock(&w, &shared, true, "App lock is on.", move |store| {
                commands::lock_enable(store, &pin, &confirm)
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_change(move |current, new, confirm| {
            let Some(w) = weak.upgrade() else { return };
            change_lock(&w, &shared, true, "PIN changed.", move |store| {
                commands::lock_change(store, &current, &new, &confirm)
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_disable(move |current| {
            let Some(w) = weak.upgrade() else { return };
            change_lock(&w, &shared, false, "App lock is off.", move |store| {
                commands::lock_disable(store, &current)
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_now(move || {
            let Some(w) = weak.upgrade() else { return };
            lock_window(&w, &shared);
        });
    }
}

/// Make a saved change of the speed mode live and show it. False when it
/// failed.
fn show_speed_mode(w: &Main, shared: &Arc<Shared>, saved: Result<Settings, CmdError>) -> bool {
    match saved {
        Ok(settings) => {
            apply_speed_limits(shared, &settings);
            push_caps_to_ui(w, &settings);
            refresh_main(shared);
            true
        }
        Err(e) => {
            report_cmd_error(w, "speed mode not changed", &e);
            false
        }
    }
}

/// Use the Reduced limits, as they read in the speed menu, until `end`.
fn reduce_until(w: &Main, shared: &Arc<Shared>, end: Result<u64, CmdError>) -> bool {
    let saved = end.and_then(|end| {
        let (down, up) = (w.get_preset_alt_down(), w.get_preset_alt_up());
        commands::reduce_for_a_while(&lock_store(shared), end, &down, &up)
    });
    if let Ok(settings) = &saved {
        w.set_alt_down_cap(settings.alt_down_cap_kbps.to_string().into());
        w.set_alt_up_cap(settings.alt_up_cap_kbps.to_string().into());
    }
    show_speed_mode(w, shared, saved)
}

/// Normal and reduced speed.
fn wire_speed(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_speed_mode(move || {
            let Some(w) = weak.upgrade() else { return };
            let saved = commands::toggle_speed_mode(lock_store(&shared));
            show_speed_mode(&w, &shared, saved);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_speed_mode(move |reduced| {
            let Some(w) = weak.upgrade() else { return };
            let saved = commands::set_speed_mode(&lock_store(&shared), reduced);
            show_speed_mode(&w, &shared, saved);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_reduce_for(move |minutes| {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let end = rss::now_unix() + minutes.max(1) as u64 * 60;
            reduce_until(&w, &shared, Ok(end))
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_reduce_until(move |time| {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let end = commands::next_time_of_day(&time, rss::now_unix());
            reduce_until(&w, &shared, end)
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_speed_menu(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match store.load_settings() {
                Ok(s) => {
                    w.set_preset_down(s.down_cap_kbps.to_string().into());
                    w.set_preset_up(s.up_cap_kbps.to_string().into());
                    w.set_preset_alt_down(s.alt_down_cap_kbps.to_string().into());
                    w.set_preset_alt_up(s.alt_up_cap_kbps.to_string().into());
                }
                Err(e) => report_error(&w, "cannot load settings", e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_speed_preset(move || -> bool {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let saved = {
                let store = lock_store(&shared);
                commands::save_speed_presets(
                    &store,
                    &w.get_preset_down(),
                    &w.get_preset_up(),
                    &w.get_preset_alt_down(),
                    &w.get_preset_alt_up(),
                )
            };
            match saved {
                Ok(settings) => {
                    apply_speed_limits(&shared, &settings);
                    let engine = lock_engine(&shared);
                    w.set_down_cap(settings.down_cap_kbps.to_string().into());
                    w.set_up_cap(settings.up_cap_kbps.to_string().into());
                    w.set_alt_down_cap(settings.alt_down_cap_kbps.to_string().into());
                    w.set_alt_up_cap(settings.alt_up_cap_kbps.to_string().into());
                    push_caps_to_ui(&w, &settings);
                    let store = lock_store(&shared);
                    refresh(&w, &shared, &engine, &store);
                    true
                }
                Err(e) => {
                    w.set_status(e.message.into());
                    false
                }
            }
        });
    }
}

/// Callbacks for the Background settings section, backup/restore, update
/// check and the per-torrent limits.
fn wire_quiet(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_quiet(move || {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let input = commands::QuietInput {
                notify_complete: w.get_q_notify_complete(),
                notify_errors: w.get_q_notify_errors(),
                offer_copied_magnets: w.get_q_copied_magnets(),
                minimize_to_tray: w.get_q_to_tray(),
                start_with_windows: w.get_q_autostart(),
                disk_guard: w.get_q_disk_guard(),
                disk_min_mb: w.get_q_disk_min_mb().to_string(),
                keep_awake: w.get_q_keep_awake(),
                stall_minutes: w.get_q_stall_minutes().to_string(),
                smart_queue: w.get_q_smart_queue(),
                warn_suspicious: w.get_q_warn_suspicious(),
                update_check: w.get_q_update_check(),
                blocklist_auto_update: w.get_q_blocklist_auto(),
                blocklist_update_days: w.get_q_blocklist_days().to_string(),
            };
            let result = {
                let store = lock_store(&shared);
                commands::apply_quiet(&store, &input)
            };
            match result {
                Ok(saved) => {
                    shared
                        .to_tray
                        .store(saved.quiet.minimize_to_tray, Ordering::Relaxed);
                    shared
                        .copied_magnets
                        .store(saved.quiet.offer_copied_magnets, Ordering::Relaxed);
                    #[cfg(windows)]
                    sync_notice_identity(&data_dir(), &saved);
                    let mut message = "Saved.".to_owned();
                    match std::env::current_exe() {
                        Ok(exe) => {
                            if let Err(e) =
                                desktop::set_autostart(saved.quiet.start_with_windows, &exe)
                            {
                                message = format!("Saved, but login startup failed: {e}");
                            }
                        }
                        Err(e) => message = format!("Saved, but the program path is unknown: {e}"),
                    }
                    w.set_q_message(message.into());
                    true
                }
                Err(e) => {
                    // The Save button is far from this section, so use the status bar too.
                    report_cmd_error(&w, "command failed", &e);
                    w.set_q_message(e.message.into());
                    false
                }
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let weak = window.as_weak();
        window.on_set_default_handler(move || {
            let Some(w) = weak.upgrade() else { return };
            let message = match std::env::current_exe().and_then(|exe| desktop::register_handlers(&exe)) {
                #[cfg(windows)]
                Ok(()) => {
                    desktop::open_default_apps_settings();
                    "In Windows Default apps, choose PixelTorrent for magnet links and .torrent files.".to_owned()
                }
                #[cfg(unix)]
                Ok(()) => "Registered for magnet links and .torrent files.".to_owned(),
                Err(e) => format!("Could not register: {e}"),
            };
            w.set_q_message(message.into());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_use_recommended_blocklist(move || {
            let Some(w) = weak.upgrade() else { return };
            let result = {
                let store = lock_store(&shared);
                commands::use_recommended_blocklist(&store)
            };
            match result {
                Ok(saved) => {
                    w.set_blocklist_enabled(saved.blocklist_enabled);
                    w.set_blocklist_url(saved.blocklist_url.clone().into());
                    w.set_blocklist_path("".into());
                    w.set_q_blocklist_auto(saved.quiet.blocklist_auto_update);
                    w.set_q_blocklist_days(saved.quiet.blocklist_update_days.to_string().into());
                    w.set_q_message(
                        "Recommended blocklist turned on. It is downloaded when PixelTorrent next starts, then refreshed automatically."
                            .into(),
                    );
                }
                Err(e) => w.set_q_message(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_backup_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let now = rss::now_unix();
            let Some(path) = rfd::FileDialog::new()
                .add_filter("PixelTorrent backup", &["json"])
                .set_file_name(format!("PixelTorrent-backup-{}.json", date_short(now)))
                .save_file()
            else {
                return;
            };
            let made = {
                let store = lock_store(&shared);
                backup::create(&store, now).and_then(|b| backup::to_json(&b))
            };
            let message = match made {
                Ok(json) => match std::fs::write(&path, json) {
                    Ok(()) => format!("Backup saved to {}", path.display()),
                    Err(e) => format!("Could not write the backup: {e}"),
                },
                Err(e) => format!("Could not make the backup: {e}"),
            };
            w.set_q_message(message.into());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_restore_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(path) = rfd::FileDialog::new()
                .add_filter("PixelTorrent backup", &["json"])
                .pick_file()
            else {
                return;
            };
            let parsed = std::fs::read_to_string(&path)
                .map_err(|e| format!("Could not read the file: {e}"))
                .and_then(|text| backup::parse(&text).map_err(|e| e.to_string()));
            let backup_data = match parsed {
                Ok(b) => b,
                Err(e) => {
                    w.set_q_message(e.into());
                    return;
                }
            };
            let history_clause = {
                let store = lock_store(&shared);
                let presets_load = store.quality_presets_load();
                let mut text = backup::restore_history_notice(
                    &backup_data,
                    &store.episode_history_entry(),
                );
                text.push(' ');
                text.push_str(&backup::restore_presets_notice(
                    &backup_data,
                    &presets_load.entry,
                ));
                if let Some(warning) = &presets_load.warning {
                    text.push(' ');
                    text.push_str(warning);
                }
                text
            };
            let sure = rfd::MessageDialog::new()
                .set_title("Restore backup")
                .set_description(format!(
                    "Replace your current settings, feeds, rules and followed shows with the ones in this backup ({} feed(s), {} rule(s), {} followed show(s))? {} Torrents you are downloading are not affected.",
                    backup_data.feeds.len(),
                    backup_data.rules.len(),
                    backup_data.series.len(),
                    history_clause
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if sure != rfd::MessageDialogResult::Yes {
                return;
            }
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match backup::restore(&store, &backup_data) {
                Ok(summary) => {
                    // A restore replaces presets and shows wholesale: any
                    // pending confirm/repair and staged ticks are stale.
                    *lock_qp_pending(&shared) = None;
                    *lock_qp_repair_pending(&shared) = None;
                    w.set_qp_confirm_text("".into());
                    w.set_qp_confirm_ids("".into());
                    w.set_qp_confirm_delete(false);
                    w.set_qp_repair_text("".into());
                    w.set_dl_preset_pending("".into());
                    w.set_dl_preset_ask(false);
                    let _ = refresh_quality_presets(&w, &store);
                    lock_view(&shared).prefs = backup_data.settings.ui.clone();
                    *lock_tags(&shared) = backup_data.tags.clone();
                    wiring::system::apply_appearance(&w, &shared);
                    shared
                        .to_tray
                        .store(backup_data.settings.quiet.minimize_to_tray, Ordering::Relaxed);
                    shared.copied_magnets.store(
                        backup_data.settings.quiet.offer_copied_magnets,
                        Ordering::Relaxed,
                    );
                    #[cfg(windows)]
                    sync_notice_identity(&data_dir(), &backup_data.settings);
                    refresh(&w, &shared, &engine, &store);
                    drop(engine);
                    drop(store);
                    // Fetch the restored feeds now instead of waiting for the next poll.
                    let _ = lock_requests(&shared)
                        .as_ref()
                        .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(None)).is_ok());
                    w.set_q_message(summary.to_string().into());
                }
                Err(e) => w.set_q_message(format!("Restore failed: {e}").into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_open_licenses(move || {
            let Some(w) = weak.upgrade() else { return };
            match pixeltorrent::licenses::text() {
                Ok(text) => {
                    // Empty lines get a space so the list keeps them as blank rows.
                    let lines: Vec<slint::SharedString> = text
                        .lines()
                        .map(|l| {
                            if l.trim().is_empty() {
                                " ".into()
                            } else {
                                l.into()
                            }
                        })
                        .collect();
                    w.set_licenses_lines(ModelRc::new(VecModel::from(lines)));
                    w.set_licenses_open(true);
                }
                Err(e) => report_error(&w, "cannot show the licenses", e),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_update(move || {
            let Some(w) = weak.upgrade() else { return };
            let Ok(settings) = lock_store(&shared).load_settings() else {
                return;
            };
            let Some(release) = settings.quiet.pending_update(env!("CARGO_PKG_VERSION")) else {
                return;
            };
            if let Err(e) = platform::open_url(&release.url) {
                w.set_status(format!("Could not open {}: {e}", release.url).into());
            }
        });
    }
    {
        let shared = shared.clone();
        window.on_dismiss_update(move || {
            update_quiet_prefs(&shared, |q| q.update_dismissed = q.update_tag.clone());
            post_update_notice(&shared);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_check_updates(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_q_message("Checking…".into());
            let shared = shared.clone();
            std::thread::spawn(move || {
                // Asking by hand brings back a notice that was closed.
                update_quiet_prefs(&shared, |q| q.update_dismissed.clear());
                let version = env!("CARGO_PKG_VERSION");
                let text = match check_for_update(&shared) {
                    Ok(quiet::UpdateStatus::Newer(r)) => {
                        format!("PixelTorrent {} is available: {}", r.tag, r.url)
                    }
                    Ok(quiet::UpdateStatus::UpToDate) => {
                        format!("You are up to date (version {version}).")
                    }
                    Ok(quiet::UpdateStatus::NoReleases) => {
                        format!("No release has been published yet (this is version {version}).")
                    }
                    Err(e) => format!("Could not check for updates: {e}"),
                };
                post_quiet_message(&shared, text);
            });
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_force_start_job(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::force_start_job(&mut engine, id.as_ref()) {
                Ok(()) => {
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_limits(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let limits = engine.torrent_limits(id.as_ref());
            let name = engine
                .jobs()
                .into_iter()
                .find(|j| j.id == id.as_str())
                .map(|j| j.name)
                .unwrap_or_default();
            let blank = |n: u32| if n == 0 { String::new() } else { n.to_string() };
            w.set_limits_name(name.into());
            w.set_limits_down(blank(limits.down_kbps).into());
            w.set_limits_up(blank(limits.up_kbps).into());
            w.set_limits_ratio(if limits.ratio > 0.0 {
                limits.ratio.to_string().into()
            } else {
                "".into()
            });
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_limits(move |id, down, up, ratio| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::set_job_limits(&mut engine, id.as_ref(), &down, &up, &ratio) {
                Ok(_) => {
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }
}

/// The scanned qBittorrent folder and its preview rows, waiting for "Import".
type QbScan = Rc<RefCell<Option<(String, Vec<QbPreviewRow>)>>>;

fn clear_qb_scan(window: &Main, scan: &QbScan) {
    *scan.borrow_mut() = None;
    window.set_qb_counts(ModelRc::default());
    window.set_qb_ready(0);
    window.set_qb_incomplete(0);
    window.set_qb_include_incomplete(false);
}

fn scan_qb_dir(window: &Main, shared: &Arc<Shared>, scan: &QbScan, dir: String) {
    clear_qb_scan(window, scan);
    // The scan reads every .torrent in the folder, so it runs without the locks.
    let store = lock_store(shared).clone();
    let rows = commands::qb_scan(&store, &dir).map(|entries| {
        let engine = lock_engine(shared);
        commands::qb_preview_rows(&engine, entries)
    });
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            window.set_qb_message(e.message.into());
            return;
        }
    };
    if rows.is_empty() {
        window.set_qb_message(format!("No torrents found in {dir}").into());
        return;
    }
    let counts = commands::qb_counts(&rows);
    let lines = [
        ("Torrents found", counts.found),
        ("Ready to import", counts.ready),
        ("Missing some files", counts.incomplete),
        ("Already in PixelTorrent", counts.already),
        ("Could not be read", counts.unreadable),
    ]
    .into_iter()
    .map(|(label, value)| FeedDetailRow {
        label: label.into(),
        value: value.to_string().into(),
    })
    .collect::<Vec<_>>();
    window.set_qb_message(format!("Found in {dir}").into());
    window.set_qb_counts(ModelRc::new(Rc::new(VecModel::from(lines))));
    window.set_qb_ready(counts.ready as i32);
    window.set_qb_incomplete(counts.incomplete as i32);
    *scan.borrow_mut() = Some((dir, rows));
}

fn wire_qb_import(window: &Main, shared: &Arc<Shared>) {
    let scan = QbScan::default();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let scan = scan.clone();
        window.on_qb_find(move || {
            let Some(w) = weak.upgrade() else { return };
            match platform::qb_dir() {
                Some(dir) => scan_qb_dir(&w, &shared, &scan, dir),
                None => {
                    clear_qb_scan(&w, &scan);
                    w.set_qb_message(
                        "No qBittorrent torrents found on this computer. Use Choose a folder…"
                            .into(),
                    );
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let scan = scan.clone();
        window.on_qb_browse(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            scan_qb_dir(&w, &shared, &scan, dir.to_string_lossy().into_owned());
        });
    }
    {
        let weak = window.as_weak();
        let scan = scan.clone();
        window.on_qb_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            clear_qb_scan(&w, &scan);
            w.set_qb_message("".into());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qb_run(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some((dir, rows)) = scan.borrow().clone() else {
                return;
            };
            let include_incomplete = w.get_qb_include_incomplete();
            let selected = commands::qb_selection(&rows, include_incomplete);
            // Re-scan outside the locks; only the adds need the engine and store.
            let store = lock_store(&shared).clone();
            let result = commands::qb_scan(&store, &dir).map(|entries| {
                let mut engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let done = commands::qb_add_entries(
                    &mut engine,
                    entries,
                    Some(&selected),
                    include_incomplete,
                );
                refresh(&w, &shared, &engine, &store);
                done
            });
            clear_qb_scan(&w, &scan);
            let message = match result {
                Ok(done) => {
                    let mut text = format!("Imported {} torrents.", done.added);
                    if !done.problems.is_empty() {
                        text.push_str(&format!(" Problems: {}", done.problems.join("; ")));
                    }
                    text
                }
                Err(e) => e.message,
            };
            w.set_qb_message(message.into());
        });
    }
}

/// The search box on the Settings screen.
pub fn wire_settings_search(window: &Main) {
    let weak = window.as_weak();
    window.on_search_settings(move |query| {
        let Some(w) = weak.upgrade() else { return };
        let desktop = settings_search::Desktop {
            tray: w.get_tray_available(),
            registration: w.get_can_register(),
        };
        let hits: Vec<SettingsHit> = settings_search::search(&query, desktop)
            .into_iter()
            .map(|s| SettingsHit {
                key: s.key.into(),
                title: s.title.into(),
                section_name: settings_search::section_name(s.section).into(),
                section: s.section,
            })
            .collect();
        w.set_settings_hits(ModelRc::new(VecModel::from(hits)));
    });
}
