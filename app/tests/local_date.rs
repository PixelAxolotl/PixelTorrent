//! Dates are shown on the same local clock the speed schedule uses.

use pixeltorrent::automation::{local_time_now, local_unix};

#[test]
fn local_unix_matches_the_schedule_clock() {
    // Linux CI runs in UTC, where a missing shift would go unnoticed.
    #[cfg(unix)]
    std::env::set_var("TZ", "UTC-8");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let shift_mins = (local_unix(now) as i64 - now as i64) / 60;
    let clock_mins = i64::from(local_time_now().1) - (now % 86_400 / 60) as i64;
    // Zones are whole quarter hours; the two reads may straddle a minute.
    let quarters = |mins: i64| (mins.rem_euclid(1440) + 7) / 15 % 96;
    assert_eq!(quarters(shift_mins), quarters(clock_mins));
    #[cfg(unix)]
    assert_eq!(shift_mins, 8 * 60);
}
