//! What everything on the system and session bus shares.

use std::future::poll_fn;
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
