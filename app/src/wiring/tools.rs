//! Names and seasons of a followed show, tag rules, feed list import and
//! export, and episodes already on disk.

use crate::*;
use pixeltorrent::catch_up;
use pixeltorrent::engine::Priority;
use pixeltorrent::on_disk::{self, Row};
use pixeltorrent::opml::{self, ImportRow, ImportStatus};
use pixeltorrent::show_download::{self, DownloadForm};
use pixeltorrent::show_settings;
use pixeltorrent::tags::TagRule;

const RESOLUTIONS: [&str; 4] = ["", "720p", "1080p", "2160p"];
const CODECS: [&str; 4] = ["", "HEVC", "H.264", "AV1"];

/// What the open panel works on, kept between its callbacks.
#[derive(Default)]
struct State {
    /// Feed ids in the order of the rule form's list, after "Any feed".
    feeds: Vec<String>,
    import: Vec<ImportRow>,
}

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    let state = Rc::new(RefCell::new(State::default()));
    wire_show(window, shared);
    wire_downloads(window, shared);
    wire_rules(window, shared, &state);
    wire_opml(window, shared, &state);
    wire_disk(window, shared);
}

/// The review list on screen, and the number of the scan that may fill it.
#[derive(Default)]
struct Disk {
    scan: u64,
    rows: Vec<Row>,
}

fn disk_lock(disk: &Arc<Mutex<Disk>>) -> std::sync::MutexGuard<'_, Disk> {
    disk.lock().unwrap_or_else(|e| e.into_inner())
}

fn show_disk_rows(w: &Main, rows: &[Row]) {
    let rows = rows
        .iter()
        .map(|r| {
            let note = if r.gone {
                "Not found now"
            } else if r.found.sure {
                ""
            } else {
                "Check"
            };
            DiskRow {
                name: format!("{} · {}", r.found.series_title, r.found.keys.join(", ")).into(),
                path: r.found.path.as_str().into(),
                note: note.into(),
                ticked: r.ticked,
            }
        })
        .collect();
    w.global::<Tools>().set_disk_rows(model(rows));
}

/// Read the saved folders and look through them off the UI thread.
fn scan_disk(w: &Main, shared: &Arc<Shared>, disk: &Arc<Mutex<Disk>>) {
    let tools = w.global::<Tools>();
    let loaded = {
        let store = lock_store(shared);
        on_disk::load(&store)
            .map_err(|e| e.message)
            .and_then(|saved| Ok((saved, store.load_series().map_err(|e| e.to_string())?)))
    };
    let ticket = {
        let mut disk = disk_lock(disk);
        disk.scan += 1;
        disk.rows.clear();
        disk.scan
    };
    show_disk_rows(w, &[]);
    tools.set_disk_scanning(false);
    let (saved, shows) = match loaded {
        Ok(loaded) => loaded,
        Err(e) => return tools.set_error(e.into()),
    };
    tools.set_error("".into());
    tools.set_disk_folders(model(saved.folders.iter().map(Into::into).collect()));
    if saved.folders.is_empty() {
        return tools.set_disk_summary("Add a folder that holds episodes you already have.".into());
    }
    if shows.is_empty() {
        return tools.set_disk_summary("Follow a show first: files are matched to it.".into());
    }
    tools.set_disk_scanning(true);
    tools.set_disk_summary("Scanning…".into());
    let weak = w.as_weak();
    let disk = disk.clone();
    std::thread::spawn(move || {
        let report = on_disk::scan(&saved.folders, &shows);
        let mut rows = on_disk::rows(&saved, &shows, &report);
        // What needs a look first.
        rows.sort_by_key(|r| r.found.sure);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut disk = disk_lock(&disk);
            if disk.scan != ticket {
                return;
            }
            let tools = w.global::<Tools>();
            tools.set_disk_scanning(false);
            tools.set_disk_summary(on_disk::summary(&rows, report.unmatched).into());
            tools.set_error(report.problems.join("\n").into());
            show_disk_rows(&w, &rows);
            disk.rows = rows;
        });
    });
}

fn wire_disk(window: &Main, shared: &Arc<Shared>) {
    let tools = window.global::<Tools>();
    let disk = Arc::new(Mutex::new(Disk::default()));
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let disk = disk.clone();
        tools.on_open_disk(move || {
            let Some(w) = weak.upgrade() else { return };
            w.global::<Tools>().set_panel(7);
            scan_disk(&w, &shared, &disk);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let disk = disk.clone();
        tools.on_disk_scan(move || {
            let Some(w) = weak.upgrade() else { return };
            scan_disk(&w, &shared, &disk);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let disk = disk.clone();
        tools.on_disk_add(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            let added = on_disk::add_folder(&lock_store(&shared), &dir.to_string_lossy());
            match added {
                Ok(()) => scan_disk(&w, &shared, &disk),
                Err(e) => w.global::<Tools>().set_error(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let disk = disk.clone();
        tools.on_disk_remove(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            let Some(dir) = tools.get_disk_folders().row_data(index) else {
                return;
            };
            let removed = on_disk::remove_folder(&lock_store(&shared), &dir);
            match removed {
                Ok(()) => scan_disk(&w, &shared, &disk),
                Err(e) => tools.set_error(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let disk = disk.clone();
        tools.on_disk_tick(move |index, on| {
            let Some(w) = weak.upgrade() else { return };
            let mut disk = disk_lock(&disk);
            on_disk::tick(
                &mut disk.rows,
                usize::try_from(index).unwrap_or(usize::MAX),
                on,
            );
            // Set in place, so that the list keeps its scroll position.
            let shown = w.global::<Tools>().get_disk_rows();
            for (i, row) in disk.rows.iter().enumerate() {
                if let Some(mut line) = shown.row_data(i) {
                    if line.ticked != row.ticked {
                        line.ticked = row.ticked;
                        shown.set_row_data(i, line);
                    }
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_disk_save(move || {
            let Some(w) = weak.upgrade() else { return };
            let answers: Vec<_> = disk_lock(&disk)
                .rows
                .iter()
                .map(|r| (r.found.clone(), r.ticked))
                .collect();
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match on_disk::confirm(&store, &answers) {
                Ok(()) => {
                    w.global::<Tools>().set_panel(0);
                    refresh(&w, &shared, &engine, &store);
                    let held = answers.iter().filter(|a| a.1).count();
                    let files = if held == 1 { "file" } else { "files" };
                    w.set_status(format!("Saved {held} {files} already on disk").into());
                }
                Err(e) => w.global::<Tools>().set_error(e.message.into()),
            }
        });
    }
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(Rc::new(VecModel::from(rows)))
}

fn names(tools: &Tools) -> Vec<String> {
    tools.get_names().iter().map(|n| n.to_string()).collect()
}

/// Recompute the matches and warnings for what the panel holds now.
fn preview(w: &Main, store: &Store) {
    let tools = w.global::<Tools>();
    let result = season_filter(&tools.get_seasons(), tools.get_unnumbered()).and_then(|seasons| {
        show_settings::preview(store, &tools.get_series_id(), &names(&tools), &seasons)
            .map_err(|e| e.message)
    });
    match result {
        Ok(p) => {
            tools.set_error("".into());
            tools.set_summary(p.summary().into());
            tools.set_conflicts(p.conflicts.join("\n").into());
            let seen: Vec<String> = p.seasons_seen.iter().map(u32::to_string).collect();
            tools.set_seen(if seen.is_empty() {
                "No season numbers in your feeds".into()
            } else {
                format!("In your feeds: {}", seen.join(", ")).into()
            });
            tools.set_rows(model(
                p.rows
                    .into_iter()
                    .map(|r| FollowRow {
                        title: r.title.into(),
                        summary: r.reason.into(),
                        status: "".into(),
                        kind: if r.taken { "download" } else { "skip" }.into(),
                    })
                    .collect(),
            ));
        }
        Err(e) => {
            tools.set_error(e.into());
            tools.set_summary("".into());
            tools.set_rows(model(Vec::new()));
        }
    }
}

fn wire_show(window: &Main, shared: &Arc<Shared>) {
    let tools = window.global::<Tools>();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_open_show(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let series = match store.load_series() {
                Ok(all) => all.into_iter().find(|s| s.id == id.as_str()),
                Err(e) => return report_error(&w, "followed shows unreadable", e),
            };
            let Some(series) = series else {
                w.set_status("series not found".into());
                return;
            };
            let tools = w.global::<Tools>();
            tools.set_series_id(id);
            tools.set_title(series.title.as_str().into());
            tools.set_names(model(series.aliases.iter().map(Into::into).collect()));
            tools.set_name_input("".into());
            tools.set_seasons(season_text(&series.seasons).into());
            tools.set_unnumbered(series.seasons.unnumbered);
            preview(&w, &store);
            tools.set_panel(1);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_add_name(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            let mut list = names(&tools);
            list.push(tools.get_name_input().to_string());
            let list = show_settings::clean_names(&tools.get_title(), &list);
            tools.set_names(model(list.into_iter().map(Into::into).collect()));
            tools.set_name_input("".into());
            preview(&w, &lock_store(&shared));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_remove_name(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            let mut list = names(&tools);
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            if index < list.len() {
                list.remove(index);
            }
            tools.set_names(model(list.into_iter().map(Into::into).collect()));
            preview(&w, &lock_store(&shared));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_preview(move || {
            let Some(w) = weak.upgrade() else { return };
            preview(&w, &lock_store(&shared));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_save_show(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            // A name still in the box is meant to be saved too.
            if !tools.get_name_input().trim().is_empty() {
                tools.invoke_add_name();
            }
            let seasons = match season_filter(&tools.get_seasons(), tools.get_unnumbered()) {
                Ok(s) => s,
                Err(e) => return tools.set_error(e.into()),
            };
            let store = lock_store(&shared);
            if let Err(e) =
                show_settings::save(&store, &tools.get_series_id(), &names(&tools), &seasons)
            {
                return tools.set_error(e.message.into());
            }
            tools.set_panel(0);
            w.set_status(format!("Saved {}", tools.get_title()).into());
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }
}

/// Fill the download panel of one followed show.
fn show_downloads(w: &Main, shared: &Arc<Shared>, id: &str) -> Result<(), String> {
    let groups = automation_ui::group_choices(shared);
    let store = lock_store(shared);
    let form = show_download::form(&store, id).map_err(|e| e.message)?;
    let series = store
        .load_series()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| "series not found".to_owned())?;
    let settings = store.load_settings().map_err(|e| e.to_string())?;
    let tools = w.global::<Tools>();
    tools.set_series_id(id.into());
    tools.set_title(series.title.as_str().into());
    tools.set_error("".into());
    // A group deleted since is shown as none.
    let group = groups
        .iter()
        .position(|g| g.as_str() == form.speed_group)
        .unwrap_or(0);
    tools.set_speed_groups(model(groups));
    tools.set_show_group(i32::try_from(group).unwrap_or(0));
    tools.set_show_priority(
        form.priority
            .and_then(|p| Priority::ALL.iter().position(|a| *a == p))
            .and_then(|i| i32::try_from(i + 1).ok())
            .unwrap_or(0),
    );
    tools.set_ratio_default(if settings.share_ratio > 0.0 {
        format!("Global: {}", settings.share_ratio).into()
    } else {
        "Global: no ratio goal".into()
    });
    tools.set_minutes_default(if settings.seed_time_mins > 0 {
        format!("Global: {}", settings.seed_time_mins).into()
    } else {
        "Global: no time goal".into()
    });
    tools.set_show_ratio(form.ratio.into());
    tools.set_show_minutes(form.seed_minutes.into());
    tools.set_show_release_groups(form.groups.into());
    tools.set_show_ranked(form.ranked);
    tools.set_show_wait(form.wait_hours.into());
    tools.set_show_per_day(form.per_day.into());
    let held: Vec<String> = show_download::holds(&series)
        .into_iter()
        .take(4)
        .map(|(key, title, until)| {
            format!(
                "{key} waits until {}, then takes {title}",
                show_download::when(until)
            )
        })
        .collect();
    tools.set_waiting(held.join("\n").into());
    tools.set_older_left(i32::try_from(catch_up::waiting(&series)).unwrap_or(i32::MAX));
    Ok(())
}

fn wire_downloads(window: &Main, shared: &Arc<Shared>) {
    let tools = window.global::<Tools>();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_open_downloads(move |id| {
            let Some(w) = weak.upgrade() else { return };
            match show_downloads(&w, &shared, &id) {
                Ok(()) => w.global::<Tools>().set_panel(6),
                Err(e) => w.set_status(e.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_save_downloads(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            let index = usize::try_from(tools.get_show_group()).unwrap_or(0);
            let speed_group = if index == 0 {
                String::new()
            } else {
                tools
                    .get_speed_groups()
                    .row_data(index)
                    .map(Into::into)
                    .unwrap_or_default()
            };
            let form = DownloadForm {
                speed_group,
                ratio: tools.get_show_ratio().into(),
                seed_minutes: tools.get_show_minutes().into(),
                priority: usize::try_from(tools.get_show_priority() - 1)
                    .ok()
                    .and_then(|i| Priority::ALL.get(i).copied()),
                groups: tools.get_show_release_groups().into(),
                ranked: tools.get_show_ranked(),
                wait_hours: tools.get_show_wait().into(),
                per_day: tools.get_show_per_day().into(),
            };
            let store = lock_store(&shared);
            if let Err(e) = show_download::save(&store, &tools.get_series_id(), &form) {
                return tools.set_error(e.message.into());
            }
            tools.set_panel(0);
            w.set_status(format!("Saved {}", tools.get_title()).into());
            let _ = refresh_dl_rules(&w, &store);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_stop_catch_up(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            let stopped =
                show_download::stop_catch_up(&lock_store(&shared), &tools.get_series_id());
            match stopped {
                Ok(()) => {
                    tools.set_older_left(0);
                    tools.set_show_per_day("".into());
                }
                Err(e) => tools.set_error(e.message.into()),
            }
        });
    }
}

fn rule_text(rule: &TagRule, feeds: &[Feed]) -> String {
    let mut parts = Vec::new();
    if !rule.feed_id.is_empty() {
        let name = feeds
            .iter()
            .find(|f| f.id == rule.feed_id)
            .map_or_else(|| "a removed feed".to_owned(), feed_label);
        parts.push(format!("from {name}"));
    }
    parts.extend(
        [&rule.resolution, &rule.codec]
            .into_iter()
            .filter(|t| !t.is_empty())
            .cloned(),
    );
    if !rule.group.is_empty() {
        parts.push(format!("group {}", rule.group));
    }
    if rule.min_mb > 0 {
        parts.push(format!("at least {} MB", rule.min_mb));
    }
    if rule.max_mb > 0 {
        parts.push(format!("at most {} MB", rule.max_mb));
    }
    format!("{}: {}", rule.tag, parts.join(", "))
}

fn feed_label(feed: &Feed) -> String {
    if feed.name.trim().is_empty() {
        feed.url.split('?').next().unwrap_or_default().to_owned()
    } else {
        feed.name.clone()
    }
}

fn show_rules(w: &Main, store: &Store, state: &mut State) {
    let tools = w.global::<Tools>();
    let (tags, feeds) = match (store.load_tags(), store.load_feeds()) {
        (Ok(t), Ok(f)) => (t, f),
        (Err(e), _) | (_, Err(e)) => return tools.set_error(e.to_string().into()),
    };
    state.feeds = feeds.iter().map(|f| f.id.clone()).collect();
    let mut labels = vec![SharedString::from("Any feed")];
    labels.extend(feeds.iter().map(|f| feed_label(f).into()));
    tools.set_feed_names(model(labels));
    tools.set_rules(model(
        tags.rules
            .iter()
            .map(|r| TagRuleRow {
                id: i32::try_from(r.id).unwrap_or_default(),
                text: rule_text(r, &feeds).into(),
            })
            .collect(),
    ));
}

/// The rule the form describes.
fn form_rule(tools: &Tools, state: &State) -> Result<TagRule, String> {
    let size = |text: SharedString| {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return Ok(0);
        }
        text.parse::<u64>()
            .map_err(|_| "sizes are whole numbers of MB".to_owned())
    };
    let pick = |list: &[&str], index: i32| {
        let index = usize::try_from(index).unwrap_or(0);
        list.get(index).copied().unwrap_or_default().to_owned()
    };
    let feed = usize::try_from(tools.get_rule_feed())
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| state.feeds.get(i));
    Ok(TagRule {
        id: 0,
        tag: tools.get_rule_tag().to_string(),
        feed_id: feed.cloned().unwrap_or_default(),
        resolution: pick(&RESOLUTIONS, tools.get_rule_resolution()),
        codec: pick(&CODECS, tools.get_rule_codec()),
        group: tools.get_rule_group().to_string(),
        min_mb: size(tools.get_rule_min())?,
        max_mb: size(tools.get_rule_max())?,
    })
}

/// Reload the shared tags after a rule changed and redraw the torrent list.
fn publish_tags(w: &Main, shared: &Arc<Shared>) {
    let jobs = lock_engine(shared).jobs();
    {
        let store = lock_store(shared);
        if let Err(e) = commands::apply_tag_rules(&store, &jobs) {
            report_cmd_error(w, "tag rules", &e);
        }
        match store.load_tags() {
            Ok(tags) => *lock_tags(shared) = tags,
            Err(e) => report_error(w, "tags unreadable", e),
        }
    }
    recompute_jobs(w, shared);
}

fn wire_rules(window: &Main, shared: &Arc<Shared>, state: &Rc<RefCell<State>>) {
    let tools = window.global::<Tools>();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let state = state.clone();
        tools.on_open_rules(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            tools.set_error("".into());
            show_rules(&w, &lock_store(&shared), &mut state.borrow_mut());
            tools.set_panel(2);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let state = state.clone();
        tools.on_add_rule(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            let rule = match form_rule(&tools, &state.borrow()) {
                Ok(rule) => rule,
                Err(e) => return tools.set_error(e.into()),
            };
            let added = commands::add_tag_rule(&lock_store(&shared), rule);
            if let Err(e) = added {
                return tools.set_error(e.message.into());
            }
            tools.set_error("".into());
            tools.set_rule_tag("".into());
            publish_tags(&w, &shared);
            show_rules(&w, &lock_store(&shared), &mut state.borrow_mut());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let state = state.clone();
        tools.on_remove_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let id = u64::try_from(id).unwrap_or_default();
            if let Err(e) = commands::remove_tag_rule(&lock_store(&shared), id) {
                return w.global::<Tools>().set_error(e.message.into());
            }
            publish_tags(&w, &shared);
            show_rules(&w, &lock_store(&shared), &mut state.borrow_mut());
        });
    }
}

fn read_list(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > opml::MAX_BYTES {
        return Err(opml::OpmlError::TooLarge.to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn show_import(w: &Main, shared: &Arc<Shared>, state: &mut State, path: &Path) {
    let rows = read_list(path).and_then(|text| {
        let feeds = lock_store(shared).load_feeds().map_err(|e| e.to_string())?;
        opml::preview(&text, &feeds).map_err(|e| e.to_string())
    });
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => return w.set_status(format!("Import failed: {e}").into()),
    };
    let tools = w.global::<Tools>();
    let new = rows
        .iter()
        .filter(|r| r.status == ImportStatus::New)
        .count();
    tools.set_import_count(i32::try_from(new).unwrap_or(i32::MAX));
    tools.set_import_rows(model(
        rows.iter()
            .map(|r| OpmlRow {
                name: r.name.as_str().into(),
                url: r.url.as_str().into(),
                status: r.status.label().into(),
                add: r.status == ImportStatus::New,
            })
            .collect(),
    ));
    state.import = rows;
    tools.set_error("".into());
    tools.set_panel(3);
}

/// Ask before writing addresses that may carry a password or token.
fn export_allowed(feeds: &[Feed]) -> bool {
    let private = feeds
        .iter()
        .filter(|f| opml::may_be_private(&f.url))
        .count();
    if private == 0 {
        return true;
    }
    let sure = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title("Export feeds")
        .set_description(format!(
            "{private} of your feed addresses may contain a password or personal token. Anyone \
             with the exported file can use them. Export anyway?"
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    sure == rfd::MessageDialogResult::Yes
}

fn wire_opml(window: &Main, shared: &Arc<Shared>, state: &Rc<RefCell<State>>) {
    let tools = window.global::<Tools>();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let state = state.clone();
        tools.on_import_opml(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(path) = rfd::FileDialog::new()
                .add_filter("Feed list", &["opml", "xml"])
                .pick_file()
            else {
                return;
            };
            show_import(&w, &shared, &mut state.borrow_mut(), &path);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let state = state.clone();
        tools.on_confirm_import(move || {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match opml::import(&store, &state.borrow().import) {
                Ok(added) => {
                    w.global::<Tools>().set_panel(0);
                    refresh(&w, &shared, &engine, &store);
                    drop(engine);
                    drop(store);
                    // Fetch the new feeds now instead of waiting for the next poll.
                    let _ = lock_requests(&shared)
                        .as_ref()
                        .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(None)).is_ok());
                    w.set_status(format!("Added {}", commands::feed_count(added)).into());
                }
                Err(e) => w.global::<Tools>().set_error(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_export_opml(move || {
            let Some(w) = weak.upgrade() else { return };
            let loaded = lock_store(&shared).load_feeds();
            let feeds = match loaded {
                Ok(feeds) => feeds,
                Err(e) => return report_error(&w, "feeds unreadable", e),
            };
            if feeds.is_empty() {
                return w.set_status("There are no feeds to export".into());
            }
            if !export_allowed(&feeds) {
                return;
            }
            let Some(path) = rfd::FileDialog::new()
                .add_filter("Feed list", &["opml"])
                .set_file_name("pixeltorrent-feeds.opml")
                .save_file()
            else {
                return;
            };
            match std::fs::write(&path, opml::export(&feeds)) {
                Ok(()) => {
                    w.set_status(format!("Exported {}", commands::feed_count(feeds.len())).into())
                }
                Err(e) => report_error(&w, "export failed", e),
            }
        });
    }
}
