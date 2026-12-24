//! Shows and closes notifications, without ever making Stasis wait for them.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::timeout;
use zbus::{Connection, Variant};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// A service that takes longer is as good as none.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub struct Notification {
    pub message: String,
    pub icon: String,
    /// It goes away by itself after this, even without Stasis.
    pub lasts: Duration,
}

enum Order {
    Show(String, Notification),
    Close(String),
}

/// Carries out orders one after another in the background, so a notification
/// is never closed before it shows.
pub struct Notifier {
    orders: UnboundedSender<Order>,
}

impl Notifier {
    pub fn start() -> Self {
        let (orders, received) = unbounded_channel();
        tokio::spawn(carry_out(received));
        Self { orders }
    }

    /// Shows a notification under a name to close it by.
    pub fn show(&self, name: String, notification: Notification) {
        // The receiver is only gone when Stasis stops.
        let _ = self.orders.send(Order::Show(name, notification));
    }

    pub fn close(&self, name: String) {
        let _ = self.orders.send(Order::Close(name));
    }
}

async fn carry_out(mut orders: UnboundedReceiver<Order>) {
    // Some services close the notifications of a program that disconnects.
    let mut bus = None;
    let mut shown = HashMap::new();
    while let Some(order) = orders.recv().await {
        match order {
            Order::Show(name, notification) => match within(show(&mut bus, notification)).await {
                Ok(id) => {
                    shown.insert(name, id);
                }
                Err(error) => {
                    bus = None;
                    eprintln!("{name}: couldn't show the warning: {error}");
                }
            },
            Order::Close(name) => {
                if let (Some(id), Some(bus)) = (shown.remove(&name), &bus) {
                    // An error means that it is gone already.
                    let _ = within(close(bus, id)).await;
                }
            }
        }
    }
}

async fn within<T>(call: impl Future<Output = zbus::Result<T>>) -> Result<T, String> {
    match timeout(PATIENCE, call).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err("the notification service didn't answer".into()),
    }
}

async fn show(bus: &mut Option<Connection>, notification: Notification) -> zbus::Result<u32> {
    let bus = match bus {
        Some(bus) => bus,
        None => bus.insert(Connection::session().await?),
    };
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
    let reply = bus
        .call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &request)
        .await?;
    reply.body().deserialize()
}

async fn close(bus: &Connection, id: u32) -> zbus::Result<()> {
    bus.call_method(
        Some(SERVICE),
        PATH,
        Some(SERVICE),
        "CloseNotification",
        &(id,),
    )
    .await?;
    Ok(())
}
