//! Keeps track of a coming sleep, which logind holds back for a few seconds.

use std::time::{Duration, Instant};

use super::Rules;

/// How long the `lock` step waits for the `before` command.
const BEFORE: Duration = Duration::from_secs(2);

/// When to let the computer sleep whatever happens. logind stops waiting after
/// 5 seconds by default.
const LIMIT: Duration = Duration::from_secs(4);

#[derive(Debug, Default)]
pub enum Sleep {
    #[default]
    Awake,
    Preparing(Preparing),
    /// Stasis is ready, and the computer may sleep at any moment.
    Allowed,
}

#[derive(Debug, Clone, Copy)]
pub struct Preparing {
    pub id: u32,
    began: Instant,
    pub before_runs: bool,
    /// Whether locking had its turn. An unlock gives it another one.
    pub lock_done: bool,
    /// Whether the `lock` step ran for this sleep. If not, an earlier one can
    /// still turn out to have failed.
    pub lock_ran: bool,
}

impl Preparing {
    pub fn new(id: u32, rules: Rules, now: Instant) -> Self {
        Self {
            id,
            began: now,
            before_runs: rules.before,
            lock_done: !rules.lock_first,
            lock_ran: false,
        }
    }

    pub fn lock_is_due(&self, now: Instant) -> bool {
        !self.lock_done && (!self.before_runs || self.began + BEFORE <= now)
    }

    pub fn out_of_time(&self, now: Instant) -> bool {
        self.end() <= now
    }

    /// When to look again, given when the screen should be covered.
    pub fn next_look(&self, covered_at: Option<Instant>) -> Instant {
        if !self.lock_done {
            self.began + BEFORE
        } else if self.before_runs {
            self.end()
        } else {
            covered_at.map_or(self.end(), |at| at.min(self.end()))
        }
    }

    fn end(&self) -> Instant {
        self.began + LIMIT
    }
}
