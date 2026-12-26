//! The command palette: every action and setting that Ctrl+K can find.

use crate::settings_search::{self, Desktop};

/// What an action needs before it can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Needs {
    Nothing,
    Torrents,
    Selected,
    OneSelected,
    Pausable,
    Resumable,
    QueueOrder,
    AppLock,
    Feeds,
    Compact,
}

struct Command {
    id: &'static str,
    title: &'static str,
    /// Keyboard shortcut, shown beside the title.
    hint: &'static str,
    words: &'static str,
    needs: Needs,
}

const fn command(
    id: &'static str,
    title: &'static str,
    hint: &'static str,
    words: &'static str,
    needs: Needs,
) -> Command {
    Command {
        id,
        title,
        hint,
        words,
        needs,
    }
}

#[rustfmt::skip]
const COMMANDS: &[Command] = &[
    command("add-file", "Add a torrent file", "Ctrl+O", "open new", Needs::Nothing),
    command("add-magnet", "Add a magnet link", "", "paste new url", Needs::Nothing),
    command("add-several", "Add several magnet links", "", "batch paste new", Needs::Nothing),
    command("pause", "Pause the selected torrents", "Ctrl+P", "stop", Needs::Pausable),
    command("resume", "Resume the selected torrents", "Ctrl+S", "start", Needs::Resumable),
    command("force-start", "Force start the selected torrent", "Ctrl+M", "queue now", Needs::OneSelected),
    command("recheck", "Recheck the selected torrents", "", "verify hash files", Needs::Selected),
    command("open-files", "Choose files of the selected torrent", "", "contents priority", Needs::OneSelected),
    command("move-up", "Move the selected torrent up the queue", "", "priority order", Needs::QueueOrder),
    command("move-down", "Move the selected torrent down the queue", "", "priority order", Needs::QueueOrder),
    command("move-top", "Move the selected torrents to the top of the queue", "", "priority order first", Needs::Selected),
    command("move-bottom", "Move the selected torrents to the bottom of the queue", "", "priority order last", Needs::Selected),
    command("save-torrent", "Save the selected torrent as a .torrent file", "", "export", Needs::OneSelected),
    command("remove", "Remove the selected torrents", "Delete", "forget", Needs::Selected),
    command("delete-data", "Remove the selected torrents and their files", "Shift+Delete", "delete data erase", Needs::Selected),
    command("select-all", "Select all shown torrents", "Ctrl+A", "everything", Needs::Torrents),
    command("filter", "Filter torrents by name", "Ctrl+F", "search find", Needs::Nothing),
    command("save-filter", "Save a filter", "", "sidebar new conditions", Needs::Nothing),
    command("save-columns", "Save the column layout", "", "preset table", Needs::Compact),
    command("resize-columns", "Resize columns to fit", "", "width auto table", Needs::Compact),
    command("reset-columns", "Reset columns", "", "default table", Needs::Compact),
    command("toggle-compact", "Switch between compact and expanded view", "", "layout list", Needs::Nothing),
    command("graph", "Show the speed graph", "", "download upload rate chart history", Needs::Nothing),
    command("speed-mode", "Switch reduced speed mode on or off", "", "limit throttle normal", Needs::Nothing),
    command("theme-light", "Use the light theme", "", "appearance colour color", Needs::Nothing),
    command("theme-dark", "Use the dark theme", "", "appearance colour color night", Needs::Nothing),
    command("go-torrents", "Go to Torrents", "", "tab page downloads", Needs::Nothing),
    command("go-following", "Go to Following", "", "tab page shows series", Needs::Nothing),
    command("go-calendar", "Go to Calendar", "", "tab page airing", Needs::Nothing),
    command("go-search", "Go to Search", "", "tab page releases", Needs::Nothing),
    command("go-notices", "Go to Notices", "", "tab page notifications errors", Needs::Nothing),
    command("go-settings", "Go to Settings", "", "tab page preferences options", Needs::Nothing),
    command("refresh-feeds", "Check the feeds now", "", "refresh rss poll update", Needs::Feeds),
    command("downloader", "Open the RSS Downloader", "", "rules automatic", Needs::Nothing),
    command("lock", "Lock the app", "", "privacy pin password", Needs::AppLock),
];

/// The state that decides which actions can run.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// Torrents in the list, whether or not the filters show them.
    pub torrents: usize,
    pub selected: usize,
    /// Every selected torrent is paused.
    pub selected_paused: bool,
    pub queue_order: bool,
    pub lock_enabled: bool,
    pub has_feeds: bool,
    pub compact: bool,
    pub saved_filters: Vec<String>,
    pub column_presets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub hint: String,
    /// Why it cannot run now; empty when it can.
    pub reason: String,
}

fn reason(needs: Needs, ctx: &Context) -> &'static str {
    let one = || match ctx.selected {
        0 => "Select a torrent first",
        1 => "",
        _ => "Select just one torrent",
    };
    match needs {
        Needs::Nothing => "",
        Needs::Torrents if ctx.torrents == 0 => "No torrents yet",
        Needs::Selected if ctx.selected == 0 => "Select a torrent first",
        Needs::OneSelected => one(),
        Needs::Pausable if ctx.selected == 0 => "Select a torrent first",
        Needs::Pausable if ctx.selected_paused => "Already paused",
        Needs::Resumable if ctx.selected == 0 => "Select a torrent first",
        Needs::Resumable if !ctx.selected_paused => "Not paused",
        Needs::QueueOrder if ctx.selected == 1 && !ctx.queue_order => "Sort by Queue first",
        Needs::QueueOrder => one(),
        Needs::AppLock if !ctx.lock_enabled => "Turn on App lock in Settings first",
        Needs::Feeds if !ctx.has_feeds => "Add a feed first",
        Needs::Compact if !ctx.compact => "Only in compact view",
        _ => "",
    }
}

/// Most results one search returns.
pub const LIMIT: usize = 60;

/// Entries matching every word of `query`, ignoring case, title matches first.
/// With no query, the actions that can run now come first; settings only show
/// once something is typed.
pub fn search(query: &str, ctx: &Context, desktop: Desktop) -> Vec<Entry> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    let has_all = |text: &str| terms.iter().all(|term| text.contains(term));
    // (rank, entry); lower ranks first, otherwise the order below is kept.
    let mut found: Vec<(u8, Entry)> = Vec::new();
    let mut add = |id: String, title: String, hint: &str, words: &str, why: &str| {
        let low = title.to_lowercase();
        if has_all(&format!("{low} {words}")) {
            let rank = if terms.is_empty() {
                u8::from(!why.is_empty())
            } else {
                u8::from(!has_all(&low))
            };
            found.push((
                rank,
                Entry {
                    id,
                    title,
                    hint: hint.to_owned(),
                    reason: why.to_owned(),
                },
            ));
        }
    };
    for c in COMMANDS {
        add(
            c.id.to_owned(),
            c.title.to_owned(),
            c.hint,
            c.words,
            reason(c.needs, ctx),
        );
    }
    for name in &ctx.saved_filters {
        add(
            format!("filter:{name}"),
            format!("Show filter: {name}"),
            "",
            "saved",
            "",
        );
    }
    let compact = reason(Needs::Compact, ctx);
    for name in &ctx.column_presets {
        add(
            format!("columns:{name}"),
            format!("Use columns: {name}"),
            "",
            "preset layout saved",
            compact,
        );
    }
    if !terms.is_empty() {
        for hit in settings_search::search(&query, desktop) {
            let section = settings_search::section_name(hit.section);
            found.push((
                2,
                Entry {
                    id: format!("setting:{}:{}", hit.section, hit.key),
                    title: format!("Setting: {}", hit.title),
                    hint: section.to_owned(),
                    reason: String::new(),
                },
            ));
        }
    }
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().take(LIMIT).map(|(_, e)| e).collect()
}
