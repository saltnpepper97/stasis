//! Lets apps ask Stasis itself to keep the computer awake, with
//! `org.freedesktop.ScreenSaver`. If another program offers that already,
//! Stasis stands in line for it.

use std::collections::HashMap;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use zbus::message::Type;
use zbus::{Connection, Message, MessageStream};

use super::bus::{self, BUS};
use crate::manager::{Event, Holder, Source};

const SERVICE: &str = "org.freedesktop.ScreenSaver";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// Lets a desktop that starts later take over, and waits until it leaves.
const ALLOW_REPLACEMENT: u32 = 1;
const IN_LINE: u32 = 2;

/// Sends the full list on every change, until the bus is out of reach.
pub async fn watch(events: UnboundedSender<Event>) {
    let send = |holders| {
        // The receiver is only gone when Stasis stops.
        let _ = events.send(Event::Holds {
            source: Source::App,
            holders,
        });
    };
    if let Err(error) = serve(&send).await {
        log!("apps: the session bus isn't available, so apps can't ask Stasis to wait: {error}");
    }
    send(Vec::new());
}

struct Request {
    /// What the app ends it with.
    cookie: u32,
    /// Its name on the bus, which it has as long as it is connected.
    client: String,
    holder: Holder,
}

async fn serve(send: &impl Fn(Vec<Holder>)) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    // Listening comes first: a request may follow the name at once.
    let mut messages = MessageStream::from(&bus);
    let ask = (SERVICE, ALLOW_REPLACEMENT);
    let reply = bus
        .call_method(Some(BUS), BUS_PATH, Some(BUS), "RequestName", &ask)
        .await?;
    if reply.body().deserialize::<u32>()? == IN_LINE {
        log!("apps: another program answers {SERVICE}, so Stasis doesn't hear what apps ask there");
    }

    let (gone, mut left) = unbounded_channel();
    let mut requests: Vec<Request> = Vec::new();
    let mut watched: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut last_cookie = 0_u32;
    loop {
        // Nothing here waits for an answer, as the bus stops reading when too
        // many messages are left.
        tokio::select! {
            message = bus::next(&mut messages) => {
                let message = message?;
                match message.header().message_type() {
                    Type::MethodCall => {
                        let next = last_cookie.checked_add(1).unwrap_or(1);
                        match answer(&bus, &message, next, &mut requests).await? {
                            Changed::Not => continue,
                            Changed::Added => last_cookie = next,
                            Changed::Removed => {}
                        }
                    }
                    // The apps have to ask the new one now.
                    Type::Signal if lost_name(&message) => requests.clear(),
                    _ => continue,
                }
            }
            Some(client) = left.recv() => requests.retain(|request| request.client != client),
        }

        watched.retain(|client, task| {
            let needed = requests.iter().any(|request| request.client == *client);
            if !needed {
                task.abort();
            }
            needed
        });
        for Request { client, .. } in &requests {
            watched.entry(client.clone()).or_insert_with(|| {
                let (bus, client, gone) = (bus.clone(), client.clone(), gone.clone());
                tokio::spawn(async move {
                    // Without a way to know, it must not hold anything off.
                    let _ = leaves(&bus, &client).await;
                    let _ = gone.send(client);
                })
            });
        }
        send(
            requests
                .iter()
                .map(|request| request.holder.clone())
                .collect(),
        );
    }
}

enum Changed {
    Not,
    Added,
    Removed,
}

async fn answer(
    bus: &Connection,
    call: &Message,
    cookie: u32,
    requests: &mut Vec<Request>,
) -> zbus::Result<Changed> {
    let header = call.header();
    let refuse = async |error: &str, text: &str| {
        let error = format!("org.freedesktop.DBus.Error.{error}");
        bus.reply_error(&header, error, &text).await?;
        Ok(Changed::Not)
    };
    let is_ours = header.interface().is_none_or(|name| name == SERVICE);
    let (Some(client), Some(member)) = (header.sender(), header.member()) else {
        return Ok(Changed::Not);
    };
    let client = client.to_string();
    match member.as_str() {
        "Inhibit" if is_ours => {
            let Ok((name, reason)) = call.body().deserialize::<(String, String)>() else {
                return refuse("InvalidArgs", "Inhibit needs a name and a reason").await;
            };
            let text = |text: String| (!text.is_empty()).then_some(text);
            let holder = Holder {
                name: text(name),
                reason: text(reason),
            };
            bus.reply(&header, &cookie).await?;
            requests.push(Request {
                cookie,
                client,
                holder,
            });
            Ok(Changed::Added)
        }
        "UnInhibit" if is_ours => {
            let Ok(cookie) = call.body().deserialize::<u32>() else {
                return refuse("InvalidArgs", "UnInhibit needs the number from Inhibit").await;
            };
            let ended = |request: &Request| request.cookie == cookie && request.client == client;
            let Some(place) = requests.iter().position(ended) else {
                return refuse("InvalidArgs", "you have no request with this number").await;
            };
            requests.remove(place);
            bus.reply(&header, &()).await?;
            Ok(Changed::Removed)
        }
        _ => refuse("UnknownMethod", "Stasis only offers Inhibit and UnInhibit").await,
    }
}

/// Whether another program took over. Only the bus itself can say so.
fn lost_name(signal: &Message) -> bool {
    let header = signal.header();
    header.sender().is_some_and(|sender| sender == BUS)
        && header.member().is_some_and(|member| member == "NameLost")
        && signal
            .body()
            .deserialize::<String>()
            .is_ok_and(|name| name == SERVICE)
}

/// Waits until a program is gone from the bus, however it ended.
async fn leaves(bus: &Connection, client: &str) -> zbus::Result<()> {
    // Listening comes first, so an end in between isn't missed.
    let mut owners = bus::owners(bus, client).await?;
    let reply = bus
        .call_method(Some(BUS), BUS_PATH, Some(BUS), "NameHasOwner", &(client,))
        .await?;
    if reply.body().deserialize()? {
        while !bus::new_owner(&bus::next(&mut owners).await?)?.is_empty() {}
    }
    Ok(())
}
