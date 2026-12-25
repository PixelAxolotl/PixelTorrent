#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::calendar::{self, Inputs};
use pixeltorrent::calendar_model::{AiringEpisode, AnilistShow, CalendarEntry};
use pixeltorrent::history::EpisodeHistory;
use pixeltorrent::store::{CalendarCache, Store};

const NOW: u64 = 1_700_000_000;

fn inputs(store: &Store, all: &[AnilistShow]) -> Inputs {
    Inputs {
        watch: store.load_calendar_watch().unwrap(),
        cache: CalendarCache::default(),
        series: Vec::new(),
        feeds: Vec::new(),
        caches: Vec::new(),
        history: EpisodeHistory::default(),
        jobs: Vec::new(),
        now: NOW,
        all: all.to_vec(),
        all_airing: vec![AiringEpisode {
            anilist_id: 7,
            episode: 3,
            air_unix: NOW,
        }],
    }
}

fn only_entry(inputs: &Inputs) -> CalendarEntry {
    let mut entries = calendar::week_entries(inputs, 0, &|_| 0);
    assert_eq!(entries.len(), 1);
    entries.remove(0)
}

#[test]
fn bookmarking_adds_and_removes_a_show_without_following_it() {
    let dir = std::env::temp_dir().join(format!("pt-bookmarks-{}", std::process::id()));
    temp::prepare(&dir);
    let store = Store::open(&dir).unwrap();
    let mut watch = store.load_calendar_watch().unwrap();
    watch.anilist_enabled = true;
    store.save_calendar_watch(&watch).unwrap();
    let all = [AnilistShow {
        anilist_id: 7,
        title: "Quiet Harbor".into(),
        aliases: Vec::new(),
        episodes_total: None,
        services: Vec::new(),
        poster_url: None,
    }];

    let seen = inputs(&store, &all);
    let card = only_entry(&seen);
    assert!(!calendar::is_bookmarked(&seen, &card));
    calendar::toggle_bookmark(&store, &seen, &card).unwrap();

    let seen = inputs(&store, &all);
    let card = only_entry(&seen);
    assert!(calendar::is_bookmarked(&seen, &card));
    assert!(store.load_series().unwrap().is_empty());
    calendar::toggle_bookmark(&store, &seen, &card).unwrap();

    let seen = inputs(&store, &all);
    assert!(store.load_calendar_watch().unwrap().shows.is_empty());
    assert!(!calendar::is_bookmarked(&seen, &only_entry(&seen)));
}
