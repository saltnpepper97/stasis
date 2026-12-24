//! Listens to UPower for whether the computer runs on battery.

use tokio::sync::mpsc::UnboundedSender;
use zbus::message::Type;
use zbus::{Connection, MatchRule, MessageStream};

use super::bus::{self, PROPERTIES};
use crate::config::Power;

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";

/// Sends the power source, and then every change, until UPower or the bus is
/// out of reach. The last one stands after that.
pub async fn watch(power: UnboundedSender<Power>) {
    if let Err(error) = listen(&power).await {
        eprintln!(
            "power: UPower isn't available, so Stasis doesn't notice when you plug in or \
             unplug: {error}"
        );
    }
}

async fn listen(power: &UnboundedSender<Power>) -> zbus::Result<()> {
    let bus = Connection::system().await?;
    // Listening comes first, so a change in between isn't missed.
    let mut owners = bus::owners(&bus, UPOWER).await?;
    let changes = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(UPOWER)
        .path(UPOWER_PATH)
        .interface(PROPERTIES)
        .member("PropertiesChanged")
        .build()?;
    let mut changes = MessageStream::for_match_rule(changes, &bus, None).await?;

    let mut last = None;
    loop {
        // Any program can send a signal straight to this one, so a signal is
        // only a reason to ask UPower itself.
        let on_battery = bus::property(&bus, UPOWER, UPOWER_PATH, UPOWER, "OnBattery").await?;
        let now = if on_battery.try_into()? {
            Power::Battery
        } else {
            Power::Ac
        };
        if last != Some(now) {
            last = Some(now);
            let _ = power.send(now);
        }
        tokio::select! {
            change = bus::next(&mut changes) => drop(change?),
            started = started(&mut owners) => started?,
        }
    }
}

/// Waits until UPower starts again. Asking while it is gone would start it
/// each time it stops.
async fn started(owners: &mut MessageStream) -> zbus::Result<()> {
    while bus::new_owner(&bus::next(owners).await?)?.is_empty() {}
    Ok(())
}
