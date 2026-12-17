//! Keeps one repeating plugin error from filling the log (issue 4292).

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The same error is logged again after this long.
const INTERVAL: Duration = Duration::from_secs(60);
/// Different errors remembered at once. When it is full the old ones are forgotten.
const MAX_KEYS: usize = 512;

struct Entry {
    logged: Instant,
    suppressed: u64,
}

#[derive(Default)]
struct LogThrottle {
    entries: Mutex<Option<HashMap<String, Entry>>>,
}

impl LogThrottle {
    const fn new() -> Self {
        Self {
            entries: Mutex::new(None),
        }
    }

    fn admit(&self, key: &str, now: Instant) -> Option<u64> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entries = entries.get_or_insert_default();
        if let Some(entry) = entries.get_mut(key) {
            if now.saturating_duration_since(entry.logged) < INTERVAL {
                entry.suppressed += 1;
                return None;
            }
            entry.logged = now;
            return Some(std::mem::take(&mut entry.suppressed));
        }
        if entries.len() >= MAX_KEYS {
            entries.retain(|_, entry| now.saturating_duration_since(entry.logged) < INTERVAL);
            if entries.len() >= MAX_KEYS {
                entries.clear();
            }
        }
        entries.insert(
            key.to_owned(),
            Entry {
                logged: now,
                suppressed: 0,
            },
        );
        Some(0)
    }
}

static THROTTLE: LogThrottle = LogThrottle::new();

/// Whether the error `key` may be logged now: the first time, then once a minute.
///
/// The value is how many of them were left out since the last one that was logged.
#[must_use]
pub fn admit_log(key: &str) -> Option<u64> {
    THROTTLE.admit(key, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::{INTERVAL, Instant, LogThrottle, MAX_KEYS};

    #[test]
    fn a_repeating_error_is_logged_once_per_interval_with_a_count() {
        let throttle = LogThrottle::new();
        let start = Instant::now();
        assert_eq!(throttle.admit("a", start), Some(0));
        for _ in 0..170_000 {
            assert_eq!(throttle.admit("a", start), None);
        }
        assert_eq!(throttle.admit("b", start), Some(0));
        assert_eq!(throttle.admit("a", start + INTERVAL), Some(170_000));
        assert_eq!(throttle.admit("a", start + INTERVAL), None);
    }

    #[test]
    fn the_number_of_remembered_errors_is_bounded() {
        let throttle = LogThrottle::new();
        let start = Instant::now();
        for key in 0..MAX_KEYS * 3 {
            assert_eq!(throttle.admit(&key.to_string(), start), Some(0));
        }
        let entries = throttle.entries.lock().expect("entries");
        assert!(entries.as_ref().expect("map").len() <= MAX_KEYS);
    }
}
