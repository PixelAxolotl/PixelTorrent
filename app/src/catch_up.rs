//! Catch-up: of the episodes that were already out when it was switched on, only
//! a few start each day. Newer episodes are never delayed.

use crate::release;
use crate::rss::{NewLink, SEASON_ONLY};
use crate::series::{episode_key, evaluate_candidate, group_place, JobAction, Series};
use crate::store::Feed;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The daily limit covers any 24 hours, so it needs no time zone.
const DAY: u64 = 86_400;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatchUp {
    pub per_day: u32,
    /// The newest episode out when catch-up started, as (season, episode) with
    /// season 0 for absolute numbers. It and everything before it is paced.
    pub upto: (u32, u32),
    /// The same for releases numbered without a season.
    #[serde(default)]
    pub upto_absolute: u32,
    /// When each recent older episode started.
    #[serde(default)]
    pub taken: Vec<u64>,
}

impl CatchUp {
    pub fn left_today(&self, now: u64) -> u32 {
        let used = self
            .taken
            .iter()
            .filter(|&&t| t.saturating_add(DAY) > now)
            .count();
        self.per_day
            .saturating_sub(u32::try_from(used).unwrap_or(u32::MAX))
    }

    /// Whether a release holds only episodes that were already out.
    pub fn is_older(&self, episodes: &[(Option<u32>, u32)]) -> bool {
        !episodes.is_empty()
            && episodes.iter().all(|&(season, e)| match season {
                Some(s) if e == SEASON_ONLY => s <= self.upto.0,
                // Specials have no place in the order: never delayed.
                Some(0) => false,
                Some(s) => (s, e) <= self.upto,
                None => e <= self.upto_absolute,
            })
    }

    /// Count a release that started. A season pack uses the whole day.
    pub fn record(&mut self, episodes: &[(Option<u32>, u32)], now: u64) {
        if !self.is_older(episodes) {
            return;
        }
        let count = if episodes.iter().any(|e| e.1 == SEASON_ONLY) {
            self.per_day as usize
        } else {
            episodes.len().min(self.per_day as usize)
        };
        self.taken.retain(|&t| t.saturating_add(DAY) > now);
        self.taken.extend(std::iter::repeat_n(now, count));
    }
}

/// True when the show's daily limit holds this release back right now.
pub fn holds_back(series: &Series, episodes: &[(Option<u32>, u32)], now: u64) -> bool {
    series
        .catch_up
        .as_ref()
        .is_some_and(|c| c.is_older(episodes) && c.left_today(now) == 0)
}

/// Start pacing: everything among these release titles, and the show's own
/// record, counts as already out.
pub fn starting<'a>(
    series: &Series,
    per_day: u32,
    titles: impl IntoIterator<Item = &'a str>,
) -> CatchUp {
    let mut upto = series
        .last_episode
        .map_or((0, 0), |(s, e)| (s.unwrap_or(0), e));
    let mut absolute = 0;
    for title in titles {
        for (s, e) in release::parse(title).season_episodes {
            if e == SEASON_ONLY {
                continue;
            }
            upto = upto.max((s.unwrap_or(0), e));
            if s.is_none() {
                absolute = absolute.max(e);
            }
        }
    }
    CatchUp {
        per_day,
        upto,
        upto_absolute: absolute.max(upto.1),
        taken: Vec::new(),
    }
}

/// Older episodes still waiting their turn: queued, or held from before
/// catch-up started.
pub fn waiting(series: &Series) -> usize {
    let Some(catch_up) = &series.catch_up else {
        return 0;
    };
    let mut keys = BTreeSet::new();
    for queued in &series.follow_queue {
        let parsed = release::parse(&queued.title);
        if !catch_up.is_older(&parsed.season_episodes) {
            continue;
        }
        keys.extend(
            parsed
                .season_episodes
                .iter()
                .map(|&(s, e)| episode_key(s, e))
                .filter(|k| !series.episodes.contains_key(k)),
        );
    }
    keys.extend(older_holds(series, catch_up));
    keys.len()
}

fn older_holds(series: &Series, catch_up: &CatchUp) -> Vec<String> {
    series
        .episodes
        .iter()
        .filter(|(_, st)| st.job_id.is_empty())
        .filter(|(_, st)| {
            st.held_title
                .as_deref()
                .is_some_and(|t| catch_up.is_older(&release::parse(t).season_episodes))
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Stop catching up: the older episodes still waiting are not downloaded.
/// Newer ones stay queued.
pub fn stop(series: &mut Series) {
    let Some(catch_up) = series.catch_up.take() else {
        return;
    };
    series
        .follow_queue
        .retain(|p| !catch_up.is_older(&release::parse(&p.title).season_episodes));
    for key in older_holds(series, &catch_up) {
        series.episodes.remove(&key);
    }
}

/// One show's older releases, oldest first, and how many may start now.
pub struct Turns<'a> {
    left: u32,
    items: Vec<((u32, u32), &'a NewLink)>,
}

impl<'a> Turns<'a> {
    /// Offer releases to `fetch`, oldest episode first, until enough episodes
    /// have one. A release that cannot be fetched uses no turn, so a dead link
    /// never blocks the episodes after it. Returns those left for later.
    pub fn run(self, mut fetch: impl FnMut(&'a NewLink) -> bool) -> Vec<&'a NewLink> {
        let mut granted = BTreeSet::new();
        let mut later = Vec::new();
        for (episode, item) in self.items {
            if granted.contains(&episode) || granted.len() < self.left as usize {
                if fetch(item) {
                    granted.insert(episode);
                }
            } else {
                later.push(item);
            }
        }
        later
    }
}

/// Older releases by show index, each with its first episode.
type Paced<'a> = BTreeMap<usize, Vec<((u32, u32), &'a NewLink)>>;

/// Split a poll's items into those to fetch now and each show's older ones, so
/// no .torrent file is fetched for a release that would only wait.
pub fn split<'a>(
    shows: &[Series],
    feeds: &[Feed],
    items: &'a [NewLink],
    now: u64,
) -> (Vec<&'a NewLink>, Vec<Turns<'a>>) {
    let mut paced = Paced::new();
    let mut ready = Vec::new();
    for item in items {
        let feed_url = crate::series_poll::feed_url_of(feeds, &item.feed_id);
        let owner = crate::series_poll::owning_series(shows, feed_url, &item.title);
        let older = owner.and_then(|i| {
            let catch_up = shows[i].catch_up.as_ref()?;
            let decision = evaluate_candidate(&shows[i], &item.title, now);
            (decision.action == JobAction::Add && catch_up.is_older(&decision.episodes)).then(
                || {
                    let first = decision.episodes.first().copied().unwrap_or_default();
                    (i, (first.0.unwrap_or(0), first.1))
                },
            )
        });
        match older {
            Some((show, episode)) => paced.entry(show).or_default().push((episode, item)),
            None => ready.push(item),
        }
    }
    let turns = paced
        .into_iter()
        .map(|(show, mut items)| {
            // The preferred release of an episode is offered first.
            items.sort_by_key(|(episode, item)| (*episode, preference(&shows[show], &item.title)));
            Turns {
                left: shows[show]
                    .catch_up
                    .as_ref()
                    .map_or(0, |c| c.left_today(now)),
                items,
            }
        })
        .collect();
    (ready, turns)
}

/// Sort key among releases of one show, lowest first: quality, then the place
/// of its group when groups are ranked.
pub fn preference(series: &Series, title: &str) -> (std::cmp::Reverse<u32>, usize) {
    let place = if series.profile.ranked_groups {
        group_place(&series.profile, release::parse(title).group.as_deref())
    } else {
        0
    };
    (
        std::cmp::Reverse(crate::following::release_rank(title)),
        place,
    )
}
