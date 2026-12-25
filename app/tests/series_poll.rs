use pixeltorrent::rss::NewLink;
use pixeltorrent::rules::{matching_rule_available, why_unmatched, DownloadRule, Unmatched};
use pixeltorrent::series::{evaluate_candidate, record_episode, JobAction, Series};
use pixeltorrent::series_poll::{
    complete_hold_download, expired_hold_plans, owning_series, plan_for_item, reload_current,
    unowned_action_for, UnownedAction,
};
use pixeltorrent::store::{Feed, Store};

fn series_with(title: &str) -> Series {
    Series::new("s1", title)
}

fn feed(url: &str) -> Feed {
    Feed::new(url, "")
}

fn item(feed_id: &str, title: &str, link: &str) -> NewLink {
    NewLink {
        feed_id: feed_id.to_owned(),
        link: link.to_owned(),
        title: title.to_owned(),
        key: link.to_owned(),
        time: 1000,
    }
}

#[test]
fn new_episode_plans_add() {
    let s = series_with("Show");
    let f = feed("https://example.com/rss");
    let it = item(&f.id, "Show S01E01 1080p", "magnet:a");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &it,
        1000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
    assert_eq!(plan.decision.reason, "new-episode");
    assert_eq!(plan.decision.keys, vec!["S01E01".to_owned()]);
}

#[test]
fn duplicate_plans_ignore_but_stays_owned() {
    let mut s = series_with("Show");
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    record_episode(&mut s, &d, "job1", "Show S01E01 1080p", "magnet:a", 1000);
    let f = feed("https://example.com/rss");
    let it = item(&f.id, "Show S01E01 1080p", "magnet:a");
    // Still owned (no legacy double download) but ignored; the feed key
    // stays staged because the worker only unstages on intake failure.
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &it,
        2000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Ignore);
    assert_eq!(plan.decision.reason, "duplicate");
}

#[test]
fn preferred_upgrade_inside_window_then_cap() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 24;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    let f = feed("https://example.com/rss");
    let hold = item(&f.id, "[Okay] Show - 01 [1080p]", "magnet:a");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &hold,
        1000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Hold);
    record_episode(&mut s, &plan.decision, "", &hold.title, &hold.link, 1000);
    // Preferred group replaces the hold as Add, upgrade unspent.
    let pref = item(&f.id, "[Good] Show - 01 [1080p]", "magnet:b");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &pref,
        2000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
    record_episode(
        &mut s,
        &plan.decision,
        "job2",
        &pref.title,
        &pref.link,
        2000,
    );
    assert!(!s.episodes["E01"].upgraded);
    // Genuinely better release upgrades.
    let best = item(&f.id, "[Best] Show - 01 [2160p]", "magnet:c");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &best,
        3000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Upgrade);
    record_episode(
        &mut s,
        &plan.decision,
        "job3",
        &best.title,
        &best.link,
        3000,
    );
    // The single upgrade is now spent.
    let late = item(&f.id, "[Late] Show - 01 [2160p]", "magnet:d");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &late,
        4000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Ignore);
    assert_eq!(plan.decision.reason, "already-upgraded");
}

#[test]
fn hold_expiry_promotes_held_episode() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 1;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    let f = feed("https://example.com/rss");
    let hold = item(&f.id, "[Okay] Show - 01 [1080p]", "magnet:a");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &hold,
        1000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Hold);
    record_episode(&mut s, &plan.decision, "", &hold.title, &hold.link, 1000);
    // Inside the window there is no expiry plan.
    assert!(expired_hold_plans(&[s.clone()], 2000).is_empty());
    // Past the window the worker downloads the held link.
    let plans = expired_hold_plans(&[s.clone()], 1000 + 7200);
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].decision.action, JobAction::Add);
    assert_eq!(plans[0].decision.reason, "hold-expired");
    assert_eq!(plans[0].link, "magnet:a");
    complete_hold_download(
        &mut s,
        &plans[0].decision,
        "job1",
        &plans[0].title,
        &plans[0].link,
        1000 + 7200,
    );
    let st = &s.episodes["E01"];
    assert_eq!(st.job_id, "job1");
    assert!(st.pending_upgrade_until.is_none());
    assert!(st.held_title.is_none());
    // No second expiry plan for the same episode.
    assert!(expired_hold_plans(&[s.clone()], 1000 + 7300).is_empty());
    // A late preferred release can still upgrade the downloaded episode.
    let pref = item(&f.id, "[Good] Show - 01 [1080p]", "magnet:b");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &pref,
        1000 + 7400,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Upgrade);
}

#[test]
fn expired_wait_without_improvement_is_ignored() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 1;
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    record_episode(&mut s, &d, "job1", "Show S01E01 1080p", "magnet:a", 1000);
    let f = feed("https://example.com/rss");
    // Same quality, no preferred group, past the window: nothing to do.
    let late = item(&f.id, "[Other] Show S01E01 1080p", "magnet:b");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &late,
        1000 + 7200,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Ignore);
    assert_eq!(plan.decision.reason, "wait-expired");
}

#[test]
fn absolute_numbering_hint_only_for_next_episode() {
    let mut s = series_with("Show");
    s.last_episode = Some((Some(1), 12));
    let f = feed("https://example.com/rss");
    let next = item(&f.id, "[Group] Show - 13 [1080p]", "magnet:a");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &next,
        1000,
    )
    .expect("owned");
    assert!(plan.decision.keys.iter().any(|k| k == "S01E13"));
    let jump = item(&f.id, "[Group] Show - 25 [1080p]", "magnet:b");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &jump,
        1000,
    )
    .expect("owned");
    assert_eq!(plan.decision.keys, vec!["E25".to_owned()]);
}

#[test]
fn feed_urls_restrict_which_feeds_match() {
    let mut s = series_with("Show");
    s.feed_urls = vec!["https://example.com/a".to_owned()];
    let fa = feed("https://example.com/a");
    let fb = feed("https://example.com/b");
    let ia = item(&fa.id, "Show S01E01 1080p", "magnet:a");
    let ib = item(&fb.id, "Show S01E01 1080p", "magnet:b");
    assert!(plan_for_item(&[s.clone()], &[fa.clone(), fb.clone()], &ia, 1000).is_some());
    // Feed B is not in the series list: legacy path stays responsible.
    assert!(plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&fb),
        &ib,
        1000
    )
    .is_none());
    // Empty feed_urls means every feed matches.
    let mut any = series_with("Show");
    any.feed_urls.clear();
    let ib2 = item(&fb.id, "Show S01E01 1080p", "magnet:b");
    assert!(plan_for_item(
        std::slice::from_ref(&any),
        std::slice::from_ref(&fb),
        &ib2,
        1000
    )
    .is_some());
}

#[test]
fn unmatched_titles_stay_on_legacy_path() {
    let s = series_with("Frieren");
    let f = feed("https://example.com/rss");
    let it = item(&f.id, "Apothecary S01E01 1080p", "magnet:x");
    assert!(plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &it,
        1000
    )
    .is_none());
    assert!(expired_hold_plans(&[], 1000).is_empty());
}

#[test]
fn unmonitored_series_never_owns() {
    let mut s = series_with("Show");
    s.monitored = false;
    let f = feed("https://example.com/rss");
    let it = item(&f.id, "Show S01E01 1080p", "magnet:a");
    assert!(plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &it,
        1000
    )
    .is_none());
    assert!(owning_series(&[], Some("https://example.com/rss"), "Show S01E01").is_none());
}

#[test]
fn duplicate_series_pick_deterministic_winner() {
    let a = Series::new("b-id", "Show");
    let b = Series::new("a-id", "Show");
    let f = feed("https://example.com/rss");
    let title = "Show S01E01 1080p";
    // Lower (id, title) wins regardless of slice order.
    let ab = vec![a.clone(), b.clone()];
    let ba = vec![b, a];
    let first = owning_series(&ab, Some(&f.url), title).map(|i| ab[i].id.clone());
    let second = owning_series(&ba, Some(&f.url), title).map(|i| ba[i].id.clone());
    assert_eq!(first, second);
    assert_eq!(first.as_deref(), Some("a-id"));
}

#[test]
fn partial_batch_adds_only_unseen_keys() {
    let mut s = series_with("Show");
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    record_episode(&mut s, &d, "job1", "Show S01E01 1080p", "magnet:a", 1000);
    let f = feed("https://example.com/rss");
    let batch = item(&f.id, "Show S01E01-E02 1080p", "magnet:b");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &batch,
        2000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
    assert_eq!(plan.decision.reason, "partial-batch");
    assert_eq!(plan.decision.keys, vec!["S01E02".to_owned()]);
}

#[test]
fn avoided_group_is_owned_but_ignored() {
    let mut s = series_with("Show");
    s.profile.avoided_groups = vec!["Bad".to_owned()];
    let f = feed("https://example.com/rss");
    let it = item(&f.id, "[Bad] Show - 01 [1080p]", "magnet:a");
    // Owned so legacy must not download it, but ignored by profile.
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &it,
        1000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Ignore);
    assert_eq!(plan.decision.reason, "avoided-group");
}

#[test]
fn hold_expiry_cleans_stale_hint_key() {
    // Hold stored under S01E13 via season hint; a later episode advanced
    // last_episode so re-evaluation keys it season-less. Completing the
    // download must not leave the stale key behind to re-trigger.
    let mut s = series_with("Show");
    s.profile.wait_hours = 1;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    s.last_episode = Some((Some(1), 12));
    let d = evaluate_candidate(&s, "[Okay] Show - 13 [1080p]", 1000);
    assert_eq!(d.keys, vec!["S01E13".to_owned()]);
    record_episode(&mut s, &d, "", "[Okay] Show - 13 [1080p]", "magnet:a", 1000);
    s.last_episode = Some((Some(1), 14));
    let plans = expired_hold_plans(&[s.clone()], 1000 + 7200);
    assert_eq!(plans.len(), 1);
    // Pinned to the stored key even though the season hint drifted.
    assert_eq!(plans[0].decision.keys, vec!["S01E13".to_owned()]);
    complete_hold_download(
        &mut s,
        &plans[0].decision,
        "job1",
        &plans[0].title,
        &plans[0].link,
        1000 + 7200,
    );
    assert_eq!(s.episodes.len(), 1);
    let only = s.episodes.values().next().unwrap();
    assert_eq!(only.job_id, "job1");
    // The held episode downloaded exactly once: no further expiry plans.
    assert!(expired_hold_plans(std::slice::from_ref(&s), 1000 + 7300).is_empty());
}

#[test]
fn shows_and_feeds_changed_during_the_downloads_are_judged_as_they_are_now() {
    let dir = std::env::temp_dir().join(format!("pt-poll-current-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let kept = feed("https://example.com/kept");
    let gone = feed("https://example.com/gone");
    store.save_feeds(&[kept.clone(), gone.clone()]).unwrap();

    let mut deleted = Series::new("a", "Deleted");
    deleted.profile.wait_hours = 24;
    let mut off = Series::new("b", "Off");
    let mut stays = Series::new("c", "Stays");
    stays.backfill = true;
    for show in [&mut deleted, &mut off] {
        show.profile.wait_hours = 24;
        show.profile.preferred_groups = vec!["Good".to_owned()];
        let title = format!("[Okay] {} - 01 [1080p]", show.title);
        let held = evaluate_candidate(show, &title, 0);
        assert_eq!(held.action, JobAction::Hold);
        record_episode(show, &held, "", &title, "magnet:held", 0);
    }
    store
        .save_series(&[deleted, off.clone(), stays.clone()])
        .unwrap();

    // The poll's view: it cleared one backfill flag and that save failed.
    let snapshot = store.load_series().unwrap();
    let mut working = snapshot.clone();
    working[2].backfill = false;
    let unsaved = [working[2].id.clone()];

    assert_eq!(expired_hold_plans(&snapshot, u64::MAX).len(), 2);

    // What the user did while the torrent files were downloading.
    off.monitored = false;
    stays.folder = "D:/new".to_owned();
    store.save_series(&[off, stays]).unwrap();
    store.remove_feed(&gone.id).unwrap();

    let now = reload_current(&store, &snapshot, &working, &unsaved, true).unwrap();
    assert!(now.has_feed(&kept.id));
    assert!(!now.has_feed(&gone.id));
    let owned = |title: &str| {
        let item = item(&kept.id, title, "magnet:new");
        plan_for_item(&now.working, &now.feeds, &item, 1000)
    };
    assert!(owned("Deleted S01E02 1080p").is_none());
    assert!(owned("Off S01E02 1080p").is_none());
    assert_eq!(owned("Stays S01E02 1080p").unwrap().folder, "D:/new");
    assert!(expired_hold_plans(&now.working, u64::MAX).is_empty());
    assert_eq!(now.early_changed, [1]);
    assert!(now.working[1].backfill, "cleared only once it was scanned");
}

#[test]
fn a_rule_changed_during_the_downloads_is_judged_as_it_is_now() {
    let dir = std::env::temp_dir().join(format!("pt-poll-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let feed = feed("https://example.com/feed");
    store.save_feeds(std::slice::from_ref(&feed)).unwrap();
    let mut rule = DownloadRule::new("Show");
    rule.show = "Show".to_owned();
    rule.feed_ids = vec![feed.id.clone()];
    let at_fetch = [rule.clone()];
    let title = "Show S01E01 1080p";

    // The rule that takes the release at the locked step, or why none does.
    let judge = |stored: &[DownloadRule]| {
        store.save_rules(stored).unwrap();
        let now = reload_current(&store, &[], &[], &[], true).unwrap();
        matching_rule_available(&now.rules, &feed.id, title, 1000, &Default::default())
            .cloned()
            .ok_or_else(|| why_unmatched(&at_fetch, &now.rules, &feed.id, title, 1000))
    };
    let edited = |edit: fn(&mut DownloadRule)| {
        let mut rule = rule.clone();
        edit(&mut rule);
        [rule]
    };

    assert!(judge(&at_fetch).is_ok());
    assert_eq!(judge(&[]).unwrap_err(), Unmatched::RuleChanged);
    for changed in [
        edited(|r| r.enabled = false),
        edited(|r| r.show = "Other".to_owned()),
        edited(|r| r.must_not = "1080p".to_owned()),
        edited(|r| r.feed_ids = vec!["elsewhere".to_owned()]),
    ] {
        assert_eq!(judge(&changed).unwrap_err(), Unmatched::RuleChanged);
    }
    let moved = judge(&edited(|r| r.rule_dir = "D:/new".to_owned())).unwrap();
    assert_eq!(moved.rule_dir, "D:/new");
    let cooling = edited(|r| {
        r.ignore_days = 1;
        r.last_matched_at = Some(999);
    });
    assert_eq!(judge(&cooling).unwrap_err(), Unmatched::Cooldown);
    assert_eq!(
        why_unmatched(&[], &[], &feed.id, title, 1000),
        Unmatched::NoRule
    );

    for file in ["rules.json", "rules.json.bak", "rules.bak"] {
        if dir.join(file).exists() || file == "rules.json" {
            std::fs::write(dir.join(file), "{").unwrap();
        }
    }
    assert!(reload_current(&store, &[], &[], &[], true).is_err());
    let without = reload_current(&store, &[], &[], &[], false).unwrap();
    assert!(without.rules.is_empty());
}

#[test]
fn a_limited_show_keeps_its_item_when_the_feed_url_changes_during_the_check() {
    let dir = std::env::temp_dir().join(format!("pt-poll-url-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let at_fetch = [feed("https://example.com/feed")];
    let mut show = Series::new("s1", "Show");
    show.feed_urls = vec![at_fetch[0].url.clone()];
    let shows = [show];
    store.save_feeds(&at_fetch).unwrap();
    store.upsert_series(&shows[0]).unwrap();
    let id = &at_fetch[0].id;
    pixeltorrent::commands::set_feed_url(&store, id, "https://example.com/moved").unwrap();

    let now = reload_current(&store, &shows, &shows, &[], true).unwrap();
    let it = item(id, "Show S01E01 1080p", "k1");
    // The show moved with the feed, so the item is planned like one of a
    // show that is not limited to any feed, instead of looking unowned.
    let plan = plan_for_item(&now.working, &now.feeds, &it, 1000).expect("still followed");
    assert_eq!(plan.series_id, "s1");
    assert_eq!(plan.feed_url, "https://example.com/moved");
    // Should the show go away during the check, the item is still left
    // unseen, judged by the address it was fetched from.
    let live = [(id.clone(), it.key.clone())].into();
    assert_eq!(
        unowned_action_for(&shows, &at_fetch, &it, &live, &Default::default(), false),
        UnownedAction::DropUnstaged
    );
}

#[test]
fn a_skip_stops_a_held_episode_whose_number_is_read_differently_later() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 1;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    s.last_episode = Some((Some(1), 4));
    let title = "[Okay] Show - 05 [1080p]";
    let hold = evaluate_candidate(&s, title, 1000);
    assert_eq!(hold.keys, ["S01E05"]);
    record_episode(&mut s, &hold, "", title, "magnet:a", 1000);
    s.last_episode = Some((Some(1), 6));
    let ended = 1000 + 7200;
    assert_eq!(evaluate_candidate(&s, title, ended).keys, ["E05"]);
    assert_eq!(expired_hold_plans(std::slice::from_ref(&s), ended).len(), 1);

    s.skipped_episodes = vec!["S01E05".to_owned()];
    assert!(expired_hold_plans(std::slice::from_ref(&s), ended).is_empty());
}
