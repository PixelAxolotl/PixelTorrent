use pixeltorrent::release::parse;
use pixeltorrent::rss::{self, NewLink};
use pixeltorrent::series::{evaluate_candidate, record_episode, BatchPolicy, JobAction, Series};
use pixeltorrent::series_poll::plan_for_item;
use pixeltorrent::store::Feed;

const SUBS_S2: &str =
    "[SubsPlease] Hyouken no Majutsushi ga Sekai wo Suberu S2 - 11 (1080p) [146480AA].mkv";

fn pairs(title: &str) -> Vec<(Option<u32>, u32)> {
    parse(title).season_episodes
}

fn spec_feed(show: &str, episodes: &str) -> Feed {
    let mut feed = Feed::new("https://example.test/rss", show);
    feed.episodes = episodes.to_owned();
    feed
}

fn item(feed_id: &str, title: &str, n: usize) -> NewLink {
    NewLink {
        feed_id: feed_id.to_owned(),
        link: format!("magnet:?xt=urn:btih:{n:040}"),
        title: title.to_owned(),
        key: title.to_owned(),
        time: 1,
    }
}

#[test]
fn subsplease_season_dash_episode_is_one_episode() {
    let p = parse(SUBS_S2);
    assert_eq!(p.season, Some(2));
    assert_eq!(p.episodes, vec![11]);
    assert_eq!(p.season_episodes, vec![(Some(2), 11)]);
    assert!(!p.batch);
    assert!(p.pack_seasons.is_empty());
    assert_eq!(
        p.title.as_deref(),
        Some("Hyouken no Majutsushi ga Sekai wo Suberu")
    );
}

#[test]
fn season_dash_episode_matches_rule_and_feed_filters() {
    let title = "[SubsPlease] Ao Ashi S2 - 11 (1080p) [ABCDEF12].mkv";
    assert!(!rss::title_matches(&spec_feed("Ao Ashi", "E11"), title));
    assert!(rss::title_matches(&spec_feed("Ao Ashi", "S02E11"), title));
    assert!(rss::title_matches(&spec_feed("Ao Ashi", "S02"), title));
}

#[test]
fn season_pack_stays_a_pack() {
    let p = parse("[Group] Show S02 [BD 1080p FLAC Batch]");
    assert!(p.season_episodes.is_empty());
    assert!(p.episodes.is_empty());
    assert_eq!(p.pack_seasons, vec![2]);
    assert!(p.batch);
}

#[test]
fn episode_ranges_expand_with_their_season() {
    let want: Vec<(Option<u32>, u32)> = (1..=4).map(|e| (Some(1), e)).collect();
    assert_eq!(pairs("Show S01E01-E04 1080p"), want);
    assert_eq!(pairs("Show S01E01-04 1080p"), want);
    assert_eq!(pairs("Show S01E01E02E03E04 1080p"), want);
    // A resolution after the dash is not an episode range.
    assert_eq!(pairs("Show S01E01-1080p"), vec![(Some(1), 1)]);
}

#[test]
fn cross_season_titles_keep_each_season() {
    assert_eq!(
        pairs("Show S01E12 S02E01"),
        vec![(Some(1), 12), (Some(2), 1)]
    );
    let mut s = Series::new("s1", "Show");
    let d = evaluate_candidate(&s, "Show S01E12 S02E01 1080p", 1);
    assert_eq!(d.keys, vec!["S01E12".to_owned(), "S02E01".to_owned()]);
    record_episode(&mut s, &d, "job1", "Show S01E12 S02E01", "magnet:a", 1);
    // Real S01E01 is not covered by S02E01.
    let d = evaluate_candidate(&s, "Show S01E01 1080p", 2);
    assert_eq!(d.action, JobAction::Add);
}

#[test]
fn version_suffix_and_fraction() {
    assert_eq!(pairs("Show S01E01v2 1080p"), vec![(Some(1), 1)]);
    assert_eq!(parse("Show - 07v2 [1080p]").episodes, vec![7]);
    assert_eq!(
        parse("[Group] Show - 07v2 (1080p)").title.as_deref(),
        Some("Show")
    );
    assert!(pairs("Show E07.5 1080p").is_empty());
    assert!(pairs("Show S01E07.5 1080p").is_empty());
}

#[test]
fn crc_with_leading_e_is_not_an_episode() {
    let feed = spec_feed("Show", "E1234567");
    assert!(!rss::title_matches(&feed, "Show [E1234567] 1080p"));
    assert!(rss::title_matches(
        &spec_feed("Show", "E1234"),
        "Show E1234"
    ));
    assert!(pairs("Show [ECD14E09]").is_empty());
}

#[test]
fn four_digit_absolute_episode_reaches_rules() {
    let title = "[SubsPlease] One Piece - 1150 (1080p) [ABCDEF12].mkv";
    assert_eq!(parse(title).episodes, vec![1150]);
    assert!(rss::title_matches(&spec_feed("One Piece", "E1150"), title));
    // A year after a dash is not an episode.
    assert!(pairs("Movie - 2019 (BDRip)").is_empty());
}

#[test]
fn titles_ending_in_tag_words_or_numbers_keep_their_name() {
    assert_eq!(
        parse("[SubsPlease] Yowaki Max - 11 (1080p) [ABCDEF12].mkv")
            .title
            .as_deref(),
        Some("Yowaki Max")
    );
    assert_eq!(
        parse("The 100 S01E01 1080p WEB-DL").title.as_deref(),
        Some("The 100")
    );
    assert_eq!(parse("Naruto 107").title.as_deref(), Some("Naruto"));
    assert_eq!(
        parse("Show Name 2024 S01E01 1080p").title.as_deref(),
        Some("Show Name")
    );
}

#[test]
fn followed_season_two_show_downloads_the_next_episode() {
    let feed = Feed::new("https://example.test/rss", "");
    let mut s = Series::new("s1", "Hyouken no Majutsushi ga Sekai wo Suberu");
    s.exact = true;
    s.feed_urls = vec![feed.url.clone()];
    let ten = SUBS_S2.replace("11", "10");
    let d = evaluate_candidate(&s, &ten, 1);
    assert_eq!(d.action, JobAction::Add);
    record_episode(&mut s, &d, "job10", &ten, "magnet:a", 1);
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&feed),
        &item(&feed.id, SUBS_S2, 1),
        2,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
    assert_eq!(plan.decision.keys, vec!["S02E11".to_owned()]);
    // Later singles still dedupe against the recorded keys.
    record_episode(&mut s, &plan.decision, "job11", SUBS_S2, "magnet:b", 2);
    let again = evaluate_candidate(&s, SUBS_S2, 3);
    assert_eq!(again.action, JobAction::Ignore);
}

#[test]
fn a_range_release_does_not_redownload_its_middle_episodes() {
    let mut s = Series::new("s1", "Show");
    let d = evaluate_candidate(&s, "Show S01E01-E04 1080p", 1);
    assert_eq!(d.keys.len(), 4);
    record_episode(&mut s, &d, "job1", "Show S01E01-E04", "magnet:a", 1);
    assert_eq!(
        evaluate_candidate(&s, "Show S01E03 1080p", 2).action,
        JobAction::Ignore
    );
    assert_eq!(
        evaluate_candidate(&s, "Show S01E05 1080p", 2).action,
        JobAction::Add
    );
}

fn pack_series(policy: BatchPolicy) -> Series {
    let mut s = Series::new("s1", "Show");
    s.profile.batch = policy;
    s
}

#[test]
fn season_pack_follows_batch_policy() {
    let pack = "[Group] Show S02 Complete (1080p)";
    let skip = evaluate_candidate(&pack_series(BatchPolicy::Skip), pack, 1);
    assert_eq!(
        (skip.action, skip.reason.as_str()),
        (JobAction::Ignore, "batch-skipped")
    );
    for policy in [BatchPolicy::Prefer, BatchPolicy::Only] {
        let d = evaluate_candidate(&pack_series(policy), pack, 1);
        assert_eq!(
            (d.action, d.reason.as_str()),
            (JobAction::Add, "season-pack")
        );
        assert_eq!(d.keys, vec!["S02PACK".to_owned()]);
    }
}

#[test]
fn recorded_pack_covers_its_season_and_singles_are_rejected_in_only_mode() {
    let mut s = pack_series(BatchPolicy::Only);
    let pack = "[Group] Show S02 Complete (1080p)";
    let d = evaluate_candidate(&s, pack, 1);
    record_episode(&mut s, &d, "job1", pack, "magnet:a", 1);
    assert!(s.last_episode.is_none());
    // The same pack again is a duplicate.
    assert_eq!(evaluate_candidate(&s, pack, 2).reason, "duplicate");
    // Only mode never takes singles.
    let single = evaluate_candidate(&s, "Show S02E01 1080p", 2);
    assert_eq!(single.action, JobAction::Ignore);
    // Prefer mode: singles of a packed season are covered, other seasons are not.
    s.profile.batch = BatchPolicy::Prefer;
    let covered = evaluate_candidate(&s, "Show S02E01 1080p", 2);
    assert_eq!(
        (covered.action, covered.reason.as_str()),
        (JobAction::Ignore, "covered-by-pack")
    );
    assert_eq!(
        evaluate_candidate(&s, "Show S03E01 1080p", 2).action,
        JobAction::Add
    );
}

#[test]
fn pack_covered_key_is_excluded_from_mixed_batch() {
    let mut s = pack_series(BatchPolicy::Prefer);
    let ep = evaluate_candidate(&s, "Show S01E12 1080p", 1);
    record_episode(&mut s, &ep, "job1", "Show S01E12 1080p", "magnet:a", 1);
    let pack = "[Group] Show S02 Complete (1080p)";
    let pd = evaluate_candidate(&s, pack, 2);
    record_episode(&mut s, &pd, "job2", pack, "magnet:b", 2);
    let d = evaluate_candidate(&s, "Show S01E12 S02E01 1080p", 3);
    assert_eq!(d.action, JobAction::Ignore, "{:?}", d.reason);
    assert_ne!(d.reason, "new-episode");
}

#[test]
fn two_season_markers_count_as_batch_and_label_both() {
    let p = parse("Show S01E01 S02E01 1080p");
    assert_eq!(p.season_episodes, vec![(Some(1), 1), (Some(2), 1)]);
    assert!(p.batch);
    assert_eq!(
        pixeltorrent::release::episode_label(&p).as_deref(),
        Some("S01E01, S02E01")
    );
}

#[test]
fn pack_is_skipped_when_the_season_already_downloaded_episodes() {
    let mut s = pack_series(BatchPolicy::Prefer);
    let d = evaluate_candidate(&s, "Show S02E01 1080p", 1);
    record_episode(&mut s, &d, "job1", "Show S02E01", "magnet:a", 1);
    let d = evaluate_candidate(&s, "[Group] Show S02 Complete (1080p)", 2);
    assert_eq!(
        (d.action, d.reason.as_str()),
        (JobAction::Ignore, "season-covered")
    );
}
