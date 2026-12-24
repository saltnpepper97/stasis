//! What everything on the system and session bus shares.

use std::future::{pending, poll_fn};
use std::pin::Pin;
use std::time::Duration;

use futures_core::Stream;
use tokio::time::{Instant, sleep_until};
use zbus::message::Type;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedVariant};

pub const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
pub const BUS: &str = "org.freedesktop.DBus";
pub const BUS_PATH: &str = "/org/freedesktop/DBus";

pub async fn property(
    bus: &Connection,
    service: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> zbus::Result<OwnedVariant> {
    let request = (interface, name);
    let reply = bus
        .call_method(Some(service), path, Some(PROPERTIES), "Get", &request)
        .await?;
    reply.body().deserialize()
}

/// Hears when a service starts, stops or restarts.
pub async fn owners(bus: &Connection, service: &str) -> zbus::Result<MessageStream> {
    let owners = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS)
        .interface(BUS)
        .member("NameOwnerChanged")
        .arg(0, service)
        .build()?;
    MessageStream::for_match_rule(owners, bus, None).await
}

/// The bus name that a service has now. Empty if it stopped.
pub fn new_owner(change: &Message) -> zbus::Result<String> {
    let (_, _, owner): (String, String, String) = change.body().deserialize()?;
    Ok(owner)
}

/// The next signal, or an error once the connection is gone.
pub async fn next(signals: &mut MessageStream) -> zbus::Result<Message> {
    poll_fn(|cx| Pin::new(&mut *signals).poll_next(cx))
        .await
        .unwrap_or_else(|| Err(zbus::Error::Failure("the bus went away".into())))
}

/// How long to wait for an answer before that counts as trouble.
const PATIENCE: Duration = Duration::from_secs(5);

pub enum Heard<T> {
    Answer(T),
    /// There is no answer, or not yet. A late one still comes.
    Trouble(zbus::Error),
    /// The service stopped.
    Gone,
}

/// Asks a service something, and again whenever its properties change or it
/// starts, until the bus is out of reach.
pub async fn follow<T, F: Future<Output = zbus::Result<T>>>(
    bus: &Connection,
    service: &'static str,
    path: &'static str,
    ask: impl Fn() -> F,
    mut hear: impl FnMut(Heard<T>),
) -> zbus::Result<()> {
    // Listening comes first, so a change in between isn't missed.
    let mut owners = owners(bus, service).await?;
    let changes = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(service)
        .path(path)
        .interface(PROPERTIES)
        .member("PropertiesChanged")
        .build()?;
    let mut changes = MessageStream::for_match_rule(changes, bus, None).await?;

    let mut question = None;
    let mut again = true;
    let mut patience = None;
    loop {
        if again && question.is_none() {
            question = Some(Box::pin(ask()));
            again = false;
            patience = Some(Instant::now() + PATIENCE);
        }
        let answer = async {
            match &mut question {
                Some(question) => question.await,
                None => pending().await,
            }
        };
        // Signals have to be taken in while waiting for an answer. zbus stops
        // reading when too many are left, and then the answer can't come.
        tokio::select! {
            answer = answer => {
                (question, patience) = (None, None);
                hear(answer.map_or_else(Heard::Trouble, Heard::Answer));
            }
            () = until(patience) => {
                patience = None;
                hear(Heard::Trouble(zbus::Error::Failure("no answer".into())));
            }
            // Any program can send a signal straight to this one, so a signal
            // is only a reason to ask the service itself.
            change = next(&mut changes) => {
                change?;
                again = true;
            }
            // Asking while it is gone would start it each time it stops.
            change = next(&mut owners) => {
                let (_, old, new): (String, String, String) = change?.body().deserialize()?;
                if !old.is_empty() {
                    // A reply from the old service may never come, or tell us
                    // something that is no longer true.
                    (question, patience) = (None, None);
                    hear(Heard::Gone);
                }
                again = !new.is_empty();
            }
        }
    }
}

async fn until(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time).await,
        None => pending().await,
    }
}
