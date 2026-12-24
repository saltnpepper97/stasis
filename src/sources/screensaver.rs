//! Lets apps ask Stasis itself to keep the computer awake, with
//! `org.freedesktop.ScreenSaver`. If another program offers that already,
//! Stasis stands in line for it.

use std::collections::HashSet;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use zbus::message::{Flags, Type};
use zbus::{Connection, Message, MessageStream};

use super::bus::{self, BUS};
use crate::manager::{Event, Holder, Source};

const SERVICE: &str = "org.freedesktop.ScreenSaver";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// Lets a desktop that starts later take over, and waits until it leaves.
const ALLOW_REPLACEMENT: u32 = 1;
const IN_LINE: u32 = 2;

/// A broken app must not fill the memory. More would change nothing, as one is
/// enough to keep the computer awake.
const MOST: usize = 100;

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

#[derive(Default)]
struct Requests {
    list: Vec<Request>,
    last_cookie: u32,
    /// Whether apps that ask reach Stasis, and not another program.
    is_ours: bool,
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
    let mut requests = Requests::default();
    // Until they leave the bus, even with nothing left to ask. Stopping halfway
    // can leave the bus listening for nothing, and it allows only so much.
    let mut watched: HashSet<String> = HashSet::new();
    loop {
        // Nothing here waits for an answer, as the bus stops reading when too
        // many messages are left.
        let changed = tokio::select! {
            message = bus::next(&mut messages) => requests.hear(&bus, &message?).await?,
            Some(client) = left.recv() => {
                watched.remove(&client);
                requests.end(|request| request.client == client)
            }
        };
        if !changed {
            continue;
        }
        for Request { client, .. } in &requests.list {
            if watched.insert(client.clone()) {
                let (bus, client, gone) = (bus.clone(), client.clone(), gone.clone());
                tokio::spawn(async move {
                    // Without a way to know, it must not hold anything off.
                    if let Err(error) = leaves(&bus, &client).await {
                        log!("apps: dropped a request, as its end could be missed: {error}");
                    }
                    let _ = gone.send(client);
                });
            }
        }
        let holders = requests.list.iter().map(|request| request.holder.clone());
        send(holders.collect());
    }
}

impl Requests {
    /// Returns whether the list changed.
    async fn hear(&mut self, bus: &Connection, message: &Message) -> zbus::Result<bool> {
        let header = message.header();
        match header.message_type() {
            Type::MethodCall => match self.answer(message) {
                Ok(Answer::Added(cookie)) => bus.reply(&header, &cookie).await.map(|()| true),
                Ok(Answer::Ended) => bus.reply(&header, &()).await.map(|()| true),
                Err((error, text)) => {
                    let error = format!("org.freedesktop.DBus.Error.{error}");
                    bus.reply_error(&header, error, &text).await.map(|()| false)
                }
            },
            // Only the bus itself can say who has the name.
            Type::Signal if header.sender().is_some_and(|sender| sender == BUS) => {
                let name = message.body().deserialize::<String>();
                if name.is_ok_and(|name| name == SERVICE) {
                    self.is_ours = header
                        .member()
                        .is_some_and(|member| member == "NameAcquired");
                }
                // The apps have to ask the new one now.
                Ok(!self.is_ours && self.end(|_| true))
            }
            _ => Ok(false),
        }
    }

    fn answer(&mut self, call: &Message) -> Result<Answer, (&'static str, &'static str)> {
        let header = call.header();
        let unknown = ("UnknownMethod", "Stasis only offers Inhibit and UnInhibit");
        let (Some(client), Some(member)) = (header.sender(), header.member()) else {
            return Err(unknown);
        };
        if header.interface().is_some_and(|name| name != SERVICE) {
            return Err(unknown);
        }
        let client = client.as_str();
        match member.as_str() {
            "Inhibit" => {
                let Ok((name, reason)) = call.body().deserialize::<(String, String)>() else {
                    return Err(("InvalidArgs", "Inhibit needs a name and a reason"));
                };
                if !self.is_ours {
                    return Err(("Failed", "another program answers this now"));
                }
                // Without the number, the app could never end it.
                if header.primary().flags().contains(Flags::NO_REPLY_EXPECTED) {
                    return Err((
                        "InvalidArgs",
                        "Inhibit needs a caller that waits for the number",
                    ));
                }
                if self.list.len() >= MOST {
                    return Err(("LimitsExceeded", "too many requests"));
                }
                self.last_cookie = self.last_cookie.checked_add(1).unwrap_or(1);
                self.list.push(Request {
                    cookie: self.last_cookie,
                    client: client.to_owned(),
                    holder: Holder::new(&name, &reason),
                });
                Ok(Answer::Added(self.last_cookie))
            }
            "UnInhibit" => {
                let Ok(cookie) = call.body().deserialize::<u32>() else {
                    return Err(("InvalidArgs", "UnInhibit needs the number from Inhibit"));
                };
                if self.end(|request| request.cookie == cookie && request.client == client) {
                    Ok(Answer::Ended)
                } else {
                    Err(("InvalidArgs", "you have no request with this number"))
                }
            }
            _ => Err(unknown),
        }
    }

    /// Returns whether there was such a request.
    fn end(&mut self, which: impl Fn(&Request) -> bool) -> bool {
        let before = self.list.len();
        self.list.retain(|request| !which(request));
        self.list.len() < before
    }
}

enum Answer {
    Added(u32),
    Ended,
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
