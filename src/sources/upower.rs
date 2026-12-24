//! Listens to UPower for whether the computer runs on battery.

use std::future::pending;

use tokio::sync::mpsc::UnboundedSender;
use zbus::message::Type;
use zbus::{Connection, MatchRule, MessageStream};

use super::bus::{self, PROPERTIES};
use crate::config::Power;

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";

/// Sends the power source, and then every change, until the bus is out of
/// reach. While UPower doesn't answer, the last one stands.
pub async fn watch(power: UnboundedSender<Power>) {
    if let Err(error) = listen(&power).await {
        eprintln!(
            "power: the system bus isn't available, so Stasis doesn't notice when you plug in \
             or unplug: {error}"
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
    let mut reachable = true;
    let mut question = None;
    let mut ask = true;
    loop {
        if ask && question.is_none() {
            question = Some(Box::pin(read(&bus)));
            ask = false;
        }
        let answer = async {
            match &mut question {
                Some(question) => question.await,
                None => pending().await,
            }
        };
        // Signals have to be taken in while waiting for an answer. zbus stops
        // reading when too many are left, and then the answer can't come.
        tokio::select! {
            answer = answer => {
                question = None;
                if let Err(error) = &answer && reachable {
                    eprintln!(
                        "power: couldn't ask UPower, so Stasis may not notice when you plug in \
                         or unplug: {error}"
                    );
                }
                reachable = answer.is_ok();
                if let Ok(now) = answer && last != Some(now) {
                    last = Some(now);
                    let _ = power.send(now);
                }
            }
            // Any program can send a signal straight to this one, so a signal
            // is only a reason to ask UPower itself.
            change = bus::next(&mut changes) => {
                change?;
                ask = true;
            }
            // Asking while it is gone would start it each time it stops.
            change = bus::next(&mut owners) => {
                ask |= !bus::new_owner(&change?)?.is_empty();
            }
        }
    }
}

async fn read(bus: &Connection) -> zbus::Result<Power> {
    let on_battery = bus::property(bus, UPOWER, UPOWER_PATH, UPOWER, "OnBattery").await?;
    Ok(if on_battery.try_into()? {
        Power::Battery
    } else {
        Power::Ac
    })
}
