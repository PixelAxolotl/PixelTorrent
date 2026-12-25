//! Shared data types for the airing calendar. No logic and no I/O here.
//! `anilist.rs` produces `AiringEpisode`s, `schedule.rs` merges them with
//! feed and download data into `CalendarEntry`s, and the UI shows those.

use serde::{Deserialize, Serialize};

/// One show the user picked from AniList to keep on the calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedShow {
    pub anilist_id: u64,
    pub title: String,
    /// Other names (romaji, English, synonyms) used to match feed releases.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Follow automatically once a feed carries an episode.
    #[serde(default)]
    pub auto_follow: bool,
    /// Series id once the show is followed (links to `series.json`).
    #[serde(default)]
    pub series_id: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    /// Cover image address at AniList, fetched only while AniList is on.
    #[serde(default)]
    pub poster_url: Option<String>,
}

/// An episode with a known air time from the schedule source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiringEpisode {
    pub anilist_id: u64,
    pub episode: u32,
    /// Unix seconds (UTC).
    pub air_unix: u64,
}

/// A show as returned by an AniList search or the seasonal list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnilistShow {
    pub anilist_id: u64,
    pub title: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub episodes_total: Option<u32>,
    /// Streaming service names from AniList external links (e.g. "Crunchyroll").
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub poster_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryState {
    /// Not aired yet.
    Upcoming,
    /// Aired but no feed carries it yet (watching).
    Aired,
    /// Aired and at least one feed carries it, show not followed.
    InFeeds,
    /// Followed and the matching release is held or not eligible.
    Held,
    /// Followed and downloading.
    Downloading,
    /// Downloaded.
    Done,
}

/// One feed's copy of an episode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedRelease {
    pub feed_id: String,
    pub feed_name: String,
    pub title: String,
    pub link: String,
    pub time: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEntry {
    pub anilist_id: u64,
    pub series_id: Option<String>,
    pub title: String,
    pub episode: u32,
    pub air_unix: u64,
    /// True when the time is estimated from learned rhythm, not the source.
    pub estimated: bool,
    pub service: Option<String>,
    pub followed: bool,
    pub state: EntryState,
    /// Feeds that carry this episode (empty until one does).
    pub feeds: Vec<FeedRelease>,
}
