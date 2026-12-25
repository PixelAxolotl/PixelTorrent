//! Total download and upload rates over the last minute, hour and day, and the
//! chart drawn from them. Kept in memory only, so it starts empty on launch.

use std::collections::VecDeque;

use crate::commands::format_speed;

/// Size of the chart in the UI. Slint keeps a path's aspect ratio, so this has to
/// match the size the graph panel draws it at.
pub const CHART_W: f32 = 592.0;
pub const CHART_H: f32 = 200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Range {
    #[default]
    Minute,
    Hour,
    Day,
}

impl Range {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Hour,
            2 => Self::Day,
            _ => Self::Minute,
        }
    }

    /// Seconds each point stands for, and how many points the range holds.
    fn shape(self) -> (u64, usize) {
        match self {
            Self::Minute => (1, 60),
            Self::Hour => (30, 120),
            Self::Day => (600, 144),
        }
    }

    pub fn start_label(self) -> &'static str {
        match self {
            Self::Minute => "60 seconds ago",
            Self::Hour => "60 minutes ago",
            Self::Day => "24 hours ago",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    down: u64,
    up: u64,
    samples: u64,
}

#[derive(Debug, Default)]
struct Tier {
    /// Time of the last slot, in units of the tier's step.
    last: u64,
    slots: VecDeque<Slot>,
}

impl Tier {
    fn push(&mut self, range: Range, now: u64, down: u64, up: u64) {
        let (step, len) = range.shape();
        let index = now / step;
        // The clock was set back: what is stored no longer lines up.
        if index < self.last {
            self.slots.clear();
        }
        if self.slots.is_empty() {
            self.slots.push_back(Slot::default());
        } else {
            // Time without samples (the PC slept) is drawn as zero.
            for _ in 0..(index - self.last).min(len as u64) {
                self.slots.push_back(Slot::default());
            }
        }
        self.last = index;
        while self.slots.len() > len {
            self.slots.pop_front();
        }
        if let Some(slot) = self.slots.back_mut() {
            slot.down += down;
            slot.up += up;
            slot.samples += 1;
        }
    }

    fn averages(&self) -> Vec<(u64, u64)> {
        self.slots
            .iter()
            .map(|s| {
                let n = s.samples.max(1);
                (s.down / n, s.up / n)
            })
            .collect()
    }
}

#[derive(Debug, Default)]
pub struct SpeedHistory {
    minute: Tier,
    hour: Tier,
    day: Tier,
}

/// Everything the graph panel shows for one range. The paths are SVG commands in
/// a `CHART_W` by `CHART_H` box, newest point at the right edge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Chart {
    pub down_path: String,
    pub up_path: String,
    pub top_label: String,
    pub mid_label: String,
    pub down_now: String,
    pub up_now: String,
    pub down_peak: String,
    pub up_peak: String,
    pub start_label: String,
}

/// A round number at or above `max` for the top of the axis, at least 10 kB/s.
pub fn axis_top(max: u64) -> u64 {
    let max = max.max(10 * 1024);
    let unit: u64 = if max > 1000 * 1024 { 1 << 20 } else { 1024 };
    let mut scale = 1u64;
    loop {
        for step in [1, 2, 5] {
            let top = step * scale * unit;
            if top >= max {
                return top;
            }
        }
        scale *= 10;
    }
}

fn path(values: &[u64], len: usize, top: u64) -> String {
    let gap = CHART_W / (len - 1) as f32;
    let first_x = CHART_W - values.len().saturating_sub(1) as f32 * gap;
    let mut out = String::new();
    for (i, &value) in values.iter().enumerate() {
        let x = first_x + i as f32 * gap;
        let y = CHART_H - value as f32 / top as f32 * CHART_H;
        let verb = if i == 0 { 'M' } else { 'L' };
        out.push_str(&format!("{verb} {x:.1} {y:.1} "));
    }
    // A single sample still shows as a short line.
    if let [value] = values {
        let y = CHART_H - *value as f32 / top as f32 * CHART_H;
        out = format!("M {:.1} {y:.1} L {CHART_W:.1} {y:.1} ", CHART_W - gap);
    }
    out
}

impl SpeedHistory {
    /// Record the total rates, in bytes per second, at `now` (Unix seconds).
    pub fn push(&mut self, now: u64, down: u64, up: u64) {
        self.minute.push(Range::Minute, now, down, up);
        self.hour.push(Range::Hour, now, down, up);
        self.day.push(Range::Day, now, down, up);
    }

    pub fn chart(&self, range: Range) -> Chart {
        let tier = match range {
            Range::Minute => &self.minute,
            Range::Hour => &self.hour,
            Range::Day => &self.day,
        };
        let points = tier.averages();
        let down: Vec<u64> = points.iter().map(|p| p.0).collect();
        let up: Vec<u64> = points.iter().map(|p| p.1).collect();
        let down_peak = down.iter().copied().max().unwrap_or(0);
        let up_peak = up.iter().copied().max().unwrap_or(0);
        let top = axis_top(down_peak.max(up_peak));
        let len = range.shape().1;
        Chart {
            down_path: path(&down, len, top),
            up_path: path(&up, len, top),
            top_label: format_speed(top),
            mid_label: format_speed(top / 2),
            down_now: format_speed(down.last().copied().unwrap_or(0)),
            up_now: format_speed(up.last().copied().unwrap_or(0)),
            down_peak: format_speed(down_peak),
            up_peak: format_speed(up_peak),
            start_label: range.start_label().to_owned(),
        }
    }

    /// How many points a range holds so far.
    pub fn len(&self, range: Range) -> usize {
        match range {
            Range::Minute => self.minute.slots.len(),
            Range::Hour => self.hour.slots.len(),
            Range::Day => self.day.slots.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.minute.slots.is_empty()
    }
}
