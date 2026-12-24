//! Listens to UPower for whether the computer runs on battery.

use tokio::sync::mpsc::UnboundedSender;
use zbus::Connection;

use super::bus::{self, Heard};
use crate::config::Power;

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";

/// Sends the power source, and then every change, until the bus is out of
/// reach. While UPower doesn't answer, the last one stands.
pub async fn watch(power: UnboundedSender<Power>) {
    if let Err(error) = listen(&power).await {
        log!(
            Warn,
            "power: the system bus isn't available, so Stasis doesn't notice when you plug in \
             or unplug: {}",
            crate::log::bus_error(&error)
        );
    }
}

async fn listen(power: &UnboundedSender<Power>) -> zbus::Result<()> {
    let bus = Connection::system().await?;
    let (mut last, mut reachable) = (None, true);
    let read = || read(bus.clone());
    bus::follow(&bus, UPOWER, UPOWER_PATH, read, |heard| match heard {
        Heard::Answer(now) => {
            reachable = true;
            if last != Some(now) {
                last = Some(now);
                // The receiver is only gone when Stasis stops.
                let _ = power.send(now);
            }
        }
        Heard::Trouble(error) => {
            if std::mem::take(&mut reachable) {
                log!(
                    Warn,
                    "power: couldn't ask UPower, so Stasis may not notice when you plug in or \
                     unplug: {}",
                    crate::log::bus_error(&error)
                );
            }
        }
        Heard::Gone => {}
    })
    .await
}

async fn read(bus: Connection) -> zbus::Result<Power> {
    let on_battery = bus::property(&bus, UPOWER, UPOWER_PATH, UPOWER, "OnBattery").await?;
    Ok(if on_battery.try_into()? {
        Power::Battery
    } else {
        Power::Ac
    })
}
