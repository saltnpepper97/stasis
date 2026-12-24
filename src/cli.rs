//! The commands that talk to a running Stasis.

use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{self, Config, Mode, NO_PROFILE, Power, Settings};
use crate::manager::State;
use crate::protocol::{Info, Request, ms};
use crate::socket;
use crate::step::StepName;
use crate::text::{show_steps, show_time};

pub const HELP: &str = "\
Usage:
  stasis                  Start Stasis
  stasis info [--json]    Show what Stasis is doing
  stasis pause [for 30m]  Run no steps for a while, or until you resume
  stasis resume           End a pause
  stasis toggle           Pause, or end a pause
  stasis run <step>       Run a step now, such as lock or dim
  stasis watch            Print a line of JSON on every change
  stasis profile [name]   Show the profiles, or switch to one. none switches back
  stasis reload           Use the config as it is now
  stasis check [file]     Look for mistakes in a config without using it
  stasis stop             Stop Stasis";

const PAUSED: &str = "Paused until you run: stasis resume";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Start,
    Help,
    Info { json: bool },
    Pause { time: Option<Duration> },
    Resume,
    Toggle,
    Run { step: String },
    Watch,
    Profile { name: Option<String> },
    Reload,
    Check { file: Option<String> },
    Stop,
}

pub fn parse(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Start),
        ["help" | "--help" | "-h"] => Ok(Command::Help),
        ["info"] => Ok(Command::Info { json: false }),
        ["info", "--json"] => Ok(Command::Info { json: true }),
        ["pause"] => Ok(Command::Pause { time: None }),
        ["pause", "for", time] => match parse_time(time) {
            Some(time) => Ok(Command::Pause { time: Some(time) }),
            None => Err(format!(
                "\"{time}\" isn't a time. Write it like 30m or 1h30m"
            )),
        },
        ["resume"] => Ok(Command::Resume),
        // The second names are from 1.7, for keys that are already set up.
        ["toggle" | "toggle-inhibit"] => Ok(Command::Toggle),
        ["run" | "trigger", step] => Ok(Command::Run {
            step: (*step).into(),
        }),
        ["watch"] => Ok(Command::Watch),
        ["profile"] => Ok(Command::Profile { name: None }),
        ["profile", name] => Ok(Command::Profile {
            name: Some((*name).into()),
        }),
        ["reload"] => Ok(Command::Reload),
        ["check"] => Ok(Command::Check { file: None }),
        ["check", file] => Ok(Command::Check {
            file: Some((*file).into()),
        }),
        ["stop"] => Ok(Command::Stop),
        _ => Err(format!("unknown command \"{}\"\n\n{HELP}", args.join(" "))),
    }
}

/// Reads a time such as `1h30m`. `None` if it isn't one, or is zero.
fn parse_time(text: &str) -> Option<Duration> {
    let mut rest = text;
    let mut seconds: u64 = 0;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let number: u64 = rest[..digits].parse().ok()?;
        let unit = match rest.as_bytes()[digits] {
            b'h' => 3600,
            b'm' => 60,
            b's' => 1,
            _ => return None,
        };
        seconds = seconds.checked_add(number.checked_mul(unit)?)?;
        rest = &rest[digits + 1..];
    }
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// What to ask Stasis, if the command needs it.
fn request(command: &Command) -> Option<Request> {
    match command {
        Command::Start | Command::Help | Command::Check { .. } => None,
        Command::Info { .. } => Some(Request::Info {}),
        Command::Pause { time } => Some(Request::Pause {
            for_ms: time.map(ms),
        }),
        Command::Resume => Some(Request::Resume {}),
        Command::Toggle => Some(Request::Toggle {}),
        Command::Run { step } => Some(Request::Run { step: step.clone() }),
        Command::Watch => Some(Request::Subscribe {}),
        Command::Profile { name } => Some(Request::Profile { name: name.clone() }),
        Command::Reload => Some(Request::Reload {}),
        Command::Stop => Some(Request::Stop {}),
    }
}

/// Prints the state of the running Stasis, and every new one.
pub fn watch() -> Result<(), String> {
    socket::subscribe(&socket::folder()?, |line| {
        // An error means that nobody reads this any more.
        writeln!(std::io::stdout(), "{line}").is_ok()
    })
}

/// Looks for mistakes in a config, or in the usual one. Returns what to print.
pub fn check(file: Option<&str>) -> Result<String, String> {
    let path = match file {
        Some(file) => file.to_owned(),
        None => config::find()?,
    };
    let config = config::load(&path).map_err(|error| error.to_string())?;
    let summary = summary(&config);
    Ok(if config.warnings.is_empty() {
        format!("No mistakes found in {path}\n{summary}")
    } else {
        let warnings = config.warnings.join("\n\n");
        format!("{warnings}\n\n{path} can be used, but look at the above\n{summary}")
    })
}

/// What the main settings and each profile come down to, and what a battery
/// changes about them.
fn summary(config: &Config) -> String {
    let mut parts = Vec::new();
    for profile in std::iter::once(None).chain(config.profiles().map(Some)) {
        let settings = |power| {
            config.settings(&Mode {
                profile: profile.map(Into::into),
                power: Some(power),
            })
        };
        let (ac, battery) = (settings(Power::Ac), settings(Power::Battery));
        let (title, on_battery) = match profile {
            None => (String::new(), "On battery\n".into()),
            Some(name) => (
                format!("Profile {name}\n"),
                format!("Profile {name} on battery\n"),
            ),
        };
        let (ac_summary, battery_summary) = (settings_summary(ac), settings_summary(battery));
        let same_times = battery_summary == ac_summary;
        parts.push(title + &ac_summary);
        if !same_times {
            parts.push(on_battery + &battery_summary);
        } else if battery != ac {
            parts.push(on_battery + "The same times, but other commands");
        }
    }
    parts.join("\n\n")
}

fn settings_summary(settings: &Settings) -> String {
    let lock = settings
        .steps
        .iter()
        .find(|step| step.name == StepName::Lock);
    let lock = match (lock, settings.sleep.lock_first) {
        (None, _) => "never, as there is no lock step",
        (Some(lock), true) if lock.enabled => "at its time and before sleep",
        (Some(lock), false) if lock.enabled => "at its time, but not before sleep",
        (Some(_), true) => "only before sleep and when asked to, as the step is off",
        (Some(_), false) => "only when asked to, as the step is off",
    };
    let off = settings.steps.iter().filter(|step| !step.enabled);
    let off: Vec<_> = off.map(|step| step.name.as_str()).collect();
    let off = if off.is_empty() {
        String::new()
    } else {
        format!("Off: {}\n", off.join(", "))
    };
    format!("Steps: {}\n{off}Lock: {lock}", settings.order())
}

/// Asks the running Stasis, and returns what to print.
pub fn ask(command: &Command) -> Result<String, String> {
    let Some(request) = request(command) else {
        return Ok(HELP.into());
    };
    let reply = socket::ask(&socket::folder()?, &request)?;
    Ok(match command {
        Command::Info { json } => {
            let info = reply.info.ok_or("the answer from Stasis has no state")?;
            if *json {
                serde_json::to_string(&info).map_err(|error| error.to_string())?
            } else {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                describe(&info, ms(now.unwrap_or_default()))
            }
        }
        Command::Pause { time: Some(time) } => format!("Paused for {}", show_time(*time)),
        Command::Pause { time: None } => PAUSED.into(),
        Command::Toggle if reply.paused == Some(true) => PAUSED.into(),
        Command::Run { step } => format!("Running {step}"),
        Command::Profile { name } => {
            let info = reply.info.ok_or("the answer from Stasis has no state")?;
            match name {
                Some(name) if name == NO_PROFILE => {
                    format!("Using your main settings. {}", steps_line(&info))
                }
                Some(name) => format!("Using profile {name}. {}", steps_line(&info)),
                None => show_profiles(&reply.profiles, info.profile.as_deref()),
            }
        }
        Command::Reload => {
            let info = reply.info.ok_or("the answer from Stasis has no state")?;
            let mut lines = reply.warnings;
            lines.push(format!("Reloaded. {}", steps_line(&info)));
            lines.join("\n\n")
        }
        Command::Stop => "Stopped".into(),
        _ => "Not paused".into(),
    })
}

fn show_profiles(profiles: &[String], used: Option<&str>) -> String {
    if profiles.is_empty() {
        return "There are no profiles in your config".into();
    }
    let used = used.unwrap_or(NO_PROFILE);
    let names = std::iter::once(NO_PROFILE).chain(profiles.iter().map(String::as_str));
    let lines = names.map(|name| match name {
        name if name == used => format!("{name} (in use)"),
        name => name.into(),
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn steps_line(info: &Info) -> String {
    let steps = info.steps.iter();
    let steps = steps.map(|step| (step.step.as_str(), Duration::from_millis(step.after_ms)));
    format!("Steps: {}", show_steps(steps))
}

fn describe(info: &Info, now_ms: u64) -> String {
    let left = |at_ms: u64| show_time(Duration::from_millis(at_ms.saturating_sub(now_ms)));
    let next = info
        .next
        .as_ref()
        .map(|next| format!("{} in {}", next.step, left(next.at_ms)));
    let pause = match info.paused_until_ms {
        Some(until) => format!("Paused for another {}", left(until)),
        None => PAUSED.into(),
    };
    let mut lines = vec![match (info.state, next) {
        (State::Awake, _) => "Awake: you're using the computer".into(),
        (State::Counting, Some(next)) => format!("Counting down: {next}"),
        (State::Counting, None) => "Idle: no step left to run".into(),
        (State::Locked, Some(next)) => format!("Locked: {next}"),
        (State::Locked, None) => "Locked".into(),
        (State::Paused, _) => pause.clone(),
    }];
    if info.state == State::Locked && info.holds.iter().any(|hold| hold.kind == "pause") {
        lines.push(pause);
    }
    if let Some(profile) = &info.profile {
        lines.push(format!("Profile: {profile}"));
    }
    if info.power == Some(Power::Battery) {
        lines.push("On battery".into());
    }
    lines.push(steps_line(info));
    if let Some(error) = &info.config_error {
        lines.push(format!(
            "\nThis is the last config that worked, as yours can't be used. Fix it and run: \
             stasis reload\n{error}"
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Hold, Next, StepInfo};

    #[test]
    fn commands_are_read() {
        let pause = |seconds| Command::Pause {
            time: Some(Duration::from_secs(seconds)),
        };
        for (args, command) in [
            (&[] as &[&str], Command::Start),
            (&["info", "--json"], Command::Info { json: true }),
            (&["pause"], Command::Pause { time: None }),
            (&["pause", "for", "30m"], pause(1800)),
            (&["pause", "for", "1h30m"], pause(5400)),
            (&["resume"], Command::Resume),
            (&["toggle-inhibit"], Command::Toggle),
            (&["run", "dim"], Command::Run { step: "dim".into() }),
            (
                &["trigger", "lock"],
                Command::Run {
                    step: "lock".into(),
                },
            ),
            (&["watch"], Command::Watch),
            (&["profile"], Command::Profile { name: None }),
            (
                &["profile", "tv"],
                Command::Profile {
                    name: Some("tv".into()),
                },
            ),
            (&["reload"], Command::Reload),
            (&["check"], Command::Check { file: None }),
            (
                &["check", "a.kugi"],
                Command::Check {
                    file: Some("a.kugi".into()),
                },
            ),
            (&["stop"], Command::Stop),
        ] {
            assert_eq!(parse(args), Ok(command));
        }
    }

    #[test]
    fn a_timed_pause_asks_for_its_time() {
        let asks = |args| request(&parse(args).unwrap());
        let timed = Request::Pause {
            for_ms: Some(1_800_000),
        };
        assert_eq!(asks(&["pause", "for", "30m"]), Some(timed));
        let endless = Request::Pause { for_ms: None };
        assert_eq!(asks(&["pause"]), Some(endless));
        assert_eq!(asks(&["resume"]), Some(Request::Resume {}));
    }

    #[test]
    fn mistakes_are_not_guessed_at() {
        for time in [
            "30",
            "m",
            "",
            "0m",
            "5x",
            "-5m",
            "5é",
            "99999999999999999999h",
        ] {
            let error = parse(&["pause", "for", time]).unwrap_err();
            assert!(error.contains("isn't a time"), "{time}: {error}");
        }
        for args in [&["pause", "30m"] as &[&str], &["dance"], &["info", "x"]] {
            assert!(parse(args).unwrap_err().contains("unknown command"));
        }
    }

    #[test]
    fn info_reads_well() {
        let mut info = Info {
            v: 1,
            state: State::Counting,
            profile: None,
            power: Some(Power::Ac),
            next: Some(Next {
                step: "lock".into(),
                at_ms: 300_000,
            }),
            paused_until_ms: None,
            holds: Vec::new(),
            config_error: None,
            steps: vec![
                StepInfo {
                    step: "dim".into(),
                    after_ms: 240_000,
                },
                StepInfo {
                    step: "lock".into(),
                    after_ms: 5_400_000,
                },
            ],
        };
        let steps = "Steps: dim at 4m → lock at 1h 30m";
        let shown = |info: &Info| describe(info, 100_500);
        assert_eq!(
            shown(&info),
            format!("Counting down: lock in 3m 20s\n{steps}")
        );

        info.next = None;
        info.state = State::Locked;
        info.holds.push(Hold {
            kind: "pause".into(),
            blocks: "everything".into(),
            since_ms: 0,
        });
        info.paused_until_ms = Some(110_500);
        info.profile = Some("tv".into());
        info.power = Some(Power::Battery);
        assert_eq!(
            shown(&info),
            format!("Locked\nPaused for another 10s\nProfile: tv\nOn battery\n{steps}")
        );
    }

    #[test]
    fn the_profile_in_use_stands_out() {
        let profiles = ["tv".to_owned(), "work".to_owned()];
        assert_eq!(show_profiles(&profiles, None), "none (in use)\ntv\nwork");
        assert_eq!(
            show_profiles(&profiles, Some("tv")),
            "none\ntv (in use)\nwork"
        );
        assert!(show_profiles(&[], None).contains("no profiles"));
    }

    #[test]
    fn a_check_says_when_the_screen_locks() {
        for (steps, says) in [
            ("lock { at 5m, run \"x\" }", "Lock: at its time and before"),
            (
                "lock { at 5m, run \"x\" }\nsleep { lock-first false }",
                "but not before",
            ),
            (
                "lock { at 5m, run \"x\", enabled false }",
                "Off: lock\nLock: only before",
            ),
            (
                "lock { at 5m, run \"x\", enabled false }\nsleep { lock-first false }",
                "Lock: only when asked",
            ),
            ("suspend { at 5m }", "Lock: never"),
        ] {
            let name = format!("stasis-{}-says.kugi", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, format!(":: version 1\n{steps}\n")).unwrap();
            let config = config::load(path.to_str().unwrap());
            std::fs::remove_file(&path).unwrap();
            let summary = summary(&config.unwrap());
            assert!(summary.contains(says), "{summary}");
        }
    }
}
