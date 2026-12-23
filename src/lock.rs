//! Works out from the lock command whether the screen is still locked.

use std::future::pending;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::commands::{self, Job};

/// A command that runs longer than this was the locker itself.
const LOCKER_RAN: Duration = Duration::from_secs(2);

/// How long to wait for something else to confirm the lock.
const CONFIRM: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockEnd {
    /// The locker ran and has finished.
    Unlocked,
    /// The screen never locked, as far as Stasis can tell.
    Failed,
}

/// The running lock command. While there is one, the screen counts as locked.
#[derive(Default)]
pub struct LockCommand {
    task: Option<JoinHandle<LockEnd>>,
}

impl LockCommand {
    pub fn start(&mut self, job: Job) {
        self.task = Some(tokio::spawn(watch(job)));
    }

    /// Waits until the screen no longer counts as locked. Never returns
    /// without a lock command. Safe to cancel.
    pub async fn ended(&mut self) -> LockEnd {
        let Some(task) = &mut self.task else {
            return pending().await;
        };
        let end = task.await;
        self.task = None;
        // Only a panic gets here, and then nothing is known about the lock.
        end.unwrap_or(LockEnd::Failed)
    }
}

async fn watch(job: Job) -> LockEnd {
    let started = Instant::now();
    let succeeded = commands::run(job).await;
    if let Some(end) = judge(started.elapsed(), succeeded) {
        return end;
    }
    // Nothing can confirm a lock yet, but the wait keeps input on a lock
    // screen that did appear from counting as coming back straight away.
    sleep(CONFIRM).await;
    eprintln!(
        "lock: the command finished at once and nothing confirmed the lock, so the screen \
         counts as unlocked. Use a command that runs until you unlock, such as \"hyprlock\", \
         without \"&\" or a daemon option"
    );
    LockEnd::Failed
}

/// What the end of the lock command means. `None` means it may have asked
/// something else to lock.
fn judge(ran_for: Duration, succeeded: bool) -> Option<LockEnd> {
    if ran_for > LOCKER_RAN {
        Some(LockEnd::Unlocked)
    } else if !succeeded {
        Some(LockEnd::Failed)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_ran_for_a_while_was_the_locker() {
        let long = Duration::from_secs(3);
        assert_eq!(judge(long, true), Some(LockEnd::Unlocked));
        // A locker that crashes also leaves the screen unlocked.
        assert_eq!(judge(long, false), Some(LockEnd::Unlocked));
    }

    #[test]
    fn a_quick_end_is_a_failure_or_undecided() {
        let quick = Duration::from_millis(100);
        assert_eq!(judge(quick, false), Some(LockEnd::Failed));
        assert_eq!(judge(quick, true), None);
    }

    #[tokio::test]
    async fn a_failing_command_ends_the_lock() {
        let mut lock = LockCommand::default();
        lock.start(Job {
            label: "lock".into(),
            command: "exit 3".into(),
        });
        assert_eq!(lock.ended().await, LockEnd::Failed);
        assert!(lock.task.is_none());
    }
}
