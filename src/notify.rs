//! Shows and closes notifications, without ever making Stasis wait for them.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;
use zbus::{Connection, Message, MessageStream, Variant};

use crate::sources::bus;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// After this, the log says that the service doesn't answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long the last notifications may take to close when Stasis stops.
const GOODBYE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    /// Plain text.
    pub body: String,
    pub icon: String,
    pub lasts: Lasts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lasts {
    For(Duration),
    /// Until it is closed. Waits for a notification service if there is none,
    /// as Stasis may start before it.
    UntilClosed,
}

/// Each notification has a task of its own, so trouble with one never touches
/// another.
#[derive(Default)]
pub struct Notifier {
    /// Those that show or are about to. Dropping one closes it.
    open: HashMap<String, oneshot::Sender<()>>,
    tasks: JoinSet<()>,
}

impl Notifier {
    /// Shows a notification under a name to close it by.
    pub fn show(&mut self, name: String, notification: Notification) {
        while self.tasks.try_join_next().is_some() {}
        let (open, closed) = oneshot::channel();
        self.open.insert(name.clone(), open);
        self.tasks.spawn(async move {
            if let Err(error) = look_after(&name, notification, closed).await {
                eprintln!("{name}: trouble with the notification: {error}");
            }
        });
    }

    pub fn close(&mut self, name: &str) {
        self.open.remove(name);
    }

    /// Closes all of them, as nobody would do so later.
    pub async fn stop(mut self) {
        self.open.clear();
        let closed = async { while self.tasks.join_next().await.is_some() {} };
        let _ = timeout(GOODBYE, closed).await;
    }
}

/// Shows a notification, and closes it once `closed` returns. However late the
/// service answers, it doesn't stay open.
async fn look_after(
    name: &str,
    notification: Notification,
    mut closed: oneshot::Receiver<()>,
) -> zbus::Result<()> {
    // Some services close the notifications of a program that disconnects, so
    // the connection stays as long as the notification.
    let bus = Connection::session().await?;
    // Nothing is ever sent to `closed`: it returns once the other half is
    // dropped.
    let reply = match notification.lasts {
        Lasts::For(_) => show_patiently(name, &bus, &notification).await?,
        Lasts::UntilClosed => {
            // Listening comes first, so a start in between isn't missed.
            let mut owners = bus::owners(&bus, SERVICE).await?;
            loop {
                match show_patiently(name, &bus, &notification).await {
                    Ok(reply) => break reply,
                    Err(error) => eprintln!("{name}: can't show a notification yet: {error}"),
                }
                tokio::select! {
                    started = started(&mut owners) => started?,
                    _ = &mut closed => return Ok(()),
                }
            }
        }
    };
    let id: u32 = reply.body().deserialize()?;
    match notification.lasts {
        Lasts::For(time) => {
            let _ = timeout(time, closed).await;
        }
        Lasts::UntilClosed => {
            let _ = closed.await;
        }
    }
    // After a restart, the same number could belong to another notification.
    let header = reply.header();
    let service = header.sender().ok_or(zbus::Error::MissingField)?;
    // An error means that it is gone already.
    let _ = bus
        .call_method(
            Some(service),
            PATH,
            Some(SERVICE),
            "CloseNotification",
            &(id,),
        )
        .await;
    Ok(())
}

async fn started(owners: &mut MessageStream) -> zbus::Result<()> {
    while bus::new_owner(&bus::next(owners).await?)?.is_empty() {}
    Ok(())
}

/// Waits for an answer however long it takes, but says so in the log.
async fn show_patiently(
    name: &str,
    bus: &Connection,
    notification: &Notification,
) -> zbus::Result<Message> {
    let mut shown = Box::pin(show(bus, notification));
    if let Ok(reply) = timeout(PATIENCE, &mut shown).await {
        return reply;
    }
    eprintln!("{name}: the notification service doesn't answer");
    shown.await
}

async fn show(bus: &Connection, notification: &Notification) -> zbus::Result<Message> {
    let Notification {
        title,
        body,
        icon,
        lasts,
    } = notification;
    // The body can have markup, and this is plain text.
    let body = body
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let (transient, lasts) = match lasts {
        Lasts::For(time) => (true, i32::try_from(time.as_millis()).unwrap_or(i32::MAX)),
        Lasts::UntilClosed => (false, 0),
    };
    // Those that end by themselves mean nothing later, so they need no history.
    let hints = HashMap::from([("transient", Variant::from(transient))]);
    let (replaces, actions) = (0_u32, Vec::<&str>::new());
    let request = ("Stasis", replaces, icon, title, body, actions, hints, lasts);
    bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &request)
        .await
}
