//! Decides whether the screen is locked.

use std::time::{Duration, Instant};

/// A command that runs longer than this was the locker itself.
const LOCKER_RAN: Duration = Duration::from_secs(2);

/// How long a locker needs to cover the screen after it starts, when
/// nothing else tells us.
const COVER: Duration = Duration::from_secs(1);

/// How long to wait for something else to confirm the lock.
const CONFIRM: Duration = Duration::from_secs(5);

/// What each source says. Whether the screen is locked is worked out from
/// these, and the strongest source wins.
#[derive(Debug, Default)]
pub struct Lock {
    /// logind says the screen is locked. Then only logind can say otherwise.
    hint: bool,
    compositor: bool,
    command: Command,
}

#[derive(Debug, Default)]
enum Command {
    #[default]
    None,
    Running {
        since: Instant,
    },
    /// It succeeded at once, so it may have asked something else to lock.
    Unconfirmed {
        until: Instant,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Something other than Stasis locked the screen.
    Locked,
    /// The user unlocked the screen.
    Unlocked,
    /// The screen never locked, as far as Stasis can tell.
    Failed,
}

/// The methods return `None` when the screen is still locked or still unlocked.
impl Lock {
    pub fn is_locked(&self) -> bool {
        self.hint || self.compositor || !matches!(self.command, Command::None)
    }

    pub fn command_started(&mut self, now: Instant) {
        self.command = Command::Running { since: now };
    }

    pub fn command_exited(&mut self, succeeded: bool, now: Instant) -> Option<Change> {
        let Command::Running { since } = self.command else {
            return None;
        };
        self.command = Command::None;
        if self.hint || self.compositor {
            return None;
        }
        if now.saturating_duration_since(since) > LOCKER_RAN {
            // A locker that crashed leaves the screen unlocked too.
            Some(Change::Unlocked)
        } else if succeeded {
            self.command = Command::Unconfirmed {
                until: now + CONFIRM,
            };
            None
        } else {
            Some(Change::Failed)
        }
    }

    pub fn hinted(&mut self, locked: bool) -> Option<Change> {
        let was_locked = self.is_locked();
        let had_hint = std::mem::replace(&mut self.hint, locked);
        if locked {
            self.confirm(was_locked)
        } else if had_hint {
            // Both weaker sources can be slow to notice the unlock.
            self.compositor = false;
            self.command = Command::None;
            Some(Change::Unlocked)
        } else {
            None
        }
    }

    pub fn reported(&mut self, locked: bool) -> Option<Change> {
        let was_locked = self.is_locked();
        let had_lock = std::mem::replace(&mut self.compositor, locked);
        if locked {
            self.confirm(was_locked)
        } else if had_lock && !self.hint {
            self.command = Command::None;
            Some(Change::Unlocked)
        } else {
            None
        }
    }

    fn confirm(&mut self, was_locked: bool) -> Option<Change> {
        if let Command::Unconfirmed { .. } = self.command {
            self.command = Command::None;
        }
        (!was_locked).then_some(Change::Locked)
    }

    pub fn hint_lost(&mut self) -> Option<Change> {
        let had_hint = std::mem::take(&mut self.hint);
        (had_hint && !self.is_locked()).then_some(Change::Unlocked)
    }

    pub fn notifier_lost(&mut self) -> Option<Change> {
        let had_lock = std::mem::take(&mut self.compositor);
        (had_lock && !self.is_locked()).then_some(Change::Unlocked)
    }

    /// Whether the screen no longer shows what was on it.
    pub fn is_covered(&self, now: Instant) -> bool {
        self.hint || self.compositor || self.covered_at().is_some_and(|at| at <= now)
    }

    /// When a running locker should have covered the screen.
    pub fn covered_at(&self) -> Option<Instant> {
        match self.command {
            Command::Running { since } => Some(since + COVER),
            _ => None,
        }
    }

    /// When to stop waiting for something to confirm the lock.
    pub fn deadline(&self) -> Option<Instant> {
        match self.command {
            Command::Unconfirmed { until } => Some(until),
            _ => None,
        }
    }

    /// Gives up on an unconfirmed lock once its time is over.
    pub fn give_up(&mut self, now: Instant) -> Option<Change> {
        self.deadline().filter(|until| *until <= now)?;
        self.command = Command::None;
        Some(Change::Failed)
    }
}
