use crate::store::Feed;

/// Coarse quality bucket derived from release resolution tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Sd,
    Hd,
    Uhd,
}

impl Quality {
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Sd => "SD",
            Quality::Hd => "HD",
            Quality::Uhd => "UHD",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Quality::Sd => 0,
            Quality::Hd => 1,
            Quality::Uhd => 2,
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label.trim().to_uppercase().as_str() {
            "SD" => Some(Quality::Sd),
            "HD" => Some(Quality::Hd),
            "UHD" => Some(Quality::Uhd),
            _ => None,
        }
    }
}

/// Structured facts pulled from a release title. Every field is optional;
/// unknown tokens are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedRelease {
    pub resolution: Option<String>,
    pub quality: Option<Quality>,
    pub source: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub version: Option<String>,
    pub service: Option<String>,
    pub group: Option<String>,
    pub container: Option<String>,
    pub season: Option<u32>,
    pub episodes: Vec<u32>,
    pub batch: bool,
    pub year: Option<u32>,
}

fn split_tokens(title: &str) -> Vec<String> {
    let chars: Vec<char> = title.chars().collect();
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let hard_boundary = c.is_whitespace()
            || matches!(c, '[' | ']' | '(' | ')' | '{' | '}' | ',' | ';' | '|' | '/');
        // Dots separate scene-style tokens (Show.S01E01.1080p.WEB-DL) but
        // stay inside H.265, 5.1, AAC2.0 and DD5.1.
        let dotted_h = i > 0
            && matches!(chars[i - 1], 'H' | 'h')
            && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit());
        let channel_dot = chars.get(i + 1).is_some_and(|c| c.is_ascii_digit())
            && !chars.get(i + 2).is_some_and(|c| c.is_ascii_digit());
        let dot_boundary = c == '.' && !(dotted_h || channel_dot);
        if hard_boundary || dot_boundary {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
        .into_iter()
        .map(|t| {
            t.trim_matches(|c: char| matches!(c, ':' | '!' | '?' | '"' | '\'' | '.'))
                .to_uppercase()
        })
        .filter(|t| !t.is_empty())
        .collect()
}

fn is_known_tag(token: &str) -> bool {
    let t = token.trim_matches(|c: char| matches!(c, '.' | ':' | ',' | '-'));
    if t.is_empty() {
        return false;
    }
    matches!(
        t,
        "SD" | "HD"
            | "FHD"
            | "UHD"
            | "4K"
            | "2160P"
            | "1440P"
            | "1080P"
            | "720P"
            | "576P"
            | "480P"
            | "360P"
            | "WEB"
            | "WEBDL"
            | "WEB-DL"
            | "WEBRIP"
            | "WEB-RIP"
            | "BLURAY"
            | "BLU-RAY"
            | "BDRIP"
            | "BRRIP"
            | "HDTV"
            | "DVDRIP"
            | "REMUX"
            | "BDREMUX"
            | "CAM"
            | "HDCAM"
            | "TS"
            | "TELESYNC"
            | "HEVC"
            | "H265"
            | "H.265"
            | "X265"
            | "H264"
            | "H.264"
            | "X264"
            | "AVC"
            | "AV1"
            | "VP9"
            | "XVID"
            | "AAC"
            | "AAC-LC"
            | "HE-AAC"
            | "FLAC"
            | "OPUS"
            | "EAC3"
            | "E-AC3"
            | "DDP"
            | "DD+"
            | "AC3"
            | "AC-3"
            | "DD"
            | "DTS"
            | "DTS-HD"
            | "TRUEHD"
            | "ATMOS"
            | "MP3"
            | "PCM"
            | "LPCM"
            | "OV"
            | "DUB"
            | "DUAL"
            | "MULTI"
            | "CR"
            | "NF"
            | "AMZN"
            | "DSNP"
            | "HIDIVE"
            | "BAHA"
            | "ADN"
            | "VRV"
            | "FUNI"
            | "HULU"
            | "MAX"
            | "ATVP"
            | "MKV"
            | "MP4"
            | "AVI"
            | "M2TS"
    )
}

fn looks_like_tag_sequence(content: &str) -> bool {
    split_tokens(content)
        .iter()
        .any(|t| is_known_tag(t) || parse_episode_token(t).is_some())
}

fn parse_episode_token(token: &str) -> Option<(Option<u32>, u32)> {
    if let Some(rest) = token.strip_prefix('S') {
        if let Some((season, ep)) = rest.split_once('E') {
            if !season.is_empty()
                && season.bytes().all(|b| b.is_ascii_digit())
                && !ep.is_empty()
                && ep.bytes().all(|b| b.is_ascii_digit())
            {
                return Some((season.parse().ok(), ep.parse().ok()?));
            }
        }
    }
    if let Some(rest) = token.strip_prefix('E') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some((None, rest.parse().ok()?));
        }
    }
    None
}

fn bracket_group(title: &str) -> Option<String> {
    let trimmed = title.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let end = trimmed.find(']')?;
    let content = trimmed[1..end].trim();
    if content.is_empty() || content.len() > 40 || looks_like_tag_sequence(content) {
        return None;
    }
    if matches!(
        content.to_uppercase().as_str(),
        "MAGNET" | "TORRENT" | "NZB"
    ) {
        return None;
    }
    // Bracketed scene suffixes like [OV-GROUP] are tags plus group, not a
    // leading fansub group name.
    if let Some((prefix, _)) = content.split_once('-') {
        let prefix = prefix.trim().to_uppercase();
        if is_known_tag(&prefix) || parse_episode_token(&prefix).is_some() {
            return None;
        }
    }
    Some(content.to_owned())
}

fn trailing_group(title: &str, tokens: &[String]) -> Option<String> {
    let last = tokens.last()?;
    if is_known_tag(last) || parse_episode_token(last).is_some() || !last.contains('-') {
        return None;
    }
    let (prefix, suffix) = last.rsplit_once('-')?;
    if prefix.is_empty()
        || suffix.len() < 2
        || suffix.len() > 24
        || !suffix.starts_with(|c: char| c.is_ascii_alphabetic())
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || is_known_tag(suffix)
        || parse_episode_token(suffix).is_some()
        || parse_episode_token(prefix).is_some()
    {
        return None;
    }
    if prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Release tags are suffixes at the end of the title. Only accept when the
    // rest of the title carries at least one recognizable media token.
    let has_media = tokens[..tokens.len() - 1].iter().any(|t| is_known_tag(t));
    if has_media {
        Some(suffix.to_owned())
    } else {
        let _ = title;
        None
    }
}

fn resolution_token(token: &str) -> Option<(Option<&'static str>, Option<Quality>)> {
    match token {
        "2160P" | "4K" | "UHD" => Some((Some("2160p"), Some(Quality::Uhd))),
        "1440P" | "QHD" => Some((Some("1440p"), Some(Quality::Hd))),
        "1080P" | "FHD" => Some((Some("1080p"), Some(Quality::Hd))),
        "720P" => Some((Some("720p"), Some(Quality::Hd))),
        "HD" => Some((None, Some(Quality::Hd))),
        "576P" => Some((Some("576p"), Some(Quality::Sd))),
        "480P" => Some((Some("480p"), Some(Quality::Sd))),
        "360P" => Some((Some("360p"), Some(Quality::Sd))),
        "SD" => Some((None, Some(Quality::Sd))),
        _ => None,
    }
}

fn resolution_rank(res: &str) -> u8 {
    match res {
        "2160p" => 4,
        "1440p" => 3,
        "1080p" => 2,
        "720p" => 1,
        _ => 0,
    }
}

fn source_token(token: &str) -> Option<&'static str> {
    match token {
        "WEB-DL" | "WEBDL" => Some("WEB-DL"),
        "WEBRIP" | "WEB-RIP" => Some("WEBRip"),
        "BLURAY" | "BLU-RAY" | "BDRIP" | "BRRIP" => Some("BluRay"),
        "HDTV" => Some("HDTV"),
        "DVDRIP" => Some("DVDRip"),
        "REMUX" | "BDREMUX" => Some("REMUX"),
        "CAM" | "HDCAM" | "CAMRIP" => Some("CAM"),
        "TS" | "TELESYNC" | "HDTS" => Some("TS"),
        _ => None,
    }
}

fn source_rank(src: &str) -> u8 {
    match src {
        "REMUX" => 6,
        "WEB-DL" => 5,
        "WEBRip" => 4,
        "BluRay" => 3,
        "HDTV" => 2,
        "DVDRip" => 1,
        _ => 0,
    }
}

fn video_codec_token(token: &str) -> Option<&'static str> {
    match token {
        "HEVC" | "H265" | "H.265" | "X265" => Some("HEVC"),
        "H264" | "H.264" | "X264" | "AVC" => Some("H.264"),
        "AV1" => Some("AV1"),
        "VP9" => Some("VP9"),
        "XVID" | "DIVX" => Some("XviD"),
        _ => None,
    }
}

fn channels_suffix(rest: &str) -> Option<Option<&'static str>> {
    let r = rest.trim_start_matches(['-', '+']);
    if r.is_empty() || matches!(r, "LC" | "HE" | "HD" | "MA" | "X" | "AUDIO") {
        return Some(None);
    }
    match r {
        "2.0" | "2CH" => Some(Some("2.0")),
        "5.1" | "6CH" => Some(Some("5.1")),
        "6.1" => Some(Some("6.1")),
        "7.1" | "8CH" => Some(Some("7.1")),
        _ => None,
    }
}

fn audio_codec_token(token: &str) -> Option<(&'static str, Option<&'static str>)> {
    // Longest prefixes first so DDP is not read as DD.
    for (prefix, codec) in [
        ("TRUEHD", "TrueHD"),
        ("DTS-HD", "DTS"),
        ("DTS-X", "DTS"),
        ("E-AC3", "EAC3"),
        ("EAC3", "EAC3"),
        ("DDP", "EAC3"),
        ("DD+", "EAC3"),
        ("ATMOS", "TrueHD"),
        ("FLAC", "FLAC"),
        ("OPUS", "Opus"),
        ("LPCM", "PCM"),
        ("PCM", "PCM"),
        ("AC-3", "AC3"),
        ("AC3", "AC3"),
        ("DD", "AC3"),
        ("DTS", "DTS"),
        ("AAC", "AAC"),
        ("MP3", "MP3"),
    ] {
        if let Some(rest) = token.strip_prefix(prefix) {
            if rest.is_empty() || !rest.starts_with(|c: char| c.is_ascii_alphabetic() && c != 'C') {
                if let Some(ch) = channels_suffix(rest) {
                    return Some((codec, ch));
                }
            } else if let Some(ch) = channels_suffix(rest) {
                return Some((codec, ch));
            }
        }
    }
    None
}

fn service_token(token: &str) -> Option<&'static str> {
    match token {
        "CR" => Some("Crunchyroll"),
        "NF" => Some("Netflix"),
        "AMZN" => Some("Amazon"),
        "DSNP" => Some("Disney+"),
        "HIDIVE" => Some("HIDIVE"),
        "BAHA" => Some("Baha"),
        "ADN" => Some("ADN"),
        "VRV" => Some("VRV"),
        "FUNI" => Some("Funimation"),
        "HULU" => Some("Hulu"),
        "MAX" => Some("Max"),
        "ATVP" => Some("Apple TV+"),
        _ => None,
    }
}

fn version_rank(v: &str) -> u8 {
    match v {
        "OV" => 4,
        "DUB" => 3,
        "DUAL" => 2,
        "MULTI" => 1,
        _ => 0,
    }
}

/// Parse a release title into canonical media attributes.
pub fn parse(title: &str) -> ParsedRelease {
    let mut tokens = split_tokens(title);
    let mut out = ParsedRelease {
        group: bracket_group(title).or_else(|| trailing_group(title, &tokens)),
        ..Default::default()
    };
    // Scene groups stick to the final token (x265-GROUP, OV-GROUP): strip
    // the suffix so the media tag in front of it still parses.
    if let Some(group) = out.group.clone() {
        let suffix = format!("-{}", group.to_uppercase());
        if let Some(last) = tokens.last_mut() {
            if last.len() > suffix.len() && last.ends_with(&suffix) {
                let keep = last.len() - suffix.len();
                last.truncate(keep);
            }
        }
    }
    let mut best_version_rank = 0u8;
    for token in &tokens {
        if let Some((res, qual)) = resolution_token(token) {
            if let Some(res) = res {
                if out
                    .resolution
                    .as_deref()
                    .is_none_or(|old| resolution_rank(res) > resolution_rank(old))
                {
                    out.resolution = Some(res.to_owned());
                }
            }
            if let Some(q) = qual {
                if out.quality.is_none_or(|old| q.rank() > old.rank()) {
                    out.quality = Some(q);
                }
            }
            continue;
        }
        if let Some(src) = source_token(token) {
            if out
                .source
                .as_deref()
                .is_none_or(|old| source_rank(src) > source_rank(old))
            {
                out.source = Some(src.to_owned());
            }
            continue;
        }
        if let Some(codec) = video_codec_token(token) {
            out.video_codec.get_or_insert_with(|| codec.to_owned());
            continue;
        }
        if let Some((codec, channels)) = audio_codec_token(token) {
            out.audio_codec.get_or_insert_with(|| codec.to_owned());
            if let Some(ch) = channels {
                out.audio_channels.get_or_insert_with(|| ch.to_owned());
            }
            continue;
        }
        if matches!(token.as_str(), "2.0" | "5.1" | "6.1" | "7.1") {
            out.audio_channels.get_or_insert_with(|| token.clone());
            continue;
        }
        if matches!(token.as_str(), "MKV" | "MP4" | "AVI" | "M2TS") {
            out.container.get_or_insert_with(|| token.clone());
            continue;
        }
        if let Some(service) = service_token(token) {
            out.service.get_or_insert_with(|| service.to_owned());
            continue;
        }
        let version = match token.as_str() {
            "OV" => Some("OV"),
            "DUB" => Some("DUB"),
            "DUAL" | "DUAL-AUDIO" => Some("DUAL"),
            "MULTI" | "MULTI-AUDIO" => Some("MULTI"),
            _ => None,
        };
        if let Some(v) = version {
            if version_rank(v) > best_version_rank {
                best_version_rank = version_rank(v);
                out.version = Some(v.to_owned());
            }
            continue;
        }
        if matches!(token.as_str(), "BATCH" | "COMPLETE") {
            out.batch = true;
            continue;
        }
        if token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(year) = token.parse::<u32>() {
                if (1950..=2100).contains(&year) {
                    out.year.get_or_insert(year);
                }
            }
        }
    }
    let eps = crate::rss::extract_episodes(title);
    if let Some((season, _)) = eps.iter().find(|(s, _)| s.is_some()) {
        out.season = *season;
    }
    for (_, e) in eps {
        if e != u32::MAX && !out.episodes.contains(&e) {
            out.episodes.push(e);
        }
    }
    if out.episodes.len() > 1 || (out.season.is_some() && out.episodes.is_empty()) {
        out.batch = true;
    }
    out
}

/// True when any structured smart-filter field is set.
pub fn has_smart_rule(feed: &Feed) -> bool {
    !feed.min_quality.trim().is_empty()
        || !feed.source.trim().is_empty()
        || !feed.video_codec.trim().is_empty()
        || !feed.audio_codec.trim().is_empty()
        || !feed.version.trim().is_empty()
        || !feed.group.trim().is_empty()
}

fn same_opt(got: Option<&str>, want: &str) -> bool {
    let want = want.trim();
    want.is_empty() || got.is_some_and(|g| g.eq_ignore_ascii_case(want))
}

/// Structured part of a feed rule. Legacy substring filters live in rss.rs.
pub fn matches_rule(feed: &Feed, parsed: &ParsedRelease) -> bool {
    if let Some(min) = Quality::from_label(&feed.min_quality) {
        match parsed.quality {
            Some(q) if q.rank() >= min.rank() => {}
            _ => return false,
        }
    }
    if !same_opt(parsed.source.as_deref(), &feed.source) {
        return false;
    }
    if !same_opt(parsed.video_codec.as_deref(), &feed.video_codec) {
        return false;
    }
    if !same_opt(parsed.audio_codec.as_deref(), &feed.audio_codec) {
        return false;
    }
    if !same_opt(parsed.version.as_deref(), &feed.version) {
        return false;
    }
    let group = feed.group.trim();
    if !group.is_empty() {
        return parsed
            .group
            .as_deref()
            .is_some_and(|g| g.eq_ignore_ascii_case(group));
    }
    true
}

/// Badge pairs (label, kind) for UI rendering, in a stable display order.
pub fn badges(parsed: &ParsedRelease) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    if let Some(q) = parsed.quality {
        out.push((q.as_str().to_owned(), "quality"));
    }
    if let Some(res) = &parsed.resolution {
        out.push((res.clone(), "resolution"));
    }
    if let Some(v) = &parsed.video_codec {
        out.push((v.clone(), "video"));
    }
    if let Some(a) = &parsed.audio_codec {
        let label = match &parsed.audio_channels {
            Some(ch) => format!("{a} {ch}"),
            None => a.clone(),
        };
        out.push((label, "audio"));
    } else if let Some(ch) = &parsed.audio_channels {
        out.push((ch.clone(), "audio"));
    }
    if let Some(s) = &parsed.source {
        out.push((s.clone(), "source"));
    }
    if let Some(v) = &parsed.version {
        out.push((v.clone(), "version"));
    }
    if let Some(s) = &parsed.service {
        out.push((s.clone(), "service"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crunchyroll_style_title() {
        let p = parse(
            "[Magnet] Dragon Ball Super: Beerus - 10 [1080p CR WEB-DL AAC][us][br][mx][es][sa][fr][de][it][ru][pl][id][th][cn][Airing]",
        );
        assert_eq!(p.group, None);
        assert_eq!(p.resolution.as_deref(), Some("1080p"));
        assert_eq!(p.quality, Some(Quality::Hd));
        assert_eq!(p.source.as_deref(), Some("WEB-DL"));
        assert_eq!(p.video_codec, None);
        assert_eq!(p.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(p.service.as_deref(), Some("Crunchyroll"));
        assert_eq!(p.episodes, vec![10]);
    }

    #[test]
    fn bracketed_version_and_group() {
        let p = parse("[Magnet] Some Show - 12 [2160p NF WEBRip HEVC AAC 5.1][OV-GROUP]");
        assert_eq!(p.group.as_deref(), Some("GROUP"));
        assert_eq!(p.version.as_deref(), Some("OV"));
        assert_eq!(p.resolution.as_deref(), Some("2160p"));
        assert_eq!(p.quality, Some(Quality::Uhd));
        assert_eq!(p.source.as_deref(), Some("WEBRip"));
        assert_eq!(p.video_codec.as_deref(), Some("HEVC"));
        assert_eq!(p.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(p.audio_channels.as_deref(), Some("5.1"));
        assert_eq!(p.service.as_deref(), Some("Netflix"));
        assert_eq!(p.episodes, vec![12]);
    }

    #[test]
    fn hevc_webrip_ov_group() {
        let p = parse("[SubsPlease] Some Show - 03 (1080p) [A1B2C3D4].mkv");
        assert_eq!(p.group.as_deref(), Some("SubsPlease"));
        assert_eq!(p.resolution.as_deref(), Some("1080p"));
        assert_eq!(p.quality, Some(Quality::Hd));
        assert_eq!(p.episodes, vec![3]);

        let p = parse("Show.S02E05.2160p.WEBRip.HEVC.AAC2.0.OV-GROUP");
        assert_eq!(p.resolution.as_deref(), Some("2160p"));
        assert_eq!(p.quality, Some(Quality::Uhd));
        assert_eq!(p.source.as_deref(), Some("WEBRip"));
        assert_eq!(p.video_codec.as_deref(), Some("HEVC"));
        assert_eq!(p.audio_codec.as_deref(), Some("AAC"));
        assert_eq!(p.audio_channels.as_deref(), Some("2.0"));
        assert_eq!(p.version.as_deref(), Some("OV"));
        assert_eq!(p.group.as_deref(), Some("GROUP"));
        assert_eq!(p.season, Some(2));
        assert_eq!(p.episodes, vec![5]);
    }

    #[test]
    fn legacy_forms_and_batch() {
        let p = parse("[Erai-raws] Show - 01 [720p CR WEBRip AAC].mkv");
        assert_eq!(p.group.as_deref(), Some("Erai-raws"));
        assert_eq!(p.quality, Some(Quality::Hd));
        assert_eq!(p.source.as_deref(), Some("WEBRip"));
        assert_eq!(p.episodes, vec![1]);
        assert_eq!(p.container.as_deref(), Some("MKV"));

        let p = parse("Show S01E01-E04 480p DUAL");
        assert!(p.batch);
        assert_eq!(p.quality, Some(Quality::Sd));
        assert_eq!(p.version.as_deref(), Some("DUAL"));
        assert_eq!(p.source, None);
    }

    #[test]
    fn title_numbers_are_not_groups() {
        let p = parse("Show 10-bit 1080p x265-GROUP");
        assert_eq!(p.group.as_deref(), Some("GROUP"));
        let p = parse("Show 10-bit 1080p");
        assert_eq!(p.group, None);
    }

    #[test]
    fn rule_quality_is_minimum() {
        let mut feed = Feed::new("https://example.com/rss", "");
        feed.min_quality = "HD".into();
        assert!(!matches_rule(&feed, &parse("Show 480p")));
        assert!(matches_rule(&feed, &parse("Show 720p")));
        assert!(matches_rule(&feed, &parse("Show 1080p")));
        assert!(matches_rule(&feed, &parse("Show 2160p")));
        assert!(!matches_rule(&feed, &parse("Show unknown")));
        feed.min_quality = "UHD".into();
        assert!(!matches_rule(&feed, &parse("Show 1080p")));
        assert!(matches_rule(&feed, &parse("Show 2160p")));
    }

    #[test]
    fn rule_fields_combine() {
        let mut feed = Feed::new("https://example.com/rss", "");
        feed.min_quality = "HD".into();
        feed.source = "WEBRip".into();
        feed.video_codec = "HEVC".into();
        feed.audio_codec = "AAC".into();
        feed.version = "OV".into();
        feed.group = "Group".into();
        let good = parse("[Group] Show - 01 [1080p WEBRip HEVC AAC OV]");
        assert!(matches_rule(&feed, &good));
        let bad_source = parse("[Group] Show - 01 [1080p WEB-DL HEVC AAC OV]");
        assert!(!matches_rule(&feed, &bad_source));
        let bad_group = parse("[Other] Show - 01 [1080p WEBRip HEVC AAC OV]");
        assert!(!matches_rule(&feed, &bad_group));
    }
}
