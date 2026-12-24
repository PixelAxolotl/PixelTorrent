#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands;
use pixeltorrent::rules::{self, DownloadRule, FacetFilter, SimpleFacets};
use pixeltorrent::store::{CachedEntry, Feed, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-rss-rules-test-{}-{n}",
        std::process::id()
    ));
    temp::prepare(&dir);
    dir
}

fn entry(key: &str, title: &str, time: u64) -> CachedEntry {
    CachedEntry {
        title: title.to_owned(),
        link: format!("https://example.com/{key}"),
        time,
        key: key.to_owned(),
    }
}

fn migrated_feed(url: &str) -> Feed {
    let mut feed = Feed::new(url, "Show");
    feed.episodes = "S01E01-E06".to_owned();
    feed.source = "WEBRip".to_owned();
    feed
}

#[test]
fn migrates_per_feed_fields_into_a_rule() {
    let store = Store::open(fresh_dir()).unwrap();
    let url = "https://example.com/rss";
    let feed = migrated_feed(url);
    let feed_id = feed.id.clone();
    store.add_feed(&feed).unwrap();

    let added = commands::migrate_feed_rules(&store).unwrap();
    assert_eq!(added, 1);

    // Idempotent: a second pass adds nothing.
    assert_eq!(commands::migrate_feed_rules(&store).unwrap(), 0);

    let rules = store.load_rules().unwrap();
    assert_eq!(rules.len(), 1);
    let rule = &rules[0];
    assert!(rule.applies_to(&feed_id));
    assert!(rules::title_matches_rule(
        rule,
        "Show S01E01 1080p WEBRip HEVC AAC OV"
    ));
    assert!(!rules::title_matches_rule(
        rule,
        "Other S01E01 1080p WEBRip HEVC AAC OV"
    ));
}

#[test]
fn rule_applicability_follows_enabled_and_feed_list() {
    let mut rule = DownloadRule::new("an");
    rule.show = "Show".to_owned();
    rule.feed_ids = vec!["feed-a".to_owned()];
    let rules = vec![rule];

    assert!(rules::any_rule_matches(
        &rules,
        "feed-a",
        "Show S01E01",
        || false
    ));
    // Applies to a different feed: no fallback to legacy when a rule
    // claims the feed list... but no rule applies here, so legacy decides.
    assert!(!rules::any_rule_matches(
        &rules,
        "feed-b",
        "Show S01E01",
        || false
    ));
    assert!(rules::any_rule_matches(
        &rules,
        "feed-b",
        "Show S01E01",
        || true
    ));

    // Disabled rule never matches; legacy decides.
    let mut off = rules.clone();
    off[0].enabled = false;
    assert!(!rules::any_rule_matches(
        &off,
        "feed-a",
        "Show S01E01",
        || false
    ));
}

#[test]
fn simple_facet_ticks_build_an_or_rule() {
    let titles = [
        "[Erai-raws] Show - 02 [1080p WEBRip HEVC EAC3].mkv",
        "[SubsPlease] Show - 03 [720p WEBRip H.264 AAC].mkv",
    ];
    let refs: Vec<&str> = titles.to_vec();
    let options = rules::facets_from_titles(&refs);
    assert!(options.resolutions.contains(&"1080p".to_owned()));
    assert!(options.resolutions.contains(&"720p".to_owned()));

    // Tick both resolutions (OR) plus one codec.
    let facets = SimpleFacets {
        show_query: "Show".to_owned(),
        resolutions: vec!["1080p".to_owned(), "720p".to_owned()],
        video_codecs: vec!["HEVC".to_owned()],
        ..SimpleFacets::default()
    };
    let mut rule = DownloadRule::new("f");
    rules::simple_to_rule(&mut rule, &facets);
    assert!(rules::title_matches_rule(&rule, titles[0]));
    // HEVC tick excludes the H.264 release even though 720p is ticked.
    assert!(!rules::title_matches_rule(&rule, titles[1]));

    let facets = SimpleFacets {
        show_query: "Show".to_owned(),
        resolutions: vec!["1080p".to_owned(), "720p".to_owned()],
        ..SimpleFacets::default()
    };
    let mut rule = DownloadRule::new("g");
    rules::simple_to_rule(&mut rule, &facets);
    assert!(rules::title_matches_rule(&rule, titles[0]));
    assert!(rules::title_matches_rule(&rule, titles[1]));
}

#[test]
fn multi_word_search_is_order_free_case_insensitive_plus_facets() {
    let store = Store::open(fresh_dir()).unwrap();
    store
        .save_entry_cache(
            "f1",
            &[
                entry(
                    "a",
                    "[Erai-raws] Show Name - 02 [1080p WEBRip HEVC AAC].mkv",
                    3,
                ),
                entry(
                    "b",
                    "[SubsPlease] Other - 01 [720p WEBRip H.264 AAC].mkv",
                    2,
                ),
            ],
        )
        .unwrap();

    // Words match in any order and case.
    let hits =
        commands::search_entries_filtered(&store, "show 1080p", &FacetFilter::default()).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].title.contains("Show Name"));
    let hits =
        commands::search_entries_filtered(&store, "1080P SHOW", &FacetFilter::default()).unwrap();
    assert_eq!(hits.len(), 1);

    // Facet narrowing stacks on the word filter.
    let filter = FacetFilter {
        resolutions: vec!["1080p".to_owned()],
        ..FacetFilter::default()
    };
    let hits = commands::search_entries_filtered(&store, "show", &filter).unwrap();
    assert_eq!(hits.len(), 1);
    let filter = FacetFilter {
        resolutions: vec!["2160p".to_owned()],
        ..FacetFilter::default()
    };
    let hits = commands::search_entries_filtered(&store, "show", &filter).unwrap();
    assert!(hits.is_empty());

    // Empty query with no facets still returns nothing.
    let hits = commands::search_entries_filtered(&store, "", &FacetFilter::default()).unwrap();
    assert!(hits.is_empty());
}
