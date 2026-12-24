//! Lets apps ask Stasis itself to keep the computer awake, with
//! `org.freedesktop.ScreenSaver`. If another program offers that already,
//! Stasis stands in line for it, and listens to what apps ask there.

use std::collections::HashMap;
use std::future::pending;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use zbus::message::{Flags, Type};
use zbus::{Connection, Message, MessageStream};

use super::bus::{self, BUS, BUS_PATH};
use super::overheard::{Listener, Overheard};
use crate::manager::{Event, Holder, Source};

pub const SERVICE: &str = "org.freedesktop.ScreenSaver";

/// Lets a desktop that starts later take over, and waits until it leaves.
const ALLOW_REPLACEMENT: u32 = 1;

/// A broken app must not fill the memory. What a desktop took on has no limit,
/// as Stasis would forget something that still counts.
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
    /// The bus name of the program they reach, as far as it is known.
    owner: String,
}

/// What the bus was asked in the background.
enum Later {
    Gone(String),
    Owner(String),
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

    let mut owners = bus::owners(&bus, SERVICE).await?;

    let (sender, mut later) = unbounded_channel();
    let mut requests = Requests {
        list: Vec::new(),
        me: bus
            .unique_name()
            .map(ToString::to_string)
            .unwrap_or_default(),
        last_cookie: 0,
        is_ours: false,
        owner: String::new(),
    };
    // Dropping the sender ends the wait for an app to leave.
    let mut watched: HashMap<String, oneshot::Sender<()>> = HashMap::new();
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
                Ok(Overheard::Added(request)) => {
                    // The listener may be ahead of the news, or behind it.
                    if request.answered_by != requests.owner {
                        let (bus, sender) = (bus.clone(), sender.clone());
                        tokio::spawn(async move {
                            let owner = owner(&bus).await.unwrap_or_default();
                            let _ = sender.send(Later::Owner(owner));
                        });
                    }
                    requests.add(request)
                }
                Ok(Overheard::Ended { client, cookie, told }) => {
                    requests.end_elsewhere(&client, cookie, &told)
                }
                Err(error) => {
                    log!("apps: no longer hears what apps ask of other programs: {error}");
                    listener = None;
                    requests.answered_only_by(String::new())
                }
            },
            change = bus::next(&mut owners) => {
                requests.answered_only_by(bus::new_owner(&change?)?)
            }
            Some(news) = later.recv() => match news {
                Later::Gone(client) => requests.end(|request| request.client == client),
                Later::Owner(owner) => requests.answered_only_by(owner),
            },
        };
        if !changed {
            continue;
        }
        watched.retain(|client, _| {
            let mut left = requests.list.iter();
            left.any(|request| request.client == *client)
        });
        for Request { client, .. } in &requests.list {
            if watched.contains_key(client) {
                continue;
            }
            let (stop, stopped) = oneshot::channel();
            watched.insert(client.clone(), stop);
            let (bus, client, sender) = (bus.clone(), client.clone(), sender.clone());
            tokio::spawn(async move {
                let left = leaves(&bus, &client, stopped)
                    .await
                    .unwrap_or_else(|error| {
                        // Without a way to know, it must not hold anything off.
                        log!("apps: dropped a request, as its end could be missed: {error}");
                        true
                    });
                if left {
                    let _ = sender.send(Later::Gone(client));
                }
            });
        }
        // One is enough to keep the computer awake.
        let shown = requests.list.iter().take(MOST);
        let holders = shown.map(|request| request.holder.clone());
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

    /// Adds what another program answered. Returns whether the list changed, as
    /// what Stasis itself answered is known already.
    fn add(&mut self, request: Request) -> bool {
        let is_new = request.answered_by != self.me;
        if is_new {
            self.list.push(request);
        }
        is_new
    }

    /// An app told another program that it is done.
    fn end_elsewhere(&mut self, client: &str, cookie: u32, told: &str) -> bool {
        let me = self.me.clone();
        self.end(|request| {
            request.answered_by != me
                && (told == SERVICE || told == request.answered_by)
                && request.client == client
                && request.cookie == cookie
        })
    }

    /// Another program answers from now on, or none if it is empty. Stasis hears
    /// first-hand when that ends its own answers.
    fn answered_only_by(&mut self, owner: String) -> bool {
        let me = self.me.clone();
        self.owner.clone_from(&owner);
        self.end(|request| request.answered_by != me && request.answered_by != owner)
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

/// The program that answers now.
async fn owner(bus: &Connection) -> zbus::Result<String> {
    let ask = (SERVICE,);
    let reply = bus
        .call_method(Some(BUS), BUS_PATH, Some(BUS), "GetNameOwner", &ask)
        .await?;
    reply.body().deserialize()
}

/// Waits until a program is gone from the bus, however it ended. Returns false
/// if that no longer matters.
async fn leaves(
    bus: &Connection,
    client: &str,
    mut stopped: oneshot::Receiver<()>,
) -> zbus::Result<bool> {
    // Listening comes first, so an end in between isn't missed. Stopping halfway
    // through could leave the bus listening for nothing.
    let mut owners = bus::owners(bus, client).await?;
    let reply = bus
        .call_method(Some(BUS), BUS_PATH, Some(BUS), "NameHasOwner", &(client,))
        .await?;
    if !reply.body().deserialize()? {
        return Ok(true);
    }
    loop {
        tokio::select! {
            change = bus::next(&mut owners) => {
                if bus::new_owner(&change?)?.is_empty() {
                    return Ok(true);
                }
            }
            _ = &mut stopped => return Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same app asked Stasis and a desktop, and got the same number.
    fn requests() -> Requests {
        let request = |answered_by: &str| Request {
            cookie: 1,
            client: ":1.5".into(),
            holder: Holder::default(),
            answered_by: answered_by.into(),
        };
        Requests {
            list: vec![request("me"), request("desktop")],
            me: "me".into(),
            last_cookie: 1,
            is_ours: true,
            owner: String::new(),
        }
    }

    #[test]
    fn a_new_owner_ends_only_what_others_answered() {
        let mut requests = requests();
        assert!(!requests.answered_only_by("desktop".into()));
        assert!(requests.answered_only_by(String::new()));
        assert_eq!(requests.list.len(), 1);
        assert_eq!(requests.list[0].answered_by, "me");
    }

    #[test]
    fn an_app_ends_only_its_own_where_it_asked() {
        let mut requests = requests();
        assert!(!requests.end_elsewhere(":1.5", 1, ":1.9"));
        assert!(!requests.end_elsewhere(":1.6", 1, SERVICE));
        assert!(!requests.end_elsewhere(":1.5", 2, SERVICE));
        assert!(requests.end_elsewhere(":1.5", 1, "desktop"));
        assert!(!requests.end_elsewhere(":1.5", 1, SERVICE));
        assert_eq!(requests.list[0].answered_by, "me");
    }
}
