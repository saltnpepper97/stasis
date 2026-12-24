//! What everything on the system and session bus shares.

use std::future::{pending, poll_fn};
use std::pin::Pin;

use futures_core::Stream;
use zbus::message::Type;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedVariant};

pub const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BUS: &str = "org.freedesktop.DBus";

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

/// Asks a service something, and again whenever its properties change or it
/// starts, until the bus is out of reach.
pub async fn follow<T, F: Future<Output = zbus::Result<T>>>(
    bus: &Connection,
    service: &'static str,
    path: &'static str,
    ask: impl Fn() -> F,
    mut hear: impl FnMut(zbus::Result<T>),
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
    loop {
        if again && question.is_none() {
            question = Some(Box::pin(ask()));
            again = false;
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
                question = None;
                hear(answer);
            }
            // Any program can send a signal straight to this one, so a signal
            // is only a reason to ask the service itself.
            change = next(&mut changes) => {
                change?;
                again = true;
            }
            // Asking while it is gone would start it each time it stops.
            change = next(&mut owners) => {
                again |= !new_owner(&change?)?.is_empty();
            }
        }
    }
}
