//! Listens to UPower for the power source and the lid.

use std::collections::HashMap;

use tokio::sync::mpsc::UnboundedSender;
use zbus::{Connection, OwnedVariant};

use super::bus::{self, Heard};
use crate::config::Power;

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// Without an answer the last power source stands.
    pub power: Option<Power>,
    /// Without a lid there must be nothing to hold the clock.
    pub closed: Option<bool>,
}

pub async fn watch(power: UnboundedSender<Reading>) {
    if let Err(error) = listen(&power).await {
        log!(
            Warn,
            "power: the system bus isn't available, so Stasis can't follow the power source \
             or the lid: {error}"
        );
        let _ = power.send(Reading::default());
    }
}

async fn listen(power: &UnboundedSender<Reading>) -> zbus::Result<()> {
    let (mut last, mut reachable) = (Reading::default(), true);
    let bus = Connection::system().await?;
    let read = || read(bus.clone());
    bus::follow(&bus, UPOWER, UPOWER_PATH, read, |heard| {
        let now = match heard {
            Heard::Answer(now) => {
                reachable = true;
                now
            }
            Heard::Trouble(error) => {
                if std::mem::take(&mut reachable) {
                    log!(
                        Warn,
                        "power: couldn't ask UPower about the power source or the lid: {error}"
                    );
                }
                Reading::default()
            }
            Heard::Gone => Reading::default(),
        };
        if last != now {
            last = now;
            // The receiver is only gone when Stasis stops.
            let _ = power.send(now);
        }
    })
    .await
}

async fn read(bus: Connection) -> zbus::Result<Reading> {
    // The lid and the power source can change together when docking.
    let reply = bus
        .call_method(
            Some(UPOWER),
            UPOWER_PATH,
            Some(bus::PROPERTIES),
            "GetAll",
            &(UPOWER,),
        )
        .await?;
    let properties: HashMap<String, OwnedVariant> = reply.body().deserialize()?;
    let flag = |name: &str| bool::try_from(properties.get(name)?).ok();
    let power = flag("OnBattery").map(|on| if on { Power::Battery } else { Power::Ac });
    let closed = flag("LidIsPresent")
        .filter(|present| *present)
        .and_then(|_| flag("LidIsClosed"));
    Ok(Reading { power, closed })
}
