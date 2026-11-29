//! A call budget: stay well inside a vendor's published limits so we are never blocked.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::Path;

/// A vendor's published request limits.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub per_second: u32,
    pub burst: u32,
    pub per_minute: u32,
    pub per_day: u32,
    pub failures_in_a_row: u32,
    pub failure_pause_secs: u64,
}

/// Home Connect's published limits.
pub const HOME_CONNECT: Limits = Limits {
    per_second: 10,
    burst: 20,
    per_minute: 50,
    per_day: 1000,
    failures_in_a_row: 10,
    failure_pause_secs: 600,
};

const DAY: u64 = 86_400;

/// Not allowed yet: try again at `until` (seconds since 1970). `why` is short and plain.
#[derive(Debug, PartialEq)]
pub struct Wait {
    pub until: u64,
    pub why: &'static str,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Budget {
    day: u64,
    day_count: u32,
    minute: VecDeque<u64>,
    bucket: u32,
    bucket_at: u64,
    failures: u32,
    failed_at: u64,
    blocked_until: u64,
    blocked_by_failures: bool,
}

impl Budget {
    /// Counts the request and returns Ok when allowed, else says when to try again.
    pub fn check(&mut self, limits: &Limits, now: u64) -> Result<(), Wait> {
        // A wrong clock must never mean waiting more than a day.
        let cap = now.saturating_add(DAY);
        let wait = |until: u64, why| Wait {
            until: until.min(cap),
            why,
        };
        let margin = |n: u32| ((u64::from(n) * 9 / 10) as u32).max(1); // 90 %, rounded down

        self.blocked_until = self.blocked_until.min(cap);
        self.failed_at = self.failed_at.min(now);
        // One failure short of the vendor's own limit: pause, and start the streak again.
        if self.failures >= limits.failures_in_a_row.saturating_sub(1).max(1) {
            self.failures = 0;
            self.block(
                self.failed_at.saturating_add(limits.failure_pause_secs),
                true,
            );
            self.blocked_until = self.blocked_until.min(cap);
        }
        if self.blocked_until > now {
            let why = if self.blocked_by_failures {
                "several requests failed in a row"
            } else {
                "the server asked us to wait"
            };
            return Err(wait(self.blocked_until, why));
        }
        let today = now / DAY;
        if today < self.day {
            self.day = today; // the clock went back: keep the count, the next day resets it
        } else if today > self.day {
            self.day = today;
            self.day_count = 0;
        }
        if self.day_count >= margin(limits.per_day) {
            return Err(wait(
                today.saturating_add(1).saturating_mul(DAY),
                "the daily limit is nearly used up",
            ));
        }
        while self
            .minute
            .front()
            .is_some_and(|t| t.saturating_add(60) <= now)
        {
            self.minute.pop_front();
        }
        if self.minute.len() >= margin(limits.per_minute) as usize {
            let first = self.minute.front().copied().unwrap_or(now);
            return Err(wait(
                first.saturating_add(60),
                "too many requests this minute",
            ));
        }
        // Leaky bucket: holds `burst`, drains `per_second` each second.
        let drained = now.saturating_sub(self.bucket_at) * u64::from(limits.per_second);
        let level = u64::from(self.bucket).saturating_sub(drained);
        if level + 1 > u64::from(limits.burst) {
            let over = level + 1 - u64::from(limits.burst);
            let secs = over.div_ceil(u64::from(limits.per_second.max(1)));
            return Err(wait(now.saturating_add(secs), "too many requests at once"));
        }
        self.bucket = (level + 1) as u32;
        self.bucket_at = self.bucket_at.max(now);
        self.day_count += 1;
        self.minute.push_back(now);
        Ok(())
    }

    /// Tells the budget how a request went. A success ends the failure streak.
    pub fn record(&mut self, ok: bool, retry_after_secs: Option<u64>, now: u64) {
        if let Some(secs) = retry_after_secs {
            self.block(now.saturating_add(secs), false);
        }
        if ok {
            self.failures = 0;
        } else {
            self.failures += 1;
            self.failed_at = now;
        }
    }

    fn block(&mut self, until: u64, by_failures: bool) {
        if until > self.blocked_until {
            self.blocked_until = until;
            self.blocked_by_failures = by_failures;
        }
    }

    /// A missing or damaged file gives a fresh budget.
    pub fn load(path: &Path) -> Budget {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Writes `path.tmp`, then renames it over `path`.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let json = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000 - 1_800_000_000 % DAY + 1000; // early in a UTC day

    fn passes(b: &mut Budget, n: u32, now: u64) -> u32 {
        (0..n)
            .filter(|_| b.check(&HOME_CONNECT, now).is_ok())
            .count() as u32
    }

    #[test]
    fn day_limit_stops_short_of_the_vendor_block() {
        let mut b = Budget::default();
        for i in 0..900u64 {
            assert!(b.check(&HOME_CONNECT, T + i * 5).is_ok(), "check {i}");
        }
        let now = T + 900 * 5;
        let w = b.check(&HOME_CONNECT, now).unwrap_err();
        assert_eq!(w.until, (T / DAY + 1) * DAY);
        assert_eq!(w.why, "the daily limit is nearly used up");
    }

    #[test]
    fn minute_limit_waits_out_the_minute() {
        let mut b = Budget::default();
        for i in 0..45 {
            assert!(b.check(&HOME_CONNECT, T + i / 5).is_ok());
        }
        let w = b.check(&HOME_CONNECT, T + 9).unwrap_err();
        assert_eq!(w.until, T + 60);
        assert!(b.check(&HOME_CONNECT, T + 60).is_ok());
    }

    #[test]
    fn burst_then_steady_rate() {
        let mut b = Budget::default();
        assert_eq!(passes(&mut b, 20, T), 20);
        let w = b.check(&HOME_CONNECT, T).unwrap_err();
        assert_eq!(
            w,
            Wait {
                until: T + 1,
                why: "too many requests at once"
            }
        );
        assert_eq!(passes(&mut b, 30, T + 1), 10);
    }

    #[test]
    fn retry_after_is_honoured() {
        let mut b = Budget::default();
        b.record(false, Some(120), T);
        let w = b.check(&HOME_CONNECT, T + 10).unwrap_err();
        assert_eq!(
            w,
            Wait {
                until: T + 120,
                why: "the server asked us to wait"
            }
        );
        b.record(true, None, T + 10); // a success does not lift the block
        assert!(b.check(&HOME_CONNECT, T + 119).is_err());
        assert!(b.check(&HOME_CONNECT, T + 120).is_ok());
    }

    #[test]
    fn nine_failures_pause_ten_minutes_and_a_success_resets() {
        let mut b = Budget::default();
        for _ in 0..8 {
            b.record(false, None, T);
        }
        assert!(b.check(&HOME_CONNECT, T).is_ok());
        b.record(true, None, T); // streak reset
        for _ in 0..8 {
            b.record(false, None, T);
        }
        assert!(b.check(&HOME_CONNECT, T).is_ok());
        b.record(false, None, T); // the 9th in a row
        let w = b.check(&HOME_CONNECT, T + 1).unwrap_err();
        assert_eq!(
            w,
            Wait {
                until: T + 600,
                why: "several requests failed in a row"
            }
        );
        assert!(b.check(&HOME_CONNECT, T + 600).is_ok());
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "freemiele-budget-{name}-{}-{n}",
            std::process::id()
        ))
    }

    #[test]
    fn damaged_file_gives_a_fresh_budget() {
        let p = temp_path("bad");
        std::fs::write(&p, "{not json").unwrap();
        let mut b = Budget::load(&p);
        assert_eq!(passes(&mut b, 20, T), 20);
        assert!(
            Budget::load(&temp_path("missing"))
                .check(&HOME_CONNECT, T)
                .is_ok()
        );
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn save_then_load_keeps_the_counts() {
        let p = temp_path("save");
        let mut b = Budget::default();
        for i in 0..899u64 {
            b.check(&HOME_CONNECT, T + i * 5).unwrap();
        }
        b.save(&p).unwrap();
        assert!(!p.with_extension("tmp").exists());
        let mut again = Budget::load(&p);
        let now = T + 899 * 5;
        assert!(again.check(&HOME_CONNECT, now).is_ok()); // the 900th
        assert!(again.check(&HOME_CONNECT, now).is_err()); // the 901st
        std::fs::remove_file(&p).unwrap();

        let mut m = Budget::default();
        assert_eq!(passes(&mut m, 45, T), 20); // burst stops it at 20
        m.save(&p).unwrap();
        let mut m = Budget::load(&p);
        assert_eq!(passes(&mut m, 45, T + 1), 10); // bucket level survived too
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn clock_jumping_back_gives_a_safe_wait() {
        let mut b = Budget::default();
        for i in 0..45 {
            b.check(&HOME_CONNECT, T + 3600 + i / 10).unwrap();
        }
        match b.check(&HOME_CONNECT, T) {
            Ok(()) => {}
            Err(w) => assert!(w.until <= T + 86_400),
        }
    }

    #[test]
    fn budget_never_stays_blocked_past_a_day() {
        let mut b = Budget::default();
        b.record(false, Some(1_000_000_000), T);
        assert!(b.check(&HOME_CONNECT, T + 1).is_err());
        assert!(b.check(&HOME_CONNECT, T + 86_401).is_ok());
    }

    #[test]
    fn day_count_after_clock_back_frees_within_a_day() {
        let mut b = Budget::default();
        for i in 0..900u64 {
            b.check(&HOME_CONNECT, T + 3 * DAY + i * 5).unwrap();
        }
        let w = b.check(&HOME_CONNECT, T).unwrap_err();
        assert!(w.until <= T + DAY);
        assert!(b.check(&HOME_CONNECT, (T / DAY + 1) * DAY).is_ok());
    }

    #[test]
    fn failure_pause_never_reaches_past_a_day() {
        let long = Limits {
            failure_pause_secs: 10 * DAY,
            ..HOME_CONNECT
        };
        let mut b = Budget::default();
        for _ in 0..9 {
            b.record(false, None, T);
        }
        assert_eq!(b.check(&long, T).unwrap_err().until, T + DAY);
        assert!(b.blocked_until <= T + DAY);
    }
}
