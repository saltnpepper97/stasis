//! Lets apps ask Stasis itself to keep the computer awake, with
//! `org.freedesktop.ScreenSaver`. If another program offers that already,
//! Stasis stands in line for it, and listens to what apps ask there.

use std::collections::HashSet;
use std::future::pending;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use zbus::message::{Flags, Type};
use zbus::{Connection, Message, MessageStream};

use super::bus::{self, BUS, BUS_PATH};
use super::overheard::{Listener, Overheard};
use crate::manager::{Event, Holder, Source};

pub const SERVICE: &str = "org.freedesktop.ScreenSaver";

/// Lets a desktop that starts later take over, and waits until it leaves.
const ALLOW_REPLACEMENT: u32 = 1;

/// A broken app must not fill the memory. More would change nothing, as one is
/// enough to keep the computer awake.
pub const MOST: usize = 100;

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

pub struct Request {
    /// What the app ends it with.
    pub cookie: u32,
    /// Its name on the bus, which it has as long as it is connected.
    pub client: String,
    pub holder: Holder,
    /// The bus name of the program that gave the number.
    pub answered_by: String,
}

struct Requests {
    list: Vec<Request>,
    /// The bus name of Stasis.
    me: String,
    last_cookie: u32,
    /// Whether apps that ask reach Stasis, and not another program.
    is_ours: bool,
}

async fn serve(send: &impl Fn(Vec<Holder>)) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    let mut listener = match Listener::start().await {
        Ok(listener) => Some(listener),
        Err(error) => {
            log!("apps: can't hear what apps ask of other programs: {error}");
            None
        }
    };
    // Listening comes first: a request may follow the name at once.
    let mut messages = MessageStream::from(&bus);
    let ask = (SERVICE, ALLOW_REPLACEMENT);
    bus.call_method(Some(BUS), BUS_PATH, Some(BUS), "RequestName", &ask)
        .await?;

    let (gone, mut left) = unbounded_channel();
    let mut requests = Requests {
        list: Vec::new(),
        me: bus
            .unique_name()
            .map(ToString::to_string)
            .unwrap_or_default(),
        last_cookie: 0,
        is_ours: false,
    };
    // Until they leave the bus, even with nothing left to ask. Stopping halfway
    // can leave the bus listening for nothing, and it allows only so much.
    let mut watched: HashSet<String> = HashSet::new();
    loop {
        // Nothing here waits for an answer, as the bus stops reading when too
        // many messages are left.
        let overheard = async {
            match &mut listener {
                Some(listener) => listener.next().await,
                None => pending().await,
            }
        };
        let changed = tokio::select! {
            message = bus::next(&mut messages) => requests.hear(&bus, &message?).await?,
            news = overheard => match news {
                Ok(news) => requests.overhear(news),
                Err(error) => {
                    log!("apps: no longer hears what apps ask of other programs: {error}");
                    listener = None;
                    requests.overhear(Overheard::Owner(String::new()))
                }
            },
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
                let me = self.me.clone();
                Ok(!self.is_ours && self.end(|request| request.answered_by == me))
            }
            _ => Ok(false),
        }
    }

    /// Returns whether the list changed. What Stasis itself answered is known
    /// already, and may be newer than what the listener says.
    fn overhear(&mut self, news: Overheard) -> bool {
        let me = self.me.clone();
        match news {
            Overheard::Added(request) => {
                let is_new = request.answered_by != me && self.list.len() < MOST;
                if is_new {
                    self.list.push(request);
                }
                is_new
            }
            Overheard::Ended { client, cookie } => self.end(|request| {
                request.answered_by != me && request.client == client && request.cookie == cookie
            }),
            Overheard::Owner(owner) => {
                self.end(|request| request.answered_by != me && request.answered_by != owner)
            }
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
                    answered_by: self.me.clone(),
                });
                Ok(Answer::Added(self.last_cookie))
            }
            "UnInhibit" => {
                let Ok(cookie) = call.body().deserialize::<u32>() else {
                    return Err(("InvalidArgs", "UnInhibit needs the number from Inhibit"));
                };
                let me = self.me.clone();
                if self.end(|request| {
                    request.answered_by == me
                        && request.cookie == cookie
                        && request.client == client
                }) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_owner_ends_only_what_others_answered() {
        let request = |answered_by: &str| Request {
            cookie: 1,
            client: ":1.5".into(),
            holder: Holder::default(),
            answered_by: answered_by.into(),
        };
        let mut requests = Requests {
            list: vec![request("me"), request("desktop")],
            me: "me".into(),
            last_cookie: 1,
            is_ours: true,
        };
        assert!(!requests.overhear(Overheard::Owner("desktop".into())));
        assert!(requests.overhear(Overheard::Owner(String::new())));
        // Stasis hears first-hand when it loses its own.
        assert_eq!(requests.list.len(), 1);
        assert_eq!(requests.list[0].answered_by, "me");
    }
}
