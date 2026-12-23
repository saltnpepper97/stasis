//! Decides whether the screen is locked.

use std::time::{Duration, Instant};

/// A command that runs longer than this was the locker itself.
const LOCKER_RAN: Duration = Duration::from_secs(2);

/// How long to wait for something else to confirm the lock.
const CONFIRM: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub struct Lock {
    state: State,
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Unlocked,
    /// The lock command is running.
    Command { since: Instant },
    /// The command succeeded at once, so it may have asked something else to
    /// lock.
    Unconfirmed { until: Instant },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The user unlocked the screen.
    Unlocked,
    /// The screen never locked, as far as Stasis can tell.
    Failed,
}

impl Lock {
    pub fn is_locked(&self) -> bool {
        !matches!(self.state, State::Unlocked)
    }

    pub fn command_started(&mut self, now: Instant) {
        self.state = State::Command { since: now };
    }

    /// `None` means the screen still counts as locked, or already didn't.
    pub fn command_exited(&mut self, succeeded: bool, now: Instant) -> Option<End> {
        let State::Command { since } = self.state else {
            return None;
        };
        if now.saturating_duration_since(since) > LOCKER_RAN {
            // A locker that crashed leaves the screen unlocked too.
            self.state = State::Unlocked;
            Some(End::Unlocked)
        } else if succeeded {
            self.state = State::Unconfirmed {
                until: now + CONFIRM,
            };
            None
        } else {
            self.state = State::Unlocked;
            Some(End::Failed)
        }
    }

    /// When to stop waiting for something to confirm the lock.
    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Unconfirmed { until } => Some(until),
            _ => None,
        }
    }

    /// Gives up on an unconfirmed lock once its time is over.
    pub fn give_up(&mut self, now: Instant) -> bool {
        let over = self.deadline().is_some_and(|until| until <= now);
        if over {
            self.state = State::Unlocked;
        }
        over
    }
}
