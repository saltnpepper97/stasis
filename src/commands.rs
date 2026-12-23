//! Runs the user's commands without ever making Stasis wait for them.

use std::time::Duration;

use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// How long a command may hold up the next one, counted from its own start.
/// Long enough for a slow fade to finish before the command that undoes it.
const LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// What to call it in the log.
    pub label: String,
    pub command: String,
    /// Starts at once, and nothing waits for it. For lockers, which run until
    /// you unlock.
    pub alone: bool,
}

pub struct Runner {
    limit: Duration,
    /// Ends when every command given so far has had its turn.
    queue: Option<JoinHandle<()>>,
}

impl Default for Runner {
    fn default() -> Self {
        Self {
            limit: LIMIT,
            queue: None,
        }
    }
}

impl Runner {
    /// Queues commands behind all earlier ones. They start in order, each once
    /// the one before it has finished or used up its time. A command that runs
    /// out of time carries on, but nothing waits for it any more.
    pub fn start(&mut self, jobs: Vec<Job>) {
        let (alone, queued): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|job| job.alone);
        for job in alone {
            tokio::spawn(run(job));
        }
        if queued.is_empty() {
            return;
        }
        let limit = self.limit;
        let earlier = self.queue.take();
        self.queue = Some(tokio::spawn(async move {
            if let Some(earlier) = earlier {
                // Only a panic makes this fail, and later commands still matter.
                let _ = earlier.await;
            }
            for job in queued {
                let _ = timeout(limit, tokio::spawn(run(job))).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::time::sleep;

    fn jobs(commands: &[&str]) -> Vec<Job> {
        let job = |command: &&str| Job {
            label: "test".into(),
            command: command.to_string(),
            alone: false,
        };
        commands.iter().map(job).collect()
    }

    /// An empty file for commands to write to.
    fn log(name: &str) -> String {
        let path = std::env::temp_dir().join(format!("stasis-{}-{name}", std::process::id()));
        std::fs::write(&path, "").unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// Waits until the log has this many lines, then removes it.
    async fn lines(path: &str, count: usize) -> Vec<String> {
        let started = Instant::now();
        loop {
            let text = std::fs::read_to_string(path).unwrap();
            if text.lines().count() >= count {
                std::fs::remove_file(path).unwrap();
                return text.lines().map(Into::into).collect();
            }
            assert!(started.elapsed() < Duration::from_secs(3), "got {text:?}");
            sleep(Duration::from_millis(20)).await;
        }
    }

    fn runner(limit: Duration) -> Runner {
        Runner { limit, queue: None }
    }

    #[tokio::test]
    async fn coming_back_never_overtakes_commands_still_waiting() {
        let log = log("order");
        let mut runner = runner(LIMIT);
        runner.start(jobs(&["sleep 0.3", &format!("echo off >> {log}")]));
        sleep(Duration::from_millis(100)).await;
        runner.start(jobs(&[&format!("echo on >> {log}")]));

        assert_eq!(lines(&log, 2).await, ["off", "on"]);
    }

    #[tokio::test]
    async fn a_stuck_command_holds_up_the_next_one_only_for_a_while() {
        let log = log("stuck");
        let mut runner = runner(Duration::from_millis(200));
        runner.start(jobs(&["sleep 5", &format!("echo undim >> {log}")]));

        assert_eq!(lines(&log, 1).await, ["undim"]);
    }

    #[tokio::test]
    async fn a_command_that_used_up_its_time_does_not_delay_later_events() {
        let log = log("later");
        let mut runner = runner(Duration::from_millis(200));
        runner.start(jobs(&["sleep 5"]));
        sleep(Duration::from_millis(400)).await;
        let started = Instant::now();
        runner.start(jobs(&[&format!("echo on >> {log}")]));

        lines(&log, 1).await;
        assert!(started.elapsed() < Duration::from_millis(150));
    }

    #[tokio::test]
    async fn a_command_that_runs_alone_does_not_wait() {
        let log = log("alone");
        let mut runner = runner(LIMIT);
        let mut all = jobs(&["sleep 5", &format!("echo locked >> {log}")]);
        all[1].alone = true;
        runner.start(all);

        assert_eq!(lines(&log, 1).await, ["locked"]);
    }
}
