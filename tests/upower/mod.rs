//! A pretend UPower on a system bus of its own. Needs `dbus-daemon`.

use std::collections::HashMap;
use std::future::poll_fn;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};

use futures_core::Stream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zbus::connection::Builder;
use zbus::message::Type;
use zbus::{Connection, MessageStream, Variant};

const UPOWER: &str = "org.freedesktop.UPower";
const PATH: &str = "/org/freedesktop/UPower";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Nothing on this bus can start or reach a real service.
const CONFIG: &str = r#"<busconfig>
  <type>session</type>
  <listen>unix:path=ADDRESS</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>"#;

pub enum Order {
    /// Changes the power source and says so.
    Battery(bool),
    /// Answers the next question with an error, after saying something changed.
    Fail,
    /// Says that something changed, this many times in a row.
    Repeat(usize),
    Stop,
    /// Starts again, on battery or not.
    Start(bool),
}

pub struct UPower {
    orders: UnboundedSender<Order>,
    bus: Child,
}

impl Drop for UPower {
    fn drop(&mut self) {
        let _ = self.bus.kill();
        let _ = self.bus.wait();
    }
}

impl UPower {
    /// Starts plugged in, on the bus at `socket`.
    pub fn start(socket: &Path) -> Self {
        let config = socket.with_extension("conf");
        let socket = socket.to_str().unwrap();
        std::fs::write(&config, CONFIG.replace("ADDRESS", socket)).unwrap();
        let bus = Command::new("dbus-daemon")
            .arg("--nofork")
            .arg(format!("--config-file={}", config.display()))
            .stderr(Stdio::null())
            .spawn()
            .expect("these tests need dbus-daemon");
        let (orders, received) = unbounded_channel();
        let (ready, is_ready) = std::sync::mpsc::channel();
        let upower = Self { orders, bus };
        let address = format!("unix:path={socket}");
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let bus = connect(&address).await;
                bus.request_name(UPOWER).await.unwrap();
                ready.send(()).unwrap();
                // An error means that the test is over.
                let _ = serve(&bus, received).await;
            });
        });
        is_ready.recv().expect("the pretend UPower didn't start");
        upower
    }

    pub fn order(&self, order: Order) {
        self.orders.send(order).unwrap();
    }
}

async fn connect(address: &str) -> Connection {
    for _ in 0..500 {
        if let Ok(bus) = Builder::address(address).build().await {
            return bus;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the bus didn't start");
}

async fn serve(bus: &Connection, mut orders: UnboundedReceiver<Order>) -> zbus::Result<()> {
    let mut messages = MessageStream::from(bus);
    let mut on_battery = false;
    let mut fail = false;
    let changed = async || {
        let changed = HashMap::<&str, Variant>::new();
        let body = (UPOWER, changed, ["OnBattery"]);
        bus.emit_signal(None::<&str>, PATH, PROPERTIES, "PropertiesChanged", &body)
            .await
    };
    loop {
        let message = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx));
        tokio::select! {
            Some(message) = message => {
                let message = message?;
                let header = message.header();
                if header.message_type() != Type::MethodCall {
                    continue;
                }
                if std::mem::take(&mut fail) {
                    let error = "org.freedesktop.DBus.Error.Failed";
                    bus.reply_error(&header, error, &"not now").await?;
                } else {
                    bus.reply(&header, &Variant::from(on_battery)).await?;
                }
            }
            Some(order) = orders.recv() => match order {
                Order::Battery(on) => {
                    on_battery = on;
                    changed().await?;
                }
                Order::Fail => {
                    fail = true;
                    changed().await?;
                }
                Order::Repeat(times) => for _ in 0..times {
                    changed().await?;
                },
                Order::Stop => {
                    bus.release_name(UPOWER).await?;
                }
                Order::Start(on) => {
                    on_battery = on;
                    bus.request_name(UPOWER).await?;
                }
            },
            else => return Ok(()),
        }
    }
}
