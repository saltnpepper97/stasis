//! Asks logind which programs want the computer not to go idle.

use tokio::sync::mpsc::UnboundedSender;
use zbus::Connection;

use super::bus::{self, Heard};
use super::logind::{LOGIND, LOGIND_PATH, MANAGER};
use crate::manager::{Blocks, Event, Holder, Source};

/// As logind lists them: what, who, why, mode, user and process.
type Inhibitor = (String, String, String, String, u32, u32);

/// Sends the full list, and then every new one, until the bus is out of reach.
pub async fn watch(events: UnboundedSender<Event>) {
    let send = |holders| {
        // The receiver is only gone when Stasis stops.
        let _ = events.send(Event::Holds {
            source: Source::Logind,
            holders,
        });
    };
    if let Err(error) = listen(&send).await {
        log!(
            Warn,
            "logind: not available, so Stasis can't tell which programs want to hold off \
             suspend: {}",
            crate::log::bus_error(&error)
        );
    }
    send(Vec::new());
}

async fn listen(send: &impl Fn(Vec<Holder>)) -> zbus::Result<()> {
    let bus = Connection::system().await?;
    let mut reachable = true;
    let list = || list(bus.clone());
    bus::follow(&bus, LOGIND, LOGIND_PATH, list, |heard| {
        // What nobody can take back must not keep the computer awake.
        send(match heard {
            Heard::Answer(holders) => {
                reachable = true;
                holders
            }
            Heard::Trouble(error) => {
                if std::mem::take(&mut reachable) {
                    log!(
                        Warn,
                        "logind: couldn't ask which programs want to hold off suspend: {}",
                        crate::log::bus_error(&error)
                    );
                }
                Vec::new()
            }
            Heard::Gone => Vec::new(),
        });
    })
    .await
}

async fn list(bus: Connection) -> zbus::Result<Vec<Holder>> {
    let service = Some(LOGIND);
    let reply = bus
        .call_method(service, LOGIND_PATH, Some(MANAGER), "ListInhibitors", &())
        .await?;
    let inhibitors: Vec<Inhibitor> = reply.body().deserialize()?;
    Ok(inhibitors.into_iter().filter_map(holder).collect())
}

/// Only what blocks idle matters here. logind itself refuses to suspend while
/// something blocks sleep.
fn holder((what, who, why, mode, _, _): Inhibitor) -> Option<Holder> {
    let blocks_idle =
        what.split(':').any(|what| what == "idle") && matches!(&*mode, "block" | "block-weak");
    blocks_idle.then(|| Holder::new(&who, &why, Blocks::Suspend))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_those_that_block_idle_count() {
        let named = |what: &str, mode: &str| {
            let text = |text: &str| text.to_owned();
            holder((text(what), text("app"), text(""), text(mode), 0, 1))
        };
        let app = Some(Holder {
            name: Some("app".into()),
            reason: None,
            blocks: Blocks::Suspend,
        });
        assert_eq!(named("idle", "block"), app);
        assert_eq!(named("sleep:idle", "block-weak"), app);
        assert_eq!(named("idle", "delay"), None);
        assert_eq!(named("idle", "blocked"), None);
        assert_eq!(named("sleep", "block"), None);
        assert_eq!(named("handle-lid-switch", "block"), None);
    }
}
