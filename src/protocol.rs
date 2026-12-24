//! The messages on the socket. Each one is a line of JSON.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};

use crate::config::{Mode, Power};
use crate::manager::{self, Blocks, Manager, Source, State, Status};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    // The braces make serde refuse unknown fields here too.
    Info {},
    Log {},
    /// Without a time, the pause lasts until `Resume`.
    Pause {
        #[serde(
            default,
            deserialize_with = "not_null",
            skip_serializing_if = "Option::is_none"
        )]
        for_ms: Option<u64>,
    },
    Resume {},
    /// Pauses, or ends a pause.
    Toggle {},
    /// Runs a step now.
    Run {
        step: String,
    },
    /// After the reply comes the state, and then the new state whenever it
    /// changes, until the other side closes its half of the connection.
    Subscribe {},
    /// Reads the config again. With a mistake in it, nothing changes.
    Reload {},
    /// Switches to a profile, or with `none` back to the main settings.
    /// Without a name, only lists them.
    Profile {
        #[serde(
            default,
            deserialize_with = "not_null",
            skip_serializing_if = "Option::is_none"
        )]
        name: Option<String>,
    },
    Stop {},
}

/// A script with an empty variable shouldn't start an endless pause.
fn not_null<'de, D, T>(value: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(value).map(Some)
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What `toggle` did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    /// Problems in the config that `reload` could live with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// The names in the config, for `profile`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    /// Recent log lines, oldest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<String>>,
    #[serde(flatten)]
    pub info: Option<Info>,
}

impl Reply {
    pub fn done() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    pub fn paused(paused: bool) -> Self {
        Self {
            paused: Some(paused),
            ..Self::done()
        }
    }

    pub fn info(info: Info) -> Self {
        Self {
            info: Some(info),
            ..Self::done()
        }
    }

    pub fn error(error: impl ToString) -> Self {
        Self {
            error: Some(error.to_string()),
            ..Self::default()
        }
    }
}

/// What Stasis is doing. Within version 1, fields may be added but not changed.
/// Times ending in `at_ms`, `until_ms` or `since_ms` count from 1970.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    pub v: u32,
    pub state: State,
    /// Null with the main settings.
    pub profile: Option<String>,
    /// Null if nothing says, as without UPower.
    pub power: Option<Power>,
    pub next: Option<Next>,
    /// Null without a pause, and during one that has no set end.
    pub paused_until_ms: Option<u64>,
    /// What keeps the computer awake.
    pub holds: Vec<Hold>,
    /// What keeps Stasis from using your config since it started. It uses the
    /// last one that worked instead, or else only locks the screen.
    pub config_error: Option<String>,
    /// The steps that run by themselves, the soonest first.
    pub steps: Vec<StepInfo>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Next {
    pub step: String,
    pub at_ms: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub kind: Kind,
    /// Who it is, if anyone says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Who told Stasis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    pub blocks: Blocks,
    /// In the words of the program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub since_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Pause,
    Lid,
    /// A program asked for it.
    App,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepInfo {
    pub step: String,
    /// How long after the last input it runs.
    pub after_ms: u64,
}

impl Info {
    /// `now` and `clock` are the same moment, on the two clocks.
    pub fn new(
        manager: &Manager,
        mode: &Mode,
        config_error: Option<&str>,
        now: Instant,
        clock: SystemTime,
    ) -> Self {
        let since_1970 = clock.duration_since(UNIX_EPOCH).unwrap_or_default();
        let on_clock = |at: Instant| {
            let past = now.saturating_duration_since(at);
            let future = at.saturating_duration_since(now);
            ms((since_1970 + future).saturating_sub(past))
        };
        let Status {
            state,
            next,
            pause,
            holds,
        } = manager.status();
        let pause_hold = pause.map(|pause| Hold {
            kind: Kind::Pause,
            name: None,
            source: None,
            blocks: Blocks::Everything,
            reason: None,
            since_ms: on_clock(pause.since),
        });
        let describe = |hold: manager::Hold| Hold {
            kind: if hold.source == Source::Lid {
                Kind::Lid
            } else {
                Kind::App
            },
            name: hold.holder.name,
            source: Some(hold.source),
            blocks: hold.holder.blocks,
            reason: hold.holder.reason,
            since_ms: on_clock(hold.since),
        };
        Self {
            v: 1,
            state,
            profile: mode.profile.clone(),
            power: mode.power,
            next: next.map(|(step, at)| Next {
                step: step.as_str().into(),
                at_ms: on_clock(at),
            }),
            paused_until_ms: pause.and_then(|pause| pause.until).map(on_clock),
            holds: pause_hold
                .into_iter()
                .chain(holds.into_iter().map(describe))
                .collect(),
            config_error: config_error.map(Into::into),
            steps: manager
                .steps()
                .iter()
                .filter(|step| step.enabled)
                .map(|step| StepInfo {
                    step: step.name.as_str().into(),
                    after_ms: ms(step.at),
                })
                .collect(),
        }
    }
}

pub fn ms(time: Duration) -> u64 {
    time.as_millis().try_into().unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::{Event, Rules};
    use crate::step::{Step, StepName};

    #[test]
    fn requests_look_as_documented() {
        for (line, request) in [
            (r#"{"cmd":"info"}"#, Request::Info {}),
            (r#"{"cmd":"pause"}"#, Request::Pause { for_ms: None }),
            (
                r#"{"cmd":"pause","for_ms":1800000}"#,
                Request::Pause {
                    for_ms: Some(1_800_000),
                },
            ),
            (r#"{"cmd":"log"}"#, Request::Log {}),
            (r#"{"cmd":"resume"}"#, Request::Resume {}),
            (r#"{"cmd":"toggle"}"#, Request::Toggle {}),
            (
                r#"{"cmd":"run","step":"dim"}"#,
                Request::Run { step: "dim".into() },
            ),
            (r#"{"cmd":"subscribe"}"#, Request::Subscribe {}),
            (r#"{"cmd":"reload"}"#, Request::Reload {}),
            (r#"{"cmd":"profile"}"#, Request::Profile { name: None }),
            (
                r#"{"cmd":"profile","name":"tv"}"#,
                Request::Profile {
                    name: Some("tv".into()),
                },
            ),
            (r#"{"cmd":"stop"}"#, Request::Stop {}),
        ] {
            assert_eq!(serde_json::from_str::<Request>(line).unwrap(), request);
            assert_eq!(serde_json::to_string(&request).unwrap(), line);
        }
        // The first two must not turn a short pause into an endless one.
        for mistake in [
            r#"{"cmd":"pause","for":5}"#,
            r#"{"cmd":"pause","for_ms":null}"#,
            r#"{"cmd":"resume","for_ms":5}"#,
            r#"{"cmd":"info","x":5}"#,
            r#"{"cmd":"run"}"#,
            r#"{"cmd":"profile","name":null}"#,
        ] {
            let read = serde_json::from_str::<Request>(mistake);
            assert!(read.is_err(), "{mistake}");
        }
    }

    #[test]
    fn replies_look_as_documented() {
        let steps = vec![Step {
            name: StepName::Lock,
            at: Duration::from_secs(300),
            enabled: true,
            warn: None,
        }];
        let rules = Rules {
            lock_first: true,
            before: false,
            inhibitors: true,
            pause_on_close: true,
        };
        let mut manager = Manager::new(steps, rules);
        let now = Instant::now() + Duration::from_secs(60);
        let clock = UNIX_EPOCH + Duration::from_secs(1000);
        let last_input = now - Duration::from_secs(10);
        manager.handle(Event::Idle { last_input }, now);
        let line = |reply: &Reply| serde_json::to_string(reply).unwrap();

        let counting = Reply::info(Info::new(&manager, &Mode::default(), None, now, clock));
        assert_eq!(
            line(&counting),
            r#"{"ok":true,"v":1,"state":"counting","profile":null,"power":null,"next":{"step":"lock","at_ms":1290000},"paused_until_ms":null,"holds":[],"config_error":null,"steps":[{"step":"lock","after_ms":300000}]}"#
        );
        assert_eq!(
            serde_json::from_str::<Reply>(&line(&counting)).unwrap(),
            counting
        );

        let until = Some(now + Duration::from_secs(5));
        manager.handle(Event::Paused { until }, now - Duration::from_secs(1));
        let tv = Mode {
            profile: Some("tv".into()),
            power: Some(Power::Battery),
        };
        assert_eq!(
            line(&Reply::info(Info::new(
                &manager,
                &tv,
                Some("no"),
                now,
                clock
            ))),
            r#"{"ok":true,"v":1,"state":"paused","profile":"tv","power":"battery","next":null,"paused_until_ms":1005000,"holds":[{"kind":"pause","blocks":"everything","since_ms":999000}],"config_error":"no","steps":[{"step":"lock","after_ms":300000}]}"#
        );

        assert_eq!(line(&Reply::done()), r#"{"ok":true}"#);
        assert_eq!(line(&Reply::paused(true)), r#"{"ok":true,"paused":true}"#);
        assert_eq!(line(&Reply::error("no")), r#"{"ok":false,"error":"no"}"#);
        assert_eq!(
            serde_json::from_str::<Reply>(r#"{"ok":true}"#).unwrap(),
            Reply::done()
        );
    }
}
