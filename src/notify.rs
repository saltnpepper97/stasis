//! Shows and closes notifications, without ever making Stasis wait for them.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;
use zbus::{Connection, Message, Variant};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// After this, the log says that the service doesn't answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long the last notifications may take to close when Stasis stops.
const GOODBYE: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
pub struct Notification {
    pub message: String,
    pub icon: String,
    /// It goes away by itself after this, even without Stasis.
    pub lasts: Duration,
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
    closed: oneshot::Receiver<()>,
) -> zbus::Result<()> {
    // Some services close the notifications of a program that disconnects, so
    // the connection stays as long as the notification.
    let bus = Connection::session().await?;
    let mut shown = Box::pin(show(&bus, notification));
    let reply = match timeout(PATIENCE, &mut shown).await {
        Ok(reply) => reply?,
        Err(_) => {
            eprintln!("{name}: the notification service doesn't answer");
            shown.await?
        }
    };
    let id: u32 = reply.body().deserialize()?;
    // Nothing is ever sent: it returns once the other half is dropped.
    let _ = closed.await;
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

async fn show(bus: &Connection, notification: Notification) -> zbus::Result<Message> {
    let Notification {
        message,
        icon,
        lasts,
    } = notification;
    let lasts = i32::try_from(lasts.as_millis()).unwrap_or(i32::MAX);
    // It means nothing any more once it is gone, so it needs no history.
    let hints = HashMap::from([("transient", Variant::from(true))]);
    let (replaces, body, actions) = (0_u32, "", Vec::<&str>::new());
    let request = (
        "Stasis", replaces, icon, message, body, actions, hints, lasts,
    );
    bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &request)
        .await
}
