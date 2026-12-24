//! Shows and closes notifications, without ever making Stasis wait for them.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;
use zbus::{Connection, Variant};

use crate::sources::bus;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// After this, the log says that the service doesn't answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// After this much longer, nobody waits for it any more.
const LONGEST: Duration = Duration::from_secs(60);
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
    /// as Stasis may start before it, and shows again if that restarts.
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
                log!(
                    Warn,
                    "{name}: trouble with the notification: {}",
                    crate::log::bus_error(&error)
                );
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

/// Shows a notification, and closes it once `closed` returns, which is when its
/// other half is dropped.
async fn look_after(
    name: &str,
    notification: Notification,
    mut closed: oneshot::Receiver<()>,
) -> zbus::Result<()> {
    // Some services close the notifications of a program that disconnects, so
    // the connection stays as long as the notification.
    let bus = Connection::session().await?;
    if let Lasts::For(time) = notification.lasts {
        let shown = show_patiently(name, &bus, SERVICE, &notification).await?;
        let _ = timeout(time, closed).await;
        shown.close(&bus).await;
        return Ok(());
    }

    // Listening comes first, so a start in between isn't missed.
    let mut owners = bus::owners(&bus, SERVICE).await?;
    // The bus may start a service for this name.
    let mut service = SERVICE.to_owned();
    loop {
        let shown = show_patiently(name, &bus, &service, &notification).await;
        if let Err(error) = &shown {
            log!(
                Warn,
                "{name}: can't show a notification yet: {}",
                crate::log::bus_error(error)
            );
        }
        // Another service knows nothing of this notification. From here on it
        // is asked directly: by name, one that crashes would start forever.
        service = loop {
            let owner = tokio::select! {
                change = bus::next(&mut owners) => bus::new_owner(&change?)?,
                _ = &mut closed => {
                    if let Ok(shown) = shown {
                        shown.close(&bus).await;
                    }
                    return Ok(());
                }
            };
            let has_it = shown.as_ref().is_ok_and(|shown| shown.service == owner);
            if !owner.is_empty() && !has_it {
                break owner;
            }
        };
    }
}

struct Shown {
    /// The service itself: after a restart, the same number could belong to
    /// another notification.
    service: String,
    id: u32,
}

impl Shown {
    async fn close(self, bus: &Connection) {
        let service = Some(&*self.service);
        // An error means that it is gone already.
        let _ = bus
            .call_method(
                service,
                PATH,
                Some(SERVICE),
                "CloseNotification",
                &(self.id,),
            )
            .await;
    }
}

/// Waits long for an answer, so that a notification that shows late can still
/// be closed, but not forever.
async fn show_patiently(
    name: &str,
    bus: &Connection,
    service: &str,
    notification: &Notification,
) -> zbus::Result<Shown> {
    let mut shown = Box::pin(show(bus, service, notification));
    if let Ok(reply) = timeout(PATIENCE, &mut shown).await {
        return reply;
    }
    log!(Warn, "{name}: the notification service doesn't answer");
    let gave_up = |_| zbus::Error::Failure("the notification service never answered".into());
    timeout(LONGEST, shown).await.map_err(gave_up)?
}

async fn show(bus: &Connection, service: &str, notification: &Notification) -> zbus::Result<Shown> {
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
    let reply = bus
        .call_method(Some(service), PATH, Some(SERVICE), "Notify", &request)
        .await?;
    let header = reply.header();
    let service = header.sender().ok_or(zbus::Error::MissingField)?;
    Ok(Shown {
        service: service.to_string(),
        id: reply.body().deserialize()?,
    })
}
