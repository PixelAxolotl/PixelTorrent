//! The notification center, metered networks and the settings that came with
//! them: file skipping and portable mode.

use super::*;

/// Keep a message in the notification center. No lock may be held.
pub fn record(shared: &Arc<Shared>, kind: notices::Kind, title: &str, body: &str) {
    edit(shared, |center| {
        center.push(rss::now_unix(), kind, title, body)
    });
}

fn lock_notices(shared: &Shared) -> std::sync::MutexGuard<'_, notices::Center> {
    shared.notices.lock().unwrap_or_else(|e| e.into_inner())
}

/// Change the list, save it and show it, from any thread.
fn edit(shared: &Arc<Shared>, change: impl FnOnce(&mut notices::Center)) {
    let store = lock_store(shared).clone();
    {
        // Saved under the lock, so an older list cannot be written last.
        let mut center = lock_notices(shared);
        let before = center.clone();
        change(&mut center);
        if *center == before {
            return;
        }
        if let Err(e) = store.save_notices(&center) {
            log::warn!("cannot save the notifications: {e}");
        }
    }
    let main = lock_main(shared).clone();
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = main.and_then(|w| w.upgrade()) {
            show(&w, &shared);
        }
    });
}

/// Put the list on screen. Nothing is shown while the app is locked.
pub fn show(window: &Main, shared: &Arc<Shared>) {
    if shared.is_locked() {
        return;
    }
    let now = rss::now_unix();
    let (rows, unread): (Vec<NoticeRow>, usize) = {
        let center = lock_notices(shared);
        let rows = center.entries.iter().map(|e| NoticeRow {
            id: e.id.to_string().into(),
            when: feed_health::ago(now, e.at).into(),
            kind: match e.kind {
                notices::Kind::Done => 0,
                notices::Kind::Warning => 1,
                notices::Kind::Error => 2,
            },
            title: e.title.as_str().into(),
            body: e.body.as_str().into(),
            unread: !e.read,
        });
        (rows.collect(), center.unread())
    };
    window.set_notice_rows(ModelRc::new(Rc::new(VecModel::from(rows))));
    window.set_notice_unread(unread as i32);
}

pub fn push_settings(window: &Main, settings: &Settings) {
    let skip = &settings.file_skip;
    window.set_x_skip_samples(skip.samples);
    window.set_x_skip_extras(skip.extras);
    window.set_x_skip_extensions(skip.extensions.as_str().into());
    window.set_x_metered_index(match metered::Action::from_key(&settings.metered_action) {
        metered::Action::Nothing => 0,
        metered::Action::Pause => 1,
        metered::Action::Reduce => 2,
    });
    window.set_x_metered_supported(metered::SUPPORTED);
    let program = portable::program_dir();
    window.set_x_portable(program.is_some_and(|dir| portable::is_enabled(&dir)));
}

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    {
        let shared = shared.clone();
        window.on_notice_read(move |id| {
            if let Ok(id) = id.parse() {
                edit(&shared, |center| center.mark_read(id));
            }
        });
    }
    {
        let shared = shared.clone();
        window.on_notices_read_all(move || edit(&shared, notices::Center::mark_all_read));
    }
    {
        let shared = shared.clone();
        window.on_notices_clear(move || edit(&shared, notices::Center::clear));
    }
    {
        // The "how long ago" texts are written when the tab opens.
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_notices_opened(move || {
            if let Some(w) = weak.upgrade() {
                show(&w, &shared);
            }
        });
    }
    let weak = window.as_weak();
    let shared = shared.clone();
    window.on_save_extras(move || {
        let Some(w) = weak.upgrade() else {
            return false;
        };
        let input = commands::ExtrasInput {
            skip_samples: w.get_x_skip_samples(),
            skip_extras: w.get_x_skip_extras(),
            skip_extensions: w.get_x_skip_extensions().to_string(),
            metered: match w.get_x_metered_index() {
                1 => metered::Action::Pause,
                2 => metered::Action::Reduce,
                _ => metered::Action::Nothing,
            },
            alt_down_cap: w.get_alt_down_cap().to_string(),
            alt_up_cap: w.get_alt_up_cap().to_string(),
        };
        let saved = commands::apply_extras(&lock_store(&shared), &input);
        if let Err(e) = saved {
            report_cmd_error(&w, "command failed", &e);
            return false;
        }
        save_portable(&w, w.get_x_portable())
    });
}

/// Turn portable mode on or off for the next start.
fn save_portable(window: &Main, wanted: bool) -> bool {
    let Some(program) = portable::program_dir() else {
        window.set_x_portable_note("The program's folder is unknown.".into());
        return !wanted;
    };
    if portable::is_enabled(&program) == wanted {
        return true;
    }
    let changed = if wanted {
        portable::enable(&program)
    } else {
        portable::disable(&program)
    };
    match changed {
        Ok(()) => {
            let note = if wanted {
                format!(
                    "Quit and start PixelTorrent again. Your settings and downloads list are then copied to {}.",
                    program.join(portable::DATA_FOLDER).display()
                )
            } else {
                "Quit and start PixelTorrent again to go back to the usual profile.".to_owned()
            };
            window.set_x_portable_note(note.into());
            true
        }
        Err(e) => {
            log::warn!("portable mode: {e}");
            window.set_x_portable_note(format!("Portable mode was not changed: {e}").into());
            window.set_status(format!("Portable mode was not changed: {e}").into());
            window.set_x_portable(!wanted);
            false
        }
    }
}

#[derive(Default)]
pub struct MeteredState {
    /// The network was metered and an action was chosen, at the last look.
    on: bool,
}

/// Pause or slow down while the network is metered, and undo it afterwards.
/// No lock may be held.
pub fn metered_tick(shared: &Arc<Shared>, state: &mut MeteredState) {
    let Ok(settings) = lock_store(shared).load_settings() else {
        return;
    };
    let action = metered::Action::from_key(&settings.metered_action);
    let on = action != metered::Action::Nothing && metered::is_metered() == Some(true);
    lock_engine(shared).set_metered_hold(on && action == metered::Action::Pause);
    let reduce = on && action == metered::Action::Reduce;
    if reduce != metered::reducing() {
        metered::set_reducing(reduce);
        apply_speed_limits(shared, &settings);
    }
    if on == state.on {
        return;
    }
    state.on = on;
    let text = match (on, action) {
        (true, metered::Action::Pause) => {
            "Metered network: torrents are paused. Resume one to run it anyway."
        }
        (true, _) => "Metered network: the Reduced speed limits apply.",
        (false, _) => "The metered network limits are lifted.",
    };
    log::info!("{text}");
    post_status(shared, text.to_owned());
    record(shared, notices::Kind::Warning, "Metered network", text);
    if settings.quiet.notify_errors {
        tray_notify(shared, "PixelTorrent", text, false);
    }
}
