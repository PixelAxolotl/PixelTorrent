//! One poll of the RSS feeds: fetch them, decide about every new release and
//! add what is wanted. The network is used with no lock held; the decisions are
//! made afterwards, on freshly loaded feeds, rules and shows, under one hold of
//! the engine and store locks. The decisions themselves live in
//! `pixeltorrent::series_poll`.

use super::*;
use pixeltorrent::approvals::{self, Approval, ApprovalState, Approvals};
use pixeltorrent::commands::is_magnet;
use pixeltorrent::decision_log::LogEntry;
use pixeltorrent::decisions::Decisions;
use pixeltorrent::history::{EpisodeRecord, HistoryNote};
use pixeltorrent::missing::{self, EpisodeCoverage, JobSnap, SavedJobAction};
use pixeltorrent::rss::FetchError;
use pixeltorrent::rules::Unmatched;
use pixeltorrent::series::{CandidateMatch, EpisodeState, ExplicitRequest, ExplicitState, Series};
use pixeltorrent::series_poll::{AddedJob, HoldPlan, SeriesPlan, UnownedAction};
use pixeltorrent::store::EpisodeHistoryEntry;
use pixeltorrent::{catch_up, show_download};
use std::collections::BTreeSet;

/// Feed id and item key.
type ItemKey = (String, String);
/// Feed id, item key, link and title: exactly this release.
type ExactItem = (String, String, String, String);
/// Series id and episode key.
type EpisodeId = (String, String);

fn item_key(item: &NewLink) -> ItemKey {
    (item.feed_id.clone(), item.key.clone())
}

fn exact_item(item: &NewLink) -> ExactItem {
    (
        item.feed_id.clone(),
        item.key.clone(),
        item.link.clone(),
        item.title.clone(),
    )
}

/// What a poll did, for the status line and the decision history.
struct Report<'a> {
    now: u64,
    problems: &'a mut Vec<String>,
    decisions: Vec<DecisionRecord>,
    /// Items to look at again in a later poll.
    unstaged: Vec<ItemKey>,
    /// Releases newly put in the approval inbox.
    held_for_approval: usize,
}

/// How a decision record names its outcome, action and reason.
struct Verdict<'a> {
    outcome: &'a str,
    action: &'a str,
    reason: &'a str,
}

fn verdict<'a>(outcome: &'a str, action: &'a str, reason: &'a str) -> Verdict<'a> {
    Verdict {
        outcome,
        action,
        reason,
    }
}

/// The show a decision was made for.
#[derive(Clone, Copy)]
struct Show<'a> {
    id: &'a str,
    title: &'a str,
}

impl<'a> Show<'a> {
    fn of(series: &'a Series) -> Self {
        Self {
            id: &series.id,
            title: &series.title,
        }
    }

    fn planned(plan: &'a SeriesPlan) -> Self {
        Self {
            id: &plan.series_id,
            title: &plan.series_title,
        }
    }
}

impl Report<'_> {
    /// Record a decision with the usual explanation of its reason. `winner` is
    /// the release that was taken instead.
    fn decided(
        &mut self,
        item: &NewLink,
        verdict: Verdict,
        show: Option<Show>,
        winner: Option<&str>,
    ) {
        let text =
            decisions::explain_reason(verdict.reason, &item.title, winner, show.map(|s| s.title));
        self.record(item, verdict, text, show, winner);
    }

    fn failed(&mut self, item: &NewLink, reason: &str, text: String, show: Option<Show>) {
        self.record(item, verdict("failed", "error", reason), text, show, None);
    }

    fn record(
        &mut self,
        item: &NewLink,
        verdict: Verdict,
        explanation: String,
        show: Option<Show>,
        winner: Option<&str>,
    ) {
        self.decisions.push(DecisionRecord {
            feed_id: item.feed_id.clone(),
            key: item.key.clone(),
            title: item.title.clone(),
            outcome: verdict.outcome.to_owned(),
            action: verdict.action.to_owned(),
            reason: verdict.reason.to_owned(),
            explanation,
            series_id: show.map(|s| s.id.to_owned()),
            series_title: show.map(|s| s.title.to_owned()),
            rule_name: None,
            winner_title: winner.map(str::to_owned),
            decided_at: self.now,
        });
    }

    /// Name the rule behind the latest decision.
    fn by_rule(&mut self, rule: &DownloadRule) {
        if let Some(record) = self.decisions.last_mut() {
            record.rule_name = Some(rule.name.clone());
        }
    }

    /// Let a later poll take this item.
    fn unstage(&mut self, item: &NewLink) {
        self.unstaged.push(item_key(item));
    }
}

/// What the feeds were fetched with.
struct Sources {
    feeds: Vec<Feed>,
    rules: Vec<DownloadRule>,
    /// False when the rules file is unreadable.
    rules_ok: bool,
    followed: Vec<Series>,
}

/// The new items of a poll, and the shows as they were when they came in.
struct Intake {
    pending: Vec<NewLink>,
    /// Working copy with this poll's queue and backfill changes.
    series: Vec<Series>,
    /// What is really on disk after the early saves. It tells changes the user
    /// made during the poll from changes made by the poll.
    snapshot: Vec<Series>,
    /// Shows whose early save failed: the final save tries them again.
    unsaved_ids: Vec<String>,
    decision_log: Decisions,
    /// Items that came from the feeds just now.
    live_keys: HashSet<ItemKey>,
    /// Items that are only here because a show was followed.
    follow_only_keys: HashSet<ItemKey>,
    /// Just-followed shows whose cached releases were offered.
    scanned_ids: Vec<String>,
    backfill: HashSet<ExactItem>,
}

impl Intake {
    /// Offered from the cache only. A live item never counts, even when a cache
    /// copy shares its exact identity: it comes again when unstaged.
    fn is_backfill(&self, item: &NewLink) -> bool {
        self.backfill.contains(&exact_item(item)) && !self.live_keys.contains(&item_key(item))
    }
}

/// The .torrent files fetched for this poll. Magnet links need none.
struct Fetched<'a> {
    /// Best release of an episode first, so it is the one taken.
    ready: Vec<(&'a NewLink, Option<Vec<u8>>)>,
    /// Not fetched: catch-up has not reached them yet.
    paced: Vec<&'a NewLink>,
    /// Not fetched because the VPN is away: no failed attempt.
    gated: Vec<&'a NewLink>,
    /// By link, for expired holds.
    holds: HashMap<String, Vec<u8>>,
    /// By link, for episodes the user asked for.
    explicit: HashMap<String, Vec<u8>>,
    /// Links that failed, and whether for good.
    explicit_failed: HashMap<String, bool>,
    /// By link, for releases the user approved.
    approved: HashMap<String, Vec<u8>>,
    approved_failed: HashMap<String, String>,
    /// Some release was approved and is not downloaded yet.
    any_approved: bool,
}

/// Poll every feed. Returns the answer for a manual refresh, unless the rules
/// could not be read.
pub fn poll(shared: &Arc<Shared>, problems: &mut Vec<String>) -> Option<String> {
    let now = rss::now_unix();
    let mut report = Report {
        now,
        problems,
        decisions: Vec::new(),
        unstaged: Vec::new(),
        held_for_approval: 0,
    };
    let sources = load_sources(shared, report.problems);
    // A corrupt rules file fails closed: without rules no match is trustworthy,
    // and the legacy feed fields must not decide alone.
    let results = if sources.rules_ok {
        rss::fetch_all_following(
            &*shared.http,
            &sources.feeds,
            &sources.rules,
            &sources.followed,
            now,
        )
    } else {
        Vec::new()
    };

    let Gathered {
        intake,
        fetch_errors,
        auto_followed,
    } = gather(shared, &sources.feeds, results, now, report.problems);
    for text in auto_followed {
        tray_notify(shared, "Following from your calendar", &text, false);
        post_status(shared, text);
    }
    let failed_feeds: HashSet<&str> = fetch_errors.iter().map(|(id, _)| id.as_str()).collect();
    let answer = sources
        .rules_ok
        .then(|| commands::refresh_result(sources.feeds.len(), failed_feeds.len()));
    for (feed_id, e) in &fetch_errors {
        report.problems.push(format!("feed {feed_id}: {e}"));
    }

    let expired_holds = series_poll::expired_hold_plans(&intake.series, now);
    let fetched = fetch_torrents(shared, &sources.feeds, &intake, &expired_holds, &mut report);
    let has_work = !fetched.ready.is_empty()
        || !fetched.paced.is_empty()
        || !expired_holds.is_empty()
        || fetched.any_approved
        || series_poll::requests_pending_phase(&intake.series)
        || intake.snapshot.iter().any(|s| s.backfill);
    if has_work || !series_poll::final_save_ids(&intake.unsaved_ids, &[], has_work).is_empty() {
        download_wanted(shared, &sources, &intake, fetched, &mut report);
    }

    if !report.decisions.is_empty() {
        let records = std::mem::take(&mut report.decisions);
        save_records(&lock_store(shared), records, report.problems);
    }
    if report.held_for_approval > 0 {
        let text = match report.held_for_approval {
            1 => "1 release is waiting for your approval".to_owned(),
            n => format!("{n} releases are waiting for your approval"),
        };
        tray_notify(shared, "Approval needed", &text, false);
        post_status(shared, text);
    }
    if !report.unstaged.is_empty() {
        let store = lock_store(shared);
        for (feed_id, key) in &report.unstaged {
            if let Err(e) = rss::unstage_key(&store, feed_id, key) {
                report.problems.push(format!("feed {feed_id}: save: {e}"));
            }
        }
    }
    answer
}

/// Keep the latest decision per feed item and add to the history. Both are
/// read again here, so an answer given in the window during the poll stays.
fn save_records(store: &Store, records: Vec<DecisionRecord>, problems: &mut Vec<String>) {
    match store.load_decision_log() {
        Ok(mut log) => {
            let mut added = false;
            for record in &records {
                added |= log.record(LogEntry::from(record));
            }
            if added {
                if let Err(e) = store.save_decision_log(&log) {
                    problems.push(format!("decision history: save: {e}"));
                }
            }
        }
        Err(e) => problems.push(format!("decision history: {e}")),
    }
    let mut latest = store.load_decisions().unwrap_or_default();
    latest.retain_cached(&store.load_all_entry_caches().unwrap_or_default());
    for record in records.into_iter().filter(|r| !r.feed_id.is_empty()) {
        latest.put(record);
    }
    if let Err(e) = store.save_decisions(&latest) {
        problems.push(format!("decisions: save: {e}"));
    }
}

fn load_sources(shared: &Arc<Shared>, problems: &mut Vec<String>) -> Sources {
    let store = lock_store(shared);
    // Migrate legacy per-feed fields before matching, so the legacy fallback
    // only ever sees converted feeds.
    if let Err(e) = commands::migrate_feed_rules(&store) {
        problems.push(format!("rule migration failed: {}", e.message));
    }
    let feeds = store.load_feeds().unwrap_or_default();
    let rules = store.load_rules();
    if let Err(e) = &rules {
        problems.push(format!("rules unreadable: {e}"));
    }
    Sources {
        feeds,
        rules_ok: rules.is_ok(),
        rules: rules.unwrap_or_default(),
        followed: store.load_series().unwrap_or_default(),
    }
}

struct Gathered {
    intake: Intake,
    /// Feed id and message.
    fetch_errors: Vec<(String, String)>,
    /// A notice for each show the calendar followed on its own.
    auto_followed: Vec<String>,
}

/// Take in what the feeds brought, and add the queued and cached releases of
/// followed shows.
fn gather(
    shared: &Arc<Shared>,
    feeds: &[Feed],
    results: Vec<Result<rss::FetchedFeed, String>>,
    now: u64,
    problems: &mut Vec<String>,
) -> Gathered {
    let store = lock_store(shared);
    let (new_items, fetch_errors) = rss::commit_results(&store, feeds, results, now);
    let live_keys: HashSet<ItemKey> = new_items.iter().map(item_key).collect();
    // Before the shows are loaded, so this same poll takes what was just queued.
    let (auto_followed, errors) = pixeltorrent::calendar::auto_follow(&store, now);
    problems.extend(errors);

    let mut series = store.load_series().unwrap_or_default();
    let before = series.clone();
    let mut unsaved_ids: Vec<String> = Vec::new();
    for i in series_poll::prune_orphan_follow_queue(&mut series, feeds) {
        if let Err(e) = store.upsert_series(&series[i]) {
            problems.push(format!("series queue: {e}"));
            unsaved_ids.push(series[i].id.clone());
        }
    }
    // Just-followed shows also take the cached releases (the followed episode
    // and earlier ones). The backfill flag is not saved here: it clears in the
    // locked phase for every scanned show, so a failed load there loses nothing.
    let caches = store.load_all_entry_caches().unwrap_or_default();
    let (cached_items, scanned) =
        series_poll::backfill_links(&mut series, feeds, &caches, &new_items);
    let scanned_ids: Vec<String> = scanned.iter().map(|&i| series[i].id.clone()).collect();
    let queued_keys = before
        .iter()
        .flat_map(|s| &s.follow_queue)
        .map(|p| (p.feed_id.clone(), p.key.clone()));
    let follow_only_keys = queued_keys
        .chain(cached_items.iter().map(item_key))
        .collect();
    let backfill = cached_items.iter().map(exact_item).collect();
    let snapshot = series_poll::reload_poll_snapshot(&store, before);

    let mut pending = new_items;
    pending.extend(cached_items);
    pending.extend(series_poll::follow_queue_links(&series, feeds));
    let mut seen = HashSet::new();
    pending.retain(|item| seen.insert(item_key(item)));
    let mut decision_log = store.load_decisions().unwrap_or_default();
    decision_log.retain_cached(&caches);
    let intake = Intake {
        pending,
        series,
        snapshot,
        unsaved_ids,
        decision_log,
        live_keys,
        follow_only_keys,
        scanned_ids,
        backfill,
    };
    Gathered {
        intake,
        fetch_errors,
        auto_followed,
    }
}

/// Fetch every .torrent file this poll may need. What to do with them is
/// decided again under the lock.
fn fetch_torrents<'a>(
    shared: &Arc<Shared>,
    feeds: &[Feed],
    intake: &'a Intake,
    expired_holds: &[HoldPlan],
    report: &mut Report,
) -> Fetched<'a> {
    let mut fetched = Fetched {
        ready: Vec::new(),
        paced: Vec::new(),
        gated: Vec::new(),
        holds: HashMap::new(),
        explicit: HashMap::new(),
        explicit_failed: HashMap::new(),
        approved: HashMap::new(),
        approved_failed: HashMap::new(),
        any_approved: false,
    };
    let (due, turns) = catch_up::split(&intake.series, feeds, &intake.pending, report.now);
    // Everything certain to be wanted is fetched up front, hosts side by side.
    // Catch-up releases are not: whether one is needed depends on the last.
    let approved = lock_store(shared).load_approvals().unwrap_or_default();
    let explicit = explicit_links(shared, &intake.series);
    let wanted: BTreeSet<&str> = approved
        .approved()
        .map(|item| item.link.as_str())
        .chain(due.iter().map(|item| item.link.as_str()))
        .chain(expired_holds.iter().map(|hold| hold.link.as_str()))
        .chain(explicit.iter().map(String::as_str))
        .filter(|link| !is_magnet(link))
        .collect();
    let mut files = Prefetched {
        shared,
        files: shared
            .torrent_http
            .fetch_torrents(&wanted.into_iter().collect::<Vec<_>>()),
    };
    for item in approved.approved() {
        fetched.any_approved = true;
        if is_magnet(&item.link) {
            continue;
        }
        match files.take(&item.link) {
            None => {}
            Some(Ok(bytes)) => {
                fetched.approved.insert(item.link.clone(), bytes);
            }
            Some(Err(e)) => {
                fetched.approved_failed.insert(item.link.clone(), e.message);
            }
        }
    }
    for item in due {
        fetch_item(&mut files, item, &mut fetched, report);
    }
    for show in turns {
        let later = show.run(|item| fetch_item(&mut files, item, &mut fetched, report));
        fetched.paced.extend(later);
    }
    for hold in expired_holds.iter().filter(|h| !is_magnet(&h.link)) {
        match files.take(&hold.link) {
            None => {}
            Some(Ok(bytes)) => {
                fetched.holds.insert(hold.link.clone(), bytes);
            }
            Some(Err(e)) => report.problems.push(format!("series hold: {}", e.message)),
        }
    }
    for link in explicit {
        match files.take(&link) {
            // Neither fetched nor failed: the request waits.
            None => {}
            Some(Ok(bytes)) => {
                fetched.explicit.insert(link, bytes);
            }
            Some(Err(e)) => {
                report
                    .problems
                    .push(format!("series explicit download: {}", e.message));
                fetched.explicit_failed.insert(link, e.is_permanent());
            }
        }
    }
    // Best first; with ranked groups, the better group of two equal releases.
    fetched.ready.sort_by_cached_key(|(item, _)| {
        let feed_url = series_poll::feed_url_of(feeds, &item.feed_id);
        match series_poll::owning_series(&intake.series, feed_url, &item.title) {
            Some(i) => catch_up::preference(&intake.series[i], &item.title),
            None => (std::cmp::Reverse(following::release_rank(&item.title)), 0),
        }
    });
    fetched
}

/// The .torrent files fetched ahead, and a way to get one that was not.
struct Prefetched<'s> {
    shared: &'s Arc<Shared>,
    files: HashMap<String, Result<Vec<u8>, FetchError>>,
}

impl Prefetched<'_> {
    /// `None` when the VPN is away: not a failed attempt.
    fn take(&mut self, link: &str) -> Option<Result<Vec<u8>, FetchError>> {
        if let Some(answer) = self.files.get(link) {
            if matches!(answer, Err(e) if e.message == rss::WAITING_FOR_VPN) {
                return None;
            }
            return Some(answer.clone());
        }
        let answer = self.shared.torrent_http.fetch_torrent_unless_gated(link)?;
        self.files.insert(link.to_owned(), answer.clone());
        Some(answer)
    }
}

/// Fetch one release's .torrent file. False when there is nothing to add.
fn fetch_item<'a>(
    files: &mut Prefetched,
    item: &'a NewLink,
    fetched: &mut Fetched<'a>,
    report: &mut Report,
) -> bool {
    if is_magnet(&item.link) {
        fetched.ready.push((item, None));
        return true;
    }
    match files.take(&item.link) {
        None => {
            fetched.gated.push(item);
            report.unstage(item);
            false
        }
        Some(Ok(bytes)) => {
            fetched.ready.push((item, Some(bytes)));
            true
        }
        Some(Err(e)) => {
            report
                .problems
                .push(format!("feed {}: {}", item.feed_id, e.message));
            report.unstage(item);
            let verdict = verdict("failed", "error", "torrent-fetch-failed");
            report.decided(item, verdict, None, None);
            false
        }
    }
}

fn history_records(store: &Store) -> Vec<EpisodeRecord> {
    match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(history) => history.records,
        _ => Vec::new(),
    }
}

/// The .torrent links of requested episodes that still have to be downloaded.
fn explicit_links(shared: &Arc<Shared>, series: &[Series]) -> Vec<String> {
    let jobs = jobs_snapshot(&lock_engine(shared));
    let records = history_records(&lock_store(shared));
    let needs_file = |s: &Series, r: &ExplicitRequest| {
        r.state == ExplicitState::Queued
            && !is_magnet(&r.link)
            && (r.failed_job_id.is_empty()
                || missing::saved_job_action(&r.failed_job_id, &jobs) == SavedJobAction::Readd)
            && !matches!(
                missing::episode_coverage(s, &records, &jobs, &r.episode_key),
                EpisodeCoverage::Downloaded | EpisodeCoverage::InProgress
            )
    };
    let mut links: Vec<String> = Vec::new();
    for s in series {
        for r in &s.explicit_requests {
            if !links.contains(&r.link) && needs_file(s, r) {
                links.push(r.link.clone());
            }
        }
    }
    links
}

/// The locked phase: one version of the feeds, rules and shows from here on,
/// freshly loaded, with only this poll's failed early saves reapplied. The
/// locks stay held until after the final save, so nothing changes underneath.
fn download_wanted(
    shared: &Arc<Shared>,
    sources: &Sources,
    intake: &Intake,
    mut fetched: Fetched,
    report: &mut Report,
) {
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    let settings = store.load_settings().unwrap_or_default();
    let current = match series_poll::reload_current(
        &store,
        &intake.snapshot,
        &intake.series,
        &intake.unsaved_ids,
        sources.rules_ok,
    ) {
        Ok(current) => current,
        Err(e) => {
            report.problems.push(format!("feeds, rules and shows: {e}"));
            report.unstaged.extend(intake.pending.iter().map(item_key));
            return;
        }
    };
    fetched
        .ready
        .retain(|(item, _)| current.has_feed(&item.feed_id));
    // Stopping a catch-up (or choosing again) during the fetch takes releases
    // out of the queue: those that are only here because they were queued go.
    let dropped = |item: &NewLink| {
        !intake.live_keys.contains(&item_key(item))
            && !intake.backfill.contains(&exact_item(item))
            && queued_in(&intake.snapshot, item)
            && !queued_in(&current.working, item)
    };
    fetched.ready.retain(|(item, _)| !dropped(item));
    fetched.paced.retain(|item| !dropped(item));
    let had_jobs = jobs_snapshot(&engine).into_iter().map(|j| j.id).collect();
    let (inbox, inbox_ok) = match store.load_approvals() {
        Ok(inbox) => (inbox, true),
        Err(e) => {
            report.problems.push(format!("approval inbox: {e}"));
            (Approvals::default(), false)
        }
    };
    let mut downloads = Downloads {
        shared,
        engine: &mut engine,
        store: &store,
        settings,
        sources,
        intake,
        report,
        feeds: current.feeds,
        rules: current.rules,
        shows: current.working,
        dirty: current.early_changed.into_iter().collect(),
        fired_rules: HashSet::new(),
        handled: HashSet::new(),
        taken: HashSet::new(),
        waiting: HashSet::new(),
        records: Vec::new(),
        notes: Vec::new(),
        had_jobs,
        inbox_before: inbox.clone(),
        inbox,
        inbox_ok,
        moved_holds: Vec::new(),
        newly_held: Vec::new(),
    };
    downloads.finish_backfill(&fetched.gated);
    // Requests first, with their stored links, so a better automatic release in
    // this same poll cannot take a chosen episode's place.
    downloads.take_requests(&fetched);
    downloads.take_approved(&fetched);
    for item in &fetched.paced {
        if let Some(plan) = series_poll::plan_for_item(
            &downloads.shows,
            &downloads.feeds,
            item,
            downloads.report.now,
        ) {
            // The limit may have been switched off during the fetch.
            if downloads.shows[plan.series_index].catch_up.is_some() {
                downloads.pace(item, &plan);
            } else {
                downloads.report.unstage(item);
            }
        }
    }
    for (item, bytes) in &fetched.ready {
        downloads.take_item(item, bytes.as_deref());
    }
    downloads.take_expired_holds(&fetched.holds);
    downloads.save(&fetched.ready);
}

struct Downloads<'a, 'p> {
    shared: &'a Arc<Shared>,
    engine: &'a mut Engine<PeerSession>,
    store: &'a Store,
    settings: Settings,
    sources: &'a Sources,
    intake: &'a Intake,
    report: &'a mut Report<'p>,
    feeds: Vec<Feed>,
    rules: Vec<DownloadRule>,
    shows: Vec<Series>,
    /// Indices of the shows to save.
    dirty: HashSet<usize>,
    /// Rules with a cooldown that already took something in this poll.
    fired_rules: HashSet<String>,
    handled: HashSet<ItemKey>,
    /// Episodes a request took, or still waits for: closed to other releases.
    taken: HashSet<EpisodeId>,
    /// Episodes with a waiting request.
    waiting: HashSet<EpisodeId>,
    records: Vec<EpisodeRecord>,
    notes: Vec<HistoryNote>,
    /// Jobs there before this poll: show settings are for new ones only.
    had_jobs: HashSet<String>,
    inbox: Approvals,
    inbox_before: Approvals,
    /// False when the inbox is unreadable: it is then left alone, and releases
    /// that need an answer wait.
    inbox_ok: bool,
    /// Expired holds moved to the inbox, to put back if it cannot be saved.
    moved_holds: Vec<(usize, String, EpisodeState)>,
    /// Feed items newly put in the inbox.
    newly_held: Vec<ItemKey>,
}

impl Downloads<'_, '_> {
    /// One Follow means one scan of the cache: clear the flag before any
    /// intake, and queue what could not be fetched for the next poll.
    fn finish_backfill(&mut self, gated: &[&NewLink]) {
        self.dirty.extend(series_poll::clear_scanned_backfill(
            &mut self.shows,
            &self.intake.snapshot,
            &self.intake.scanned_ids,
        ));
        for item in gated {
            if !self.intake.is_backfill(item) {
                continue;
            }
            let plan = series_poll::plan_for_item(&self.shows, &self.feeds, item, self.report.now);
            if let Some(plan) = plan {
                self.queue_for_later(plan.series_index, item);
            }
        }
    }

    fn queue_for_later(&mut self, index: usize, item: &NewLink) {
        if series_poll::queue_held_back_item(&mut self.shows[index], item) {
            self.dirty.insert(index);
        }
    }

    /// Download the episodes the user asked for. The decisions are made in
    /// `series_poll::process_explicit_requests`.
    fn take_requests(&mut self, fetched: &Fetched) {
        let jobs = jobs_snapshot(self.engine);
        self.dirty.extend(missing::drop_unneeded_batches(
            self.store,
            &mut self.shows,
            &jobs,
        ));
        let records = history_records(self.store);
        let (engine, settings) = (&mut *self.engine, &self.settings);
        let outcome = series_poll::process_explicit_requests(
            &mut self.shows,
            &fetched.explicit,
            &fetched.explicit_failed,
            &records,
            &jobs,
            self.report.now,
            &mut |series, request, bytes| {
                add_requested(engine, settings, &jobs, series, request, bytes)
            },
        );
        self.dirty.extend(outcome.dirty);
        for added in &outcome.added {
            let index = added.series_index;
            let show_id = &self.shows[index].id;
            self.taken.extend(
                added
                    .decision
                    .keys
                    .iter()
                    .map(|key| (show_id.clone(), key.clone())),
            );
            self.add_history(index, &added.decision, &added.job_id, &added.title);
            self.apply_show_settings(index, &added.job_id);
            let show = Show::of(&self.shows[index]);
            self.report.decided(
                &requested_item(&added.feed_id, &added.title, &added.link),
                verdict(
                    "download",
                    decisions::action_label(added.decision.action),
                    &added.decision.reason,
                ),
                Some(show),
                None,
            );
            let title = self.shows[index].title.clone();
            self.copy_show_tags(&title, &added.job_id);
            self.note_source(&added.job_id, &added.feed_id, &added.title);
        }
        for failed in &outcome.failed {
            let show = Show::of(&self.shows[failed.series_index]);
            self.report
                .problems
                .push(format!("series {}: {}", show.title, failed.reason_text));
            self.report.failed(
                &requested_item(&failed.feed_id, &failed.title, &failed.link),
                &failed.reason_code,
                failed.reason_text.clone(),
                Some(show),
            );
        }
        self.taken.extend(outcome.deferred.iter().cloned());
        self.waiting.extend(outcome.deferred);
        // Still-queued requests also hold back automatic releases covering
        // their episodes this poll.
        for show in &self.shows {
            let queued = show
                .explicit_requests
                .iter()
                .filter(|r| r.state == ExplicitState::Queued);
            self.waiting
                .extend(queued.map(|r| (show.id.clone(), r.episode_key.clone())));
        }
    }

    /// Decide about one release from a feed, the cache or the follow queue.
    fn take_item(&mut self, item: &NewLink, bytes: Option<&[u8]>) {
        let now = self.report.now;
        let rule = rules::matching_rule_available(
            &self.rules,
            &item.feed_id,
            &item.title,
            now,
            &self.fired_rules,
        )
        .cloned();
        let Some(mut plan) = series_poll::plan_for_item(&self.shows, &self.feeds, item, now) else {
            self.take_unowned(item, bytes, rule);
            return;
        };
        if series_poll::release_covers_waiting(
            &plan.decision.parsed,
            &plan.series_id,
            &self.waiting,
        ) {
            self.hold_back(item, &plan);
            return;
        }
        // An explicit choice made earlier in this poll wins over even a better
        // automatic release.
        if series_poll::decision_covered_by(&plan.decision, &plan.series_id, &self.taken) {
            plan.decision.action = JobAction::Ignore;
            plan.decision.reason = "duplicate".to_owned();
        }
        let index = plan.series_index;
        let reason = plan.decision.reason.as_str();
        match plan.decision.action {
            // Recorded for now, no download.
            JobAction::Hold => {
                record_episode(
                    &mut self.shows[index],
                    &plan.decision,
                    "",
                    &item.title,
                    &item.link,
                    now,
                );
                self.dirty.insert(index);
                self.handled.insert(item_key(item));
                self.report.decided(
                    item,
                    verdict("waiting", "hold", reason),
                    Some(Show::planned(&plan)),
                    None,
                );
            }
            JobAction::Ignore => {
                self.handled.insert(item_key(item));
                let episodes = &self.shows[index].episodes;
                let winner = plan
                    .decision
                    .keys
                    .iter()
                    .find_map(|key| episodes.get(key))
                    .map(|episode| episode.title.as_str())
                    .filter(|title| *title != item.title);
                self.report.decided(
                    item,
                    verdict("skipped", "ignore", reason),
                    Some(Show::planned(&plan)),
                    winner,
                );
            }
            JobAction::Add
                if catch_up::holds_back(&self.shows[index], &plan.decision.episodes, now) =>
            {
                self.pace(item, &plan);
            }
            JobAction::Add | JobAction::Upgrade => {
                let asked = self.newly_held.len();
                let known = self.in_inbox(&plan);
                if !self.inbox_takes(item, Some(&plan)) {
                    self.download_episode(item, bytes, rule.as_ref(), &plan);
                } else if self.newly_held.len() > asked && !known {
                    // Each release put in the inbox uses a turn too, or the
                    // whole back catalogue would be asked about at once.
                    self.count_catch_up(index, &plan.decision);
                }
            }
        }
    }

    /// An older episode whose turn has not come stays queued for a later day.
    fn pace(&mut self, item: &NewLink, plan: &SeriesPlan) {
        self.queue_for_later(plan.series_index, item);
        self.report.decided(
            item,
            verdict("waiting", "hold", "catch-up"),
            Some(Show::planned(plan)),
            None,
        );
    }

    /// Another release of these episodes already waits for an answer.
    fn in_inbox(&self, plan: &SeriesPlan) -> bool {
        self.inbox.items.iter().any(|a| {
            a.state == ApprovalState::Pending
                && a.series_id.as_deref() == Some(plan.series_id.as_str())
                && pixeltorrent::release::parse(&a.title).season_episodes
                    == plan.decision.parsed.season_episodes
        })
    }

    /// An automatic download of an older episode uses one of today's turns.
    fn count_catch_up(&mut self, index: usize, decision: &CandidateMatch) {
        if decision.action != JobAction::Add {
            return;
        }
        if let Some(catch_up) = self.shows[index].catch_up.as_mut() {
            catch_up.record(&decision.episodes, self.report.now);
            self.dirty.insert(index);
        }
    }

    /// Give a new job the show's speed group, seeding goals and priority.
    fn apply_show_settings(&mut self, index: usize, job_id: &str) {
        if self.had_jobs.contains(job_id) {
            return;
        }
        let show = &self.shows[index];
        if let Err(e) = show_download::apply(self.engine, job_id, &show.download) {
            self.report
                .problems
                .push(format!("series {}: {e}", show.title));
        }
        if !show.download.speed_group.is_empty() {
            crate::automation_ui::queue_group(self.shared, job_id, &show.download.speed_group);
        }
    }

    /// A release covering an episode with a waiting request stays unconsumed.
    fn hold_back(&mut self, item: &NewLink, plan: &SeriesPlan) {
        if self.intake.is_backfill(item) {
            self.queue_for_later(plan.series_index, item);
        }
        self.report.unstage(item);
        self.report.decided(
            item,
            verdict("waiting", "ignore", "waiting-request"),
            Some(Show::planned(plan)),
            None,
        );
    }

    fn download_episode(
        &mut self,
        item: &NewLink,
        bytes: Option<&[u8]>,
        rule: Option<&DownloadRule>,
        plan: &SeriesPlan,
    ) {
        // The show's folder wins over the matched rule's.
        let folder = if plan.folder.trim().is_empty() {
            rule.map(|r| r.rule_dir.as_str())
        } else {
            Some(plan.folder.as_str())
        };
        let dir = commands::resolve_save_dir(&self.settings, folder);
        let layout = self.settings.ui.layout();
        let show = Show::planned(plan);
        match add_release(self.engine, &self.settings, &item.link, bytes, &dir, layout) {
            Ok(job_id) => {
                let index = plan.series_index;
                record_episode(
                    &mut self.shows[index],
                    &plan.decision,
                    &job_id,
                    &item.title,
                    &item.link,
                    self.report.now,
                );
                self.add_history(index, &plan.decision, &job_id, &item.title);
                self.dirty.insert(index);
                self.count_catch_up(index, &plan.decision);
                self.apply_show_settings(index, &job_id);
                self.handled.insert(item_key(item));
                self.report.decided(
                    item,
                    verdict(
                        "download",
                        decisions::action_label(plan.decision.action),
                        &plan.decision.reason,
                    ),
                    Some(show),
                    None,
                );
                if let Some(rule) = rule {
                    self.start_rule_cooldown(rule);
                }
                self.copy_show_tags(&plan.series_title, &job_id);
                self.note_source(&job_id, &item.feed_id, &item.title);
            }
            Err(e) => {
                self.report
                    .problems
                    .push(format!("series {}: {e}", plan.series_title));
                self.add_failed(item, &e, Some(show));
            }
        }
    }

    /// No followed show owns this item (any more): only a rule can take it.
    fn take_unowned(&mut self, item: &NewLink, bytes: Option<&[u8]>, rule: Option<DownloadRule>) {
        // A show removed, paused or out of scope during the fetch: work that
        // exists only because of Follow drops, and a live item is left unseen.
        match series_poll::unowned_action_for(
            &self.sources.followed,
            &self.sources.feeds,
            item,
            &self.intake.live_keys,
            &self.intake.follow_only_keys,
            rule.is_some(),
        ) {
            UnownedAction::DropHandled => {
                self.not_followed(item);
                return;
            }
            UnownedAction::DropUnstaged => {
                self.skip_unstaged(item, "no-rule");
                return;
            }
            UnownedAction::LegacyRules => {}
        }
        let Some(rule) = rule else {
            match rules::why_unmatched(
                &self.sources.rules,
                &self.rules,
                &item.feed_id,
                &item.title,
                self.report.now,
            ) {
                Unmatched::Cooldown => self.skip_unstaged(item, "rule-cooldown"),
                Unmatched::RuleChanged => self.skip_unstaged(item, "no-rule"),
                Unmatched::NoRule => self.not_followed(item),
            }
            return;
        };
        if self.inbox_takes(item, None) {
            return;
        }
        // The rule's folder and layout win over the global ones.
        let dir = commands::rule_save_dir(&self.settings, Some(&rule));
        let layout = rule.layout.resolve(self.settings.ui.layout());
        match add_release(self.engine, &self.settings, &item.link, bytes, &dir, layout) {
            Ok(job_id) => {
                self.note_source(&job_id, &item.feed_id, &item.title);
                self.handled.insert(item_key(item));
                self.report
                    .decided(item, verdict("rule", "add", "rule"), None, None);
                self.report.by_rule(&rule);
                self.start_rule_cooldown(&rule);
            }
            Err(e) => {
                self.report
                    .problems
                    .push(format!("feed {}: {e}", item.feed_id));
                self.add_failed(item, &e, None);
            }
        }
    }

    /// True when this release, which would be downloaded now, is left to the
    /// approval inbox: a rule asks first, or the user already answered.
    fn inbox_takes(&mut self, item: &NewLink, plan: Option<&SeriesPlan>) -> bool {
        let asking = approvals::rule_asking(&self.rules, Some(&item.feed_id), &item.title).cloned();
        if !self.inbox_ok {
            if asking.is_some() {
                self.report.unstage(item);
            }
            return asking.is_some();
        }
        let known = self.inbox.find(&item.feed_id, &item.key, &item.link);
        match known.map(|a| a.state) {
            Some(ApprovalState::Dismissed) => {
                self.handled.insert(item_key(item));
                let show = plan.map(Show::planned);
                self.report
                    .decided(item, verdict("skipped", "ignore", "dismissed"), show, None);
                return true;
            }
            Some(ApprovalState::Pending | ApprovalState::Approved) => {
                self.handled.insert(item_key(item));
                return true;
            }
            Some(ApprovalState::Added) if asking.is_some() => {
                self.handled.insert(item_key(item));
                return true;
            }
            _ => {}
        }
        let Some(rule) = asking else {
            return false;
        };
        let show = plan.map(Show::planned);
        self.inbox.hold(waiting_approval(
            &item.feed_id,
            &item.key,
            &item.title,
            &item.link,
            &rule,
            show,
            self.report.now,
        ));
        self.newly_held.push(item_key(item));
        self.report.held_for_approval += 1;
        self.handled.insert(item_key(item));
        self.report.decided(
            item,
            verdict("waiting", "hold", "needs-approval"),
            show,
            None,
        );
        self.report.by_rule(&rule);
        if rules::rule_due(&rule, self.report.now) {
            self.start_rule_cooldown(&rule);
        }
        true
    }

    /// Download what the user approved in the inbox.
    fn take_approved(&mut self, fetched: &Fetched) {
        if !self.inbox_ok {
            return;
        }
        let waiting: Vec<Approval> = self.inbox.approved().cloned().collect();
        for wanted in waiting {
            let bytes = fetched.approved.get(&wanted.link).map(Vec::as_slice);
            let index = wanted
                .series_id
                .as_ref()
                .and_then(|id| self.shows.iter().position(|s| &s.id == id));
            let item = requested_item(&wanted.feed_id, &wanted.title, &wanted.link);
            let item = NewLink {
                key: wanted.key.clone(),
                ..item
            };
            if bytes.is_none() && !is_magnet(&wanted.link) {
                // Not fetched yet (VPN away, or approved during the fetch).
                if let Some(e) = fetched.approved_failed.get(&wanted.link) {
                    self.approval_failed(&wanted, &item, e);
                }
                continue;
            }
            let rule = self.rules.iter().find(|r| r.id == wanted.rule_id).cloned();
            let folder = index
                .map(|i| self.shows[i].folder.as_str())
                .filter(|f| !f.trim().is_empty())
                .or(rule.as_ref().map(|r| r.rule_dir.as_str()));
            let dir = commands::resolve_save_dir(&self.settings, folder);
            let default = self.settings.ui.layout();
            let layout = rule.as_ref().map_or(default, |r| r.layout.resolve(default));
            match add_release(
                self.engine,
                &self.settings,
                &wanted.link,
                bytes,
                &dir,
                layout,
            ) {
                Ok(job_id) => self.approval_added(&wanted, &item, index, &job_id),
                Err(e) => self.approval_failed(&wanted, &item, &e),
            }
        }
    }

    fn approval_added(
        &mut self,
        wanted: &Approval,
        item: &NewLink,
        index: Option<usize>,
        job_id: &str,
    ) {
        if let Some(entry) = self.inbox.get_mut(wanted.id) {
            entry.state = ApprovalState::Added;
        }
        if let Some(index) = index {
            let now = self.report.now;
            let mut decision =
                pixeltorrent::series::evaluate_candidate(&self.shows[index], &wanted.title, now);
            // The user said yes: no more waiting for a preferred group.
            if decision.action == JobAction::Hold {
                decision.action = JobAction::Add;
            }
            if decision.action != JobAction::Ignore {
                record_episode(
                    &mut self.shows[index],
                    &decision,
                    job_id,
                    &wanted.title,
                    &wanted.link,
                    now,
                );
                self.add_history(index, &decision, job_id, &wanted.title);
                self.dirty.insert(index);
            }
            let title = self.shows[index].title.clone();
            self.copy_show_tags(&title, job_id);
            self.apply_show_settings(index, job_id);
        }
        self.note_source(job_id, &wanted.feed_id, &wanted.title);
        let show = index.map(|i| Show::of(&self.shows[i]));
        let by_rule = show.is_none();
        self.report
            .decided(item, verdict("download", "add", "approved"), show, None);
        if let Some(rule) = self
            .rules
            .iter()
            .find(|r| by_rule && r.id == wanted.rule_id)
        {
            self.report.by_rule(rule);
        }
    }

    /// Back to the inbox, with the reason, so it can be tried again.
    fn approval_failed(&mut self, wanted: &Approval, item: &NewLink, error: &str) {
        let text = format!("Could not add this release: {error}");
        self.report
            .problems
            .push(format!("approved {}: {error}", wanted.title));
        self.report.failed(item, "add-failed", text, None);
        if let Some(entry) = self.inbox.get_mut(wanted.id) {
            entry.state = ApprovalState::Pending;
            entry.error = error.to_owned();
        }
    }

    /// Move an expired hold to the inbox when a rule asks first.
    fn inbox_takes_hold(&mut self, hold: &HoldPlan) -> bool {
        let seen = self
            .intake
            .decision_log
            .items
            .values()
            .find(|r| r.title == hold.title);
        let feed_id = seen.map(|r| r.feed_id.clone());
        let key = seen.map_or_else(|| hold.link.clone(), |r| r.key.clone());
        let asking = approvals::rule_asking(&self.rules, feed_id.as_deref(), &hold.title).cloned();
        let feed_id = feed_id.unwrap_or_default();
        if !self.inbox_ok {
            return asking.is_some();
        }
        let known = self.inbox.find(&feed_id, &key, &hold.link).map(|a| a.state);
        let index = hold.series_index;
        match (known, asking) {
            (None, None) => return false,
            (Some(ApprovalState::Added), None) => return false,
            (Some(_), _) => {}
            (None, Some(rule)) => {
                let show = Show {
                    id: &hold.series_id,
                    title: &hold.series_title,
                };
                self.inbox.hold(waiting_approval(
                    &feed_id,
                    &key,
                    &hold.title,
                    &hold.link,
                    &rule,
                    Some(show),
                    self.report.now,
                ));
                self.report.held_for_approval += 1;
                let item = NewLink {
                    key,
                    ..requested_item(&feed_id, &hold.title, &hold.link)
                };
                self.report.decided(
                    &item,
                    verdict("waiting", "hold", "needs-approval"),
                    Some(show),
                    None,
                );
                self.report.by_rule(&rule);
            }
        }
        // The inbox owns this release now.
        let held: Vec<String> = self.shows[index]
            .episodes
            .iter()
            .filter(|(_, st)| {
                st.job_id.is_empty() && st.held_link.as_deref() == Some(hold.link.as_str())
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in held {
            if let Some(st) = self.shows[index].episodes.remove(&k) {
                self.moved_holds.push((index, k, st));
                self.dirty.insert(index);
            }
        }
        true
    }

    fn not_followed(&mut self, item: &NewLink) {
        self.handled.insert(item_key(item));
        self.report.decided(
            item,
            verdict("not-followed", "ignore", "no-rule"),
            None,
            None,
        );
    }

    /// Nothing takes this item now, but a later poll may.
    fn skip_unstaged(&mut self, item: &NewLink, reason: &str) {
        self.report.unstage(item);
        self.report
            .decided(item, verdict("skipped", "ignore", reason), None, None);
    }

    fn add_failed(&mut self, item: &NewLink, error: &str, show: Option<Show>) {
        self.report.unstage(item);
        let text = format!("Could not add this release: {error}");
        self.report.failed(item, "add-failed", text, show);
    }

    /// Expired holds download even with no fresh feed item. Computed on the
    /// shows as they are now, so items handled above win over the held link.
    fn take_expired_holds(&mut self, files: &HashMap<String, Vec<u8>>) {
        let now = self.report.now;
        for hold in series_poll::expired_hold_plans(&self.shows, now) {
            let index = hold.series_index;
            let show_id = &self.shows[index].id;
            // A request holds back holds too.
            if series_poll::release_covers_waiting(&hold.decision.parsed, show_id, &self.waiting)
                || series_poll::decision_covered_by(&hold.decision, show_id, &self.taken)
            {
                continue;
            }
            if catch_up::holds_back(&self.shows[index], &hold.decision.episodes, now) {
                continue;
            }
            let asked = self.report.held_for_approval;
            if self.inbox_takes_hold(&hold) {
                if self.report.held_for_approval > asked {
                    self.count_catch_up(index, &hold.decision);
                }
                continue;
            }
            let bytes = files.get(&hold.link).map(Vec::as_slice);
            if bytes.is_none() && !is_magnet(&hold.link) {
                // The fetch failed, or the hold is new this poll: try next time.
                continue;
            }
            let dir = commands::resolve_save_dir(&self.settings, Some(&hold.folder));
            let layout = self.settings.ui.layout();
            match add_release(self.engine, &self.settings, &hold.link, bytes, &dir, layout) {
                Ok(job_id) => {
                    series_poll::complete_hold_download(
                        &mut self.shows[index],
                        &hold.decision,
                        &job_id,
                        &hold.title,
                        &hold.link,
                        now,
                    );
                    self.add_history(index, &hold.decision, &job_id, &hold.title);
                    self.dirty.insert(index);
                    self.count_catch_up(index, &hold.decision);
                    self.apply_show_settings(index, &job_id);
                    let item = self.held_item(&hold);
                    let show = Show {
                        id: &hold.series_id,
                        title: &hold.series_title,
                    };
                    self.report.decided(
                        &item,
                        verdict("download", "add", "hold-expired"),
                        Some(show),
                        None,
                    );
                }
                Err(e) => {
                    self.report
                        .problems
                        .push(format!("series {}: {e}", hold.series_title));
                    let item = self.held_item(&hold);
                    let show = Show {
                        id: &hold.series_id,
                        title: &hold.series_title,
                    };
                    let text = format!("Could not add this release: {e}");
                    self.report.failed(&item, "add-failed", text, Some(show));
                }
            }
        }
    }

    /// The feed item of a held release, as far as it is still known.
    fn held_item(&self, hold: &HoldPlan) -> NewLink {
        let seen = self
            .intake
            .decision_log
            .items
            .values()
            .find(|r| r.title == hold.title);
        NewLink {
            key: seen.map_or_else(|| hold.link.clone(), |r| r.key.clone()),
            ..requested_item(
                seen.map_or("", |r| r.feed_id.as_str()),
                &hold.title,
                &hold.link,
            )
        }
    }

    /// Save the inbox. If that fails, nothing that was put there may be lost.
    fn save_inbox(&mut self) {
        if !self.inbox_ok || self.inbox == self.inbox_before {
            return;
        }
        let Err(e) = self.store.save_approvals(&self.inbox) else {
            return;
        };
        self.report
            .problems
            .push(format!("approval inbox: save: {e}"));
        self.report.held_for_approval = 0;
        for key in std::mem::take(&mut self.newly_held) {
            self.handled.remove(&key);
            self.report.unstaged.push(key);
        }
        for (index, k, st) in std::mem::take(&mut self.moved_holds) {
            self.shows[index].episodes.insert(k, st);
        }
    }

    fn save(mut self, ready: &[(&NewLink, Option<Vec<u8>>)]) {
        self.save_inbox();
        // Approved Follow selections are used up once handled, exact entries
        // only; failures (and replacements made during the fetch) stay queued.
        let done: HashSet<ExactItem> = ready
            .iter()
            .filter(|(item, _)| self.handled.contains(&item_key(item)))
            .map(|(item, _)| exact_item(item))
            .collect();
        self.dirty.extend(series_poll::clear_follow_queue_exact(
            &mut self.shows,
            &done,
        ));
        let dirty: Vec<usize> = self.dirty.into_iter().collect();
        self.report.problems.extend(series_poll::save_poll_shows(
            self.store,
            &self.shows,
            &dirty,
        ));
        // Applied onto the latest stored history, which a restore during the
        // fetch may have replaced. An unreadable history reports a problem but
        // never stops the downloads.
        if let Err(e) = commands::apply_poll_episode_history(self.store, &self.records, &self.notes)
        {
            self.report
                .problems
                .push(format!("episode history: {}", e.message));
        }
    }

    fn add_history(&mut self, index: usize, decision: &CandidateMatch, job_id: &str, title: &str) {
        self.records.extend(EpisodeRecord::from_match(
            &self.shows[index],
            decision,
            job_id,
            title,
            self.report.now,
        ));
        let (location, files, completed_at) = history_snapshot(self.engine, job_id);
        self.notes.push(HistoryNote {
            job_id: job_id.to_owned(),
            location,
            files,
            completed_at,
        });
    }

    /// Later items of this poll and the next polls skip a rule on cooldown.
    fn start_rule_cooldown(&mut self, rule: &DownloadRule) {
        let now = self.report.now;
        if !rules::mark_rule_fired(&mut self.rules, &mut self.fired_rules, &rule.id, now) {
            return;
        }
        let saved = self.store.load_rules().and_then(|mut stored| {
            match stored.iter_mut().find(|r| r.id == rule.id) {
                Some(stored) => {
                    stored.last_matched_at = Some(now);
                    self.store.upsert_rule(stored)
                }
                None => Ok(()),
            }
        });
        if let Err(e) = saved {
            self.report.problems.push(format!("rule save: {e}"));
        }
    }

    fn note_source(&mut self, job_id: &str, feed_id: &str, title: &str) {
        if let Err(e) = commands::record_tag_source(self.store, job_id, feed_id, title) {
            self.report.problems.push(e.message);
        } else if let Ok(tags) = self.store.load_tags() {
            *lock_tags(self.shared) = tags;
        }
    }

    fn copy_show_tags(&mut self, show: &str, job_id: &str) {
        if let Err(e) = commands::copy_show_tags(self.store, show, job_id) {
            self.report.problems.push(e.message);
        } else if let Ok(tags) = self.store.load_tags() {
            *lock_tags(self.shared) = tags;
        }
    }
}

/// A requested episode as a feed item, for its decision record.
fn queued_in(shows: &[Series], item: &NewLink) -> bool {
    shows.iter().flat_map(|s| &s.follow_queue).any(|p| {
        p.feed_id == item.feed_id
            && p.key == item.key
            && p.link == item.link
            && p.title == item.title
    })
}

fn requested_item(feed_id: &str, title: &str, link: &str) -> NewLink {
    NewLink {
        feed_id: feed_id.to_owned(),
        link: link.to_owned(),
        title: title.to_owned(),
        key: link.to_owned(),
        time: 0,
    }
}

/// Add a release by its .torrent file, or by its magnet link without one.
fn add_release(
    engine: &mut Engine<PeerSession>,
    settings: &Settings,
    link: &str,
    bytes: Option<&[u8]>,
    dir: &str,
    layout: ContentLayout,
) -> Result<String, String> {
    match bytes {
        Some(bytes) => apply_torrent_bytes(engine, bytes, dir, layout, settings.start_paused),
        None => apply_magnet(engine, link, dir, layout, settings.start_paused),
    }
}

/// Download one requested episode. A saved job in Error resumes first (no
/// fetch, no re-add), and any resume error fails the request with that reason,
/// keeping the job id. Only a job that is gone falls through to the link.
fn add_requested(
    engine: &mut Engine<PeerSession>,
    settings: &Settings,
    jobs: &[JobSnap],
    series: &Series,
    request: &ExplicitRequest,
    bytes: Option<&[u8]>,
) -> Result<AddedJob, String> {
    if missing::saved_job_action(&request.failed_job_id, jobs) == SavedJobAction::Resume {
        // Read the job again: one straight back in Error is a failure.
        let resumed = commands::resume_job(engine, &request.failed_job_id).map_err(|e| e.message);
        let after = jobs_snapshot(engine);
        let job = after.iter().find(|j| j.id == request.failed_job_id);
        return Ok(AddedJob {
            job_id: request.failed_job_id.clone(),
            immediate_error: missing::resume_immediate_error(resumed, job),
        });
    }
    let dir = commands::resolve_save_dir(settings, Some(&series.folder));
    let layout = settings.ui.layout();
    let job_id = add_release(engine, settings, &request.link, bytes, &dir, layout)?;
    let immediate_error = engine
        .jobs()
        .into_iter()
        .find(|j| j.id == job_id && j.state == JobState::Error)
        .and_then(|j| j.error);
    Ok(AddedJob {
        job_id,
        immediate_error,
    })
}

/// An inbox entry for a release `rule` asks about.
fn waiting_approval(
    feed_id: &str,
    key: &str,
    title: &str,
    link: &str,
    rule: &DownloadRule,
    show: Option<Show>,
    now: u64,
) -> Approval {
    Approval {
        feed_id: feed_id.to_owned(),
        key: key.to_owned(),
        title: title.to_owned(),
        link: link.to_owned(),
        rule_id: rule.id.clone(),
        rule_name: rule.name.clone(),
        series_id: show.map(|s| s.id.to_owned()),
        series_title: show.map(|s| s.title.to_owned()),
        held_at: now,
        ..Approval::default()
    }
}
