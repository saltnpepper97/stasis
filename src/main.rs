use std::error::Error;
use std::future::pending;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use stasis::clock::{Action, Clock, Step, StepName};
use stasis::commands::{Job, Runner};
use stasis::config::{self, Config};
use stasis::lock::{LockCommand, LockEnd};
use stasis::wayland::{IdleWatch, Signal};

/// Long enough not to fire between keystrokes.
const IDLE_SIGNAL: Duration = Duration::from_secs(5);

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match start().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("stasis: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn start() -> Result<(), Box<dyn Error>> {
    let path = config_path()?;
    if !path.exists() {
        return Err(format!(
            "there is no config at {}. Copy examples/stasis.kugi there to start",
            path.display()
        )
        .into());
    }
    let config = config::load(path.to_str().ok_or("the config path isn't valid UTF-8")?)?;
    let clock = Clock::new(
        config
            .steps
            .iter()
            .map(|step| Step {
                name: step.name.clone(),
                at: step.at,
            })
            .collect(),
    );
    // A step sooner than the usual signal needs the signal sooner too.
    let signal_after = clock
        .shortest_wait()
        .map_or(IDLE_SIGNAL, |wait| wait.min(IDLE_SIGNAL));
    let idle = IdleWatch::connect(signal_after)?;
    eprintln!("stasis: ready, {} steps", config.steps.len());
    run(&config, clock, idle).await
}

async fn run(config: &Config, mut clock: Clock, mut idle: IdleWatch) -> Result<(), Box<dyn Error>> {
    let mut runner = Runner::default();
    let mut lock = LockCommand::default();
    loop {
        let actions = tokio::select! {
            signal = idle.next() => match signal? {
                Signal::Idle { last_input } => {
                    clock.idle(last_input);
                    Vec::new()
                }
                Signal::Active => clock.active(),
            },
            end = lock.ended() => match end {
                LockEnd::Unlocked => clock.unlocked(Instant::now()),
                LockEnd::Failed => clock.lock_failed(Instant::now()),
            },
            () = until(clock.next_due()) => clock.advance(Instant::now()),
        };
        let mut jobs = Vec::new();
        for action in &actions {
            let Some(job) = job(config, action) else {
                continue;
            };
            // Locking never waits for other commands, nor they for it.
            if *action == Action::Run(StepName::Lock) {
                lock.start(job);
            } else {
                jobs.push(job);
            }
        }
        runner.start(jobs);
    }
}

async fn until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => pending().await,
    }
}

/// The command for an action, if the config has one.
fn job(config: &Config, action: &Action) -> Option<Job> {
    let find = |name: &StepName| config.steps.iter().find(|step| step.name == *name);
    match action {
        Action::Run(name) => Some(Job {
            label: name.to_string(),
            command: find(name)?.run.clone(),
        }),
        Action::Resume(name) => Some(Job {
            label: format!("{name} resume"),
            command: find(name)?.resume.clone()?,
        }),
    }
}

fn config_path() -> Result<PathBuf, &'static str> {
    let folder = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        .ok_or("couldn't find your home folder")?;
    Ok(folder.join("stasis/stasis.kugi"))
}
