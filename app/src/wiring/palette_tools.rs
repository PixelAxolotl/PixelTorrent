//! The speed graph, the command palette, saved filters and column layouts.

use crate::*;
use pixeltorrent::palette;
use pixeltorrent::presets::{self, SavedFilter};
use pixeltorrent::speed_history::Range;

/// Status choices of the filter editor: the label shown and the stored key.
const STATUSES: [(&str, &str); 6] = [
    ("Any", "all"),
    ("Downloading", "downloading"),
    ("Paused", "paused"),
    ("Seeding", "seeding"),
    ("Finished", "finished"),
    ("Needs attention", "attention"),
];

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    wire_graph(window, shared);
    wire_palette(window, shared);
    wire_filters(window, shared);
    wire_columns(window, shared);
}

/// Draw the graph panel from the recorded rates.
pub fn show_graph(w: &Main, shared: &Arc<Shared>) {
    let range = Range::from_index(w.get_graph_range());
    let chart = shared
        .speed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .chart(range);
    w.set_graph(SpeedChart {
        down_path: chart.down_path.into(),
        up_path: chart.up_path.into(),
        top_label: chart.top_label.into(),
        mid_label: chart.mid_label.into(),
        down_now: chart.down_now.into(),
        up_now: chart.up_now.into(),
        down_peak: chart.down_peak.into(),
        up_peak: chart.up_peak.into(),
        start_label: chart.start_label.into(),
    });
}

fn wire_graph(window: &Main, shared: &Arc<Shared>) {
    let weak = window.as_weak();
    let shared = shared.clone();
    window.on_graph_changed(move || {
        let Some(w) = weak.upgrade() else { return };
        show_graph(&w, &shared);
    });
}

fn palette_context(w: &Main, shared: &Arc<Shared>) -> palette::Context {
    let view = view_snapshot(shared);
    let has_feeds = lock_store(shared)
        .load_feeds()
        .is_ok_and(|feeds| !feeds.is_empty());
    palette::Context {
        torrents: w.get_count_all().max(0) as usize,
        selected: w.get_selected_count().max(0) as usize,
        selected_paused: w.get_selected_paused(),
        queue_order: view.prefs.sort_by == "queue",
        lock_enabled: w.get_lock_enabled(),
        has_feeds,
        compact: view.prefs.compact_view,
        saved_filters: names(view.prefs.saved_filters.iter().map(|f| &f.name)),
        column_presets: names(view.prefs.column_presets.iter().map(|p| &p.name)),
    }
}

fn names<'a>(all: impl Iterator<Item = &'a String>) -> Vec<String> {
    all.cloned().collect()
}

fn search_palette(w: &Main, shared: &Arc<Shared>, query: &str) {
    let desktop = settings_search::Desktop {
        tray: w.get_tray_available(),
        registration: w.get_can_register(),
    };
    let rows: Vec<PaletteRow> = palette::search(query, &palette_context(w, shared), desktop)
        .into_iter()
        .map(|e| PaletteRow {
            id: e.id.into(),
            title: e.title.into(),
            hint: e.hint.into(),
            reason: e.reason.into(),
        })
        .collect();
    w.set_palette_rows(ModelRc::new(VecModel::from(rows)));
    w.set_palette_index(0);
}

/// Do what the chosen palette entry says, through the same callbacks as the
/// buttons and shortcuts.
fn run_entry(w: &Main, id: &str) {
    if let Some(name) = id.strip_prefix("filter:") {
        w.set_active_tab(0);
        w.invoke_filter_apply(name.into());
        return;
    }
    if let Some(name) = id.strip_prefix("columns:") {
        w.set_active_tab(0);
        w.invoke_columns_apply(name.into());
        return;
    }
    if let Some((section, key)) = id
        .strip_prefix("setting:")
        .and_then(|rest| rest.split_once(':'))
    {
        let Ok(section) = section.parse() else { return };
        w.set_active_tab(3);
        w.set_settings_query("".into());
        w.set_settings_goto_group(section);
        w.set_settings_goto_key(key.into());
        return;
    }
    let selected = w.get_selected_id();
    match id {
        "add-file" => w.invoke_add_file(),
        "add-magnet" => {
            w.set_active_tab(0);
            w.set_add_focus_request(1);
        }
        "add-several" => {
            w.set_active_tab(0);
            w.invoke_batch_start();
        }
        "pause" => w.invoke_pause_selection(),
        "resume" => w.invoke_resume_selection(),
        "force-start" => w.invoke_force_start_job(selected),
        "recheck" => w.invoke_force_recheck_selection(),
        "open-files" => w.invoke_open_files(selected),
        "move-up" => w.invoke_move_job_up(selected),
        "move-down" => w.invoke_move_job_down(selected),
        "move-top" | "move-bottom" => w.invoke_move_selection_to_end(id == "move-top"),
        "save-torrent" => w.invoke_save_torrent_file(selected),
        "remove" | "delete-data" => {
            w.set_active_tab(0);
            w.invoke_request_remove_selection(id == "delete-data");
        }
        "select-all" => {
            w.set_active_tab(0);
            w.invoke_select_all_shown();
        }
        "filter" => {
            w.set_active_tab(0);
            w.set_filter_focus_request(1);
        }
        "save-filter" => {
            w.set_active_tab(0);
            w.invoke_filter_edit("".into());
        }
        "save-columns" => {
            w.set_active_tab(0);
            w.invoke_columns_ask_name();
        }
        "resize-columns" => w.invoke_resize_columns(),
        "reset-columns" => w.invoke_reset_columns(),
        "toggle-compact" => w.invoke_toggle_compact_view(),
        "graph" => {
            w.set_graph_open(true);
            w.invoke_graph_changed();
        }
        "speed-mode" => w.invoke_toggle_speed_mode(),
        "theme-light" => w.invoke_set_theme(false),
        "theme-dark" => w.invoke_set_theme(true),
        "go-torrents" => w.set_active_tab(0),
        "go-following" => w.set_active_tab(1),
        "go-search" => w.set_active_tab(2),
        "go-settings" => w.set_active_tab(3),
        "go-calendar" => w.set_active_tab(4),
        "go-notices" => {
            w.set_active_tab(5);
            w.invoke_notices_opened();
        }
        "refresh-feeds" => w.invoke_refresh_feeds(),
        "downloader" => w.invoke_open_downloader(),
        "lock" => w.invoke_lock_now(),
        _ => {}
    }
}

fn wire_palette(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_palette_search(move |query| {
            let Some(w) = weak.upgrade() else { return };
            search_palette(&w, &shared, &query);
        });
    }
    let weak = window.as_weak();
    window.on_palette_run(move |id| {
        let Some(w) = weak.upgrade() else { return };
        run_entry(&w, &id);
    });
}

/// Change the view preferences, save them and redraw the list.
fn change_prefs(w: &Main, shared: &Arc<Shared>, change: impl FnOnce(&mut UiPrefs)) {
    let prefs = {
        let mut view = lock_view(shared);
        change(&mut view.prefs);
        view.prefs.clone()
    };
    persist_prefs(shared, w, &prefs);
    recompute_jobs(w, shared);
}

/// The tag chips of the editor: every tag, ticked when the filter names it.
fn editor_tags(shared: &Arc<Shared>, chosen: &[String]) -> ModelRc<TagChoice> {
    let rows: Vec<TagChoice> = lock_tags(shared)
        .names
        .iter()
        .map(|name| TagChoice {
            name: name.into(),
            on: chosen.contains(name),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// MiB as the GB text of the editor; empty for no limit.
fn size_text(mb: u64) -> String {
    if mb == 0 {
        return String::new();
    }
    let gb = format!("{:.3}", mb as f64 / 1024.0);
    gb.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// An empty box is 0 (no limit); anything that is not a size is refused.
fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim().replace(',', ".");
    if text.is_empty() {
        return Some(0);
    }
    let gb: f64 = text.parse().ok()?;
    (gb.is_finite() && gb >= 0.0).then(|| (gb * 1024.0).round() as u64)
}

/// Fill the editor from the saved filter called `name`, or from what the list
/// shows now for a new one.
fn open_editor(w: &Main, shared: &Arc<Shared>, name: &str) {
    let view = view_snapshot(shared);
    let filter = view
        .prefs
        .saved_filters
        .iter()
        .find(|f| f.name == name)
        .cloned()
        .unwrap_or_else(|| SavedFilter {
            status: view.prefs.status_filter.clone(),
            tags: Some(view.tag.clone())
                .filter(|t| !t.is_empty())
                .into_iter()
                .collect(),
            text: view.filter.clone(),
            ..SavedFilter::default()
        });
    let status = STATUSES
        .iter()
        .find(|(_, key)| *key == filter.status)
        .map_or("Any", |(label, _)| label);
    w.set_filter_original(filter.name.as_str().into());
    w.set_filter_name(filter.name.as_str().into());
    w.set_filter_status(status.into());
    w.set_filter_tags(editor_tags(shared, &filter.tags));
    w.set_filter_part(filter.text.as_str().into());
    w.set_filter_min(size_text(filter.min_mb).into());
    w.set_filter_max(size_text(filter.max_mb).into());
    let days = Some(filter.added_days).filter(|d| *d > 0);
    w.set_filter_days(days.map(|d| d.to_string()).unwrap_or_default().into());
    w.set_filter_error("".into());
    w.set_filter_editor_open(true);
}

/// Read the editor back; `Err` is the message to show in it.
fn edited_filter(w: &Main) -> Result<SavedFilter, &'static str> {
    let status = w.get_filter_status();
    let days = w.get_filter_days();
    let days = days.trim();
    Ok(SavedFilter {
        name: w.get_filter_name().into(),
        status: STATUSES
            .iter()
            .find(|(label, _)| *label == status.as_str())
            .map_or("all", |(_, key)| key)
            .to_owned(),
        tags: w
            .get_filter_tags()
            .iter()
            .filter(|t| t.on)
            .map(|t| t.name.into())
            .collect(),
        text: w.get_filter_part().trim().to_owned(),
        min_mb: parse_size(&w.get_filter_min()).ok_or("Sizes are numbers of GB, such as 1.5")?,
        max_mb: parse_size(&w.get_filter_max()).ok_or("Sizes are numbers of GB, such as 1.5")?,
        added_days: if days.is_empty() {
            0
        } else {
            days.parse().map_err(|_| "Days is a whole number")?
        },
    })
}

fn wire_filters(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_edit(move |name| {
            let Some(w) = weak.upgrade() else { return };
            open_editor(&w, &shared, &name);
        });
    }
    {
        let weak = window.as_weak();
        window.on_filter_tag_toggled(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let tags = w.get_filter_tags();
            if let Some(mut tag) = tags.row_data(index as usize) {
                tag.on = !tag.on;
                tags.set_row_data(index as usize, tag);
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_save(move || {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let original = w.get_filter_original();
            let result = edited_filter(&w).map_err(str::to_owned).and_then(|filter| {
                let mut prefs = view_snapshot(&shared).prefs;
                presets::save_filter(&mut prefs, filter, &original).map_err(|e| e.to_string())?;
                Ok(prefs)
            });
            match result {
                Ok(saved) => {
                    lock_view(&shared).tag.clear();
                    change_prefs(&w, &shared, |prefs| *prefs = saved);
                    true
                }
                Err(message) => {
                    w.set_filter_error(message.into());
                    false
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_apply(move |name| {
            let Some(w) = weak.upgrade() else { return };
            lock_view(&shared).tag.clear();
            change_prefs(&w, &shared, |prefs| {
                // A second click on the active filter switches it off.
                if prefs.active_filter == name.as_str() {
                    prefs.active_filter.clear();
                } else {
                    presets::apply_filter_name(prefs, &name);
                }
            });
        });
    }
    let weak = window.as_weak();
    let shared = shared.clone();
    window.on_filter_delete(move |name| {
        let Some(w) = weak.upgrade() else { return };
        change_prefs(&w, &shared, |prefs| presets::delete_filter(prefs, &name));
    });
}

fn wire_columns(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_columns_ask_name(move || {
            let Some(w) = weak.upgrade() else { return };
            let current = presets::current_columns(&view_snapshot(&shared).prefs);
            w.set_columns_name(current.into());
            w.set_columns_error("".into());
            w.set_columns_name_open(true);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_columns_save(move || {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let mut prefs = view_snapshot(&shared).prefs;
            match presets::save_columns(&mut prefs, &w.get_columns_name()) {
                Ok(()) => {
                    change_prefs(&w, &shared, |old| *old = prefs);
                    true
                }
                Err(e) => {
                    w.set_columns_error(e.to_string().into());
                    false
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_columns_apply(move |name| {
            let Some(w) = weak.upgrade() else { return };
            change_prefs(&w, &shared, |prefs| {
                presets::apply_columns(prefs, &name);
            });
        });
    }
    let weak = window.as_weak();
    let shared = shared.clone();
    window.on_columns_delete(move |name| {
        let Some(w) = weak.upgrade() else { return };
        change_prefs(&w, &shared, |prefs| presets::delete_columns(prefs, &name));
    });
}
