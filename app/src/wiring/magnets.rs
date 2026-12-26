//! Several magnet links at once, and links copied in other programs.

use crate::*;
use pixeltorrent::magnets::{self, ClipboardWatch};

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    wire_review(window, shared);
    wire_copied(window, shared);
    watch_clipboard(shared);
}

/// Open the review with `text` in its box. What was there already stays, above it.
pub fn open_review(w: &Main, shared: &Arc<Shared>, text: &str) {
    let before = w.get_batch_text();
    let text = match before.trim() {
        "" => text.to_owned(),
        before => format!("{before}\n{text}"),
    };
    if !w.get_batch_open() {
        let settings = lock_store(shared).load_settings().unwrap_or_default();
        w.set_batch_dir(commands::dialog_start_dir(&settings).into());
        w.set_batch_paused(settings.start_paused);
    }
    // One link per line, also when they came out of the one-line box.
    let text = magnets::split_links(&text).join("\n");
    w.set_batch_text(text.as_str().into());
    review(w, shared, &text);
    w.set_batch_open(true);
}

/// Judge the links again. Ticks taken off stay off.
fn review(w: &Main, shared: &Arc<Shared>, text: &str) {
    let ids: HashSet<String> = lock_engine(shared)
        .jobs()
        .into_iter()
        .map(|j| j.id)
        .collect();
    let found = magnets::review(text, |id| ids.contains(id));
    let unticked: HashSet<SharedString> = w
        .get_batch_rows()
        .iter()
        .filter(|r| r.ready && !r.picked)
        .map(|r| r.link)
        .collect();
    let rows: Vec<BatchRow> = found
        .entries
        .iter()
        .map(|e| BatchRow {
            name: e.name.as_str().into(),
            note: e.note().into(),
            link: e.link.as_str().into(),
            ready: e.is_ready(),
            picked: e.is_ready() && !unticked.contains(e.link.as_str()),
        })
        .collect();
    w.set_batch_summary(found.summary().into());
    w.set_batch_rows(ModelRc::new(VecModel::from(rows)));
    count_picked(w);
}

fn count_picked(w: &Main) {
    let picked = w.get_batch_rows().iter().filter(|r| r.picked).count();
    w.set_batch_picked(picked as i32);
}

fn close_review(w: &Main) {
    w.set_batch_open(false);
    w.set_batch_text("".into());
    w.set_batch_summary("".into());
    w.set_batch_rows(ModelRc::default());
    w.set_batch_picked(0);
}

fn wire_review(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_batch_start(move || {
            if let Some(w) = weak.upgrade() {
                // A link typed in the box comes along.
                let typed = w.get_magnet_link();
                w.set_magnet_link("".into());
                open_review(&w, &shared, &typed);
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_batch_edited(move |text| {
            if let Some(w) = weak.upgrade() {
                review(&w, &shared, &text);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_batch_toggle(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let rows = w.get_batch_rows();
            if let Some(mut row) = rows.row_data(index as usize).filter(|r| r.ready) {
                row.picked = !row.picked;
                rows.set_row_data(index as usize, row);
                count_picked(&w);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_batch_browse(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_batch_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_batch_cancel(move || {
            if let Some(w) = weak.upgrade() {
                close_review(&w);
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_batch_add(move || {
            if let Some(w) = weak.upgrade() {
                add_picked(&w, &shared);
            }
        });
    }
}

/// Add the ticked links off the UI thread: every one is saved to disk.
fn add_picked(w: &Main, shared: &Arc<Shared>) {
    let rows = w.get_batch_rows();
    let links: Vec<String> = rows
        .iter()
        .filter(|r| r.picked)
        .map(|r| r.link.into())
        .collect();
    if links.is_empty() {
        return;
    }
    let layout = lock_store(shared)
        .load_settings()
        .map(|s| s.ui.layout())
        .unwrap_or_default();
    let dest = AddDestination {
        dir: w.get_batch_dir().into(),
        paused: w.get_batch_paused(),
        layout,
        extras: Default::default(),
    };
    // Before the review closes, so a folder that cannot be used is corrected there.
    if let Err(e) = add_flow::prepare_folder(&dest) {
        w.set_batch_summary(e.message.into());
        return;
    }
    close_review(w);
    w.set_status(format!("Adding {} torrents…", links.len()).into());
    let weak = w.as_weak();
    let shared = shared.clone();
    std::thread::spawn(move || {
        let done = add_flow::add_batch(&shared.engine, &links, &dest);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            finish_add(&w, &lock_store(&shared), &dest.dir);
            refresh_main(&shared);
            ask_about_copied(&w, &shared, Vec::new());
            say(&w, &shared, done.summary());
        });
    });
}

fn wire_copied(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_review_copied(move || {
            let Some(w) = weak.upgrade() else { return };
            let links = w.get_copied_links();
            clear_copied(&w);
            if links.contains('\n') {
                open_review(&w, &shared, &links);
            } else {
                offer_add(&shared, PendingSource::Magnet(links.into()), None);
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_dismiss_copied(move || {
            if let Some(w) = weak.upgrade() {
                clear_copied(&w);
            }
        });
    }
}

fn clear_copied(w: &Main) {
    w.set_copied_links("".into());
    w.set_copied_title("".into());
}

/// Ask whether to add links copied elsewhere. Those not answered yet stay in
/// the same question, and only its first one sends a notice.
fn offer_copied(w: &Main, shared: &Arc<Shared>, links: Vec<String>) {
    if shared.is_locked() || !shared.copied_magnets.load(Ordering::Relaxed) {
        return;
    }
    let first = w.get_copied_links().is_empty();
    ask_about_copied(w, shared, links);
    let title = w.get_copied_title();
    if first && !title.is_empty() && !shared.focused.load(Ordering::SeqCst) {
        tray_notify(shared, &title, "Open PixelTorrent to review it.", false);
    }
}

/// Show the question for what still waits and `more`, without the torrents that
/// are in the list by now.
fn ask_about_copied(w: &Main, shared: &Arc<Shared>, more: Vec<String>) {
    let mut all: Vec<String> = w.get_copied_links().lines().map(str::to_owned).collect();
    all.extend(more);
    {
        let engine = lock_engine(shared);
        all.retain(|link| commands::check_magnet_new(&*engine, link).is_ok());
    }
    let title = match all.as_slice() {
        [] => return clear_copied(w),
        [link] => format!("Magnet link copied: {}", commands::add_summary(link, false)),
        many => format!("{} magnet links copied", many.len()),
    };
    w.set_copied_links(all.join("\n").into());
    w.set_copied_title(title.into());
}

/// Look at the clipboard once a second, only while the setting is on and the
/// app is not locked. On a thread of its own: another program can be slow to
/// hand over what it copied.
fn watch_clipboard(shared: &Arc<Shared>) {
    let shared = shared.clone();
    std::thread::spawn(move || {
        let mut reader = platform::ClipboardReader::default();
        let mut watch = ClipboardWatch::default();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if !shared.copied_magnets.load(Ordering::Relaxed) || shared.is_locked() {
                reader.forget();
                watch.pause();
                continue;
            }
            let links = match reader.changed() {
                Some(text) => watch.look(&text),
                None => continue,
            };
            if links.is_empty() {
                continue;
            }
            let shared = shared.clone();
            let _ = slint::invoke_from_event_loop(move || {
                // In its own statement: the guard must be gone before the call.
                let main = lock_main(&shared).clone().and_then(|w| w.upgrade());
                if let Some(w) = main {
                    offer_copied(&w, &shared, links);
                }
            });
        }
    });
}
