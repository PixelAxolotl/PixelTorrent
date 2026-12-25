//! Reduced mode for a while.

mod common;

use common::fresh_dir;
use pixeltorrent::automation::{effective_caps_at, local_offset_secs, Automation, ScheduleRule};
use pixeltorrent::commands::{
    effective_caps, end_temporary_limits, next_time_of_day, reduce_for_a_while, set_speed_mode,
    toggle_speed_mode,
};
use pixeltorrent::rss::now_unix;
use pixeltorrent::store::{Settings, Store};

fn store() -> Store {
    let dir = fresh_dir("temporary-limits");
    let store = Store::open(&dir).unwrap();
    let settings = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        down_cap_kbps: 1000,
        up_cap_kbps: 200,
        ..Default::default()
    };
    store.save_settings(&settings).unwrap();
    store
}

#[test]
fn the_reduced_limits_apply_until_the_end_and_then_the_normal_ones() {
    let store = store();
    let now = now_unix();
    let settings = reduce_for_a_while(&store, now + 900, "50", "5").unwrap();
    assert_eq!(effective_caps(&settings), (50, 5));
    assert_eq!(settings.temporary_until(now), Some(now + 900));
    assert_eq!(settings.temporary_until(now + 900), None);
    assert_eq!(store.load_settings().unwrap(), settings);

    // Too early: nothing changes.
    end_temporary_limits(&store, now).unwrap();
    assert_eq!(store.load_settings().unwrap().reduced_until, now + 900);
    end_temporary_limits(&store, now + 901).unwrap();
    let after = store.load_settings().unwrap();
    assert_eq!(after.reduced_until, 0);
    assert_eq!(effective_caps(&after), (1000, 200));
}

#[test]
fn an_end_that_passed_counts_for_nothing_even_before_it_is_cleared() {
    let settings = Settings {
        down_cap_kbps: 1000,
        alt_down_cap_kbps: 50,
        reduced_until: now_unix() - 1,
        ..Default::default()
    };
    assert_eq!(effective_caps(&settings), (1000, 0));
    // A clock set far back must not keep the limits for days.
    let settings = Settings {
        reduced_until: now_unix() + 90_000 * 7,
        ..settings
    };
    assert_eq!(effective_caps(&settings), (1000, 0));
}

#[test]
fn a_schedule_returns_after_a_temporary_limit() {
    let settings = Settings {
        down_cap_kbps: 1000,
        alt_down_cap_kbps: 50,
        reduced_until: now_unix() + 60,
        ..Default::default()
    };
    let auto = Automation {
        schedule_enabled: true,
        schedule: vec![ScheduleRule {
            days: 0x7f,
            start_min: 0,
            end_min: 1439,
            down_kbps: 300,
            up_kbps: 30,
        }],
        ..Default::default()
    };
    assert_eq!(effective_caps_at(&settings, &auto, 0, 100), (50, 0));
    let over = Settings {
        reduced_until: 0,
        ..settings
    };
    assert_eq!(effective_caps_at(&over, &auto, 0, 100), (300, 30));
}

#[test]
fn choosing_a_mode_ends_a_temporary_limit() {
    let store = store();
    let end = now_unix() + 900;
    reduce_for_a_while(&store, end, "50", "5").unwrap();
    // The speed button goes back to Normal.
    let settings = toggle_speed_mode(&store).unwrap();
    assert!(!settings.is_reduced());
    assert_eq!(settings.reduced_until, 0);

    reduce_for_a_while(&store, end, "50", "5").unwrap();
    let settings = set_speed_mode(&store, true).unwrap();
    assert!(settings.speed_reduced);
    assert_eq!(settings.reduced_until, 0);

    // From Reduced for good to Reduced for a while: Normal comes after it.
    let settings = reduce_for_a_while(&store, end, "50", "5").unwrap();
    assert!(!settings.speed_reduced && settings.is_reduced());
}

#[test]
fn zero_limits_and_bad_numbers_are_refused_and_change_nothing() {
    let store = store();
    let before = store.load_settings().unwrap();
    let end = now_unix() + 900;
    for (down, up) in [("0", "0"), ("x", "5"), ("5000000", "1")] {
        assert!(reduce_for_a_while(&store, end, down, up).is_err());
    }
    assert_eq!(store.load_settings().unwrap(), before);
}

#[test]
fn a_time_of_day_means_its_next_occurrence() {
    let now = now_unix();
    let local_minute = |ts: u64| (ts as i64 + local_offset_secs(ts)).rem_euclid(86_400) / 60;
    for text in ["00:00", "12:34", "23:59"] {
        let end = next_time_of_day(text, now).unwrap();
        // Allow an hour for a clock change in between.
        assert!(end > now && end <= now + 25 * 3600, "{text}");
        let (hour, minute) = text.split_once(':').unwrap();
        let wanted = hour.parse::<i64>().unwrap() * 60 + minute.parse::<i64>().unwrap();
        assert_eq!(local_minute(end), wanted, "{text}");
    }
    for bad in ["", "9", "25:00", "12:60", "noon"] {
        assert!(next_time_of_day(bad, now).is_err(), "{bad}");
    }
}
