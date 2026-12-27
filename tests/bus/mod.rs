//! A bus of its own, with a pretend UPower, logind and notification service.
//! Needs `dbus-daemon`.

use std::collections::HashMap;
use std::future::poll_fn;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};

use futures_core::Stream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use zbus::connection::Builder;
use zbus::message::Type;
use zbus::{Connection, MessageStream, Variant};

const UPOWER: &str = "org.freedesktop.UPower";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const LOGIND: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/UPower";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Nothing on this bus can start or reach a real service. A test can put pretend
/// ones in the folder. The low limit shows when Stasis listens for more and more.
const CONFIG: &str = r#"<busconfig>
  <type>session</type>
  <listen>unix:path=ADDRESS</listen>
  <servicedir>ADDRESS-services</servicedir>
  <auth>EXTERNAL</auth>
  <limit name="max_match_rules_per_connection">50</limit>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>"#;

pub enum Order {
    /// Changes the power source and says so.
    Battery(bool),
    Lid(Option<bool>),
    /// Answers the next question with an error, after saying something changed.
    Fail,
    /// Says that something changed, this many times in a row.
    Repeat(usize),
    Stop,
    RestartDuringRead,
    /// Starts again, on battery or not.
    Start(bool),
}

pub struct Bus {
    address: String,
    daemon: Child,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

impl Bus {
    pub fn start(socket: &Path) -> Self {
        let config = socket.with_extension("conf");
        let socket = socket.to_str().unwrap();
        std::fs::write(&config, CONFIG.replace("ADDRESS", socket)).unwrap();
        let daemon = Command::new("dbus-daemon")
            .arg("--nofork")
            .arg(format!("--config-file={}", config.display()))
            .stderr(Stdio::null())
            .spawn()
            .expect("these tests need dbus-daemon");
        let bus = Self {
            address: format!("unix:path={socket}"),
            daemon,
        };
        for _ in 0..500 {
            if UnixStream::connect(socket).is_ok() {
                return bus;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the bus didn't start");
    }

    /// Runs a service in the background, once it has its name.
    fn serve<F>(
        &self,
        name: &'static str,
        service: impl FnOnce(Connection, MessageStream) -> F + Send + 'static,
    ) where
        F: Future<Output = zbus::Result<()>>,
    {
        let address = self.address.clone();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let address = Builder::address(&*address);
                let bus = address.build().await.unwrap();
                // Listening comes first: a request may follow the name at once.
                let messages = MessageStream::from(&bus);
                bus.request_name(name).await.unwrap();
                ready.send(()).unwrap();
                // An error means that the test is over.
                let _ = service(bus, messages).await;
            });
        });
        is_ready.recv().expect("the pretend service didn't start");
    }
}

pub struct UPower(UnboundedSender<Order>, std::sync::mpsc::Receiver<bool>);

impl UPower {
    /// Starts plugged in.
    pub fn start(bus: &Bus) -> Self {
        Self::with(bus, false, None)
    }

    pub fn with_battery(bus: &Bus, on_battery: bool) -> Self {
        Self::with(bus, on_battery, None)
    }

    pub fn with_lid(bus: &Bus, closed: Option<bool>) -> Self {
        Self::with(bus, false, closed)
    }

    fn with(bus: &Bus, on_battery: bool, closed: Option<bool>) -> Self {
        let (orders, received) = unbounded_channel();
        let (answers, sent) = std::sync::mpsc::channel();
        bus.serve(UPOWER, move |bus, messages| async move {
            serve_power(&bus, messages, received, (on_battery, closed), answers).await
        });
        Self(orders, sent)
    }

    /// Waits for the service to answer, even when nothing should run.
    pub fn answer(&self) -> bool {
        self.1.recv_timeout(super::PATIENCE).unwrap()
    }

    pub fn order(&self, order: Order) {
        self.0.send(order).unwrap();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Notice {
    Shown {
        icon: String,
        title: String,
        text: String,
        lasts: i32,
    },
    Closed(u32),
}

pub struct Notifications {
    notices: std::sync::mpsc::Receiver<Notice>,
    answers: watch::Sender<bool>,
}

impl Notifications {
    /// Numbers what it shows from 7. Stops once it is dropped.
    pub fn start(bus: &Bus) -> Self {
        let (notices, received) = std::sync::mpsc::channel();
        let (answers, may_answer) = watch::channel(true);
        bus.serve(NOTIFICATIONS, |bus, messages| async move {
            serve_notifications(&bus, messages, notices, may_answer).await
        });
        Self {
            notices: received,
            answers,
        }
    }

    pub fn next(&self) -> Notice {
        let patience = std::time::Duration::from_secs(5);
        self.notices
            .recv_timeout(patience)
            .expect("no notification came")
    }

    /// Whether it answers. Until then, everyone waits.
    pub fn answers(&self, now: bool) {
        self.answers.send_replace(now);
    }

    pub fn is_quiet(&self) -> bool {
        self.notices.try_recv().is_err()
    }
}

async fn serve_notifications(
    bus: &Connection,
    mut messages: MessageStream,
    notices: std::sync::mpsc::Sender<Notice>,
    mut may_answer: watch::Receiver<bool>,
) -> zbus::Result<()> {
    type Request<'a> = (
        &'a str,
        u32,
        String,
        String,
        &'a str,
        Vec<&'a str>,
        HashMap<&'a str, Variant<'a>>,
        i32,
    );
    let mut last = 6_u32;
    loop {
        let message = tokio::select! {
            Some(message) = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)) => message?,
            Err(_) = may_answer.changed() => return Ok(()),
            else => return Ok(()),
        };
        let header = message.header();
        let member = header.member().map(|member| member.to_string());
        let body = message.body();
        match member.as_deref() {
            Some("Notify") => {
                let (_, _, icon, title, text, _, hints, lasts): Request = body.deserialize()?;
                // Only those that end by themselves are kept out of the history.
                assert_eq!(hints["transient"], Variant::from(lasts > 0));
                last += 1;
                let _ = notices.send(Notice::Shown {
                    icon,
                    title,
                    text: text.into(),
                    lasts,
                });
                let _ = may_answer.wait_for(|now| *now).await;
                bus.reply(&header, &last).await?;
            }
            Some("CloseNotification") => {
                let _ = notices.send(Notice::Closed(body.deserialize()?));
                bus.reply(&header, &()).await?;
            }
            _ => {}
        }
    }
}

async fn serve_power(
    bus: &Connection,
    mut messages: MessageStream,
    mut orders: UnboundedReceiver<Order>,
    (mut on_battery, mut closed): (bool, Option<bool>),
    answers: std::sync::mpsc::Sender<bool>,
) -> zbus::Result<()> {
    let mut fail = false;
    let mut restart = false;
    let changed = async || {
        let changed = HashMap::<&str, Variant>::new();
        let body = (
            UPOWER,
            changed,
            ["OnBattery", "LidIsPresent", "LidIsClosed"],
        );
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
                if std::mem::take(&mut restart) {
                    bus.release_name(UPOWER).await?;
                    on_battery = true;
                    bus.request_name(UPOWER).await?;
                    continue;
                }
                if std::mem::take(&mut fail) {
                    let error = "org.freedesktop.DBus.Error.Failed";
                    bus.reply_error(&header, error, &"not now").await?;
                } else {
                    assert_eq!(header.member().unwrap().as_str(), "GetAll");
                    let (interface,): (String,) = message.body().deserialize()?;
                    assert_eq!(interface, UPOWER);
                    let properties = HashMap::from([
                        ("OnBattery", Variant::from(on_battery)),
                        ("LidIsPresent", Variant::from(closed.is_some())),
                        ("LidIsClosed", Variant::from(closed.unwrap_or(false))),
                    ]);
                    bus.reply(&header, &properties).await?;
                    let _ = answers.send(on_battery);
                }
            }
            Some(order) = orders.recv() => match order {
                Order::Lid(now) => {
                    closed = now;
                    changed().await?;
                }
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
                Order::RestartDuringRead => {
                    restart = true;
                    changed().await?;
                }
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

/// The part of logind that lists inhibitors: what, who, why and mode.
/// Stops once it is dropped.
pub struct Logind {
    lists: UnboundedSender<Vec<[&'static str; 4]>>,
    answers: watch::Sender<bool>,
}

impl Logind {
    pub fn start(bus: &Bus) -> Self {
        let (lists, received) = unbounded_channel();
        let (answers, may_answer) = watch::channel(true);
        bus.serve(LOGIND, |bus, messages| async move {
            serve_logind(&bus, messages, received, may_answer).await
        });
        Self { lists, answers }
    }

    pub fn inhibitors(&self, list: &[[&'static str; 4]]) {
        self.lists.send(list.to_vec()).unwrap();
    }

    /// Whether it answers. Until then, everyone waits.
    pub fn answers(&self, now: bool) {
        self.answers.send_replace(now);
    }
}

async fn serve_logind(
    bus: &Connection,
    mut messages: MessageStream,
    mut lists: UnboundedReceiver<Vec<[&'static str; 4]>>,
    mut may_answer: watch::Receiver<bool>,
) -> zbus::Result<()> {
    let mut list = Vec::new();
    loop {
        tokio::select! {
            Some(message) = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)) => {
                let message = message?;
                let header = message.header();
                if header.message_type() != Type::MethodCall {
                    continue;
                }
                if header.member().is_some_and(|member| member == "ListInhibitors") {
                    let _ = may_answer.wait_for(|now| *now).await;
                    let full = |&[what, who, why, mode]: &[&'static str; 4]| {
                        (what, who, why, mode, 1000_u32, 1_u32)
                    };
                    let list: Vec<_> = list.iter().map(full).collect();
                    bus.reply(&header, &list).await?;
                } else {
                    let error = "org.freedesktop.DBus.Error.Failed";
                    bus.reply_error(&header, error, &"not here").await?;
                }
            }
            new = lists.recv() => {
                let Some(new) = new else { return Ok(()) };
                list = new;
                let changed = HashMap::<&str, Variant>::new();
                let body = ("org.freedesktop.login1.Manager", changed, ["BlockInhibited"]);
                let path = "/org/freedesktop/login1";
                bus.emit_signal(None::<&str>, path, PROPERTIES, "PropertiesChanged", &body)
                    .await?;
            }
        }
    }
}

/// A desktop that answers what apps ask, so Stasis can only listen. It stops
/// once dropped.
pub struct Desktop {
    _stops: UnboundedSender<()>,
}

impl Desktop {
    pub fn start(bus: &Bus) -> Self {
        let (stops, mut stopped) = unbounded_channel::<()>();
        bus.serve(
            "org.freedesktop.ScreenSaver",
            |bus, mut messages| async move {
                let mut cookie = 0_u32;
                loop {
                    let message = tokio::select! {
                        message = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)) => message,
                        _ = stopped.recv() => return Ok(()),
                    };
                    let Some(message) = message.transpose()? else {
                        return Ok(());
                    };
                    let header = message.header();
                    match header.member().map(|member| member.as_str()) {
                        Some("Inhibit") => {
                            let (name, _): (String, String) = message.body().deserialize()?;
                            if name == "refused" {
                                let error = "org.freedesktop.DBus.Error.Failed";
                                bus.reply_error(&header, error, &"no").await?;
                            } else {
                                cookie += 1;
                                bus.reply(&header, &cookie).await?;
                            }
                        }
                        Some("UnInhibit") => bus.reply(&header, &()).await?,
                        _ => {}
                    }
                }
            },
        );
        Self { _stops: stops }
    }
}

/// A session manager like GNOME's. It stops once dropped.
pub struct Session {
    _stops: UnboundedSender<()>,
}

const SESSION: &str = "org.gnome.SessionManager";

impl Session {
    pub fn start(bus: &Bus) -> Self {
        Self::with(bus, false)
    }

    /// Answers for the screensaver too, with numbers that start over there.
    pub fn with_screensaver(bus: &Bus) -> Self {
        Self::with(bus, true)
    }

    fn with(bus: &Bus, has_screensaver: bool) -> Self {
        let (stops, mut stopped) = unbounded_channel::<()>();
        let (ready, is_ready) = std::sync::mpsc::channel();
        bus.serve(SESSION, move |bus, mut messages| async move {
            if has_screensaver {
                bus.request_name("org.freedesktop.ScreenSaver").await?;
            }
            let _ = ready.send(());
            let mut last = HashMap::<String, u32>::new();
            loop {
                let message = tokio::select! {
                    message = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)) => message,
                    _ = stopped.recv() => return Ok(()),
                };
                let Some(message) = message.transpose()? else {
                    return Ok(());
                };
                let header = message.header();
                match header.member().map(|member| member.as_str()) {
                    Some("Inhibit") => {
                        let service = header.interface().unwrap().to_string();
                        let cookie = last.entry(service).or_default();
                        *cookie += 1;
                        bus.reply(&header, &*cookie).await?;
                    }
                    Some("Uninhibit" | "UnInhibit") => bus.reply(&header, &()).await?,
                    _ => {}
                }
            }
        });
        is_ready.recv().unwrap();
        Self { _stops: stops }
    }
}

/// A desktop portal. It stops once dropped.
pub struct Portal {
    _stops: UnboundedSender<()>,
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";

impl Portal {
    pub fn start(bus: &Bus) -> Self {
        let (stops, mut stopped) = unbounded_channel::<()>();
        bus.serve(PORTAL, |bus, mut messages| async move {
            let mut last = 0;
            loop {
                let message = tokio::select! {
                    message = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)) => message,
                    _ = stopped.recv() => return Ok(()),
                };
                let Some(message) = message.transpose()? else {
                    return Ok(());
                };
                let header = message.header();
                match header.member().map(|member| member.as_str()) {
                    Some("Inhibit") => {
                        last += 1;
                        let path = format!("/org/freedesktop/portal/desktop/request/1_5/{last}");
                        let path = zbus::OwnedObjectPath::try_from(path).unwrap();
                        bus.reply(&header, &path).await?;
                    }
                    Some("Close") => bus.reply(&header, &()).await?,
                    _ => {}
                }
            }
        });
        Self { _stops: stops }
    }
}

/// An app that asks for the computer to stay awake. It leaves once dropped.
pub struct App {
    bus: Connection,
    runtime: tokio::runtime::Runtime,
}

impl App {
    pub fn start(bus: &Bus) -> Self {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().build().unwrap();
        let address = Builder::address(&*bus.address);
        let bus = runtime.block_on(async { address.build().await.unwrap() });
        Self { bus, runtime }
    }

    fn call<B: serde::Serialize + zbus::DynamicType>(
        &self,
        method: &str,
        body: &B,
    ) -> zbus::Result<zbus::Message> {
        let path = "/org/freedesktop/ScreenSaver";
        let name = Some("org.freedesktop.ScreenSaver");
        let call = self.bus.call_method(name, path, name, method, body);
        self.runtime.block_on(call)
    }

    /// Returns the number to end it with.
    pub fn inhibit(&self, name: &str, reason: &str) -> zbus::Result<u32> {
        self.call("Inhibit", &(name, reason))?.body().deserialize()
    }

    /// Asks without wanting to know the number.
    pub fn inhibit_silently(&self) {
        let service = "org.freedesktop.ScreenSaver";
        let call = zbus::Message::method_call("/org/freedesktop/ScreenSaver", "Inhibit")
            .with_flags(zbus::message::Flags::NO_REPLY_EXPECTED)
            .destination(service)
            .interface(service)
            .build(&("silent", ""))
            .unwrap();
        self.runtime.block_on(self.bus.send(&call)).unwrap();
    }

    /// Asks a program by its own name on the bus.
    pub fn inhibit_at(&self, program: &str) -> zbus::Result<u32> {
        let path = "/org/freedesktop/ScreenSaver";
        let service = Some("org.freedesktop.ScreenSaver");
        let call = self
            .bus
            .call_method(Some(program), path, service, "Inhibit", &("direct", ""));
        self.runtime.block_on(call)?.body().deserialize()
    }

    /// Who answers what apps ask.
    pub fn owner(&self) -> String {
        let bus = Some("org.freedesktop.DBus");
        let service = &("org.freedesktop.ScreenSaver",);
        let call = self
            .bus
            .call_method(bus, "/org/freedesktop/DBus", bus, "GetNameOwner", service);
        let reply = self.runtime.block_on(call).unwrap();
        reply.body().deserialize().unwrap()
    }

    /// Takes the service over, and gives it back once dropped.
    pub fn take_over(&self) {
        let bus = Some("org.freedesktop.DBus");
        let replace = &("org.freedesktop.ScreenSaver", 2_u32);
        let call = self
            .bus
            .call_method(bus, "/org/freedesktop/DBus", bus, "RequestName", replace);
        self.runtime.block_on(call).unwrap();
    }

    /// Returns the number to end it with.
    pub fn inhibit_session(&self, name: &str, what: u32) -> u32 {
        self.call_session("Inhibit", &(name, 0_u32, "busy", what))
            .body()
            .deserialize()
            .unwrap()
    }

    pub fn uninhibit_session(&self, cookie: u32) {
        self.call_session("Uninhibit", &(cookie,));
    }

    fn call_session<B: serde::Serialize + zbus::DynamicType>(
        &self,
        method: &str,
        body: &B,
    ) -> zbus::Message {
        let path = "/org/gnome/SessionManager";
        let call = self
            .bus
            .call_method(Some(SESSION), path, Some(SESSION), method, body);
        self.runtime.block_on(call).unwrap()
    }

    /// Returns the path to end it with.
    pub fn inhibit_portal(&self, what: u32, reason: &str) -> String {
        let options = HashMap::from([("reason", Variant::from(reason))]);
        let body = &("", what, options);
        let path = "/org/freedesktop/portal/desktop";
        let interface = Some("org.freedesktop.portal.Inhibit");
        let call = self
            .bus
            .call_method(Some(PORTAL), path, interface, "Inhibit", body);
        let reply = self.runtime.block_on(call).unwrap();
        let path: zbus::OwnedObjectPath = reply.body().deserialize().unwrap();
        path.to_string()
    }

    pub fn close_portal(&self, path: &str) {
        let interface = Some("org.freedesktop.portal.Request");
        let call = self
            .bus
            .call_method(Some(PORTAL), path, interface, "Close", &());
        self.runtime.block_on(call).unwrap();
    }

    /// Leaves out the interface, as D-Bus allows.
    pub fn uninhibit_briefly(&self, program: &str, cookie: u32) -> zbus::Result<()> {
        let path = "/org/freedesktop/ScreenSaver";
        let body = &(cookie,);
        let call = self
            .bus
            .call_method(Some(program), path, None::<&str>, "UnInhibit", body);
        self.runtime.block_on(call).map(drop)
    }

    pub fn uninhibit_silently_at(&self, program: &str, cookie: u32) {
        let call = zbus::Message::method_call("/org/freedesktop/ScreenSaver", "UnInhibit")
            .with_flags(zbus::message::Flags::NO_REPLY_EXPECTED)
            .destination(program)
            .interface("org.freedesktop.ScreenSaver")
            .build(&(cookie,))
            .unwrap();
        self.runtime.block_on(self.bus.send(&call)).unwrap();
    }

    /// Its own name on the bus.
    pub fn name(&self) -> String {
        self.bus.unique_name().unwrap().to_string()
    }

    pub fn uninhibit(&self, cookie: u32) -> zbus::Result<()> {
        self.call("UnInhibit", &(cookie,)).map(drop)
    }
}
