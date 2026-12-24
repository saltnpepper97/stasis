//! The commands that talk to a running Stasis.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::manager::State;
use crate::protocol::{Info, Request, ms};
use crate::socket;

pub const HELP: &str = "\
Usage:
  stasis                  Start Stasis
  stasis info [--json]    Show what Stasis is doing
  stasis pause [for 30m]  Run no steps for a while, or until you resume
  stasis resume           End a pause";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Start,
    Help,
    Info { json: bool },
    Pause { time: Option<Duration> },
    Resume,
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
        Command::Start | Command::Help => None,
        Command::Info { .. } => Some(Request::Info {}),
        Command::Pause { time } => Some(Request::Pause {
            for_ms: time.map(ms),
        }),
        Command::Resume => Some(Request::Resume {}),
    }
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
        Command::Pause { time: Some(time) } => format!("Paused for {}", show_time(ms(*time))),
        Command::Pause { time: None } => "Paused until you run: stasis resume".into(),
        _ => "Not paused".into(),
    })
}

fn describe(info: &Info, now_ms: u64) -> String {
    let left = |at_ms: u64| show_time(at_ms.saturating_sub(now_ms));
    let next = info
        .next
        .as_ref()
        .map(|next| format!("{} in {}", next.step, left(next.at_ms)));
    let pause = match info.paused_until_ms {
        Some(until) => format!("Paused for another {}", left(until)),
        None => "Paused until you run: stasis resume".into(),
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
    let steps: Vec<_> = info
        .steps
        .iter()
        .map(|step| format!("{} at {}", step.step, show_time(step.after_ms)))
        .collect();
    lines.push(if steps.is_empty() {
        "Steps: none".into()
    } else {
        format!("Steps: {}", steps.join(" → "))
    });
    lines.join("\n")
}

/// Shows the two largest units, such as `3m 20s`. Rounds up, so a step that is
/// still to come is never 0 seconds away.
fn show_time(ms: u64) -> String {
    let seconds = ms.div_ceil(1000);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (h, m, s) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, 0, _) => format!("{h}h"),
        (h, m, _) => format!("{h}h {m}m"),
    }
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
            next: Some(Next {
                step: "lock".into(),
                at_ms: 300_000,
            }),
            paused_until_ms: None,
            holds: Vec::new(),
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
        assert_eq!(
            shown(&info),
            format!("Locked\nPaused for another 10s\n{steps}")
        );
    }
}
