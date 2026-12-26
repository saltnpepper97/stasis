//! The commands that talk to a running Stasis.

use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{self, Config, Mode, NO_PROFILE, Power, Settings};
use crate::manager::{Blocks, Source, State};
use crate::protocol::{Hold, Info, Kind, Request, ms};
use crate::socket;
use crate::step::StepName;
use crate::text::{show_steps, show_time};

pub const HELP: &str = "\
Usage:
  stasis                  Start Stasis
  stasis --config <file>  Start Stasis with another config
  stasis info [--json]    Show what Stasis is doing
  stasis blame [--json]   Show what keeps the computer awake
  stasis pause            Pause until you resume
  stasis pause for 30m    Pause for a while
  stasis pause until 17:00  Pause until the next 17:00 on your clock
  stasis resume           End a pause
  stasis toggle           Pause, or end a pause
  stasis run <step>       Run a step now, such as lock or dim. all runs every step
  stasis log              Show the last 500 log lines, oldest first
  stasis watch [--waybar] Print a line of JSON on every change
  stasis profile [name]   Show the profiles, or switch to one. none switches back
  stasis reload           Use the config as it is now
  stasis check [file]     Look for mistakes in a config without using it
  stasis stop             Stop Stasis
  stasis --version        Show the version";

const PAUSED: &str = "Paused until you run: stasis resume";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Start { config: Option<String> },
    Help,
    Version,
    Info { json: bool },
    Blame { json: bool },
    Pause { time: Option<Duration> },
    PauseUntil { clock: String, ms: u64 },
    Resume,
    Toggle,
    Run { step: String },
    RunAll,
    Log,
    Watch { waybar: bool },
    Profile { name: Option<String> },
    Reload,
    Check { file: Option<String> },
    Stop,
}

pub fn parse(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Start { config: None }),
        ["--config" | "-c", file] if !file.is_empty() => Ok(Command::Start {
            config: Some((*file).into()),
        }),
        ["--config" | "-c", ..] => Err("--config needs one file, and only starts Stasis".into()),
        ["version" | "--version" | "-V"] => Ok(Command::Version),
        ["help" | "--help" | "-h"] => Ok(Command::Help),
        ["info"] => Ok(Command::Info { json: false }),
        ["info", "--json"] => Ok(Command::Info { json: true }),
        ["blame"] => Ok(Command::Blame { json: false }),
        ["blame", "--json"] => Ok(Command::Blame { json: true }),
        ["pause"] => Ok(Command::Pause { time: None }),
        ["pause", "for", time] => match parse_time(time) {
            Some(time) => Ok(Command::Pause { time: Some(time) }),
            None => Err(format!(
                "\"{time}\" isn't a time. Write it like 30m, 1h30m or 1d"
            )),
        },
        ["pause", "until", clock] => Ok(Command::PauseUntil {
            clock: (*clock).into(),
            ms: until(&parse_clock(clock)?)?,
        }),
        ["resume"] => Ok(Command::Resume),
        // The second names are from 1.7, for keys that are already set up.
        ["toggle" | "toggle-inhibit"] => Ok(Command::Toggle),
        ["run" | "trigger", "all"] => Ok(Command::RunAll),
        ["run", step] => Ok(Command::Run {
            step: (*step).into(),
        }),
        // Shortcuts made for 1.7 use its names.
        ["trigger", step] => Ok(Command::Run {
            step: match *step {
                "dpms" => "screen-off",
                "lock_screen" | "lock-screen" | "lockscreen" => "lock",
                step => step.strip_prefix("custom:").unwrap_or(step),
            }
            .into(),
        }),
        ["log"] | ["dump", ..] => Ok(Command::Log),
        ["watch"] => Ok(Command::Watch { waybar: false }),
        ["watch", "--waybar"] => Ok(Command::Watch { waybar: true }),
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
            b'd' => 86400,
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

/// Reads a time such as `17:00` or `5:30pm`, and returns it with 24 hours.
fn parse_clock(text: &str) -> Result<String, String> {
    let mistake = || format!("\"{text}\" isn't a time of day. Write it like 7:05, 17:00 or 5:30pm");
    let lower = text.to_ascii_lowercase();
    let (clock, noon) = match (lower.strip_suffix("am"), lower.strip_suffix("pm")) {
        (Some(clock), _) => (clock, Some(0)),
        (_, Some(clock)) => (clock, Some(12)),
        _ => (&*lower, None),
    };
    let valid = matches!(
        clock.as_bytes(),
        [b'0'..=b'9', b':', b'0'..=b'5', b'0'..=b'9']
            | [b'0'..=b'1', b'0'..=b'9', b':', b'0'..=b'5', b'0'..=b'9']
            | [b'2', b'0'..=b'3', b':', b'0'..=b'5', b'0'..=b'9']
    );
    if !valid {
        return Err(mistake());
    }
    let Some(noon) = noon else {
        return Ok(clock.into());
    };
    let (hour, minute) = clock.split_once(':').ok_or_else(mistake)?;
    match hour.parse::<u32>() {
        // 12:30am is half an hour after midnight, and 12:30pm after noon.
        Ok(hour @ 1..=12) => Ok(format!("{}:{minute}", hour % 12 + noon)),
        _ => Err(mistake()),
    }
}

/// Milliseconds to the next occurrence on the local clock.
fn until(clock: &str) -> Result<u64, String> {
    // A day can be an hour shorter or longer when the clocks change.
    for when in [clock.to_owned(), format!("tomorrow {clock}")] {
        let output = std::process::Command::new("date")
            .args(["-d", &when, "+%s"])
            .output()
            .map_err(|error| format!("couldn't run date: {error}. Try stasis pause for 30m"))?;
        let seconds = String::from_utf8_lossy(&output.stdout);
        let at = seconds
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|s| s.checked_mul(1000));
        let Some(at) = at.filter(|_| output.status.success()) else {
            return Err(format!(
                "date -d couldn't read {when}. Try stasis pause for 30m"
            ));
        };
        let now = now_ms();
        if at > now {
            return Ok(at - now);
        }
    }
    Err(format!("date didn't give a future time for {clock}"))
}

/// What to ask Stasis, if the command needs it.
fn request(command: &Command) -> Option<Request> {
    match command {
        Command::Start { .. } | Command::Help | Command::Version | Command::Check { .. } => None,
        // It has to know the steps first.
        Command::RunAll => None,
        Command::Info { .. } | Command::Blame { .. } => Some(Request::Info {}),
        Command::Pause { time } => Some(Request::Pause {
            for_ms: time.map(ms),
        }),
        Command::PauseUntil { ms, .. } => Some(Request::Pause { for_ms: Some(*ms) }),
        Command::Resume => Some(Request::Resume {}),
        Command::Toggle => Some(Request::Toggle {}),
        Command::Run { step } => Some(Request::Run { step: step.clone() }),
        Command::Log => Some(Request::Log {}),
        Command::Watch { .. } => Some(Request::Subscribe {}),
        Command::Profile { name } => Some(Request::Profile { name: name.clone() }),
        Command::Reload => Some(Request::Reload {}),
        Command::Stop => Some(Request::Stop {}),
    }
}

/// Prints the state of the running Stasis, and every new one.
pub fn watch(waybar: bool) -> Result<(), String> {
    let folder = socket::folder()?;
    let print = |line: &str| writeln!(std::io::stdout(), "{line}").is_ok();
    if !waybar {
        return socket::subscribe(&folder, print);
    }

    let mut error = None;
    let result = socket::subscribe(&folder, |line| match serde_json::from_str::<Info>(line) {
        Ok(info) => print(&bar(&info).to_string()),
        Err(e) => {
            error = Some(format!("couldn't read the state from Stasis: {e}"));
            false
        }
    });
    if let Some(error) = error {
        return Err(error);
    }
    // Clear the last label. Waybar restarts the command even on a clean exit.
    if let Err(reason) = result {
        print(&offline().to_string());
        if !matches!(reason.as_str(), socket::STOPPED | socket::ABSENT) {
            return Err(reason);
        }
    }
    Ok(())
}

fn offline() -> serde_json::Value {
    serde_json::json!({
        "text": "", "alt": "not_running", "class": "not_running",
        "tooltip": "Stasis not running"
    })
}

fn bar(info: &Info) -> serde_json::Value {
    let (text, class) = match info.state {
        // In 1.7 only debounce counted as waiting.
        State::Awake | State::Counting => ("active", "idle_active"),
        State::Held => ("inhibited", "idle_inhibited"),
        State::Paused => ("manual", "manually_inhibited"),
        State::Locked => ("locked", "locked"),
    };
    let profile = info.profile.as_deref().unwrap_or("none");
    let manual = if info.holds.iter().any(|hold| hold.kind == Kind::Pause) {
        "yes"
    } else {
        "no"
    };
    let mut tooltip = format!("Profile: {profile}\nState: {text}\nManual Pause: {manual}");
    if let Some(next) = &info.next {
        tooltip.push_str(&format!("\nNext: {}", next.step));
    }
    serde_json::json!({"text": text, "alt": class, "class": class, "tooltip": tooltip})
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
            parts.push(on_battery + "The same times, but other settings");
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

/// Runs every step that isn't switched off, the soonest first.
fn run_all(folder: &Path) -> Result<String, String> {
    let info = socket::ask(folder, &Request::Info {})?.info;
    let info = info.ok_or("the answer from Stasis has no state")?;
    let names = info.steps.iter().map(|step| step.step.as_str());
    // Someone may have given a step of their own this name.
    let own: Vec<_> = names.clone().filter(|name| *name == "all").collect();
    let is_locked = info.state == State::Locked;
    let steps = if own.is_empty() {
        names
            .filter(|name| !(is_locked && *name == StepName::Lock.as_str()))
            .collect()
    } else {
        own
    };
    if steps.is_empty() {
        return Err("there is no step to run".into());
    }
    for step in &steps {
        let request = Request::Run {
            step: (*step).into(),
        };
        if let Err(error) = socket::ask(folder, &request) {
            // Someone else may have locked it since, which is just as good.
            let now = socket::ask(folder, &Request::Info {})?.info;
            let is_locked = now.is_some_and(|info| info.state == State::Locked);
            if *step != StepName::Lock.as_str() || !is_locked {
                return Err(error);
            }
        }
    }
    Ok(format!("Running {}", steps.join(", ")))
}

/// Asks the running Stasis, and returns what to print.
pub fn ask(command: &Command) -> Result<String, String> {
    match command {
        Command::RunAll => return run_all(&socket::folder()?),
        Command::Version => return Ok(format!("stasis {}", env!("CARGO_PKG_VERSION"))),
        _ => {}
    }
    let Some(request) = request(command) else {
        return Ok(HELP.into());
    };
    let reply = match socket::ask(&socket::folder()?, &request) {
        Err(reason)
            if reason == socket::ABSENT && matches!(command, Command::Info { json: true }) =>
        {
            let mut line = offline();
            line["profile"] = serde_json::Value::Null;
            return Ok(line.to_string());
        }
        result => result?,
    };
    Ok(match command {
        Command::Info { json } => {
            let info = reply.info.ok_or("the answer from Stasis has no state")?;
            if *json {
                #[derive(serde::Serialize)]
                struct Snapshot {
                    #[serde(flatten)]
                    bar: serde_json::Value,
                    #[serde(flatten)]
                    info: Info,
                }
                let bar = bar(&info);
                let mut info = info;
                info.profile.get_or_insert_with(|| "default".into());
                serde_json::to_string(&Snapshot { bar, info }).map_err(|error| error.to_string())?
            } else {
                describe(&info, now_ms())
            }
        }
        Command::Blame { json } => {
            let info = reply.info.ok_or("the answer from Stasis has no state")?;
            if *json {
                serde_json::to_string(&info.holds).map_err(|error| error.to_string())?
            } else {
                blame(&info.holds, now_ms())
            }
        }
        Command::Pause { time: Some(time) } => format!("Paused for {}", show_time(*time)),
        Command::PauseUntil { clock, .. } => format!("Paused until {clock}"),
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
            let profile = info.profile.as_ref();
            let using = profile.map(|name| format!(", using profile {name}"));
            lines.push(format!(
                "Reloaded{}. {}",
                using.unwrap_or_default(),
                steps_line(&info)
            ));
            lines.join("\n\n")
        }
        Command::Log => reply
            .lines
            .ok_or("the answer from Stasis has no log")?
            .join("\n"),
        Command::Stop => "Stopped".into(),
        _ => "Stasis is no longer paused".into(),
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

/// Who holds something off, apart from the user.
fn holders(info: &Info, blocks: Blocks) -> String {
    let holds = info.holds.iter();
    let apps = holds.filter(|hold| hold.kind != Kind::Pause && hold.blocks == blocks);
    apps.map(|hold| match hold.kind {
        Kind::Lid => "the closed lid".into(),
        _ => hold_name(hold),
    })
    .collect::<Vec<_>>()
    .join(", ")
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    ms(now.unwrap_or_default())
}

fn blame(holds: &[Hold], now_ms: u64) -> String {
    if holds.is_empty() {
        return "Nothing is keeping the computer awake".into();
    }
    let line = |hold: &Hold| {
        let time = show_time(Duration::from_millis(now_ms.saturating_sub(hold.since_ms)));
        let reason = hold.reason.as_deref().map(on_one_line);
        let reason = reason.map(|reason| format!(" ({reason})"));
        let only = match hold.blocks {
            Blocks::Everything => "",
            Blocks::Suspend => ", suspend only",
        };
        let (name, reason) = (hold_name(hold), reason.unwrap_or_default());
        format!("  {name}{reason}, for {time}{only}")
    };
    let lines: Vec<_> = holds.iter().map(line).collect();
    format!("Staying awake because of:\n{}", lines.join("\n"))
}

fn hold_name(hold: &Hold) -> String {
    match (&hold.name, hold.kind, hold.source) {
        (Some(name), _, _) => on_one_line(name),
        (None, Kind::Lid, _) => "the lid is closed".into(),
        (None, Kind::Pause, _) => "your pause".into(),
        (None, _, Some(Source::Compositor)) => "an app, through the compositor".into(),
        (None, _, _) => "an app without a name".into(),
    }
}

/// Other programs choose these texts, and they shouldn't mess up a terminal.
fn on_one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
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
        (State::Held, _) => format!("Kept awake by {}", holders(info, Blocks::Everything)),
        (State::Paused, _) => pause.clone(),
    }];
    if info.state == State::Locked && info.holds.iter().any(|hold| hold.kind == Kind::Pause) {
        lines.push(pause);
    }
    let off_suspend = holders(info, Blocks::Suspend);
    if !off_suspend.is_empty() {
        lines.push(format!("Suspend waits for {off_suspend}"));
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
            "\nThese aren't your settings, as your config can't be used. Fix it and run: \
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
            (&[] as &[&str], Command::Start { config: None }),
            (
                &["--config", "a.kugi"],
                Command::Start {
                    config: Some("a.kugi".into()),
                },
            ),
            (
                &["-c", "a.kugi"],
                Command::Start {
                    config: Some("a.kugi".into()),
                },
            ),
            (&["--version"], Command::Version),
            (&["-V"], Command::Version),
            (&["pause", "for", "1d2h"], pause(93_600)),
            (&["run", "all"], Command::RunAll),
            (&["trigger", "all"], Command::RunAll),
            (
                &["trigger", "custom:dim"],
                Command::Run { step: "dim".into() },
            ),
            (
                &["trigger", "lock-screen"],
                Command::Run {
                    step: "lock".into(),
                },
            ),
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
            (
                &["trigger", "dpms"],
                Command::Run {
                    step: "screen-off".into(),
                },
            ),
            (
                &["trigger", "lock_screen"],
                Command::Run {
                    step: "lock".into(),
                },
            ),
            (&["log"], Command::Log),
            (&["dump"], Command::Log),
            (&["dump", "20"], Command::Log),
            (&["watch"], Command::Watch { waybar: false }),
            (&["watch", "--waybar"], Command::Watch { waybar: true }),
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
    fn pause_until_takes_only_hours_and_minutes() {
        for time in [
            "", "17", "7:5", "017:00", "24:00", "2:60", "+1:00", "1:+5", "12:00:00", " 1:00",
            "é:00", "noon", "pm", "5pm", "0:30am", "13:00pm", "1:30 pm", "1:30xm",
        ] {
            let error = parse(&["pause", "until", time]).unwrap_err();
            assert!(error.contains("time of day"), "{time}: {error}");
        }
    }

    /// Answers each request with the next of these, and returns the requests.
    fn answering(
        folder: &Path,
        replies: Vec<String>,
    ) -> std::thread::JoinHandle<Vec<serde_json::Value>> {
        let listener = std::os::unix::net::UnixListener::bind(folder.join("stasis.sock")).unwrap();
        std::thread::spawn(move || {
            let answer = |reply: String| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&stream), &mut line)
                    .unwrap();
                writeln!(stream, "{reply}").unwrap();
                serde_json::from_str(&line).unwrap()
            };
            replies.into_iter().map(answer).collect()
        })
    }

    #[test]
    fn running_every_step_goes_on_if_the_screen_locks_meanwhile() {
        let info = |state: &str| {
            format!(
                r#"{{"ok":true,"v":1,"state":"{state}","profile":null,"power":null,"next":null,
                "paused_until_ms":null,"holds":[],"config_error":null,"steps":[
                {{"step":"dim","after_ms":1}},{{"step":"lock","after_ms":2}},
                {{"step":"suspend","after_ms":3}}]}}"#
            )
            .replace('\n', "")
        };
        let done = || r#"{"ok":true}"#.to_owned();
        let refused = || r#"{"ok":false,"error":"no"}"#.to_owned();
        for (after, goes_on) in [("locked", true), ("awake", false)] {
            let name = format!("stasis-{}-run-all-{after}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let mut replies = vec![info("awake"), done(), refused(), info(after)];
            replies.extend(goes_on.then(done));
            let requests = answering(&folder, replies);
            let result = run_all(&folder);
            assert_eq!(result.is_ok(), goes_on, "{result:?}");
            let requests = requests.join().unwrap();
            assert_eq!(requests.len(), if goes_on { 5 } else { 4 });
            if goes_on {
                assert_eq!(requests[4]["step"], "suspend");
            }
            std::fs::remove_dir_all(&folder).unwrap();
        }
    }

    #[test]
    fn a_time_can_have_am_or_pm() {
        for (text, clock) in [
            ("17:00", "17:00"),
            ("7:05", "7:05"),
            ("1:30pm", "13:30"),
            ("1:30AM", "1:30"),
            ("12:30am", "0:30"),
            ("12:30PM", "12:30"),
            ("11:59pm", "23:59"),
        ] {
            assert_eq!(parse_clock(text).as_deref(), Ok(clock));
        }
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
        for args in [&["--config"] as &[&str], &["-c", ""], &["-c", "a", "info"]] {
            assert!(parse(args).unwrap_err().contains("needs one file"));
        }
    }

    #[test]
    fn counting_with_only_suspend_held_is_still_active() {
        let info = Info {
            v: 1,
            state: State::Counting,
            profile: None,
            power: None,
            next: Some(Next {
                step: "lock".into(),
                at_ms: 5000,
            }),
            paused_until_ms: None,
            holds: vec![Hold {
                kind: Kind::App,
                name: None,
                source: Some(Source::Logind),
                reason: None,
                blocks: Blocks::Suspend,
                since_ms: 0,
            }],
            config_error: None,
            steps: vec![],
        };
        assert_eq!(
            bar(&info),
            serde_json::json!({
                "text": "active", "alt": "idle_active", "class": "idle_active",
                "tooltip": "Profile: none\nState: active\nManual Pause: no\nNext: lock"
            })
        );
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
            kind: Kind::Pause,
            name: None,
            source: None,
            reason: None,
            blocks: Blocks::Everything,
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

    #[test]
    fn what_keeps_the_computer_awake_is_readable() {
        assert!(blame(&[], 0).starts_with("Nothing"));
        let app = |name: Option<&str>, source, blocks, since_ms| Hold {
            kind: Kind::App,
            name: name.map(Into::into),
            source: Some(source),
            blocks,
            reason: name.map(|_| "a\nb".into()),
            since_ms,
        };
        let holds = vec![
            app(None, Source::Compositor, Blocks::Everything, 60_000),
            app(Some("re\u{1b}nder"), Source::Logind, Blocks::Suspend, 0),
        ];
        assert_eq!(
            blame(&holds, 120_000),
            "Staying awake because of:\n  an app, through the compositor, for 1m\n  \
             re nder (a b), for 2m, suspend only"
        );
    }
}
