//! Runs the user's commands without ever making Stasis wait for them.

use std::time::Duration;

use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// How long commands wait for those of the event before them.
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// What to call it in the log.
    pub label: String,
    pub command: String,
    /// Starts at once, and nothing waits for it. For lockers, which run until
    /// you unlock.
    pub alone: bool,
}

#[derive(Default)]
pub struct Runner {
    previous: Option<JoinHandle<()>>,
}

impl Runner {
    /// Starts the commands of one event. They run in order, after those of the
    /// previous event have finished or run out of time.
    pub fn start(&mut self, jobs: Vec<Job>) {
        let (alone, queued): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|job| job.alone);
        for job in alone {
            tokio::spawn(run(job));
        }
        if queued.is_empty() {
            return;
        }
        let previous = self.previous.take();
        self.previous = Some(tokio::spawn(async move {
            if let Some(previous) = previous {
                // Running out of time is fine: the old command carries on.
                let _ = timeout(PATIENCE, previous).await;
            }
            for job in queued {
                run(job).await;
            }
        }));
    }
}

async fn run(job: Job) {
    eprintln!("{}: running", job.label);
    let status = Command::new("sh")
        .arg("-c")
        .arg(&job.command)
        // Its own group, so Ctrl+C on Stasis doesn't also stop a locker.
        .process_group(0)
        .status()
        .await;
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("{}: the command failed ({status})", job.label),
        Err(error) => eprintln!("{}: couldn't start the command: {error}", job.label),
    }
}
