use std::error::Error;
use std::future::pending;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use stasis::clock::{Step, StepName};
use stasis::commands::{Job, Runner};
use stasis::config::{self, Config};
use stasis::manager::{Action, Event, Manager};
use stasis::wayland::IdleWatch;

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
    let manager = Manager::new(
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
    let signal_after = manager
        .shortest_wait()
        .map_or(IDLE_SIGNAL, |wait| wait.min(IDLE_SIGNAL));
    let idle = IdleWatch::connect(signal_after)?;
    eprintln!("stasis: ready, {} steps", config.steps.len());
    run(&config, manager, idle).await
}

async fn run(
    config: &Config,
    mut manager: Manager,
    mut idle: IdleWatch,
) -> Result<(), Box<dyn Error>> {
    let mut runner = Runner::default();
    loop {
        let event = tokio::select! {
            event = idle.next() => Some(event?),
            succeeded = runner.lock_exited() => Some(Event::LockCommandExited { succeeded }),
            () = until(manager.next_wake()) => None,
        };
        let now = Instant::now();
        let actions = match event {
            Some(event) => manager.handle(event, now),
            None => manager.wake(now),
        };
        carry_out(config, &mut runner, actions);
    }
}

fn carry_out(config: &Config, runner: &mut Runner, actions: Vec<Action>) {
    let step = |name: &StepName| config.steps.iter().find(|step| step.name == *name);
    let mut jobs = Vec::new();
    for action in actions {
        match action {
            Action::Run(name) => {
                let Some(step) = step(&name) else { continue };
                let job = Job {
                    label: name.to_string(),
                    command: step.run.clone(),
                };
                if name == StepName::Lock {
                    runner.lock(job);
                } else {
                    jobs.push(job);
                }
            }
            Action::Resume(name) => {
                if let Some(command) = step(&name).and_then(|step| step.resume.clone()) {
                    jobs.push(Job {
                        label: format!("{name} resume"),
                        command,
                    });
                }
            }
            Action::ExplainUnconfirmedLock => eprintln!(
                "lock: the command finished at once and nothing confirmed the lock, so the \
                 screen counts as unlocked. Use a command that runs until you unlock, such as \
                 \"hyprlock\", without \"&\" or a daemon option"
            ),
        }
    }
    runner.start(jobs);
}

async fn until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => pending().await,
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
