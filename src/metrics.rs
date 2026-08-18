//! In-memory time series used by the dashboard and historical views (spec §23).

use std::collections::{BTreeMap, VecDeque};

/// Seconds since the unix epoch, as used by the plot x axis.
pub fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeRange {
    Min1,
    Min5,
    Hour1,
    Hour24,
    Day7,
    Custom,
}

impl TimeRange {
    pub const ALL: [TimeRange; 6] = [
        TimeRange::Min1,
        TimeRange::Min5,
        TimeRange::Hour1,
        TimeRange::Hour24,
        TimeRange::Day7,
        TimeRange::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TimeRange::Min1 => "1 min",
            TimeRange::Min5 => "5 min",
            TimeRange::Hour1 => "1 hour",
            TimeRange::Hour24 => "24 hours",
            TimeRange::Day7 => "7 days",
            TimeRange::Custom => "Custom",
        }
    }

    pub fn seconds(self) -> f64 {
        match self {
            TimeRange::Min1 => 60.0,
            TimeRange::Min5 => 300.0,
            TimeRange::Hour1 => 3600.0,
            TimeRange::Hour24 => 86_400.0,
            TimeRange::Day7 => 604_800.0,
            TimeRange::Custom => f64::INFINITY,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Series {
    points: VecDeque<[f64; 2]>,
    capacity: usize,
}

impl Series {
    pub fn with_capacity(capacity: usize) -> Self {
        Self { points: VecDeque::new(), capacity: capacity.max(16) }
    }

    pub fn push(&mut self, t: f64, value: f64) {
        if !value.is_finite() {
            return;
        }
        self.points.push_back([t, value]);
        while self.points.len() > self.capacity {
            self.points.pop_front();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn last(&self) -> Option<f64> {
        self.points.back().map(|p| p[1])
    }

    /// Points inside `[from, to]`, downsampled so a plot never draws more than
    /// `max_points` vertices.
    pub fn window(&self, from: f64, to: f64, max_points: usize) -> Vec<[f64; 2]> {
        let selected: Vec<[f64; 2]> = self
            .points
            .iter()
            .filter(|p| p[0] >= from && p[0] <= to)
            .copied()
            .collect();
        if selected.len() <= max_points || max_points == 0 {
            return selected;
        }
        let step = selected.len().div_ceil(max_points);
        selected.iter().step_by(step).copied().collect()
    }

    pub fn stats(&self, from: f64, to: f64) -> Option<SeriesStats> {
        let values: Vec<f64> = self
            .points
            .iter()
            .filter(|p| p[0] >= from && p[0] <= to)
            .map(|p| p[1])
            .collect();
        if values.is_empty() {
            return None;
        }
        let sum: f64 = values.iter().sum();
        let min = values.iter().copied().fold(f64::INFINITY, f64::min);
        let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Some(SeriesStats { avg: sum / values.len() as f64, min, max, count: values.len() })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SeriesStats {
    pub avg: f64,
    pub min: f64,
    pub max: f64,
    pub count: usize,
}

/// Named series bag. Keys are stable strings such as `ops`, `memory_used`.
#[derive(Clone, Debug, Default)]
pub struct MetricStore {
    series: BTreeMap<String, Series>,
    capacity: usize,
}

impl MetricStore {
    pub fn new(capacity: usize) -> Self {
        Self { series: BTreeMap::new(), capacity }
    }

    pub fn push(&mut self, name: &str, t: f64, value: f64) {
        let cap = self.capacity;
        self.series
            .entry(name.to_string())
            .or_insert_with(|| Series::with_capacity(cap))
            .push(t, value);
    }

    pub fn get(&self, name: &str) -> Option<&Series> {
        self.series.get(name)
    }

    pub fn last(&self, name: &str) -> Option<f64> {
        self.series.get(name).and_then(Series::last)
    }
}

/// Turns a monotonically increasing counter into a per-second rate.
#[derive(Clone, Copy, Debug, Default)]
pub struct RateTracker {
    last_value: Option<f64>,
    last_time: Option<f64>,
}

impl RateTracker {
    pub fn update(&mut self, value: f64, t: f64) -> Option<f64> {
        let rate = match (self.last_value, self.last_time) {
            (Some(prev), Some(prev_t)) if t > prev_t && value >= prev => {
                Some((value - prev) / (t - prev_t))
            }
            // Counter went backwards: Redis restarted, so the rate is unknown.
            _ => None,
        };
        self.last_value = Some(value);
        self.last_time = Some(t);
        rate
    }
}
