use crate::store::Feed;
use std::collections::HashMap;
use std::path::Path;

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
    /// Each episode with its own season ("S01E12 S02E01" keeps both);
    /// `season` is only the first one. Season None = absolute numbering.
    pub season_episodes: Vec<(Option<u32>, u32)>,
    /// Seasons named without any episode ("Show S02 Complete"): season packs.
    pub pack_seasons: Vec<u32>,
    pub batch: bool,
    pub year: Option<u32>,
    /// Show name with group, tags, episode markers and suffixes stripped.
    pub title: Option<String>,
    /// Bare absolute number without season or dash context ("Naruto 107").
    /// A "- 07"/E07 marker may be per-season numbering, so it stays only
    /// in `episodes`.
    pub absolute_ep: Option<u32>,
    /// Subtitle tracks, e.g. "Subs", "Multi-subs".
    pub subs: Option<String>,
    /// Dynamic range, e.g. "HDR", "Dolby Vision".
    pub hdr: Option<String>,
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
            | "QHD"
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
            | "BD"
            | "BDMV"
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
            | "DIVX"
            | "DOLBY"
            | "VISION"
            | "10BIT"
            | "10-BIT"
            | "8BIT"
            | "8-BIT"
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
            | "AUDIO"
            | "EP"
            | "OV"
            | "DUB"
            | "DUAL"
            | "MULTI"
            | "DUAL-AUDIO"
            | "MULTI-AUDIO"
            | "SUB"
            | "SUBS"
            | "SUBBED"
            | "SUBTITLES"
            | "MULTISUB"
            | "MULTISUBS"
            | "MULTI-SUB"
            | "MULTI-SUBS"
            | "DUALSUBS"
            | "DUAL-SUBS"
            | "ENGSUB"
            | "SRT"
            | "ASS"
            | "HDR"
            | "HDR10"
            | "HDR10+"
            | "HDR10PLUS"
            | "HDR10-PLUS"
            | "DOLBYVISION"
            | "DOLBY-VISION"
            | "DV"
            | "HLG"
            | "SDR"
            | "SEASON"
            | "PACK"
            | "BATCH"
            | "COMPLETE"
            | "SEASONPACK"
            | "SEASON-PACK"
            | "COLLECTION"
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
            | "WEBM"
            | "MKA"
    )
}

fn is_metadata_only_tag(t: &str) -> bool {
    matches!(
        t,
        "8BIT"
            | "8-BIT"
            | "AUDIO"
            | "EP"
            | "SUB"
            | "ASS"
            | "DV"
            | "SDR"
            | "SEASON"
            | "PACK"
            | "COMPLETE"
            | "COLLECTION"
    )
}

/// Group detection predates the metadata-only tags above: a trailing
/// "-DV"/"-EP" still reads as a scene suffix, and "SUB"/"ASS" never
/// named a group. Title stripping and field parsing use [`is_known_tag`].
fn is_group_tag(token: &str) -> bool {
    let t = token.trim_matches(|c: char| matches!(c, '.' | ':' | ',' | '-'));
    if t.is_empty() || is_metadata_only_tag(t) {
        return false;
    }
    is_known_tag(token)
}

fn looks_like_tag_sequence(content: &str) -> bool {
    split_tokens(content)
        .iter()
        .any(|t| is_group_tag(t) || parse_episode_token(t).is_some())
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

/// Bare season marker: S02.
fn is_season_token(token: &str) -> bool {
    token.len() >= 2
        && token.len() <= 5
        && token.starts_with('S')
        && token[1..].bytes().all(|b| b.is_ascii_digit())
}

/// Re-release episode number: 07V2.
fn is_versioned_episode(token: &str) -> bool {
    token.split_once('V').is_some_and(|(n, v)| {
        (1..=4).contains(&n.len())
            && n.bytes().all(|b| b.is_ascii_digit())
            && !v.is_empty()
            && v.len() <= 2
            && v.bytes().all(|b| b.is_ascii_digit())
    })
}

/// CRC/hash-style hex strings like ABCD1234.
fn is_hex_hash(token: &str) -> bool {
    (6..=10).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
        && token.bytes().any(|b| (b'A'..=b'F').contains(&b))
}

/// Scene suffix: 2-24 chars, starts alpha, the rest alnum or underscore.
fn is_group_suffix(suffix: &str) -> bool {
    (2..=24).contains(&suffix.len())
        && suffix.starts_with(|c: char| c.is_ascii_alphabetic())
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn subs_token(token: &str) -> Option<&'static str> {
    match token {
        "SUB" | "SUBS" | "SUBBED" | "SUBTITLES" | "SRT" | "ASS" => Some("Subs"),
        "MULTISUB" | "MULTISUBS" | "MULTI-SUB" | "MULTI-SUBS" => Some("Multi-subs"),
        "DUALSUBS" | "DUAL-SUBS" => Some("Dual-subs"),
        "ENGSUB" => Some("Eng-subs"),
        _ => None,
    }
}

fn hdr_token(token: &str) -> Option<&'static str> {
    match token {
        "HDR" => Some("HDR"),
        "HDR10" | "HDR10+" | "HDR10PLUS" | "HDR10-PLUS" => Some("HDR10"),
        "DOLBYVISION" | "DOLBY-VISION" | "DV" => Some("Dolby Vision"),
        "HLG" => Some("HLG"),
        "SDR" => Some("SDR"),
        _ => None,
    }
}

fn hdr_rank(h: &str) -> u8 {
    match h {
        "Dolby Vision" => 4,
        "HDR10" => 3,
        "HDR" => 2,
        "HLG" => 1,
        _ => 0,
    }
}

/// Pack/collection markers only count as metadata next to episode or season
/// evidence, so a title ending in "Pack" keeps its name.
fn is_batch_word(token: &str) -> bool {
    matches!(
        token,
        "BATCH" | "COMPLETE" | "SEASONPACK" | "SEASON-PACK" | "PACK" | "SEASON" | "COLLECTION"
    )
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
        if is_group_tag(&prefix) || parse_episode_token(&prefix).is_some() {
            return None;
        }
    }
    Some(content.to_owned())
}

fn trailing_group(title: &str, tokens: &[String]) -> Option<String> {
    let last = tokens.last()?;
    if is_group_tag(last) || parse_episode_token(last).is_some() || !last.contains('-') {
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
        || is_group_tag(suffix)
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
    let has_media = tokens[..tokens.len() - 1].iter().any(|t| is_group_tag(t));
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
        "WEB" => Some("Web"),
        "BLURAY" | "BLU-RAY" | "BDRIP" | "BRRIP" | "BD" | "BDMV" => Some("BluRay"),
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
    // "Dolby Vision" arrives as two tokens; glue it for the HDR matcher.
    // (Both words are known tags, so title stripping works either way.)
    let mut glued: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "DOLBY" && tokens.get(i + 1).is_some_and(|n| n == "VISION") {
            glued.push("DOLBYVISION".to_owned());
            i += 2;
        } else {
            glued.push(std::mem::take(&mut tokens[i]));
            i += 1;
        }
    }
    let tokens = glued;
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
        if matches!(
            token.as_str(),
            "MKV" | "MP4" | "AVI" | "M2TS" | "WEBM" | "MKA"
        ) {
            out.container.get_or_insert_with(|| token.clone());
            continue;
        }
        if let Some(service) = service_token(token) {
            out.service.get_or_insert_with(|| service.to_owned());
            continue;
        }
        if let Some(subs) = subs_token(token) {
            out.subs.get_or_insert_with(|| subs.to_owned());
            continue;
        }
        if let Some(hdr) = hdr_token(token) {
            if out
                .hdr
                .as_deref()
                .is_none_or(|old| hdr_rank(hdr) > hdr_rank(old))
            {
                out.hdr = Some(hdr.to_owned());
            }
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
        if matches!(
            token.as_str(),
            "BATCH" | "COMPLETE" | "SEASONPACK" | "SEASON-PACK"
        ) {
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
    let mut eps = crate::rss::extract_episodes(title);
    let mut bare_absolute: Option<u32> = None;
    if eps.is_empty() {
        // Bare trailing number ("Naruto 107"): absolute episode without a
        // dash or SnnEnn marker. Years never qualify, and neither do bare
        // sequel/place numbers: without fansub framing (a [Group] prefix
        // or " - " separator) only 3+ digit numbers count, so "Movie 3"
        // and "Area 51" keep their names.
        if let Some(n) = trailing_absolute(title) {
            bare_absolute = Some(n);
            eps.push((None, n));
        }
    }
    if let Some((season, _)) = eps.iter().find(|(s, _)| s.is_some()) {
        out.season = *season;
    }
    for (s, e) in eps {
        if e == crate::rss::SEASON_ONLY {
            if let Some(s) = s.filter(|s| !out.pack_seasons.contains(s)) {
                out.pack_seasons.push(s);
            }
            continue;
        }
        if !out.episodes.contains(&e) {
            out.episodes.push(e);
        }
        if !out.season_episodes.contains(&(s, e)) {
            out.season_episodes.push((s, e));
        }
    }
    if !out.season_episodes.is_empty() {
        out.pack_seasons.clear();
    }
    if out.season_episodes.len() > 1 || (out.season.is_some() && out.season_episodes.is_empty()) {
        out.batch = true;
    }
    if out.season.is_none() && out.episodes.len() == 1 {
        // A "- 07"/E07 marker without season context may be per-season
        // numbering, so only a bare absolute number ("Naruto 107") earns
        // the absolute label. The episode itself stays in `episodes`.
        if bare_absolute == out.episodes.first().copied() {
            out.absolute_ep = bare_absolute;
        }
    }
    let has_ep = out.season.is_some() || !out.episodes.is_empty() || out.batch;
    out.title = extract_title(title, out.group.as_deref(), has_ep);
    out
}

/// Metadata from the end of a title: tags, episode markers, numbers,
/// hashes, scene suffixes. Pack words only count next to episode, season
/// or batch evidence. `next_number` is true when the already-dropped
/// token toward the end was number-like (for the "H 264" split).
fn metadata_token(token: &str, next_number: bool, has_ep: bool) -> bool {
    let up = token.to_ascii_uppercase();
    if up == "-" || up == "–" || up == "—" {
        return true;
    }
    if is_batch_word(&up) {
        return has_ep;
    }
    if is_known_tag(&up)
        || parse_episode_token(&up).is_some()
        || is_season_token(&up)
        || is_hex_hash(&up)
    {
        return true;
    }
    // Bare numbers only strip next to episode evidence ("Naruto 107"):
    // sequel and place numbers ("Toy Story 4", "Area 51") are show name.
    if !up.is_empty() && up.bytes().all(|b| b.is_ascii_digit()) {
        return has_ep;
    }
    if is_versioned_episode(&up) {
        return has_ep;
    }
    if matches!(
        up.as_str(),
        "2.0" | "5.1" | "6.1" | "7.1" | "2CH" | "6CH" | "8CH"
    ) {
        return true;
    }
    if up == "H" || up == "X" {
        return next_number;
    }
    // DDP5, AAC2: trailing digits on a known codec.
    let stripped = up.trim_end_matches(|c: char| c.is_ascii_digit());
    if !stripped.is_empty() && *stripped != up && is_known_tag(stripped) {
        return true;
    }
    if up.contains('-') {
        let pieces: Vec<&str> = up.split('-').collect();
        if pieces.iter().all(|p| {
            !p.is_empty()
                && (is_known_tag(p)
                    || parse_episode_token(p).is_some()
                    || is_season_token(p)
                    || p.bytes().all(|b| b.is_ascii_digit()))
        }) {
            return true;
        }
        // Scene suffix on a tag: H.265-GROUP, OV-GROUP. The prefix uses
        // the group-detection list so a show name like "Sub-Zero" (SUB
        // is metadata-only) is never treated as tag plus suffix; a real
        // "DV-GROUP" still strips via the detected-group check below.
        if let Some((pre, suf)) = up.rsplit_once('-') {
            if is_group_suffix(suf)
                && (is_group_tag(pre)
                    || parse_episode_token(pre).is_some()
                    || is_season_token(pre)
                    || pre.bytes().all(|b| b.is_ascii_digit())
                    || is_hex_hash(pre))
            {
                return true;
            }
        }
    }
    false
}

/// One bracket/paren block is metadata when every comma/space part is a
/// metadata token (dots kept: DDP5.1, H.264), or when it is a lone short
/// token in trailing position (a group, status or hash word).
fn block_is_metadata(content: &str, has_ep: bool, lone_ok: bool) -> bool {
    let parts: Vec<&str> = content
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return false;
    }
    if parts.iter().all(|p| {
        let up = p
            .trim_matches(|c: char| matches!(c, '.' | ':' | ',' | '-'))
            .to_ascii_uppercase();
        if up.is_empty() {
            return false;
        }
        if metadata_token(&up, false, has_ep) {
            return true;
        }
        // Dotted leftovers the tokenizer would split: DDP5.1, H.264.
        if up.contains('.') {
            let flat: String = up.chars().filter(|c| *c != '.').collect();
            if metadata_token(&flat, false, has_ep) {
                return true;
            }
        }
        // Channels with dots.
        matches!(up.as_str(), "2.0" | "5.1" | "6.1" | "7.1")
    }) {
        return true;
    }
    lone_ok
        && parts.len() == 1
        && parts[0].len() <= 24
        && parts[0].starts_with(|c: char| c.is_ascii_alphanumeric())
}

fn strip_extension(s: &str) -> &str {
    if let Some(dot) = s.rfind('.') {
        let ext = s[dot + 1..].to_ascii_uppercase();
        if matches!(
            ext.as_str(),
            "MKV" | "MP4" | "AVI" | "M2TS" | "TS" | "WEBM" | "MKA"
        ) && !s[dot + 1..].contains(char::is_whitespace)
        {
            return s[..dot].trim_end();
        }
    }
    s
}

/// Best-effort show name: group prefix, tag blocks, episode markers and
/// scene suffixes stripped; the rest joined with single spaces.
fn extract_title(raw: &str, group: Option<&str>, has_ep: bool) -> Option<String> {
    let mut s = strip_extension(raw).trim().to_owned();
    // Leading [Group] or [TAG] block.
    if s.starts_with('[') {
        if let Some(end) = s.find(']') {
            let content = s[1..end].trim().to_owned();
            let is_group = group.is_some_and(|g| g.eq_ignore_ascii_case(&content));
            if is_group || (!content.is_empty() && block_is_metadata(&content, true, false)) {
                s = s[end + 1..].trim_start().to_owned();
            }
        }
    }
    // Trailing tag blocks: strip repeatedly from the end.
    loop {
        let t = s.trim_end().to_owned();
        let open = if t.ends_with(']') {
            '['
        } else if t.ends_with(')') {
            '('
        } else {
            break;
        };
        let Some(start) = t.rfind(open) else {
            break;
        };
        let content = t[start + 1..t.len() - 1].trim().to_owned();
        if content.is_empty() || !block_is_metadata(&content, has_ep, true) {
            break;
        }
        s = t[..start].trim_end().to_owned();
    }
    // Leftover brackets become separators; dots/underscores join scene words.
    s = s
        .chars()
        .map(|c| match c {
            '[' | ']' | '(' | ')' => ' ',
            '.' | '_' => ' ',
            c => c,
        })
        .collect();
    let mut toks: Vec<&str> = s.split_whitespace().collect();
    let group_suffix = group.map(|g| format!("-{}", g.to_ascii_uppercase()));
    let mut next_number = false;
    // Set once an episode/season marker was stripped: whatever sits left of
    // it belongs to the show name ("Yowaki Max - 11", "The 100 S01E01").
    let mut past_marker = false;
    while let Some(last) = toks.last() {
        let up = last.to_ascii_uppercase();
        let bare = !up.is_empty() && up.bytes().all(|b| b.is_ascii_digit());
        // A range ("S01E01-E12") is a marker too.
        let is_marker = up
            .split('-')
            .any(|p| parse_episode_token(p).is_some() || is_season_token(p))
            || is_versioned_episode(&up);
        if past_marker {
            let year_like = bare
                && up.len() == 4
                && up.parse::<u32>().is_ok_and(|n| (1950..=2100).contains(&n));
            // Only service names that are also words; "CR"/"NF" stay tags.
            if (bare && !year_like) || matches!(up.as_str(), "MAX" | "HULU") {
                break;
            }
        }
        if metadata_token(last, next_number, has_ep) {
            if is_marker || (bare && !past_marker) {
                past_marker = true;
            }
            // Number-like when bare digits, or digit prefix on a group suffix.
            next_number = bare
                || up.rsplit_once('-').is_some_and(|(pre, suf)| {
                    pre.bytes().all(|b| b.is_ascii_digit()) && is_group_suffix(suf)
                });
            toks.pop();
            continue;
        }
        // Suffix the group detector already claimed ("DV-GROUP"): never
        // show name, even on a metadata-only prefix like DV.
        if let Some(suf) = &group_suffix {
            if up.len() > suf.len() && up.ends_with(suf.as_str()) {
                next_number = false;
                toks.pop();
                continue;
            }
        }
        break;
    }
    // Scene-style names carry the tags after the show name, sometimes followed
    // by an alternate title ("... S05E03 1080p BILI WEB-DL AAC2.0 H.265 (Zhen
    // Hun Jie)") that stops the strip above. The first season/episode marker
    // or resolution then ends the name.
    if let Some(cut) = toks.iter().enumerate().skip(1).find_map(|(i, tok)| {
        let up = tok.to_ascii_uppercase();
        let resolution = (3..=4).contains(&up.len().saturating_sub(1))
            && up.ends_with('P')
            && up[..up.len() - 1].bytes().all(|b| b.is_ascii_digit());
        let marker = parse_episode_token(&up).is_some() || is_season_token(&up);
        (resolution || marker).then_some(i)
    }) {
        toks.truncate(cut);
    }
    let title = toks
        .join(" ")
        .trim()
        .trim_matches(|c: char| matches!(c, '-' | '_' | '.'))
        .trim()
        .to_owned();
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

/// Bare trailing number ("Naruto 107") after tag blocks and the extension
/// are removed. Years never qualify, and neither do unframed 1-2 digit
/// numbers ("Movie 3", "Area 51"): those need fansub framing, a leading
/// [Group] or a " - " separator, to count as an episode.
fn trailing_absolute(title: &str) -> Option<u32> {
    let mut s = strip_extension(title).trim().to_owned();
    loop {
        let t = s.trim_end().to_owned();
        let open = if t.ends_with(']') {
            '['
        } else if t.ends_with(')') {
            '('
        } else {
            break;
        };
        let Some(start) = t.rfind(open) else {
            break;
        };
        s = t[..start].trim_end().to_owned();
    }
    let last = s.split_whitespace().last()?;
    let t = last.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) || t.len() > 4 {
        return None;
    }
    let n: u32 = t.parse().ok()?;
    if n == 0 || n > 1500 || (1950..=2100).contains(&n) {
        return None;
    }
    let framed = bracket_group(title).is_some() || title.contains(" - ");
    if !framed && t.len() < 3 {
        return None;
    }
    Some(n)
}

/// Compact episode text for badges and the detail view.
pub fn episode_label(parsed: &ParsedRelease) -> Option<String> {
    if !parsed.season_episodes.is_empty() {
        let mut pairs = parsed.season_episodes.clone();
        pairs.sort();
        pairs.dedup();
        let first_season = pairs[0].0;
        if pairs.iter().all(|(s, _)| *s == first_season) {
            let list = pairs
                .iter()
                .map(|(_, e)| format!("E{e:02}"))
                .collect::<Vec<_>>()
                .join(", ");
            return Some(match first_season {
                Some(s) => format!("S{s:02} {list}"),
                None => list,
            });
        }
        return Some(
            pairs
                .iter()
                .map(|(s, e)| match s {
                    Some(s) => format!("S{s:02}E{e:02}"),
                    None => format!("E{e:02}"),
                })
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if parsed.episodes.is_empty() {
        if let Some(season) = parsed.season {
            return Some(if parsed.batch {
                format!("S{season:02} batch")
            } else {
                format!("S{season:02}")
            });
        }
        return None;
    }
    let mut eps = parsed.episodes.clone();
    eps.sort_unstable();
    let list = eps
        .iter()
        .map(|e| format!("E{e:02}"))
        .collect::<Vec<_>>()
        .join(", ");
    match parsed.season {
        Some(s) => Some(format!("S{s:02} {list}")),
        None => Some(list),
    }
}

/// Short name for the torrent list ("Show  S01 E07"), in the same shape as
/// the RSS search headings. A name that does not clearly read as a video
/// release (a disc image, an archive, an unknown pattern) is returned as is.
pub fn display_name(raw: &str) -> String {
    // Batch ranges and ".5" specials are read here only: [`parse`] also
    // drives automatic downloads, which this must not change.
    let (name, extra) = match take_list_number(raw) {
        Some((rest, label)) => (rest, Some(label)),
        None => (raw.to_owned(), None),
    };
    // Frame sizes ("1920x1036") are unknown to the parser, and one of them
    // keeps the whole tag block in the title.
    let name = name
        .split(' ')
        .filter(|word| !is_frame_size(word.trim_matches(['[', ']', '(', ')'])))
        .collect::<Vec<_>>()
        .join(" ");
    let parsed = parse(&name);
    let Some(title) = parsed.title.as_deref() else {
        return raw.to_owned();
    };
    let tagged = parsed.resolution.is_some() || parsed.source.is_some();
    let release = tagged || parsed.video_codec.is_some() || parsed.group.is_some();
    if let Some(label) = extra {
        if release {
            return match parsed.season {
                Some(s) => format!("{title}  S{s:02} {label}"),
                None => format!("{title}  {label}"),
            };
        }
        return raw.to_owned();
    }
    // "SnnEnn" and "Snn" speak for themselves. A bare number only counts as
    // an episode next to a release group or video tags.
    if parsed.season.is_some() || (!parsed.episodes.is_empty() && release) {
        if let Some(label) = list_episode_label(&parsed) {
            return format!("{title}  {label}");
        }
    }
    // A movie: video tags, plus a year or a release group.
    if parsed.episodes.is_empty() && tagged && (parsed.year.is_some() || parsed.group.is_some()) {
        return title.to_owned();
    }
    raw.to_owned()
}

/// Labels for the files of one torrent in the "which file" menu: a video's
/// short name, as in the torrent list. Other files keep their path, and so do
/// videos that would end up with the same label.
pub fn file_labels(paths: &[&str]) -> Vec<String> {
    let short: Vec<String> = paths
        .iter()
        .map(|path| {
            if !crate::history::is_video_file(Path::new(path)) {
                return (*path).to_owned();
            }
            let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
            let name = display_name(file);
            if name == file {
                (*path).to_owned()
            } else {
                name
            }
        })
        .collect();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for label in &short {
        *seen.entry(label).or_default() += 1;
    }
    short
        .iter()
        .zip(paths)
        .map(|(label, path)| {
            if seen[label.as_str()] > 1 {
                (*path).to_owned()
            } else {
                label.clone()
            }
        })
        .collect()
}

fn is_frame_size(word: &str) -> bool {
    let side = |s: &str| (3..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    word.split_once(['x', 'X'])
        .is_some_and(|(w, h)| side(w) && side(h))
}

/// Cut a batch range ("(01-12)") or a special's number ("- 12.5") out of a
/// name, returning the rest and the episode text.
fn take_list_number(raw: &str) -> Option<(String, String)> {
    let digits = |s: &str| (1..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    for (start, open) in raw.match_indices(['(', '[']) {
        let close = if open == "(" { ')' } else { ']' };
        let Some(len) = raw[start + 1..].find(close) else {
            continue;
        };
        let end = start + 1 + len;
        let Some((a, b)) = raw[start + 1..end].split_once(['-', '~']) else {
            continue;
        };
        let (a, b) = (a.trim(), b.trim());
        if !digits(a) || !digits(b) {
            continue;
        }
        let (Ok(first), Ok(last)) = (a.parse::<u32>(), b.parse::<u32>()) else {
            continue;
        };
        // "(2019-2020)" is a span of years, not of episodes.
        if first >= last || last >= 1900 {
            continue;
        }
        let rest = format!("{}{}", &raw[..start], &raw[end + 1..]);
        return Some((rest, format!("E{first:02}-E{last:02}")));
    }
    for (start, dash) in raw.match_indices(" - ") {
        let after = &raw[start + dash.len()..];
        let token = after.split([' ', '[', '(']).next().unwrap_or_default();
        let number = strip_extension(token);
        let Some((whole, part)) = number.split_once('.') else {
            continue;
        };
        if !digits(whole) || part.len() != 1 || !digits(part) {
            continue;
        }
        let rest = format!("{}{}", &raw[..start], &after[number.len()..]);
        return Some((rest, format!("E{whole:0>2}.{part}")));
    }
    None
}

/// [`episode_label`] with long runs shortened ("S01 E01-E12") and every
/// named season of a pack kept.
fn list_episode_label(parsed: &ParsedRelease) -> Option<String> {
    if parsed.pack_seasons.len() > 1 {
        let seasons: Vec<String> = parsed
            .pack_seasons
            .iter()
            .map(|s| format!("S{s:02}"))
            .collect();
        return Some(seasons.join(", "));
    }
    let mut eps = parsed.season_episodes.clone();
    eps.sort_unstable();
    eps.dedup();
    if let [(season, first), .., (last_season, last)] = eps[..] {
        let run = eps.len() > 2
            && season == last_season
            && eps
                .windows(2)
                .all(|w| w[0].1.checked_add(1) == Some(w[1].1));
        if run {
            let range = format!("E{first:02}-E{last:02}");
            return Some(match season {
                Some(s) => format!("S{s:02} {range}"),
                None => range,
            });
        }
    }
    episode_label(parsed)
}

fn source_label(src: &str) -> String {
    match src {
        "WEB-DL" | "WEBRip" | "Web" => "Web".to_owned(),
        "BluRay" => "Blu-ray".to_owned(),
        "DVDRip" => "DVD".to_owned(),
        "REMUX" => "Remux".to_owned(),
        _ => src.to_owned(),
    }
}

fn version_label(v: &str) -> String {
    match v {
        "OV" => "Original".to_owned(),
        "DUB" => "Dub".to_owned(),
        "DUAL" => "Dual audio".to_owned(),
        "MULTI" => "Multi audio".to_owned(),
        _ => v.to_owned(),
    }
}

/// Plain-language explanation of a badge kind, for tooltips and readers.
pub fn badge_tip(kind: &str) -> &'static str {
    match kind {
        "quality" => "Quality bucket from the release tags",
        "resolution" => "Video resolution",
        "source" => "Release source: where the video came from",
        "video" => "Video codec",
        "audio" => "Audio codec and channels",
        "hdr" => "High dynamic range format",
        "subs" => "Subtitle tracks included",
        "version" => "Audio version: original, dub, or both",
        "service" => "Streaming service the release came from",
        "container" => "File container format",
        "episode" => "Episode or season covered by this release",
        "batch" => "Multi-episode pack, not a single episode",
        "group" => "Release group that encoded or uploaded this",
        _ => "Release tag",
    }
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
/// Labels are plain language; kinds stay machine-readable for styling and
/// tooltips via [`badge_tip`].
pub fn badges(parsed: &ParsedRelease) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    // Resolution implies the bucket, so the coarse label only shows alone.
    if let Some(res) = &parsed.resolution {
        out.push((res.clone(), "resolution"));
    } else if let Some(q) = parsed.quality {
        out.push((q.as_str().to_owned(), "quality"));
    }
    if let Some(s) = &parsed.source {
        out.push((source_label(s), "source"));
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
    if let Some(h) = &parsed.hdr {
        out.push((h.clone(), "hdr"));
    }
    if let Some(s) = &parsed.subs {
        out.push((s.clone(), "subs"));
    }
    if let Some(v) = &parsed.version {
        out.push((version_label(v), "version"));
    }
    if let Some(s) = &parsed.service {
        out.push((s.clone(), "service"));
    }
    if let Some(c) = &parsed.container {
        out.push((c.clone(), "container"));
    }
    if let Some(e) = episode_label(parsed) {
        out.push((e, "episode"));
    }
    if parsed.batch {
        out.push(("Batch".to_owned(), "batch"));
    }
    if let Some(g) = &parsed.group {
        out.push((format!("by {g}"), "group"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_names_with_trailing_alternate_titles_keep_only_the_show() {
        let name = |t: &str| parse(t).title;
        assert_eq!(
            name("[ToonsHub] RAKSHASA STREET S05E03 1080p BILI WEB-DL AAC2.0 H.265 (Zhen Hun Jie, Multi-Subs)").as_deref(),
            Some("RAKSHASA STREET")
        );
        assert_eq!(
            name("[ToonsHub] Pop Pap Polters S01E11 1080p AMZN WEB-DL DDP2.0 H.264").as_deref(),
            Some("Pop Pap Polters")
        );
        assert_eq!(
            name("[ToonsHub] Even the Student Council Has Its Holes S01E11 1080p UNCENSORED OV WEB-DL AAC2.0 H.264 (Seitokai ni mo Ana wa Aru!, English-Sub)").as_deref(),
            Some("Even the Student Council Has Its Holes")
        );
    }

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

    #[test]
    fn bare_numbers_are_not_episodes() {
        let p = parse("Movie 3 (2006)");
        assert_eq!(p.episodes, Vec::<u32>::new());
        assert_eq!(p.absolute_ep, None);
        assert_eq!(p.title.as_deref(), Some("Movie 3"));
        assert_eq!(p.year, Some(2006));

        let p = parse("Area 51 [1080p]");
        assert_eq!(p.episodes, Vec::<u32>::new());
        assert_eq!(p.absolute_ep, None);
        assert_eq!(p.title.as_deref(), Some("Area 51"));
        assert_eq!(p.resolution.as_deref(), Some("1080p"));

        let p = parse("Toy Story 4 1080p");
        assert_eq!(p.episodes, Vec::<u32>::new());
        assert_eq!(p.absolute_ep, None);
        assert_eq!(p.title.as_deref(), Some("Toy Story 4"));
    }

    #[test]
    fn framed_absolute_numbers_are_episodes() {
        let p = parse("[Group] Title - 07 [1080p]");
        assert_eq!(p.episodes, vec![7]);
        assert_eq!(p.absolute_ep, None);
        assert_eq!(p.title.as_deref(), Some("Title"));

        let p = parse("Naruto 107 [1080p]");
        assert_eq!(p.episodes, vec![107]);
        assert_eq!(p.absolute_ep, Some(107));
        assert_eq!(p.title.as_deref(), Some("Naruto"));
    }

    #[test]
    fn seasonless_dash_is_not_absolute() {
        let p = parse("[SubsPlease] Frieren - 07 (1080p) [ABCD1234].mkv");
        assert_eq!(p.episodes, vec![7]);
        assert_eq!(p.absolute_ep, None);
        assert_eq!(p.title.as_deref(), Some("Frieren"));
    }

    #[test]
    fn group_suffix_dv_ep_retained() {
        let p = parse("Show.1080p.H.264-DV");
        assert_eq!(p.group.as_deref(), Some("DV"));
        let p = parse("Show.1080p.H.264-EP");
        assert_eq!(p.group.as_deref(), Some("EP"));

        let mut feed = Feed::new("https://example.com/rss", "");
        feed.group = "DV".into();
        assert!(matches_rule(&feed, &parse("Show.1080p.H.264-DV")));
        assert!(!matches_rule(&feed, &parse("Show.1080p.H.264-EP")));
    }

    #[test]
    fn sub_zero_is_show_name() {
        let p = parse("Sub-Zero [1080p]");
        assert_eq!(p.subs, None);
        assert_eq!(p.title.as_deref(), Some("Sub-Zero"));
        assert_eq!(p.resolution.as_deref(), Some("1080p"));

        let p = parse("[Group] Title - 07 [1080p][HEVC][Dual Audio][Multi-Subs]");
        assert_eq!(p.subs.as_deref(), Some("Multi-subs"));
    }
}
