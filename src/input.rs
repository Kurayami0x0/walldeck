//! Keyboard-editing helpers that don't need a compositor: word deletion for
//! the search box and the key-repeat schedule.

use std::time::{Duration, Instant};

fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '_' | '.')
}

/// Ctrl+Backspace: removes trailing separators, then the word before them.
/// "forest-lake_2" -> "forest-lake_" -> ... one word at a time, the way
/// filenames are actually structured.
pub fn delete_word(s: &mut String) {
    while s.chars().next_back().is_some_and(is_separator) {
        s.pop();
    }
    while s.chars().next_back().is_some_and(|c| !is_separator(c)) {
        s.pop();
    }
}

/// How many repeats are owed at `now`, given when the next one was due and
/// the interval between them, and when the following one is due. Frames can
/// arrive slower than the repeat rate (or a stall can skip several), so this
/// catches up instead of dropping repeats -- but only up to `max` per call,
/// so a long stall can't dump a burst of hundreds of deletes at once; past
/// that the schedule just restarts from `now`.
pub fn repeats_due(now: Instant, next: Instant, interval: Duration, max: u32) -> (u32, Instant) {
    if now < next {
        return (0, next);
    }
    let interval = interval.max(Duration::from_millis(1));
    let owed = (now.duration_since(next).as_nanos() / interval.as_nanos()) as u32 + 1;
    if owed > max {
        (max, now + interval)
    } else {
        (owed, next + interval * owed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn del(s: &str) -> String {
        let mut s = s.to_string();
        delete_word(&mut s);
        s
    }

    #[test]
    fn word_deletion_works_one_filename_word_at_a_time() {
        assert_eq!(del("forest lake"), "forest ");
        assert_eq!(del("forest "), "");
        assert_eq!(del("forest-lake_2"), "forest-lake_");
        assert_eq!(del("forest-lake_"), "forest-");
        assert_eq!(del("a.b"), "a.");
        assert_eq!(del("   "), "");
        assert_eq!(del(""), "");
        assert_eq!(del("word"), "");
        assert_eq!(del("日本語 壁紙"), "日本語 ");
    }

    #[test]
    fn nothing_is_due_before_the_deadline() {
        let t0 = Instant::now();
        let next = t0 + Duration::from_millis(400);
        assert_eq!(repeats_due(t0, next, Duration::from_millis(40), 8), (0, next));
        assert_eq!(repeats_due(t0 + Duration::from_millis(399), next, Duration::from_millis(40), 8).0, 0);
    }

    #[test]
    fn exactly_on_time_fires_once_and_reschedules() {
        let t0 = Instant::now();
        let iv = Duration::from_millis(40);
        let (n, next) = repeats_due(t0, t0, iv, 8);
        assert_eq!((n, next), (1, t0 + iv));
    }

    #[test]
    fn slow_frames_catch_up_instead_of_dropping_repeats() {
        let t0 = Instant::now();
        let iv = Duration::from_millis(40);
        // A 100ms frame after the deadline owes 3 repeats (at 0, 40, 80).
        let (n, next) = repeats_due(t0 + Duration::from_millis(100), t0, iv, 8);
        assert_eq!(n, 3);
        assert_eq!(next, t0 + Duration::from_millis(120));
    }

    #[test]
    fn a_long_stall_is_capped_not_dumped() {
        let t0 = Instant::now();
        let iv = Duration::from_millis(40);
        let now = t0 + Duration::from_secs(10);
        let (n, next) = repeats_due(now, t0, iv, 8);
        assert_eq!(n, 8);
        assert_eq!(next, now + iv, "schedule restarts from now");
    }

    #[test]
    fn repeat_rate_is_what_was_asked_for_over_time() {
        // 25/s for one second of 60fps frames: 25 repeats, +-1.
        let t0 = Instant::now();
        let iv = Duration::from_millis(40);
        let mut next = t0;
        let mut total = 0;
        for f in 0..60u64 {
            let now = t0 + Duration::from_micros(f * 16_667);
            let (n, nn) = repeats_due(now, next, iv, 8);
            total += n;
            next = nn;
        }
        assert!((24..=26).contains(&total), "{total}");
    }
}
