//! Listens to logind for the lock state of this session and for sleep, and
//! asks it to suspend.

use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;

use futures_core::Stream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use zbus::message::Type;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedFd, OwnedObjectPath, OwnedVariant};

use crate::manager::Event;

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BUS: &str = "org.freedesktop.DBus";

/// Sends events until logind or the bus is out of reach. Stasis works without
/// them, only with less to go on, so that is logged and nothing more. After
/// each `SleepComing`, `allow_sleep` brings its number once Stasis is ready.
pub async fn watch(events: UnboundedSender<Event>, mut allow_sleep: UnboundedReceiver<u32>) {
    if let Err(error) = listen(&events, &mut allow_sleep).await {
        eprintln!(
            "logind: not available, so Stasis can't lock before sleep, and only the lock \
             command shows whether the screen is locked: {error}"
        );
    }
    // The receiver is only gone when Stasis stops.
    let _ = events.send(Event::LogindLost);
}

async fn listen(
    events: &UnboundedSender<Event>,
    allow_sleep: &mut UnboundedReceiver<u32>,
) -> zbus::Result<()> {
    let bus = Connection::system().await?;
    let owners = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS)
        .interface(BUS)
        .member("NameOwnerChanged")
        .arg(0, LOGIND)
        .build()?;
    let mut owners = MessageStream::for_match_rule(owners, &bus, None).await?;

    let mut sleeps = 0;
    // Once for each logind, as an update may restart it.
    loop {
        let mut session = Session::open(&bus).await?;
        let mut coming = None;
        let _ = events.send(Event::LockedHint {
            locked: session.locked,
        });
        loop {
            tokio::select! {
                // What logind said last comes before the news that it is gone.
                biased;
                signal = next(&mut session.signals) => {
                    if let Some(event) = event(&signal?) {
                        let _ = events.send(event);
                    }
                }
                signal = next(&mut session.sleeps) => {
                    if signal?.body().deserialize()? {
                        sleeps += 1;
                        coming = Some(sleeps);
                        let _ = events.send(Event::SleepComing { id: sleeps });
                    } else {
                        coming = None;
                        // Steps can go on even if logind is slow to answer.
                        let _ = events.send(Event::Woke);
                        // A sleep called off early leaves the old delay in place.
                        if session.delay.is_none() {
                            session.delay = delay_sleep(&bus).await;
                        }
                    }
                }
                Some(id) = allow_sleep.recv() => {
                    // An answer to a sleep that was called off must not give up
                    // the delay for the next one.
                    if coming == Some(id) {
                        session.delay = None;
                    }
                }
                change = next(&mut owners) => {
                    let change = change?;
                    let body = change.body();
                    let (_, _, owner): (&str, &str, &str) = body.deserialize()?;
                    if owner.is_empty() {
                        let _ = events.send(Event::LogindLost);
                    } else if owner != session.logind {
                        break;
                    }
                }
            }
        }
    }
}

struct Session {
    signals: MessageStream,
    sleeps: MessageStream,
    /// While this is open, logind waits a few seconds before any sleep.
    delay: Option<OwnedFd>,
    /// The bus name of the logind that this session came from.
    logind: String,
    locked: bool,
}

impl Session {
    async fn open(bus: &Connection) -> zbus::Result<Self> {
        // "auto" is this session or, for a service outside any session, the
        // user's graphical one. Signals come from the real path, though.
        let auto = "/org/freedesktop/login1/session/auto";
        let id: String = property(bus, auto, "Id").await?.try_into()?;
        let reply = bus
            .call_method(
                Some(LOGIND),
                LOGIND_PATH,
                Some(MANAGER),
                "GetSession",
                &(id,),
            )
            .await?;
        let path: OwnedObjectPath = reply.body().deserialize()?;
        let header = reply.header();
        let logind = header.sender().ok_or(zbus::Error::MissingField)?;

        // Any program can send a signal straight to this one. zbus drops those
        // from other senders, but only when it knows the sender's unique name.
        let from_logind = || {
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(logind.clone())
        };
        let session = from_logind().path(path.clone()).build()?;
        let sleeps = from_logind()
            .path(LOGIND_PATH)
            .interface(MANAGER)
            .member("PrepareForSleep")
            .build()?;
        // Listening comes first, so a change in between isn't missed.
        let signals = MessageStream::for_match_rule(session, bus, None).await?;
        let sleeps = MessageStream::for_match_rule(sleeps, bus, None).await?;
        let locked = property(bus, path.as_str(), "LockedHint")
            .await?
            .try_into()?;
        Ok(Self {
            signals,
            sleeps,
            delay: delay_sleep(bus).await,
            logind: logind.to_string(),
            locked,
        })
    }
}

/// Asks logind to suspend the computer. It refuses while another program blocks
/// sleep, and nobody is there to answer a password prompt, so it doesn't ask.
pub async fn suspend() -> zbus::Result<()> {
    let bus = Connection::system().await?;
    let ask_for_password = false;
    bus.call_method(
        Some(LOGIND),
        LOGIND_PATH,
        Some(MANAGER),
        "Suspend",
        &(ask_for_password,),
    )
    .await?;
    Ok(())
}

/// Asks logind to wait for Stasis before any sleep.
async fn delay_sleep(bus: &Connection) -> Option<OwnedFd> {
    let request = ("sleep", "Stasis", "Lock the screen first", "delay");
    let reply = bus
        .call_method(
            Some(LOGIND),
            LOGIND_PATH,
            Some(MANAGER),
            "Inhibit",
            &request,
        )
        .await;
    match reply.and_then(|reply| reply.body().deserialize()) {
        Ok(delay) => Some(delay),
        Err(error) => {
            eprintln!(
                "logind: won't wait for Stasis before sleep, so the screen may lock too late: \
                 {error}"
            );
            None
        }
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

/// The next signal, or an error once the connection is gone.
async fn next(signals: &mut MessageStream) -> zbus::Result<Message> {
    poll_fn(|cx| Pin::new(&mut *signals).poll_next(cx))
        .await
        .unwrap_or_else(|| Err(zbus::Error::Failure("the system bus went away".into())))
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

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::Variant;

    fn session_signal(name: &str) -> Message {
        Message::signal("/session", SESSION, name)
            .build(&())
            .unwrap()
    }

    fn changed(property: &str, value: bool) -> Message {
        let changed = HashMap::from([(property, Variant::from(value))]);
        Message::signal("/session", PROPERTIES, "PropertiesChanged")
            .build(&(SESSION, changed, Vec::<&str>::new()))
            .unwrap()
    }

    #[test]
    fn only_lock_signals_and_the_hint_matter() {
        assert_eq!(event(&session_signal("Lock")), Some(Event::LockRequested));
        assert_eq!(event(&session_signal("Unlock")), None);
        for locked in [true, false] {
            let hint = Some(Event::LockedHint { locked });
            assert_eq!(event(&changed("LockedHint", locked)), hint);
        }
        assert_eq!(event(&changed("Active", true)), None);
    }
}
