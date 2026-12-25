//! The download history and the approval inbox.

use crate::*;
use pixeltorrent::approvals;
use pixeltorrent::decision_log::LogEntry;

/// Most history rows the panel shows.
const HISTORY_ROWS: usize = 500;
/// The filter buttons of the history panel, as outcomes.
const FILTERS: [&str; 5] = ["", "download", "skipped", "waiting", "failed"];

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(Rc::new(VecModel::from(rows)))
}

fn date_and_time(ts: u64) -> String {
    let local = automation::local_unix(ts);
    format!(
        "{} {:02}:{:02}",
        pixeltorrent::stats::fmt_date(local),
        local % 86_400 / 3_600,
        local % 3_600 / 60
    )
}

fn history_row(entry: &LogEntry) -> HistoryRow {
    let (label, kind) = match entry.outcome.as_str() {
        "download" | "rule" => ("Downloaded", "download"),
        "waiting" => ("Waiting", "waiting"),
        "failed" => ("Failed", "failed"),
        _ => ("Skipped", "skipped"),
    };
    let mut meta = format!("{label} · {}", date_and_time(entry.at));
    if !entry.source.is_empty() {
        meta = format!("{meta} · {}", entry.source);
    }
    HistoryRow {
        title: entry.title.as_str().into(),
        meta: meta.into(),
        explanation: entry.explanation.as_str().into(),
        kind: kind.into(),
    }
}

fn show_history(w: &Main, store: &Store) {
    let tools = w.global::<Tools>();
    let filter = usize::try_from(tools.get_history_filter())
        .ok()
        .and_then(|i| FILTERS.get(i))
        .copied()
        .unwrap_or_default();
    match store.load_decision_log() {
        Ok(log) => tools.set_history(model(
            log.newest(filter, HISTORY_ROWS)
                .into_iter()
                .map(history_row)
                .collect(),
        )),
        Err(e) => report_error(w, "download history unreadable", e),
    }
}

/// Update the count on the Approvals button, and whichever panel is open.
pub fn refresh(w: &Main, store: &Store) {
    let tools = w.global::<Tools>();
    let inbox = match store.load_approvals() {
        Ok(inbox) => inbox,
        Err(e) => return report_error(w, "approval inbox unreadable", e),
    };
    let rows: Vec<ApprovalRow> = inbox
        .pending()
        .map(|a| {
            let mut meta = format!("Rule: {} · {}", a.rule_name, date_and_time(a.held_at));
            if let Some(show) = &a.series_title {
                meta = format!("{show} · {meta}");
            }
            ApprovalRow {
                id: i32::try_from(a.id).unwrap_or_default(),
                title: a.title.as_str().into(),
                meta: meta.into(),
                error: a.error.as_str().into(),
            }
        })
        .collect();
    tools.set_pending(i32::try_from(rows.len()).unwrap_or(i32::MAX));
    if tools.get_panel() == 5 {
        tools.set_approvals(model(rows));
    }
    if tools.get_panel() == 4 {
        show_history(w, store);
    }
}

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    let tools = window.global::<Tools>();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_open_history(move || {
            let Some(w) = weak.upgrade() else { return };
            w.global::<Tools>().set_panel(4);
            show_history(&w, &lock_store(&shared));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_filter_history(move || {
            let Some(w) = weak.upgrade() else { return };
            show_history(&w, &lock_store(&shared));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_open_approvals(move || {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            tools.set_error("".into());
            tools.set_panel(5);
            refresh(&w, &lock_store(&shared));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        tools.on_answer(move |id, approve| {
            let Some(w) = weak.upgrade() else { return };
            let tools = w.global::<Tools>();
            tools.set_error("".into());
            let store = lock_store(&shared);
            let id = u64::try_from(id).unwrap_or_default();
            match approvals::answer_release(&store, id, approve, rss::now_unix()) {
                Ok(title) if approve => {
                    w.set_status(format!("Downloading {title}").into());
                    // The worker fetches and adds it.
                    let _ = lock_requests(&shared)
                        .as_ref()
                        .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(None)).is_ok());
                }
                Ok(title) => w.set_status(format!("Dismissed {title}").into()),
                Err(e) => tools.set_error(e.message.into()),
            }
            // Item Details and the count follow the answer.
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }
}
