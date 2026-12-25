use serde::{Deserialize, Serialize};

/// One auto-download rule. Rules live in `rules.json`, independent of feeds;
/// each rule lists the feed ids it applies to (empty means all feeds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadRule {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub show: String,
    #[serde(default)]
    pub episodes: String,
    #[serde(default)]
    pub must: String,
    #[serde(default)]
    pub must_not: String,
    #[serde(default)]
    pub rule_dir: String,
    #[serde(default)]
    pub min_quality: String,
    /// Exact resolutions, comma-separated OR list (e.g. "1080p,720p").
    /// Empty means any; unlike `min_quality`, this is not a floor.
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub video_codec: String,
    #[serde(default)]
    pub audio_codec: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub use_regex: bool,
    /// Skip a title seen in the last N days (0 = off). Enforced by the
    /// caller, which knows item timestamps; stored here.
    #[serde(default)]
    pub ignore_days: u64,
    /// Last time this rule auto-downloaded something (unix secs). Persisted
    /// so `ignore_days` survives restarts; the poll worker updates it.
    #[serde(default)]
    pub last_matched_at: Option<u64>,
    #[serde(default)]
    pub layout: RuleLayout,
    #[serde(default)]
    pub feed_ids: Vec<String>,
    /// Hold matches in the approval inbox instead of downloading them.
    #[serde(default)]
    pub require_approval: bool,
}

/// Content layout override for one rule. `Default` follows the global
/// setting; the rest pin the layout for this rule's downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RuleLayout {
    #[default]
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "original")]
    Original,
    #[serde(rename = "subfolder")]
    Subfolder,
    #[serde(rename = "no_subfolder")]
    NoSubfolder,
}

impl RuleLayout {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_lowercase().as_str() {
            "original" => Self::Original,
            "subfolder" => Self::Subfolder,
            "no_subfolder" | "no-subfolder" | "flat" | "none" => Self::NoSubfolder,
            _ => Self::Default,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Original => "original",
            Self::Subfolder => "subfolder",
            Self::NoSubfolder => "no_subfolder",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default (use setting)",
            Self::Original => "Original",
            Self::Subfolder => "Create subfolder",
            Self::NoSubfolder => "Don't create subfolder",
        }
    }

    pub fn resolve(self, fallback: crate::store::ContentLayout) -> crate::store::ContentLayout {
        use crate::store::ContentLayout;
        match self {
            Self::Default => fallback,
            Self::Original => ContentLayout::Original,
            Self::Subfolder => ContentLayout::Subfolder,
            Self::NoSubfolder => ContentLayout::NoSubfolder,
        }
    }
}

fn default_true() -> bool {
    true
}

impl DownloadRule {
    pub fn new(name: &str) -> Self {
        Self {
            id: rule_id(name),
            name: name.to_owned(),
            enabled: true,
            show: String::new(),
            episodes: String::new(),
            must: String::new(),
            must_not: String::new(),
            rule_dir: String::new(),
            min_quality: String::new(),
            resolution: String::new(),
            source: String::new(),
            video_codec: String::new(),
            audio_codec: String::new(),
            version: String::new(),
            group: String::new(),
            use_regex: false,
            ignore_days: 0,
            last_matched_at: None,
            layout: RuleLayout::Default,
            feed_ids: Vec::new(),
            require_approval: false,
        }
    }

    /// True when the rule carries no filter at all (matches everything).
    pub fn is_empty_filter(&self) -> bool {
        self.show.trim().is_empty()
            && self.episodes.trim().is_empty()
            && self.must.trim().is_empty()
            && self.must_not.trim().is_empty()
            && self.resolution.trim().is_empty()
            && !has_smart_rule_fields(self)
    }

    /// A filter-less rule is never applicable, so it cannot shadow a feed's
    /// legacy filter or claim the feed for nothing.
    pub fn applies_to(&self, feed_id: &str) -> bool {
        if self.is_empty_filter() {
            return false;
        }
        self.feed_ids.is_empty() || self.feed_ids.iter().any(|id| id == feed_id)
    }
}

pub fn rule_id(name: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in name.trim().to_lowercase().bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("r{hash:015x}")
}

fn has_smart_rule_fields(rule: &DownloadRule) -> bool {
    !rule.min_quality.trim().is_empty()
        || !rule.source.trim().is_empty()
        || !rule.video_codec.trim().is_empty()
        || !rule.audio_codec.trim().is_empty()
        || !rule.version.trim().is_empty()
        || !rule.group.trim().is_empty()
}

/// Case-insensitive substring, or the tiny `*`/`?` pattern matcher when
/// `use_regex` is on. No regex crate on purpose (AGENTS.md: no new crates):
/// `*` spans any run, `?` one char, match is unanchored unless `^`/`$`
/// given. `shortcut: full regex syntax unsupported, add the regex crate if
/// users ask for character classes or alternation.`
pub fn pattern_hits(pattern: &str, title: &str, use_regex: bool) -> bool {
    if !use_regex {
        return title
            .to_lowercase()
            .contains(&pattern.trim().to_lowercase());
    }
    mini_match(pattern.trim(), title)
}

fn mini_match(pattern: &str, title: &str) -> bool {
    let (pat, anchored_start, anchored_end) = {
        let mut p = pattern;
        let mut start = false;
        let mut end = false;
        if let Some(rest) = p.strip_prefix('^') {
            start = true;
            p = rest;
        }
        if let Some(rest) = p.strip_suffix('$') {
            end = true;
            p = rest;
        }
        (p.to_lowercase(), start, end)
    };
    let text = title.to_lowercase();
    if pat.is_empty() {
        return true;
    }
    if !pat.contains(['*', '?']) {
        return if anchored_start && anchored_end {
            text == pat
        } else if anchored_start {
            text.starts_with(&pat)
        } else if anchored_end {
            text.ends_with(&pat)
        } else {
            text.contains(&pat)
        };
    }
    let parts: Vec<&str> = pat.split('*').collect();
    if anchored_start {
        match_prefix(&parts, &text, anchored_end)
    } else {
        // Unanchored: try every start position.
        let mut i = 0;
        while i <= text.len() {
            if match_from(&parts, &text[i..], anchored_end) {
                return true;
            }
            // Step by char, not byte.
            let next = text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            i += next;
        }
        false
    }
}

fn match_prefix(parts: &[&str], text: &str, anchored_end: bool) -> bool {
    match_from(parts, text, anchored_end)
}

fn match_from(parts: &[&str], text: &str, anchored_end: bool) -> bool {
    // Backtracking matcher over the `*`-separated parts. The first part
    // anchors at this start only when the pattern had no leading `*`;
    // every later part may start anywhere after the previous one, so a
    // trailing `$` pins the LAST part (not its first occurrence).
    let anchored_first = parts.first().is_some_and(|p| !p.is_empty());
    let core: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    if core.is_empty() {
        // Pattern was only stars: matches anything (as before).
        return true;
    }
    match_core(&core, text, anchored_first, anchored_end)
}

fn match_core(core: &[&str], text: &str, anchored_first: bool, anchored_end: bool) -> bool {
    let Some((part, rest)) = core.split_first() else {
        return !anchored_end || text.is_empty();
    };
    if anchored_first {
        if !match_q(part, text) {
            return false;
        }
        return match_core(
            rest,
            &text[part_byte_len(part, text)..],
            false,
            anchored_end,
        );
    }
    let mut i = 0;
    while i <= text.len() {
        if match_q(part, &text[i..])
            && match_core(
                rest,
                &text[i + part_byte_len(part, &text[i..])..],
                false,
                anchored_end,
            )
        {
            return true;
        }
        if i == text.len() {
            break;
        }
        let next = text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        i += next;
    }
    false
}

/// `?` matches exactly one char; other chars match literally.
fn match_q(part: &str, text: &str) -> bool {
    let mut t = text.chars();
    for pc in part.chars() {
        match t.next() {
            Some(tc) if pc == '?' || pc == tc => {}
            _ => return false,
        }
    }
    true
}

fn part_byte_len(part: &str, text: &str) -> usize {
    let n_chars: usize = part.chars().count();
    text.chars().take(n_chars).map(|c| c.len_utf8()).sum()
}

fn or_list(field: &str) -> Vec<String> {
    field
        .split(',')
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Title side of matching, shared by rules and the multi-word search.
pub fn all_words_hit(title: &str, query: &str) -> bool {
    let lower = title.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return true;
    }
    words.iter().all(|w| lower.contains(&w.to_lowercase()))
}

/// Match a release title against one rule. Mirrors `rss::title_matches`
/// field order: show, episode spec, smart fields, must, must-not.
pub fn title_matches_rule(rule: &DownloadRule, title: &str) -> bool {
    rule_failures(rule, title).is_empty()
}

/// Every condition of `rule` that `title` fails, in plain words. Empty means it
/// matches. Feeds, on/off and cooldown are the caller's to check.
pub fn rule_failures(rule: &DownloadRule, title: &str) -> Vec<String> {
    let mut failed = Vec::new();
    let smart = has_smart_rule_fields(rule);
    let new_fields_empty = rule.episodes.trim().is_empty()
        && rule.must.trim().is_empty()
        && rule.must_not.trim().is_empty()
        && rule.resolution.trim().is_empty()
        && !smart;
    if new_fields_empty && rule.show.trim().is_empty() {
        failed.push("the rule has no conditions yet".to_owned());
        return failed;
    }
    if !rule.show.trim().is_empty() && !pattern_hits(&rule.show, title, rule.use_regex) {
        failed.push(format!(
            "show name \"{}\" not in the title",
            rule.show.trim()
        ));
    }
    if new_fields_empty {
        return failed;
    }
    match crate::rss::parse_episode_spec(&rule.episodes) {
        Ok(spec) => {
            if !crate::rss::spec_matches(&spec, &crate::rss::extract_episodes(title)) {
                failed.push(format!("episode is not {}", rule.episodes.trim()));
            }
        }
        Err(e) => failed.push(e),
    }
    let parsed = crate::release::parse(title);
    let found = |got: Option<&str>| got.unwrap_or("unknown").to_owned();
    if !rule.resolution.trim().is_empty() {
        let want = or_list(&rule.resolution);
        let got = parsed.resolution.as_deref().unwrap_or("").to_lowercase();
        // Values are exact resolutions ("1080p") or quality labels ("HD").
        let hit = want.iter().any(|w| match w.as_str() {
            "sd" => parsed.quality == Some(crate::release::Quality::Sd),
            "hd" => parsed.quality == Some(crate::release::Quality::Hd),
            "uhd" | "4k" => parsed.quality == Some(crate::release::Quality::Uhd),
            exact => exact == got,
        });
        if !hit {
            failed.push(format!(
                "resolution is {}, not {}",
                found(parsed.resolution.as_deref()),
                rule.resolution.trim()
            ));
        }
    }
    if smart {
        // Each tick-box category is a comma-separated OR list (empty = any);
        // min_quality stays a quality floor.
        if let Some(min) = crate::release::Quality::from_label(&rule.min_quality) {
            if !parsed.quality.is_some_and(|q| q.rank() >= min.rank()) {
                failed.push(format!("quality is below {}", rule.min_quality.trim()));
            }
        }
        for (name, field, got) in [
            ("source", &rule.source, parsed.source.as_deref()),
            (
                "video codec",
                &rule.video_codec,
                parsed.video_codec.as_deref(),
            ),
            (
                "audio codec",
                &rule.audio_codec,
                parsed.audio_codec.as_deref(),
            ),
            ("version", &rule.version, parsed.version.as_deref()),
            ("release group", &rule.group, parsed.group.as_deref()),
        ] {
            let want = or_list(field);
            if !want.is_empty()
                && !got.is_some_and(|g| want.iter().any(|w| g.eq_ignore_ascii_case(w)))
            {
                failed.push(format!("{name} is {}, not {}", found(got), field.trim()));
            }
        }
    }
    let lower = title.to_lowercase();
    let hits = |w: &str| {
        if rule.use_regex {
            mini_match(w, title)
        } else {
            lower.contains(w)
        }
    };
    for w in or_list(&rule.must) {
        if !hits(&w) {
            failed.push(format!("\"{w}\" is missing"));
        }
    }
    for w in or_list(&rule.must_not) {
        if hits(&w) {
            failed.push(format!("contains \"{w}\""));
        }
    }
    failed
}

/// True when any enabled rule applying to `feed_id` matches `title`.
/// Empty applicable set falls back to `legacy`: the feed's own fields,
/// so feeds without rules keep working.
pub fn any_rule_matches(
    rules: &[DownloadRule],
    feed_id: &str,
    title: &str,
    legacy: impl FnOnce() -> bool,
) -> bool {
    let applicable: Vec<&DownloadRule> = rules
        .iter()
        .filter(|r| r.enabled && r.applies_to(feed_id))
        .collect();
    if applicable.is_empty() {
        return legacy();
    }
    applicable.iter().any(|r| title_matches_rule(r, title))
}

/// Name of what would auto-download `title` from `feed`: the first enabled
/// rule that applies and matches, else the feed's own filter when no rule
/// covers the feed and that filter is set. `None` when nothing matches.
pub fn matching_rule_name(
    rules: &[DownloadRule],
    feed: &crate::store::Feed,
    title: &str,
) -> Option<String> {
    let applicable: Vec<&DownloadRule> = rules
        .iter()
        .filter(|r| r.enabled && r.applies_to(&feed.id))
        .collect();
    if applicable.is_empty() {
        let has_filter = !(feed.filter.trim().is_empty()
            && feed.episodes.trim().is_empty()
            && feed.must.trim().is_empty()
            && feed.must_not.trim().is_empty())
            || crate::release::has_smart_rule(feed);
        return (has_filter && crate::rss::title_matches(feed, title))
            .then(|| "this feed's filter".to_owned());
    }
    applicable
        .iter()
        .find(|r| title_matches_rule(r, title))
        .map(|r| format!("rule \"{}\"", r.name))
}

/// True when `rule` may match at `now`: outside its `ignore_days` cooldown
/// since the last recorded match (0 disables the cooldown).
pub fn rule_due(rule: &DownloadRule, now: u64) -> bool {
    if rule.ignore_days == 0 {
        return true;
    }
    match rule.last_matched_at {
        None => true,
        Some(last) => now.saturating_sub(last) >= rule.ignore_days.saturating_mul(86_400),
    }
}

/// First enabled, due, applying rule whose filters match the title.
/// Unlike `any_rule_matches` this never falls back: feeds with no
/// applicable rule download nothing.
pub fn matching_rule_due<'a>(
    rules: &'a [DownloadRule],
    feed_id: &str,
    title: &str,
    now: u64,
) -> Option<&'a DownloadRule> {
    rules.iter().find(|r| {
        r.enabled && r.applies_to(feed_id) && rule_due(r, now) && title_matches_rule(r, title)
    })
}

pub fn has_applicable_rule(rules: &[DownloadRule], feed_id: &str) -> bool {
    rules.iter().any(|r| r.enabled && r.applies_to(feed_id))
}

/// Same as `matching_rule_due`, skipping rules that already fired this poll
/// (`fired` holds ids of rules cooled by a match in the current tick).
pub fn matching_rule_available<'a>(
    rules: &'a [DownloadRule],
    feed_id: &str,
    title: &str,
    now: u64,
    fired: &std::collections::HashSet<String>,
) -> Option<&'a DownloadRule> {
    matching_rule_due(rules, feed_id, title, now).filter(|r| !fired.contains(&r.id))
}

/// Why no rule takes an item now that one found it when the feed was fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmatched {
    Cooldown,
    /// The rule was deleted, turned off or edited since: not to be marked
    /// seen, so it is found again if the rule comes back.
    RuleChanged,
    NoRule,
}

pub fn why_unmatched(
    at_fetch: &[DownloadRule],
    rules: &[DownloadRule],
    feed_id: &str,
    title: &str,
    now: u64,
) -> Unmatched {
    let hits =
        |r: &DownloadRule| r.enabled && r.applies_to(feed_id) && title_matches_rule(r, title);
    if rules.iter().any(hits) {
        Unmatched::Cooldown
    } else if has_applicable_rule(rules, feed_id)
        || matching_rule_due(at_fetch, feed_id, title, now).is_some()
    {
        Unmatched::RuleChanged
    } else {
        Unmatched::NoRule
    }
}

/// Record a match for `ignore_days`: updates the working rule list and
/// marks it fired for the rest of this poll. Returns true when cooled.
pub fn mark_rule_fired(
    rules: &mut [DownloadRule],
    fired: &mut std::collections::HashSet<String>,
    rule_id: &str,
    now: u64,
) -> bool {
    let Some(rule) = rules.iter_mut().find(|r| r.id == rule_id) else {
        return false;
    };
    if rule.ignore_days == 0 {
        return false;
    }
    rule.last_matched_at = Some(now);
    fired.insert(rule_id.to_owned());
    true
}

/// Rule-aware match with cooldown: no applicable rule falls back to
/// `legacy`; an applicable but cooling-down set matches nothing.
pub fn any_rule_matches_due(
    rules: &[DownloadRule],
    feed_id: &str,
    title: &str,
    now: u64,
    legacy: impl FnOnce() -> bool,
) -> bool {
    let applicable: Vec<&DownloadRule> = rules
        .iter()
        .filter(|r| r.enabled && r.applies_to(feed_id))
        .collect();
    if applicable.is_empty() {
        return legacy();
    }
    applicable
        .iter()
        .any(|r| rule_due(r, now) && title_matches_rule(r, title))
}

/// Distinct parsed values across cached titles, for simple-mode tick boxes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FacetOptions {
    pub shows: Vec<String>,
    pub resolutions: Vec<String>,
    pub video_codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub sources: Vec<String>,
    pub groups: Vec<String>,
}

/// Tick-box state in the simple rule builder. Multiple ticks in one
/// category mean OR.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimpleFacets {
    pub show_query: String,
    pub show_pick: String,
    pub resolutions: Vec<String>,
    pub video_codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub sources: Vec<String>,
    pub groups: Vec<String>,
}

pub fn facets_from_titles(titles: &[&str]) -> FacetOptions {
    let mut out = FacetOptions::default();
    for t in titles {
        let p = crate::release::parse(t);
        if let Some(show) = p.title {
            if !out.shows.iter().any(|s| s == &show) {
                out.shows.push(show);
            }
        }
        for (slot, val) in [
            (&mut out.resolutions, p.resolution),
            (&mut out.video_codecs, p.video_codec),
            (&mut out.audio_codecs, p.audio_codec),
            (&mut out.sources, p.source),
            (&mut out.groups, p.group),
        ] {
            if let Some(v) = val {
                if !slot.iter().any(|s| s == &v) {
                    slot.push(v);
                }
            }
        }
    }
    out.shows.sort();
    out.resolutions.sort();
    out.video_codecs.sort();
    out.audio_codecs.sort();
    out.sources.sort();
    out.groups.sort();
    out
}

fn join_or(values: &[String]) -> String {
    values
        .iter()
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Build rule fields from simple-mode tick boxes.
pub fn simple_to_rule(rule: &mut DownloadRule, facets: &SimpleFacets) {
    if !facets.show_pick.trim().is_empty() {
        rule.show = facets.show_pick.trim().to_owned();
    } else {
        rule.show = facets.show_query.trim().to_owned();
    }
    rule.resolution = join_or(&facets.resolutions);
    rule.video_codec = join_or(&facets.video_codecs);
    rule.audio_codec = join_or(&facets.audio_codecs);
    rule.source = join_or(&facets.sources);
    rule.group = join_or(&facets.groups);
}

/// Facet narrowing for search and the item filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FacetFilter {
    pub resolutions: Vec<String>,
    pub video_codecs: Vec<String>,
    pub audio_codecs: Vec<String>,
    pub sources: Vec<String>,
    pub groups: Vec<String>,
}

impl FacetFilter {
    pub fn is_empty(&self) -> bool {
        self.resolutions.is_empty()
            && self.video_codecs.is_empty()
            && self.audio_codecs.is_empty()
            && self.sources.is_empty()
            && self.groups.is_empty()
    }
}

pub fn facet_matches(title: &str, filter: &FacetFilter) -> bool {
    if filter.is_empty() {
        return true;
    }
    let p = crate::release::parse(title);
    let hit = |want: &[String], got: Option<&str>| {
        want.is_empty() || got.is_some_and(|g| want.iter().any(|w| g.eq_ignore_ascii_case(w)))
    };
    hit(&filter.resolutions, p.resolution.as_deref())
        && hit(&filter.video_codecs, p.video_codec.as_deref())
        && hit(&filter.audio_codecs, p.audio_codec.as_deref())
        && hit(&filter.sources, p.source.as_deref())
        && hit(&filter.groups, p.group.as_deref())
}

/// One rule per feed that had any rule field set. Rule name is the feed's
/// name, filter or host; it applies to that feed only.
pub fn migrate_feeds_to_rules(feeds: &[crate::store::Feed]) -> Vec<DownloadRule> {
    let mut out = Vec::new();
    for feed in feeds {
        let has_rule = !feed.filter.trim().is_empty()
            || !feed.episodes.trim().is_empty()
            || !feed.must.trim().is_empty()
            || !feed.must_not.trim().is_empty()
            || !feed.rule_dir.trim().is_empty()
            || crate::release::has_smart_rule(feed);
        if !has_rule {
            continue;
        }
        let name = if !feed.name.trim().is_empty() {
            feed.name.trim().to_owned()
        } else if !feed.filter.trim().is_empty() {
            feed.filter.trim().to_owned()
        } else {
            feed_host(feed)
        };
        let mut rule = DownloadRule::new(&name);
        // Name collisions across feeds: keep both by suffixing the feed id.
        if out.iter().any(|r: &DownloadRule| r.id == rule.id) {
            rule.id = format!("{}-{}", rule.id, feed.id);
        }
        rule.show = feed.filter.clone();
        rule.episodes = feed.episodes.clone();
        rule.must = feed.must.clone();
        rule.must_not = feed.must_not.clone();
        rule.rule_dir = feed.rule_dir.clone();
        rule.min_quality = feed.min_quality.clone();
        rule.source = feed.source.clone();
        rule.video_codec = feed.video_codec.clone();
        rule.audio_codec = feed.audio_codec.clone();
        rule.version = feed.version.clone();
        rule.group = feed.group.clone();
        rule.feed_ids = vec![feed.id.clone()];
        out.push(rule);
    }
    out
}

fn feed_host(feed: &crate::store::Feed) -> String {
    let rest = feed
        .url
        .strip_prefix("https://")
        .or_else(|| feed.url.strip_prefix("http://"))
        .unwrap_or(&feed.url);
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or(rest)
        .trim_start_matches("www.")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_match_basics() {
        assert!(mini_match("1080p", "Show 1080p WEB"));
        assert!(!mini_match("720p", "Show 1080p WEB"));
        assert!(mini_match("show*1080p", "Show S01 1080p"));
        assert!(mini_match("S0?E01", "Show S01E01"));
        assert!(!mini_match("^1080p", "Show 1080p"));
        assert!(mini_match("1080p$", "Show 1080p"));
        assert!(!mini_match("show*p$", "Show 1080p WEB"));
        assert!(mini_match("show*p$", "show 1080p 720p"));
        assert!(mini_match("*.mkv", "Show.mkv"));
    }

    #[test]
    fn words_all_must_hit() {
        assert!(all_words_hit("Show S01E01 1080p", "show 1080p"));
        assert!(!all_words_hit("Show S01E01 1080p", "show 720p"));
        assert!(all_words_hit("Show S01E01", "  "));
    }

    #[test]
    fn or_lists_in_rule() {
        let mut rule = DownloadRule::new("r");
        rule.source = "WEBRip, WEB-DL".into();
        assert!(title_matches_rule(&rule, "Show 1080p WEBRip"));
        assert!(title_matches_rule(&rule, "Show 1080p WEB-DL"));
        assert!(!title_matches_rule(&rule, "Show 1080p BluRay"));
    }
}
