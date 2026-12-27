//! Lets apps ask Stasis itself to keep the computer awake, with
//! `org.freedesktop.ScreenSaver`. If another program offers that already,
//! Stasis stands in line for it, and listens to what apps ask there. It also
//! listens to what they ask the desktop portal, as many Flatpak apps do, and a
//! session manager like GNOME's, if there is one.

mod overheard;
mod program;
mod requests;

use std::collections::HashMap;
use std::future::pending;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use zbus::{Connection, MessageStream};

use self::overheard::{Listener, Overheard, PORTAL, SESSION};
use self::requests::{MOST, Request, Requests, SERVICE};
use super::bus::{self, BUS, BUS_PATH};
use crate::manager::{Blocks, Event, Holder, Source};

/// Lets a desktop that starts later take over, and waits until it leaves.
const ALLOW_REPLACEMENT: u32 = 1;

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
        log!(
            Warn,
            "apps: the session bus isn't available, so apps can't ask Stasis to wait: {}",
            error
        );
    }
    send(Vec::new());
}

/// What the bus was asked in the background.
enum Later {
    Gone(String),
    /// An app and its name.
    Name(String, String),
    /// The program that offers a service, asked after the request with this
    /// number.
    Owner(&'static str, String, u64),
}

async fn serve(send: &impl Fn(Vec<Holder>)) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    let mut listener = match Listener::start().await {
        Ok(listener) => Some(listener),
        Err(error) => {
            log!(
                Warn,
                "apps: can't hear what apps ask of other programs: {}",
                error
            );
            None
        }
    };
    // Listening comes first: a request may follow the name at once.
    let mut messages = MessageStream::from(&bus);
    let ask = (SERVICE, ALLOW_REPLACEMENT);
    bus.call_method(Some(BUS), BUS_PATH, Some(BUS), "RequestName", &ask)
        .await?;

    let mut owners = bus::owners(&bus, SERVICE).await?;
    let mut portals = bus::owners(&bus, PORTAL).await?;
    let mut sessions = bus::owners(&bus, SESSION).await?;

    let (sender, mut later) = unbounded_channel();
    let me = bus.unique_name().map(ToString::to_string);
    let mut requests = Requests::new(me.unwrap_or_default());
    let ask_owner = |service, requests: &Requests| {
        let (bus, sender, number) = (bus.clone(), sender.clone(), requests.last_number);
        tokio::spawn(async move {
            // It is an error if there is none.
            let owner = owner(&bus, service).await.unwrap_or_default();
            let _ = sender.send(Later::Owner(service, owner, number));
        });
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
                    let (service, client) = (request.service, request.client.clone());
                    let is_nameless = request.holder.name.is_none();
                    let is_new = requests.add(request);
                    if is_new {
                        // Its program may have lost the service by now.
                        ask_owner(service, &requests);
                    }
                    if is_new && is_nameless {
                        let (bus, sender) = (bus.clone(), sender.clone());
                        tokio::spawn(async move {
                            if let Some(name) = program::name(&bus, &client).await {
                                let _ = sender.send(Later::Name(client, name));
                            }
                        });
                    }
                    is_new
                }
                Ok(Overheard::Ended { client, service, id, told }) => {
                    requests.end_elsewhere(&client, service, &id, &told)
                }
                Err(error) => {
                    log!(Warn, "apps: no longer hears what apps ask of other programs: {}", error);
                    listener = None;
                    let mut changed = false;
                    for service in [SERVICE, PORTAL, SESSION] {
                        changed |= requests.answered_only_by(service, "", u64::MAX);
                    }
                    changed
                }
            },
            // This may be old news, and the listener ahead of it.
            change = bus::next(&mut owners) => {
                change?;
                ask_owner(SERVICE, &requests);
                false
            }
            change = bus::next(&mut portals) => {
                change?;
                ask_owner(PORTAL, &requests);
                false
            }
            change = bus::next(&mut sessions) => {
                change?;
                ask_owner(SESSION, &requests);
                false
            }
            Some(news) = later.recv() => match news {
                Later::Gone(client) => requests.end(|request| request.client == client),
                Later::Name(client, name) => requests.name(&client, &name),
                Later::Owner(service, owner, number) => {
                    requests.answered_only_by(service, &owner, number)
                }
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
                        log!(
                            Warn,
                            "apps: dropped a request, as its end could be missed: {}",
                            error
                        );
                        true
                    });
                if left {
                    let _ = sender.send(Later::Gone(client));
                }
            });
        }
        // One is enough to keep the computer awake, so those that stop everything
        // come first.
        let mut holders: Vec<_> = requests.list.iter().map(|r| &r.holder).collect();
        holders.sort_by_key(|holder| holder.blocks == Blocks::Suspend);
        send(holders.into_iter().take(MOST).cloned().collect());
    }
}

/// The program that offers a service now.
async fn owner(bus: &Connection, service: &str) -> zbus::Result<String> {
    let ask = (service,);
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
