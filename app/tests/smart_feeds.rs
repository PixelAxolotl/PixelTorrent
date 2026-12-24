#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{self, SmartRule};
use pixeltorrent::release::{self, Quality};
use pixeltorrent::rss::{poll_feeds, title_matches, Http};
use pixeltorrent::store::{Feed, Store};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-smart-rss-test-{}-{n}",
        std::process::id()
    ));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct FakeHttp {
    pages: HashMap<String, String>,
}

impl Http for FakeHttp {
    fn fetch(&self, url: &str) -> Result<String, String> {
        self.pages.get(url).cloned().ok_or_else(|| "404".to_owned())
    }
}

const OLD: u64 = 1_700_000_000;
const NOW: u64 = 1_800_000_000;
const DATE: &str = "Mon, 01 Jan 2024 00:00:00 GMT";

fn item(title: &str, hash: char) -> String {
    let link = format!("magnet:?xt=urn:btih:{}", hash.to_string().repeat(40));
    format!(
        "<item><guid>{link}</guid><title>{title}</title><link>{link}</link><pubDate>{DATE}</pubDate></item>"
    )
}

fn channel(items: &str) -> String {
    format!("<rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>")
}

fn rule() -> SmartRule {
    SmartRule {
        min_quality: "HD".into(),
        source: "WEBRip".into(),
        video_codec: "HEVC".into(),
        audio_codec: "AAC".into(),
        version: "OV".into(),
        group: String::new(),
    }
}

#[test]
fn parses_common_release_attributes() {
    let p = release::parse("[Erai-raws] Show - 02 [1080p CR WEBRip HEVC AAC 2.0 OV].mkv");
    assert_eq!(p.group.as_deref(), Some("Erai-raws"));
    assert_eq!(p.resolution.as_deref(), Some("1080p"));
    assert_eq!(p.quality, Some(Quality::Hd));
    assert_eq!(p.source.as_deref(), Some("WEBRip"));
    assert_eq!(p.video_codec.as_deref(), Some("HEVC"));
    assert_eq!(p.audio_codec.as_deref(), Some("AAC"));
    assert_eq!(p.audio_channels.as_deref(), Some("2.0"));
    assert_eq!(p.version.as_deref(), Some("OV"));
    assert_eq!(p.service.as_deref(), Some("Crunchyroll"));
    assert_eq!(p.episodes, vec![2]);
}

#[test]
fn smart_poll_adds_only_matching_fresh_items() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let id = commands::add_feed_with_rule(&store, url, "Show", "S01E01-E06", "", "", "", &rule())
        .unwrap();
    let mut feed = store
        .load_feeds()
        .unwrap()
        .into_iter()
        .find(|f| f.id == id)
        .unwrap();
    feed.last_seen = Some(OLD);
    store.add_feed(&feed).unwrap();
    let xml = channel(&format!(
        "{}{}{}{}{}{}",
        item("Show S01E01 1080p WEBRip HEVC AAC OV", 'a'),
        item("Show S01E02 480p WEBRip HEVC AAC OV", 'b'),
        item("Show S01E03 1080p WEB-DL HEVC AAC OV", 'c'),
        item("Show S01E04 1080p WEBRip HEVC AAC DUB", 'd'),
        item("Show S01E05 2160p WEBRip HEVC AAC DUAL", 'e'),
        item("Show S01E06 2160p WEBRip HEVC AAC OV", 'f'),
    ));
    let http = FakeHttp {
        pages: HashMap::from([(url.to_owned(), xml)]),
    };
    let mut added = Vec::new();
    let report = poll_feeds(&store, &http, NOW, &mut |link, _| {
        added.push(link.to_owned());
        Ok(())
    })
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(added.len(), 2);
    assert!(added[0].contains(&"a".repeat(40)));
    assert!(added[1].contains(&"f".repeat(40)));
    let cached = commands::feed_entries(&store, &id, "").unwrap();
    assert_eq!(cached.len(), 6);
}

#[test]
fn smart_only_rule_works_with_empty_name_filter() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let mut feed = Feed::new(url, "");
    feed.min_quality = "HD".into();
    feed.last_seen = Some(OLD);
    let id = feed.id.clone();
    store.add_feed(&feed).unwrap();
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&format!(
                "{}{}",
                item("Anything 1080p", 'a'),
                item("Anything 480p", 'b')
            )),
        )]),
    };
    let mut added = Vec::new();
    poll_feeds(&store, &http, NOW, &mut |link, _| {
        added.push(link.to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(added.len(), 1);
    assert!(added[0].contains(&"a".repeat(40)));
    assert_eq!(
        commands::feed_entries(&store, &id, "anything")
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        commands::feed_entries(&store, &id, "1080").unwrap().len(),
        1
    );
}

#[test]
fn dash_episode_and_update_feed_rule() {
    let mut feed = Feed::new("https://example.com/rss", "Show");
    feed.episodes = "E02".into();
    assert!(title_matches(&feed, "Show - 02 [1080p]"));
    assert!(!title_matches(&feed, "Show - 03 [1080p]"));

    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let id = commands::add_feed(&store, "https://example.com/rss", "Show", "", "", "", "").unwrap();
    commands::update_feed(
        &store,
        &id,
        "Other",
        "S01",
        "must",
        "cam",
        "D:\\dl",
        &SmartRule {
            min_quality: "UHD".into(),
            source: "WEB-DL".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let saved = store.load_feeds().unwrap().remove(0);
    assert_eq!(saved.filter, "Other");
    assert_eq!(saved.min_quality, "UHD");
    assert_eq!(saved.source, "WEB-DL");
    assert_eq!(saved.rule_dir, "D:\\dl");
    assert!(
        commands::update_feed(&store, "missing", "", "", "", "", "", &SmartRule::default())
            .is_err()
    );
}

#[test]
fn old_feed_json_loads_with_empty_smart_fields() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let json = r#"{
        "abc": {
            "id": "abc",
            "url": "https://example.com/rss",
            "filter": "Show",
            "last_seen": null,
            "seen": []
        }
    }"#;
    std::fs::write(dir.join("rss.json"), json).unwrap();
    let feeds = store.load_feeds().unwrap();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0].filter, "Show");
    assert_eq!(feeds[0].min_quality, "");
    assert_eq!(feeds[0].group, "");
}

struct ReleaseCase {
    title: &'static str,
    group: Option<&'static str>,
    show: Option<&'static str>,
    season: Option<u32>,
    episodes: &'static [u32],
    absolute: Option<u32>,
    batch: bool,
    resolution: Option<&'static str>,
    source: Option<&'static str>,
    video: Option<&'static str>,
    audio: Option<&'static str>,
    channels: Option<&'static str>,
    version: Option<&'static str>,
    subs: Option<&'static str>,
    hdr: Option<&'static str>,
    container: Option<&'static str>,
}

#[test]
fn parses_fansub_scene_and_pack_styles() {
    let cases = [
        ReleaseCase {
            title: "[SubsPlease] Frieren - 07 (1080p) [ABCD1234].mkv",
            group: Some("SubsPlease"),
            show: Some("Frieren"),
            season: None,
            episodes: &[7],
            absolute: None,
            batch: false,
            resolution: Some("1080p"),
            source: None,
            video: None,
            audio: None,
            channels: None,
            version: None,
            subs: None,
            hdr: None,
            container: Some("MKV"),
        },
        ReleaseCase {
            title: "[Group] Title - 07 [1080p][HEVC][Dual Audio][Multi-Subs]",
            group: Some("Group"),
            show: Some("Title"),
            season: None,
            episodes: &[7],
            absolute: None,
            batch: false,
            resolution: Some("1080p"),
            source: None,
            video: Some("HEVC"),
            audio: None,
            channels: None,
            version: Some("DUAL"),
            subs: Some("Multi-subs"),
            hdr: None,
            container: None,
        },
        ReleaseCase {
            title: "Show.S01E07.1080p.WEB-DL.DDP5.1.H.264-GROUP",
            group: Some("GROUP"),
            show: Some("Show"),
            season: Some(1),
            episodes: &[7],
            absolute: None,
            batch: false,
            resolution: Some("1080p"),
            source: Some("WEB-DL"),
            video: Some("H.264"),
            audio: Some("EAC3"),
            channels: Some("5.1"),
            version: None,
            subs: None,
            hdr: None,
            container: None,
        },
        ReleaseCase {
            title: "Show S02 [BD 1080p FLAC Batch]",
            group: None,
            show: Some("Show"),
            season: Some(2),
            episodes: &[],
            absolute: None,
            batch: true,
            resolution: Some("1080p"),
            source: Some("BluRay"),
            video: None,
            audio: Some("FLAC"),
            channels: None,
            version: None,
            subs: None,
            hdr: None,
            container: None,
        },
        ReleaseCase {
            title: "Naruto 107 [1080p]",
            group: None,
            show: Some("Naruto"),
            season: None,
            episodes: &[107],
            absolute: Some(107),
            batch: false,
            resolution: Some("1080p"),
            source: None,
            video: None,
            audio: None,
            channels: None,
            version: None,
            subs: None,
            hdr: None,
            container: None,
        },
        ReleaseCase {
            title: "[SomeGroup] Other Show - 12 [2160p WEB-DL HDR DDP5.1 Dolby Vision][Multi-Subs]",
            group: Some("SomeGroup"),
            show: Some("Other Show"),
            season: None,
            episodes: &[12],
            absolute: None,
            batch: false,
            resolution: Some("2160p"),
            source: Some("WEB-DL"),
            video: None,
            audio: Some("EAC3"),
            channels: Some("5.1"),
            version: None,
            subs: Some("Multi-subs"),
            hdr: Some("Dolby Vision"),
            container: None,
        },
        // A show name ending in a pack word keeps it without episode evidence.
        ReleaseCase {
            title: "Rat Pack 1080p",
            group: None,
            show: Some("Rat Pack"),
            season: None,
            episodes: &[],
            absolute: None,
            batch: false,
            resolution: Some("1080p"),
            source: None,
            video: None,
            audio: None,
            channels: None,
            version: None,
            subs: None,
            hdr: None,
            container: None,
        },
    ];
    for c in cases {
        let p = release::parse(c.title);
        assert_eq!(p.group.as_deref(), c.group, "group: {}", c.title);
        assert_eq!(p.title.as_deref(), c.show, "show title: {}", c.title);
        assert_eq!(p.season, c.season, "season: {}", c.title);
        assert_eq!(p.episodes, c.episodes, "episodes: {}", c.title);
        assert_eq!(p.absolute_ep, c.absolute, "absolute: {}", c.title);
        assert_eq!(p.batch, c.batch, "batch: {}", c.title);
        assert_eq!(
            p.resolution.as_deref(),
            c.resolution,
            "resolution: {}",
            c.title
        );
        assert_eq!(p.source.as_deref(), c.source, "source: {}", c.title);
        assert_eq!(p.video_codec.as_deref(), c.video, "video: {}", c.title);
        assert_eq!(p.audio_codec.as_deref(), c.audio, "audio: {}", c.title);
        assert_eq!(
            p.audio_channels.as_deref(),
            c.channels,
            "channels: {}",
            c.title
        );
        assert_eq!(p.version.as_deref(), c.version, "version: {}", c.title);
        assert_eq!(p.subs.as_deref(), c.subs, "subs: {}", c.title);
        assert_eq!(p.hdr.as_deref(), c.hdr, "hdr: {}", c.title);
        assert_eq!(
            p.container.as_deref(),
            c.container,
            "container: {}",
            c.title
        );
    }
}

#[test]
fn badges_are_plain_language_with_tips() {
    let p = release::parse("[SubsPlease] Frieren - 07 (1080p) [ABCD1234].mkv");
    let badges = release::badges(&p);
    let texts: Vec<&str> = badges.iter().map(|(t, _)| t.as_str()).collect();
    assert!(texts.contains(&"1080p"), "{texts:?}");
    assert!(texts.contains(&"E07"), "{texts:?}");
    assert!(texts.contains(&"MKV"), "{texts:?}");
    assert!(texts.contains(&"by SubsPlease"), "{texts:?}");
    // Coarse bucket hides behind the resolution.
    assert!(!texts.contains(&"HD"), "{texts:?}");
    for (_, kind) in &badges {
        assert!(!release::badge_tip(kind).is_empty(), "{kind}");
    }
    let p = release::parse("[Group] Title - 07 [1080p][HEVC][Dual Audio][Multi-Subs]");
    let texts: Vec<String> = release::badges(&p).into_iter().map(|(t, _)| t).collect();
    assert!(texts.contains(&"Dual audio".to_owned()), "{texts:?}");
    assert!(texts.contains(&"Multi-subs".to_owned()), "{texts:?}");
}
