//! Every option bubble in the RSS Downloader must be something a rule or a
//! followed show can actually match.
use pixeltorrent::release;
use pixeltorrent::rules::{title_matches_rule, DownloadRule};

fn rule_with(f: impl FnOnce(&mut DownloadRule)) -> DownloadRule {
    let mut r = DownloadRule::new("t");
    f(&mut r);
    r
}

#[test]
fn resolution_labels_match_by_quality_bucket() {
    let hd = rule_with(|r| r.resolution = "HD".into());
    assert!(title_matches_rule(&hd, "Show S01E01 1080p WEB-DL"));
    assert!(title_matches_rule(&hd, "Show S01E01 720p WEB-DL"));
    assert!(!title_matches_rule(&hd, "Show S01E01 2160p WEB-DL"));
    assert!(!title_matches_rule(&hd, "Show S01E01 480p WEB-DL"));
    let sd = rule_with(|r| r.resolution = "SD".into());
    assert!(title_matches_rule(&sd, "Show S01E01 480p DVDRip"));
    assert!(!title_matches_rule(&sd, "Show S01E01 1080p WEB-DL"));
    let uhd = rule_with(|r| r.resolution = "4K".into());
    assert!(title_matches_rule(&uhd, "Show S01E01 2160p WEB-DL"));
    assert!(!title_matches_rule(&uhd, "Show S01E01 1080p WEB-DL"));
    // Exact values and OR lists still work.
    let both = rule_with(|r| r.resolution = "720p, 1080p".into());
    assert!(title_matches_rule(&both, "Show S01E01 720p"));
    assert!(!title_matches_rule(&both, "Show S01E01 2160p"));
}

#[test]
fn followed_show_ceiling_understands_labels() {
    let parse = |t: &str| release::parse(t);
    let ok = |max: &str, t: &str| pixeltorrent::series::within_max_resolution(max, &parse(t));
    assert!(ok("", "Show S01E01 2160p"));
    assert!(ok("1080p", "Show S01E01 720p"));
    assert!(!ok("1080p", "Show S01E01 2160p"));
    assert!(ok("HD", "Show S01E01 1080p"));
    assert!(!ok("HD", "Show S01E01 2160p"));
    assert!(ok("4K", "Show S01E01 2160p"));
    assert!(ok("SD", "Show S01E01 480p"));
    assert!(!ok("SD", "Show S01E01 1080p"));
}

/// Each bubble offered in the editor is a value the parser really produces.
#[test]
fn every_option_bubble_is_a_value_the_parser_produces() {
    let titles = [
        "Show S01E01 1080p BluRay x265 FLAC",
        "Show S01E01 1080p WEBRip HEVC AAC",
        "Show S01E01 1080p WEB-DL AV1 Opus",
        "Show S01E01 1080p WEB-DL H.264 EAC3 OV",
        "Show S01E01 720p HDTV AC3 DUB",
        "Show S01E01 480p DVDRip DTS DUAL",
        "Show S01E01 1080p WEB-DL MULTI",
        "Show S01E01 2160p WEB-DL",
    ];
    let parsed: Vec<_> = titles.iter().map(|t| release::parse(t)).collect();
    let seen = |pick: &dyn Fn(&release::ParsedRelease) -> Option<String>, want: &str| {
        parsed
            .iter()
            .any(|p| pick(p).is_some_and(|v| v.eq_ignore_ascii_case(want)))
    };
    for s in ["WEB-DL", "WEBRip", "BluRay", "HDTV", "DVDRip"] {
        assert!(seen(&|p| p.source.clone(), s), "source {s}");
    }
    for v in ["HEVC", "H.264", "AV1"] {
        assert!(seen(&|p| p.video_codec.clone(), v), "video {v}");
    }
    for a in ["AAC", "FLAC", "EAC3", "AC3", "DTS", "Opus"] {
        assert!(seen(&|p| p.audio_codec.clone(), a), "audio {a}");
    }
    for v in ["OV", "DUB", "DUAL", "MULTI"] {
        assert!(seen(&|p| p.version.clone(), v), "version {v}");
    }
    for r in ["720p", "1080p", "2160p"] {
        assert!(seen(&|p| p.resolution.clone(), r), "resolution {r}");
    }
}
