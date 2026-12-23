//! Listens to logind for the lock state of this session.

use std::collections::HashMap;
use std::future::{pending, poll_fn};
use std::pin::Pin;

use futures_core::Stream;
use tokio::task::JoinHandle;
use zbus::message::Type;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant};

use crate::manager::Event;

const LOGIND: &str = "org.freedesktop.login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Stasis works without logind, only with less to go on. So a problem here is
/// logged, and `next` then never returns.
pub struct Logind {
    stage: Stage,
}

enum Stage {
    /// Connects on its own task, so a slow bus can't hold up anything else.
    Connecting(JoinHandle<zbus::Result<Session>>),
    Listening(Session),
    Gone,
}

struct Session {
    signals: MessageStream,
    /// The screen was locked before Stasis started, and nobody knows yet.
    already_locked: bool,
}

impl Logind {
    pub fn connect() -> Self {
        Self {
            stage: Stage::Connecting(tokio::spawn(Session::open())),
        }
    }

    /// Waits for the next event. Safe to cancel: no event is lost.
    pub async fn next(&mut self) -> Event {
        loop {
            match &mut self.stage {
                Stage::Connecting(task) => {
                    self.stage = match task.await {
                        Ok(Ok(session)) => Stage::Listening(session),
                        Ok(Err(error)) => gone(&error),
                        Err(error) => gone(&error),
                    }
                }
                Stage::Listening(session) => {
                    if std::mem::take(&mut session.already_locked) {
                        return Event::LockedHint { locked: true };
                    }
                    let signals = &mut session.signals;
                    match poll_fn(|cx| Pin::new(&mut *signals).poll_next(cx)).await {
                        Some(Ok(signal)) => {
                            if let Some(event) = event(&signal) {
                                return event;
                            }
                        }
                        Some(Err(error)) => eprintln!("logind: skipped a bad message: {error}"),
                        None => self.stage = gone(&"the system bus closed the connection"),
                    }
                }
                Stage::Gone => pending().await,
            }
        }
    }
}

fn gone(why: &dyn std::fmt::Display) -> Stage {
    eprintln!(
        "logind: not available, so only the lock command shows whether the screen is locked: {why}"
    );
    Stage::Gone
}

impl Session {
    async fn open() -> zbus::Result<Self> {
        let bus = Connection::system().await?;
        // "auto" is this session or, for a service outside any session, the
        // user's graphical one. Signals come from the real path, though.
        let auto = "/org/freedesktop/login1/session/auto";
        let id: String = property(&bus, auto, "Id").await?.try_into()?;
        let reply = bus
            .call_method(
                Some(LOGIND),
                "/org/freedesktop/login1",
                Some(MANAGER),
                "GetSession",
                &(id,),
            )
            .await?;
        let path: OwnedObjectPath = reply.body().deserialize()?;

        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(LOGIND)
            .path(path.clone())
            .build()?;
        // Listening comes first, so a change in between isn't missed.
        let signals = MessageStream::for_match_rule(rule, &bus, None).await?;
        let already_locked = property(&bus, path.as_str(), "LockedHint")
            .await?
            .try_into()?;
        Ok(Self {
            signals,
            already_locked,
        })
    }
}

async fn property(bus: &Connection, path: &str, name: &str) -> zbus::Result<OwnedVariant> {
    let reply = bus
        .call_method(
            Some(LOGIND),
            path,
            Some(PROPERTIES),
            "Get",
            &(SESSION, name),
        )
        .await?;
    reply.body().deserialize()
}

/// What a signal from the session means, if it matters here.
fn event(signal: &Message) -> Option<Event> {
    let header = signal.header();
    match (header.interface()?.as_str(), header.member()?.as_str()) {
        (SESSION, "Lock") => Some(Event::LockRequested),
        (PROPERTIES, "PropertiesChanged") => {
            let body = signal.body();
            let (_, changed, _): (String, HashMap<String, OwnedVariant>, Vec<String>) =
                body.deserialize().ok()?;
            let locked = bool::try_from(changed.get("LockedHint")?).ok()?;
            Some(Event::LockedHint { locked })
        }
        _ => None,
    }
}
