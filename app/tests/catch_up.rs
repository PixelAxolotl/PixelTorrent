use pixeltorrent::catch_up::{self, CatchUp};
use pixeltorrent::rss::NewLink;

/// A season pack carries no episode number.
const SEASON_ONLY: u32 = u32::MAX;
use pixeltorrent::series::{PendingRelease, Series};
use pixeltorrent::store::Feed;

const NOW: u64 = 1_000_000;

fn show(per_day: u32) -> Series {
    let mut s = Series::new("show", "Show");
    s.catch_up = Some(CatchUp {
        per_day,
        upto: (1, 5),
        upto_absolute: 5,
        taken: Vec::new(),
    });
    s
}

fn item(n: u32) -> NewLink {
    let title = format!("Show S01E{n:02} 1080p");
    NewLink {
        feed_id: "f".into(),
        link: format!("magnet:?{n}"),
        key: title.clone(),
        title,
        time: 0,
    }
}

fn feeds() -> Vec<Feed> {
    serde_json::from_str(r#"[{"id":"f","url":"http://feed","filter":"","seen":[]}]"#).unwrap()
}

#[test]
fn older_episodes_go_oldest_first_and_new_ones_pass() {
    let shows = vec![show(2)];
    let items: Vec<NewLink> = [6, 5, 3, 1, 2].map(item).into();
    let (mut ready, turns) = catch_up::split(&shows, &feeds(), &items, NOW);
    let mut later = Vec::new();
    for show in turns {
        later.extend(show.run(|item| {
            ready.push(item);
            true
        }));
    }
    let titles =
        |list: &[&NewLink]| -> Vec<String> { list.iter().map(|i| i.title.clone()).collect() };
    assert_eq!(
        titles(&ready),
        [
            "Show S01E06 1080p",
            "Show S01E01 1080p",
            "Show S01E02 1080p"
        ]
    );
    assert_eq!(titles(&later), ["Show S01E03 1080p", "Show S01E05 1080p"]);
}

#[test]
fn the_limit_covers_any_24_hours() {
    let mut c = show(2).catch_up.unwrap();
    c.record(&[(Some(1), 1)], NOW);
    c.record(&[(Some(1), 2)], NOW + 10);
    assert_eq!(c.left_today(NOW + 20), 0);
    assert_eq!(c.left_today(NOW + 86_400), 1);
    assert_eq!(c.left_today(NOW + 86_410), 2);
}

#[test]
fn newer_episodes_are_not_counted_and_a_pack_uses_the_day() {
    let mut c = show(3).catch_up.unwrap();
    c.record(&[(Some(1), 6)], NOW);
    assert_eq!(c.left_today(NOW), 3);
    c.record(&[(Some(1), SEASON_ONLY)], NOW);
    assert_eq!(c.left_today(NOW), 0);
}

#[test]
fn stopping_drops_only_the_older_queued_releases() {
    let mut s = show(1);
    s.follow_queue = [2, 4, 7]
        .map(|n| {
            let i = item(n);
            PendingRelease {
                feed_id: i.feed_id,
                title: i.title,
                link: i.link,
                key: i.key,
                time: 0,
            }
        })
        .into();
    assert_eq!(catch_up::waiting(&s), 2);
    catch_up::stop(&mut s);
    assert!(s.catch_up.is_none());
    assert_eq!(s.follow_queue.len(), 1);
    assert_eq!(s.follow_queue[0].title, "Show S01E07 1080p");
}

#[test]
fn a_dead_link_does_not_block_the_episodes_after_it() {
    let shows = vec![show(1)];
    let items: Vec<NewLink> = [1, 2, 3].map(item).into();
    let (_, turns) = catch_up::split(&shows, &feeds(), &items, NOW);
    let mut offered = Vec::new();
    let later: Vec<_> = turns
        .into_iter()
        .flat_map(|show| {
            show.run(|item| {
                offered.push(item.title.clone());
                !item.title.contains("E01")
            })
        })
        .collect();
    assert_eq!(offered, ["Show S01E01 1080p", "Show S01E02 1080p"]);
    assert_eq!(later.len(), 1);
}

#[test]
fn older_episodes_do_not_wait_for_a_better_group() {
    let mut s = show(1);
    s.profile.preferred_groups = vec!["First".into()];
    s.profile.wait_hours = 24;
    let old = pixeltorrent::series::evaluate_candidate(&s, "Show S01E02 1080p", 0);
    let new = pixeltorrent::series::evaluate_candidate(&s, "Show S01E06 1080p", 0);
    assert_eq!(old.action, pixeltorrent::series::JobAction::Add);
    assert_eq!(new.action, pixeltorrent::series::JobAction::Hold);
}
