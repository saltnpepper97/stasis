//! Runs the user's commands, and suspends, without ever making Stasis wait for them.

use std::future::pending;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::sources::logind;

/// How long a command may hold up the next one, counted from its own start.
/// Long enough for a slow fade to finish before the command that undoes it.
const LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// What to call it in the log.
    pub label: String,
    pub work: Work,
    /// Whether it's pointless once the user is back.
    pub only_away: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Work {
    /// A shell command.
    Command(String),
    /// Ask logind to suspend the computer.
    Suspend,
}

pub struct Runner {
    /// How long a command may hold up the next one.
    limit: Duration,
    /// Ends when every command given so far has had its turn.
    queue: Option<JoinHandle<()>>,
    /// How often the user came back.
    returns: Arc<AtomicU32>,
    pub lock: Watched,
    pub before_sleep: Watched,
}

/// A command that runs beside the queue, and whose end matters.
#[derive(Default)]
pub struct Watched {
    /// Says whether the command succeeded, once it ends.
    command: Option<JoinHandle<bool>>,
}

impl Default for Runner {
    fn default() -> Self {
        Self {
            limit: LIMIT,
            queue: None,
            returns: Arc::default(),
            lock: Watched::default(),
            before_sleep: Watched::default(),
        }
    }
}

impl Runner {
    /// Queues commands behind all earlier ones. They start in order, each once
    /// the one before it has finished or used up its time. A command that runs
    /// out of time carries on, but nothing waits for it any more.
    pub fn start(&mut self, jobs: Vec<Job>) {
        if jobs.is_empty() {
            return;
        }
        let limit = self.limit;
        let returns = self.returns.clone();
        let before = returns.load(Relaxed);
        self.queue(async move {
            for job in jobs {
                if job.only_away && returns.load(Relaxed) != before {
                    log!(Debug, "{}: called off, as you're back", job.label);
                    continue;
                }
                let _ = timeout(limit, tokio::spawn(run(job))).await;
            }
        });
    }

    /// Calls off what only makes sense while the user is away, unless it already
    /// started.
    pub fn user_is_back(&mut self) {
        self.returns.fetch_add(1, Relaxed);
    }

    /// Starts the command to run before sleep at once, as there is no time to
    /// wait for earlier ones. Later ones wait for it as usual.
    pub fn start_before_sleep(&mut self, job: Job) {
        let (running, ended) = oneshot::channel::<()>();
        self.before_sleep.command = Some(tokio::spawn(async move {
            let _running = running;
            run(job).await
        }));
        let end = Instant::now() + self.limit;
        self.queue(async move {
            // Nothing is ever sent: `ended` returns once `running` is dropped.
            let _ = timeout_at(end, ended).await;
        });
    }

    fn queue(&mut self, turn: impl Future<Output = ()> + Send + 'static) {
        let earlier = self.queue.take();
        self.queue = Some(tokio::spawn(async move {
            if let Some(earlier) = earlier {
                // Only a panic makes this fail, and later commands still matter.
                let _ = earlier.await;
            }
            turn.await;
        }));
    }
}

impl Watched {
    /// Starts the command at once. It never waits for others, nor they for it.
    /// An earlier one still running carries on, but its end is no longer told.
    pub fn start(&mut self, job: Job) {
        self.command = Some(tokio::spawn(run(job)));
    }

    /// Waits for the command to end and says whether it succeeded. Never
    /// returns without one. Safe to cancel.
    pub async fn exited(&mut self) -> bool {
        let Some(command) = &mut self.command else {
            return pending().await;
        };
        // Only a panic makes this fail, and then it did nothing.
        let succeeded = command.await.unwrap_or(false);
        self.command = None;
        succeeded
    }
}

/// Does a job to its end, logs a failure and says whether it succeeded.
async fn run(job: Job) -> bool {
    log!(Debug, "{}: running", job.label);
    let result = match &job.work {
        Work::Command(command) => shell(command).await,
        Work::Suspend => suspend().await,
    };
    if let Err(error) = &result {
        log!(Error, "{}: {error}", job.label);
    }
    result.is_ok()
}

async fn suspend() -> Result<(), String> {
    match timeout(LIMIT, logind::suspend()).await {
        Ok(result) => {
            result.map_err(|error| format!("logind didn't suspend the computer: {}", error))
        }
        Err(_) => Err("logind didn't answer in time".into()),
    }
}

async fn shell(command: &str) -> Result<(), String> {
    let status = Command::new("sh")
        .arg("-c")
        .arg(command)
        // Its own group, so Ctrl+C on Stasis doesn't also stop a locker.
        .process_group(0)
        // Outside the terminal's own group, reading from it would hang.
        .stdin(Stdio::null())
        .status()
        .await;
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("the command failed ({status})")),
        Err(error) => Err(format!("couldn't start the command: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::sleep;

    fn jobs(commands: &[&str]) -> Vec<Job> {
        let job = |command: &&str| Job {
            label: "test".into(),
            work: Work::Command(command.to_string()),
            only_away: false,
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
        Runner {
            limit,
            ..Runner::default()
        }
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
    async fn a_watched_command_waits_for_nothing_and_reports_its_end() {
        let mut runner = runner(LIMIT);
        runner.start(jobs(&["sleep 5"]));
        for (command, succeeded) in [("true", true), ("exit 3", false)] {
            runner.lock.start(jobs(&[command]).remove(0));
            let end = timeout(Duration::from_secs(3), runner.lock.exited()).await;
            assert_eq!(end, Ok(succeeded));
        }
        let again = timeout(Duration::from_millis(50), runner.lock.exited()).await;
        assert!(again.is_err(), "one end was reported twice");
    }

    #[tokio::test]
    async fn a_command_cannot_wait_for_the_terminal() {
        let log = log("stdin");
        runner(LIMIT).start(jobs(&[&format!("readlink /proc/self/fd/0 >> {log}")]));

        assert_eq!(lines(&log, 1).await, ["/dev/null"]);
    }

    #[tokio::test]
    async fn what_runs_after_sleep_waits_for_what_ran_before_it() {
        let log = log("sleep");
        let mut runner = runner(LIMIT);
        let before = format!("sleep 0.3; echo before >> {log}");
        runner.start_before_sleep(jobs(&[&before]).remove(0));
        runner.start(jobs(&[&format!("echo after >> {log}")]));

        assert_eq!(lines(&log, 2).await, ["before", "after"]);
    }

    #[tokio::test]
    async fn a_stuck_command_before_sleep_holds_up_later_ones_only_for_a_while() {
        let log = log("stuck-sleep");
        let mut runner = runner(Duration::from_millis(200));
        runner.start_before_sleep(jobs(&["sleep 5"]).remove(0));
        runner.start(jobs(&[&format!("echo after >> {log}")]));

        assert_eq!(lines(&log, 1).await, ["after"]);
    }
}
