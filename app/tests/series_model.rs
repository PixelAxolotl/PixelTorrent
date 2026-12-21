use pixeltorrent::commands::{
    add_series, list_series, migrate_feeds_to_series_cmd, remove_series, update_series, SeriesInput,
};
use pixeltorrent::series::JobAction;
use pixeltorrent::series::{
    candidate_score, evaluate_candidate, record_episode, title_matches_series, BatchPolicy,
    QualityProfile, Series,
};
use pixeltorrent::store::{migrate_feeds_to_series, Feed, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1000);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-series-test-{}-{}",
        std::process::id(),
        id
    ));
    // A recycled process id can land on a leftover folder from an earlier
    // run; clear it so every test starts from an empty store.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn series_with(title: &str) -> Series {
    Series::new("s1", title)
}

fn input(title: &str) -> SeriesInput {
    SeriesInput {
        title: title.to_owned(),
        monitored: true,
        wait_hours: "0".to_owned(),
        batch: "prefer".to_owned(),
        ..Default::default()
    }
}

// --- title matching ---

#[test]
fn title_and_alias_match_case_insensitive() {
    let mut s = series_with("Frieren");
    s.aliases = vec!["Sousou no Frieren".to_owned()];
    assert!(title_matches_series(
        &s,
        "[Group] Sousou No Frieren - 12 [1080p]"
    ));
    assert!(title_matches_series(&s, "[Group] frieren - 12 [1080p]"));
    assert!(!title_matches_series(&s, "[Group] Apothecary - 12 [1080p]"));
}

#[test]
fn empty_alias_never_matches() {
    let mut s = series_with("Frieren");
    s.aliases = vec!["   ".to_owned(), "".to_owned()];
    assert!(!title_matches_series(&s, "something else"));
}

// --- profile filtering ---

#[test]
fn min_quality_rejects_below() {
    let mut s = series_with("Show");
    s.profile.min_quality = "HD".to_owned();
    let d = evaluate_candidate(&s, "Show S01E01 480p", 1000);
    assert_eq!(d.action, JobAction::Ignore);
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    assert_eq!(d.action, JobAction::Add);
}

#[test]
fn required_and_avoided_groups() {
    let mut s = series_with("Show");
    s.profile.required_group = "Group".to_owned();
    let d = evaluate_candidate(&s, "[Other] Show - 01 [1080p]", 1000);
    assert_eq!(d.action, JobAction::Ignore);
    let d = evaluate_candidate(&s, "[Group] Show - 01 [1080p]", 1000);
    assert_eq!(d.action, JobAction::Add);

    let mut s = series_with("Show");
    s.profile.avoided_groups = vec!["Bad".to_owned()];
    let d = evaluate_candidate(&s, "[bad] Show - 01 [1080p]", 1000);
    assert_eq!(d.action, JobAction::Ignore);
}

#[test]
fn batch_policies() {
    let mut s = series_with("Show");
    s.profile.batch = BatchPolicy::Skip;
    let d = evaluate_candidate(&s, "Show S01E01-E04 1080p", 1000);
    assert_eq!(d.action, JobAction::Ignore);

    let mut s = series_with("Show");
    s.profile.batch = BatchPolicy::Only;
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    assert_eq!(d.action, JobAction::Ignore);
    let d = evaluate_candidate(&s, "Show S01E01-E04 1080p", 1000);
    assert!(matches!(d.action, JobAction::Add | JobAction::Hold));
    assert!(d.keys.len() >= 2);
}

#[test]
fn batch_default_is_prefer() {
    assert_eq!(QualityProfile::default().batch, BatchPolicy::Prefer);
}

// --- dedupe / upgrade / wait ---

#[test]
fn dedupe_second_add_is_duplicate() {
    let mut s = series_with("Show");
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    assert_eq!(d.action, JobAction::Add);
    record_episode(&mut s, &d, "job1", "Show S01E01 1080p", "magnet:a", 1000);
    let d2 = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    assert_eq!(d2.action, JobAction::Ignore);
}

#[test]
fn preferred_group_hold_then_add_without_consuming_upgrade() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 24;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    let d = evaluate_candidate(&s, "[Okay] Show - 01 [1080p]", 1000);
    assert_eq!(d.action, JobAction::Hold);
    record_episode(&mut s, &d, "", "[Okay] Show - 01 [1080p]", "magnet:a", 1000);
    assert!(!s.episodes.is_empty());
    // Preferred group arrives inside the window: replaces the hold as an
    // Add, leaving the single upgrade unspent.
    let d2 = evaluate_candidate(&s, "[Good] Show - 01 [1080p]", 2000);
    assert_eq!(d2.action, JobAction::Add);
    record_episode(
        &mut s,
        &d2,
        "job2",
        "[Good] Show - 01 [1080p]",
        "magnet:b",
        2000,
    );
    assert!(!s.episodes["E01"].upgraded);
    // The upgrade is still available for a genuinely better release.
    let d3 = evaluate_candidate(&s, "[Best] Show - 01 [2160p]", 3000);
    assert_eq!(d3.action, JobAction::Upgrade);
}

#[test]
fn better_quality_replaces_hold_without_consuming_upgrade() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 24;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    let d = evaluate_candidate(&s, "[Okay] Show - 01 [1080p]", 1000);
    assert_eq!(d.action, JobAction::Hold);
    record_episode(&mut s, &d, "", "[Okay] Show - 01 [1080p]", "magnet:a", 1000);
    // Better quality from the same non-preferred group: Add, not Upgrade.
    let d2 = evaluate_candidate(&s, "[Okay] Show - 01 [2160p]", 2000);
    assert_eq!(d2.action, JobAction::Add);
    record_episode(
        &mut s,
        &d2,
        "job2",
        "[Okay] Show - 01 [2160p]",
        "magnet:b",
        2000,
    );
    assert!(!s.episodes["E01"].upgraded);
    // Preferred group can still upgrade afterwards.
    let d3 = evaluate_candidate(&s, "[Good] Show - 01 [2160p]", 3000);
    assert_eq!(d3.action, JobAction::Upgrade);
}

#[test]
fn partial_batch_adds_only_unseen_episodes() {
    let mut s = series_with("Show");
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 1000);
    assert_eq!(d.action, JobAction::Add);
    record_episode(&mut s, &d, "job1", "Show S01E01 1080p", "magnet:a", 1000);
    // Batch covering one seen + one unseen episode: only the unseen key.
    let d2 = evaluate_candidate(&s, "Show S01E01-E02 1080p", 2000);
    assert_eq!(d2.action, JobAction::Add);
    assert_eq!(d2.keys, vec!["S01E02".to_owned()]);
    record_episode(
        &mut s,
        &d2,
        "job2",
        "Show S01E01-E02 1080p",
        "magnet:b",
        2000,
    );
    assert_eq!(s.episodes["S01E01"].job_id, "job1");
    assert!(!s.episodes["S01E01"].upgraded);
    assert_eq!(s.episodes["S01E02"].job_id, "job2");
    // Fully seen batch is a duplicate, not an upgrade.
    let d3 = evaluate_candidate(&s, "Show S01E01-E02 1080p", 3000);
    assert_eq!(d3.action, JobAction::Ignore);
}

#[test]
fn batch_upgrade_needs_every_seen_key_beaten() {
    let mut s = series_with("Show");
    for (ep, job) in [("Show S01E01 1080p", "job1"), ("Show S01E02 720p", "job2")] {
        let d = evaluate_candidate(&s, ep, 1000);
        record_episode(&mut s, &d, job, ep, "magnet:x", 1000);
    }
    // Better than E02 but not E01: no upgrade.
    let d = evaluate_candidate(&s, "Show S01E01-E02 1080p", 2000);
    assert_eq!(d.action, JobAction::Ignore);
    // Better than both: upgrade.
    let d = evaluate_candidate(&s, "Show S01E01-E02 2160p", 2000);
    assert_eq!(d.action, JobAction::Upgrade);
}

#[test]
fn wait_expiry_promotes_held_episode() {
    let mut s = series_with("Show");
    s.profile.wait_hours = 1;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    let d = evaluate_candidate(&s, "[Okay] Show - 01 [1080p]", 1000);
    assert_eq!(d.action, JobAction::Hold);
    record_episode(&mut s, &d, "", "[Okay] Show - 01 [1080p]", "magnet:a", 1000);
    // Past the 1h window the worker re-evaluates the stored held title so the
    // held link still downloads instead of rotting as Ignore.
    let held_title = s.episodes["E01"].held_title.clone().unwrap();
    let d2 = evaluate_candidate(&s, &held_title, 1000 + 7200);
    assert_eq!(d2.action, JobAction::Add);
    record_episode(&mut s, &d2, "job1", &held_title, "magnet:a", 1000 + 7200);
    let st = &s.episodes["E01"];
    assert_eq!(st.job_id, "job1");
    assert_eq!(st.link, "magnet:a");
    assert!(!st.upgraded);
    assert!(st.pending_upgrade_until.is_none());
    assert!(st.held_title.is_none() && st.held_link.is_none());
    // A late preferred release can still upgrade the now-downloaded episode.
    let d3 = evaluate_candidate(&s, "[Good] Show - 01 [1080p]", 1000 + 7300);
    assert_eq!(d3.action, JobAction::Upgrade);
}

#[test]
fn resolution_upgrade_beats_window() {
    let mut s = series_with("Show");
    let d = evaluate_candidate(&s, "Show S01E01 720p", 1000);
    record_episode(&mut s, &d, "job1", "t", "magnet:a", 1000);
    let d2 = evaluate_candidate(&s, "Show S01E01 1080p", 1000 + 99 * 3600);
    assert_eq!(d2.action, JobAction::Upgrade);
}

#[test]
fn absolute_season_hint_only_for_next_episode() {
    let mut s = series_with("Show");
    s.last_episode = Some((Some(1), 12));
    // Direct next episode keeps the hint.
    let d = evaluate_candidate(&s, "[Group] Show - 13 [1080p]", 1000);
    assert!(d.keys.iter().any(|k| k == "S01E13"));
    // A jump ahead does not guess the season.
    let d = evaluate_candidate(&s, "[Group] Show - 25 [1080p]", 1000);
    assert_eq!(d.keys, vec!["E25".to_owned()]);
    // No hint: season-less key.
    let s2 = series_with("Show");
    let d2 = evaluate_candidate(&s2, "[Group] Show - 13 [1080p]", 1000);
    assert!(d2.keys.iter().any(|k| k == "E13"));
}

#[test]
fn candidate_score_prefers_quality_and_group() {
    let p = QualityProfile {
        preferred_groups: vec!["Good".to_owned()],
        ..Default::default()
    };
    let low = pixeltorrent::release::parse("Show S01E01 720p");
    let high = pixeltorrent::release::parse("[Good] Show S01E01 1080p");
    assert!(candidate_score(&high, &p) > candidate_score(&low, &p));
}

// --- store roundtrip / backup ---

#[test]
fn series_roundtrip_and_backup() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert!(store.load_series().unwrap().is_empty());
    let mut s = Series::new("abc", "Show");
    s.profile.min_quality = "HD".to_owned();
    s.feed_urls = vec!["https://example.com/rss".to_owned()];
    store.upsert_series(&s).unwrap();
    let got = store.load_series().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].title, "Show");
    // Second write creates a backup of the first.
    let mut s2 = s.clone();
    s2.folder = "dir".to_owned();
    store.upsert_series(&s2).unwrap();
    assert!(dir.join("series.json.bak").exists());
    // Corrupt main, backup heals.
    std::fs::write(dir.join("series.json"), b"{bad").unwrap();
    let healed = store.load_series().unwrap();
    assert_eq!(healed[0].folder, "");
}

#[test]
fn corrupt_both_returns_corrupt() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let s = Series::new("abc", "Show");
    store.upsert_series(&s).unwrap();
    std::fs::write(dir.join("series.json"), b"{bad").unwrap();
    std::fs::write(dir.join("series.json.bak"), b"{bad").unwrap();
    assert!(store.load_series().is_err());
}

// --- migration ---

#[test]
fn migrate_skips_empty_filter_and_is_deterministic() {
    let feeds = vec![
        Feed::new("https://example.com/a", "Frieren"),
        Feed::new("https://example.com/b", ""),
    ];
    let out = migrate_feeds_to_series(&feeds);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "Frieren");
    assert_eq!(out[0].feed_urls, vec!["https://example.com/a".to_owned()]);
    let again = migrate_feeds_to_series(&feeds);
    assert_eq!(out[0].id, again[0].id);
}

#[test]
fn migrate_merges_duplicate_titles() {
    let feeds = vec![
        Feed::new("https://example.com/a", "Show"),
        Feed::new("https://example.com/b", "show"),
        Feed::new("https://example.com/c", "Other"),
    ];
    let out = migrate_feeds_to_series(&feeds);
    assert_eq!(out.len(), 2);
    let show = out.iter().find(|s| s.title == "Show").unwrap();
    assert_eq!(
        show.feed_urls,
        vec![
            "https://example.com/a".to_owned(),
            "https://example.com/b".to_owned()
        ]
    );
    // Deterministic: same single id, no -2 suffix series.
    let again = migrate_feeds_to_series(&feeds);
    assert_eq!(out[0].id, again[0].id);
}

#[test]
fn migrate_maps_smart_fields() {
    let mut f = Feed::new("https://example.com/a", "Show");
    f.min_quality = "HD".to_owned();
    f.source = "WEB-DL".to_owned();
    f.group = "Group".to_owned();
    f.rule_dir = "Anime".to_owned();
    let out = migrate_feeds_to_series(&[f]);
    assert_eq!(out[0].profile.min_quality, "HD");
    assert_eq!(out[0].profile.source, "WEB-DL");
    assert_eq!(out[0].profile.required_group, "Group");
    assert_eq!(out[0].folder, "Anime");
}

#[test]
fn migrate_cmd_idempotent() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store
        .add_feed(&Feed::new("https://example.com/a", "Show"))
        .unwrap();
    assert_eq!(migrate_feeds_to_series_cmd(&store).unwrap(), 1);
    assert_eq!(migrate_feeds_to_series_cmd(&store).unwrap(), 0);
    assert_eq!(list_series(&store).unwrap().len(), 1);
}

// --- command validation ---

#[test]
fn add_update_remove_series_validation() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut bad = input("");
    assert!(add_series(&store, &bad).is_err());
    bad = input("Show");
    bad.feed_urls = "not-a-url".to_owned();
    assert!(add_series(&store, &bad).is_err());
    bad = input("Show");
    bad.wait_hours = "xyz".to_owned();
    assert!(add_series(&store, &bad).is_err());

    let id = add_series(&store, &input("Show")).unwrap();
    assert!(add_series(&store, &input("Show")).is_err()); // duplicate
                                                          // Blank wait_hours means no wait; unknown batch labels are rejected.
    let mut blank = input("Blank");
    blank.wait_hours = "   ".to_owned();
    blank.batch = "".to_owned();
    let blank_id = add_series(&store, &blank).unwrap();
    let got = list_series(&store).unwrap();
    let got_blank = got.iter().find(|s| s.id == blank_id).unwrap();
    assert_eq!(got_blank.profile.wait_hours, 0);
    assert_eq!(got_blank.profile.batch, BatchPolicy::Prefer);
    let mut bogus = input("Bogus");
    bogus.batch = "everything".to_owned();
    let err = add_series(&store, &bogus).unwrap_err();
    assert_eq!(err.code, "bad_series");
    let mut upd = input("Renamed");
    upd.wait_hours = "5".to_owned();
    update_series(&store, &id, &upd).unwrap();
    assert_eq!(list_series(&store).unwrap()[0].title, "Renamed");
    assert!(update_series(&store, "missing", &upd).is_err());
    assert!(remove_series(&store, &id).unwrap());
    assert!(!remove_series(&store, &id).unwrap());
}

// --- soft codec preference ---

#[test]
fn preferred_codec_is_soft_without_a_wait() {
    let mut s = series_with("Show");
    s.profile.preferred_codec = "HEVC".to_owned();
    // Only AVC exists: it still downloads.
    let d = evaluate_candidate(&s, "Show S01E01 1080p WEB-DL H.264", 1000);
    assert_eq!(d.action, JobAction::Add);
    // The strict filter still skips other codecs.
    let mut strict = series_with("Show");
    strict.profile.video_codec = "HEVC".to_owned();
    let d = evaluate_candidate(&strict, "Show S01E01 1080p WEB-DL H.264", 1000);
    assert_eq!(d.action, JobAction::Ignore);
}

#[test]
fn preferred_codec_waits_then_wins_inside_the_window() {
    let mut s = series_with("Show");
    s.profile.preferred_codec = "HEVC".to_owned();
    s.profile.wait_hours = 24;
    let avc = "Show S01E01 1080p WEB-DL H.264";
    let hevc = "Show S01E01 1080p WEB-DL HEVC";
    let d = evaluate_candidate(&s, avc, 1000);
    assert_eq!(d.action, JobAction::Hold);
    record_episode(&mut s, &d, "", avc, "magnet:a", 1000);
    let d2 = evaluate_candidate(&s, hevc, 2000);
    assert_eq!(d2.action, JobAction::Add);
    record_episode(&mut s, &d2, "job2", hevc, "magnet:b", 2000);
    // The preferred codec is already out: AVC afterwards is not downloaded.
    assert_eq!(evaluate_candidate(&s, avc, 3000).action, JobAction::Ignore);
}

#[test]
fn preferred_codec_upgrades_a_downloaded_avc_inside_the_window() {
    let mut s = series_with("Show");
    s.profile.preferred_codec = "HEVC".to_owned();
    s.profile.wait_hours = 24;
    let avc = "Show S01E01 1080p WEB-DL H.264";
    // Wait expired once: the AVC release was downloaded.
    let d = evaluate_candidate(&s, avc, 1000);
    record_episode(&mut s, &d, "", avc, "magnet:a", 1000);
    let late = 1000 + 25 * 3600;
    let d = evaluate_candidate(&s, avc, late);
    assert_eq!(d.action, JobAction::Add);
    record_episode(&mut s, &d, "job1", avc, "magnet:a", late);
    // HEVC shows up later inside a fresh window: upgrade once.
    let d = evaluate_candidate(&s, "Show S01E01 1080p WEB-DL HEVC", late + 3600);
    assert_eq!(d.action, JobAction::Upgrade);
}

#[test]
fn preferred_channels_is_a_strict_filter() {
    let mut s = series_with("Show");
    s.profile.preferred_channels = "5.1".to_owned();
    s.profile.wait_hours = 24;
    let two = "Show S01E01 1080p AMZN WEB-DL DUAL DDP2.0 H.264";
    let six = "Show S01E01 1080p NF WEB-DL DUAL DDP5.1 H.264";
    let d = evaluate_candidate(&s, two, 1000);
    assert_eq!(d.action, JobAction::Ignore);
    assert_eq!(d.reason, "audio-channels-mismatch");
    let d2 = evaluate_candidate(&s, six, 2000);
    assert_eq!(d2.action, JobAction::Add);
    record_episode(&mut s, &d2, "job2", six, "magnet:b", 2000);
    let d3 = evaluate_candidate(&s, two, 3000);
    assert_eq!(d3.action, JobAction::Ignore);
    assert_eq!(d3.reason, "audio-channels-mismatch");
    // The filter is strict regardless of the wait window.
    let mut no_wait = series_with("Show");
    no_wait.profile.preferred_channels = "5.1".to_owned();
    let d = evaluate_candidate(&no_wait, two, 1000);
    assert_eq!(d.action, JobAction::Ignore);
    assert_eq!(d.reason, "audio-channels-mismatch");
    assert_eq!(
        evaluate_candidate(&no_wait, six, 1000).action,
        JobAction::Add
    );
    // And reversed: preferring 2.0 rejects a 5.1-only release.
    let mut two_pref = series_with("Show");
    two_pref.profile.preferred_channels = "2.0".to_owned();
    let d = evaluate_candidate(&two_pref, six, 1000);
    assert_eq!(d.action, JobAction::Ignore);
    assert_eq!(d.reason, "audio-channels-mismatch");
    assert_eq!(
        evaluate_candidate(&two_pref, two, 2000).action,
        JobAction::Add
    );
    // A title without a channel tag cannot prove a match, so it is rejected too.
    let untagged = "Show S01E01 1080p WEB-DL H.264";
    let d = evaluate_candidate(&two_pref, untagged, 3000);
    assert_eq!(d.action, JobAction::Ignore);
    assert_eq!(d.reason, "audio-channels-mismatch");
}
