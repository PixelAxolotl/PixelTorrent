//! The data behind the speed graph.

use pixeltorrent::speed_history::{axis_top, Range, SpeedHistory, CHART_W};

#[test]
fn each_range_keeps_its_own_span() {
    let mut history = SpeedHistory::default();
    for t in 0..200_000 {
        history.push(1_000_000 + t, 1024, 0);
    }
    assert_eq!(history.len(Range::Minute), 60);
    assert_eq!(history.len(Range::Hour), 120);
    assert_eq!(history.len(Range::Day), 144);
}

#[test]
fn longer_ranges_show_the_average_of_each_step() {
    let mut history = SpeedHistory::default();
    // One 30 second step: half at 0, half at 4 kB/s.
    for t in 0..30 {
        history.push(30_000 + t, if t < 15 { 0 } else { 4096 }, 0);
    }
    assert_eq!(history.len(Range::Hour), 1);
    assert_eq!(history.chart(Range::Hour).down_now, "2 kB/s");
    assert_eq!(history.chart(Range::Minute).down_now, "4 kB/s");
}

#[test]
fn time_without_samples_counts_as_zero() {
    let mut history = SpeedHistory::default();
    history.push(100, 5000, 0);
    history.push(110, 5000, 0);
    assert_eq!(history.len(Range::Minute), 11);
    // A long sleep keeps only the empty span before the new sample.
    history.push(10_000, 5000, 0);
    assert_eq!(history.len(Range::Minute), 60);
}

#[test]
fn setting_the_clock_back_starts_over() {
    let mut history = SpeedHistory::default();
    history.push(5000, 1, 1);
    history.push(5001, 1, 1);
    history.push(100, 1, 1);
    assert_eq!(history.len(Range::Minute), 1);
}

#[test]
fn the_newest_point_sits_at_the_right_edge() {
    let mut history = SpeedHistory::default();
    assert!(history.is_empty());
    assert_eq!(history.chart(Range::Minute).down_path, "");
    history.push(100, 10_240, 0);
    let one = history.chart(Range::Minute).down_path;
    assert!(one.starts_with('M') && one.contains('L'), "{one}");
    history.push(101, 0, 0);
    let chart = history.chart(Range::Minute);
    assert!(
        chart
            .down_path
            .trim()
            .ends_with(&format!("{CHART_W:.1} 200.0")),
        "{}",
        chart.down_path
    );
    assert_eq!(chart.down_peak, "10 kB/s");
    assert_eq!(chart.top_label, "10 kB/s");
}

#[test]
fn the_axis_top_is_a_round_number() {
    assert_eq!(axis_top(0), 10 * 1024);
    assert_eq!(axis_top(11 * 1024), 20 * 1024);
    assert_eq!(axis_top(300 * 1024), 500 * 1024);
    assert_eq!(axis_top(3 << 20), 5 << 20);
    assert_eq!(axis_top(1100 * 1024), 2 << 20);
}
