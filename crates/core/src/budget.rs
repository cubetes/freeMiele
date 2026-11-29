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

/// Home Connect's published request limits. These are the limits on requests only. Home Connect
/// also limits token refreshes (100 a day) and programme starts and stops (5 a minute each);
/// Carbon budgets those separately. Before two processes (the command line and the app) share
/// one budget file, loading, checking and saving it must become one locked step.
pub const HOME_CONNECT: Limits = Limits {
    per_second: 10,
    burst: 20,
    per_minute: 50,
    per_day: 1000,
    failures_in_a_row: 10,
    failure_pause_secs: 600,
};

/// Home Connect publishes its limit "per day" and does not say it is a rolling 24 hours.
/// We count the fixed UTC day, the plain reading of that. If their day were rolling,
/// a full day before midnight and a full day after could meet; we accept that reading.
const DAY: u64 = 86_400;

/// 90 % of a limit, rounded down, and never 0.
fn margin(n: u32) -> u32 {
    ((u64::from(n) * 9 / 10) as u32).max(1)
}

/// Not allowed yet: try again at `until` (seconds since 1970). `why` is short and plain.
#[derive(Debug, PartialEq)]
pub struct Wait {
    pub until: u64,
    pub why: &'static str,
}

#[derive(Clone, Serialize, Deserialize, Default)]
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
    /// Pulls every stored time back into range, so a clock that jumped back
    /// (or a damaged file) can never keep us waiting for long.
    ///
    /// A clock that went back is settled the careful way for that moment: counts are
    /// kept and moved to now. When the clock comes forward again, those moved times
    /// can age out early and let a burst through. Only a broken clock does that, so
    /// we accept it.
    fn settle(&mut self, now: u64) {
        self.bucket_at = self.bucket_at.min(now);
        for t in self.minute.iter_mut() {
            *t = (*t).min(now); // keeps the count, which is the careful choice
        }
        self.minute.make_contiguous().sort_unstable(); // oldest first, even from a hand-edited file
        self.failed_at = self.failed_at.min(now);
        self.blocked_until = self.blocked_until.min(now.saturating_add(DAY));
        let today = now / DAY;
        if today > self.day {
            self.day_count = 0;
        }
        // Gone back in time: keep the count; the next day starts it again.
        self.day = today;
    }

    /// Settles the times, then puts every count back in range for these limits.
    /// After this, a check a day later always passes, whatever the file held.
    fn fit(&mut self, limits: &Limits, now: u64) {
        self.settle(now);
        self.bucket = self.bucket.min(limits.burst);
        self.day_count = self.day_count.min(margin(limits.per_day));
        let most = margin(limits.per_minute) as usize;
        while self.minute.len() > most
            || self
                .minute
                .front()
                .is_some_and(|t| t.saturating_add(60) <= now)
        {
            self.minute.pop_front();
        }
        // One failure short of the vendor's own limit: pause, and start the streak again.
        if self.failures >= limits.failures_in_a_row.saturating_sub(1).max(1) {
            self.failures = 0;
            let until = self.failed_at.saturating_add(limits.failure_pause_secs);
            self.block(until, true, now);
        }
    }

    /// Counts the request and returns Ok when allowed, else says when to try again.
    /// A refusal counts nothing.
    pub fn check(&mut self, limits: &Limits, now: u64) -> Result<(), Wait> {
        self.fit(limits, now);
        let wait = |until: u64, why| Wait {
            until: until.min(now.saturating_add(DAY)),
            why,
        };
        if self.blocked_until > now {
            let why = if self.blocked_by_failures {
                "several requests failed in a row"
            } else {
                "the server asked us to wait"
            };
            return Err(wait(self.blocked_until, why));
        }
        if self.day_count >= margin(limits.per_day) {
            let next_day = (now / DAY).saturating_add(1).saturating_mul(DAY);
            return Err(wait(next_day, "the daily limit is nearly used up"));
        }
        if self.minute.len() >= margin(limits.per_minute) as usize {
            let first = self.minute.front().copied().unwrap_or(now);
            return Err(wait(
                first.saturating_add(60),
                "too many requests this minute",
            ));
        }
        // Leaky bucket: holds `burst`, drains `per_second` each second. fit() keeps
        // the level at most `burst` and `bucket_at` at most now.
        let drained = (now - self.bucket_at).saturating_mul(u64::from(limits.per_second));
        let level = u64::from(self.bucket).saturating_sub(drained);
        if level + 1 > u64::from(limits.burst) {
            let over = level + 1 - u64::from(limits.burst);
            let secs = over.div_ceil(u64::from(limits.per_second.max(1)));
            return Err(wait(now.saturating_add(secs), "too many requests at once"));
        }
        self.bucket = (level + 1) as u32;
        self.bucket_at = now;
        self.day_count = self.day_count.saturating_add(1);
        self.minute.push_back(now);
        Ok(())
    }

    /// Tells the budget how a request went. A success ends the failure streak.
    pub fn record(&mut self, ok: bool, retry_after_secs: Option<u64>, now: u64) {
        self.settle(now);
        if let Some(secs) = retry_after_secs {
            self.block(now.saturating_add(secs), false, now);
        }
        if ok {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
            self.failed_at = now;
        }
    }

    /// Keeps the later block, but never one that ends more than a day from now.
    fn block(&mut self, until: u64, by_failures: bool, now: u64) {
        let until = until.min(now.saturating_add(DAY));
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
        let w = b.check(&HOME_CONNECT, T).unwrap_err();
        assert_eq!(w.until, T + 60);
        assert!(b.check(&HOME_CONNECT, T + 61).is_ok());
    }

    #[test]
    fn jump_back_after_burst_frees_within_seconds() {
        let mut b = Budget::default();
        assert_eq!(passes(&mut b, 20, T + 3 * DAY), 20);
        let w = b.check(&HOME_CONNECT, T).unwrap_err();
        assert!(w.until <= T + 1);
        assert!(passes(&mut b, 30, T + 2) >= 10);
    }

    #[test]
    fn jump_back_after_minute_frees_within_a_minute() {
        let mut b = Budget::default();
        for i in 0..45 {
            b.check(&HOME_CONNECT, T + 3 * DAY + i / 5).unwrap();
        }
        let w = b.check(&HOME_CONNECT, T).unwrap_err();
        assert!(w.until <= T + 60);
        assert!(b.check(&HOME_CONNECT, T + 61).is_ok());
    }

    fn json(b: &Budget) -> String {
        serde_json::to_string(b).unwrap()
    }

    /// Saved states a damaged or hand-edited file could hold, one bad field at a time,
    /// and one with every field bad.
    fn damaged(now: u64) -> Vec<String> {
        let max = u64::MAX;
        let many = vec![max; 10_000];
        let fields: Vec<(&str, serde_json::Value)> = vec![
            ("bucket", u32::MAX.into()),
            ("bucket_at", max.into()),
            ("day", max.into()),
            ("day_count", u32::MAX.into()),
            ("minute", many.clone().into()),
            ("failures", u32::MAX.into()),
            ("failed_at", max.into()),
            ("blocked_until", max.into()),
        ];
        let base = || {
            let mut v = serde_json::to_value(Budget::default()).unwrap();
            v["day"] = (now / DAY).into(); // so a huge day_count counts for today
            v
        };
        let mut all = base();
        let mut out: Vec<String> = fields
            .into_iter()
            .map(|(k, x)| {
                all[k] = x.clone();
                let mut v = base();
                v[k] = x;
                v.to_string()
            })
            .collect();
        out.push(all.to_string());
        out
    }

    #[test]
    fn damaged_state_never_blocks_past_a_day() {
        // A day reset needs no extra time: now + DAY is always a later UTC day.
        let p = temp_path("damaged");
        for (i, state) in damaged(T).iter().enumerate() {
            std::fs::write(&p, state).unwrap();
            let mut b = Budget::load(&p);
            if let Err(w) = b.check(&HOME_CONNECT, T) {
                assert!(w.until <= T + DAY, "case {i}");
            }
            assert!(b.check(&HOME_CONNECT, T + DAY).is_ok(), "case {i}");
            assert!(b.bucket <= HOME_CONNECT.burst, "case {i}");
            assert!(b.minute.len() <= 45, "case {i}");
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn never_panics_and_never_blocks_long() {
        let mut seed: u64 = 12345;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed >> 33
        };
        let mut b = Budget::default();
        let mut base = T;
        let mut errs = 0;
        for step in 0..5_000 {
            let r = next();
            let jump = next() % (30 * DAY);
            match r % 6 {
                0 => base = base.saturating_sub(jump),
                1 => base = base.saturating_add(jump),
                _ => base = base.saturating_add(next() % 20),
            }
            if step == 4_999 {
                base = base.saturating_add(1); // end on an ordinary time
            }
            let now = match (next() % 40, step) {
                (0, s) if s != 4_999 => 0,
                (1, s) if s != 4_999 => u64::MAX,
                _ => base,
            };
            if r % 97 == 0 {
                let states = damaged(now);
                let pick = &states[next() as usize % states.len()];
                b = serde_json::from_str(pick).unwrap();
            }
            if r % 3 == 0 {
                let retry = if r % 7 == 0 {
                    Some(next() % 2_000_000_000)
                } else {
                    None
                };
                b.record(r % 5 == 0, retry, now);
            } else {
                let mut want = b.clone();
                want.fit(&HOME_CONNECT, now);
                if b.check(&HOME_CONNECT, now).is_err() {
                    errs += 1;
                    assert_eq!(json(&b), json(&want), "a refusal counted, step {step}");
                }
            }
            // Whatever happened, a day later is free. Near u64::MAX the clock cannot
            // move a day forward, so those few steps are skipped.
            if let Some(later) = now.checked_add(DAY) {
                assert!(b.clone().check(&HOME_CONNECT, later).is_ok(), "step {step}");
            }
        }
        assert!(errs > 100, "the walk should hit many refusals, got {errs}");
        assert!(b.check(&HOME_CONNECT, base + DAY + 61).is_ok());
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
