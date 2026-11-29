//! How fast a build is going and how much is left: blocks per minute over a sliding window,
//! time-left estimates, and which layer is in progress.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

/// How far back the speed is measured. Long enough to smooth over trips and restocks, short
/// enough to follow a change of pace (a new bot joining, a slow part of the build).
const WINDOW: Duration = Duration::from_secs(180);
/// Rates over less time than this are measured over this much, so the first few blocks of a
/// build don't promise an absurd speed.
const MIN_SPAN: Duration = Duration::from_secs(15);

/// Blocks finished over the last few minutes.
#[derive(Debug, Default)]
pub struct Rate {
    events: VecDeque<(Instant, u32)>,
}

impl Rate {
    pub fn record(&mut self, now: Instant, blocks: u32) {
        if blocks == 0 {
            return;
        }
        self.events.push_back((now, blocks));
        while self.events.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > WINDOW) {
            self.events.pop_front();
        }
    }

    /// Blocks per minute over the window; `None` until at least two blocks were finished in it.
    pub fn per_minute(&self, now: Instant) -> Option<f64> {
        let recent = self.events.iter().filter(|(t, _)| now.saturating_duration_since(*t) <= WINDOW);
        let (first, total) = recent.fold((None, 0u32), |(first, total), (t, n)| (first.or(Some(*t)), total + n));
        let first = first?;
        if total < 2 {
            return None;
        }
        let span = now.saturating_duration_since(first).max(MIN_SPAN);
        Some(total as f64 * 60. / span.as_secs_f64())
    }
}

/// The combined speed of digging and placing, if either has been measured.
pub fn combined(placed: Option<f64>, mined: Option<f64>) -> Option<f64> {
    match (placed, mined) {
        (None, None) => None,
        _ => Some(placed.unwrap_or(0.) + mined.unwrap_or(0.)),
    }
}

/// Time to finish `left` blocks at `per_minute`.
pub fn time_left(left: usize, per_minute: f64) -> Option<Duration> {
    if left == 0 {
        return Some(Duration::ZERO);
    }
    if per_minute <= 0. {
        return None;
    }
    Duration::try_from_secs_f64(left as f64 / per_minute * 60.).ok()
}

/// "<1m", "12m", "3h05m": minutes rounded up, for chat.
pub fn short_duration(d: Duration) -> String {
    if d.as_secs() < 60 {
        return "<1m".into();
    }
    let mins = d.as_secs().div_ceil(60);
    if mins < 60 { format!("{mins}m") } else { format!("{}h{:02}m", mins / 60, mins % 60) }
}

/// The layer in progress and how many of its blocks still need work: the top layer with
/// something to dig (digging goes top down), else the bottom layer with something to place.
pub fn current_layer(dig: &HashMap<i32, usize>, place: &HashMap<i32, usize>) -> Option<(i32, usize)> {
    if let Some((&y, &n)) = dig.iter().max_by_key(|(y, _)| **y) {
        return Some((y, n));
    }
    place.iter().min_by_key(|(y, _)| **y).map(|(&y, &n)| (y, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_over_the_window() {
        let start = Instant::now();
        let mut r = Rate::default();
        assert_eq!(r.per_minute(start), None);
        r.record(start, 1);
        assert_eq!(r.per_minute(start), None, "one block says nothing about speed");
        // 60 blocks over the first minute.
        for s in 1..=60 {
            r.record(start + Duration::from_secs(s), 1);
        }
        let at = start + Duration::from_secs(60);
        let rate = r.per_minute(at).unwrap();
        assert!((rate - 61.).abs() < 0.01, "{rate}");
        // A short burst is measured over at least 15 seconds.
        let mut burst = Rate::default();
        burst.record(start, 10);
        assert_eq!(burst.per_minute(start), Some(40.));
        // Old work drops out of the window: idle for ten minutes, no speed.
        assert_eq!(r.per_minute(at + Duration::from_secs(600)), None);
        r.record(at + Duration::from_secs(600), 5);
        assert_eq!(r.events.len(), 1, "recording prunes what's out of the window");
    }

    #[test]
    fn estimates() {
        assert_eq!(time_left(0, 0.), Some(Duration::ZERO));
        assert_eq!(time_left(10, 0.), None);
        assert_eq!(time_left(120, 60.), Some(Duration::from_secs(120)));
        assert_eq!(time_left(usize::MAX, f64::MIN_POSITIVE), None, "absurd estimates are dropped, not a panic");
        assert_eq!(combined(None, None), None);
        assert_eq!(combined(Some(30.), None), Some(30.));
        assert_eq!(combined(Some(30.), Some(12.)), Some(42.));
        assert_eq!(short_duration(Duration::from_secs(20)), "<1m");
        assert_eq!(short_duration(Duration::from_secs(90)), "2m");
        assert_eq!(short_duration(Duration::from_secs(3600)), "1h00m");
        assert_eq!(short_duration(Duration::from_secs(4321)), "1h13m");
    }

    #[test]
    fn layer_in_progress() {
        let dig = HashMap::from([(70, 3), (72, 1)]);
        let place = HashMap::from([(64, 20), (65, 4)]);
        assert_eq!(current_layer(&dig, &place), Some((72, 1)), "digging goes top down");
        assert_eq!(current_layer(&HashMap::new(), &place), Some((64, 20)), "placing bottom up");
        assert_eq!(current_layer(&HashMap::new(), &HashMap::new()), None);
    }
}
