//! Asks the compositor when the user goes idle and comes back.

use std::collections::VecDeque;
use std::error::Error;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::time::{Duration, Instant};

use tokio::io::{Interest, unix::AsyncFd};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{Event, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};

use crate::manager::{self, Holder, Source};

/// How soon to look for input after a step that the user ran. Long enough to
/// let go of the keys that ran it.
const SOON: Duration = Duration::from_secs(1);

/// How much later the signal comes that ignores other apps. If it is the only
/// one by then, an app keeps the computer awake.
const LATER: Duration = Duration::from_secs(1);

/// When the user counts as idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct When {
    /// After this long without input.
    pub after: Duration,
    /// Whether apps can ask the compositor to keep the computer awake.
    pub inhibitors: bool,
}

pub struct IdleWatch {
    notifier: ExtIdleNotifierV1,
    seat: WlSeat,
    /// The timer for all steps.
    usual: ExtIdleNotificationV1,
    /// The same but only for input, to notice when an app makes the difference.
    /// Needs version 2 of the protocol.
    input: Option<ExtIdleNotificationV1>,
    /// Whether apps can keep the computer awake.
    inhibitors: bool,
    queue: EventQueue<State>,
    state: State,
    fd: AsyncFd<OwnedFd>,
}

/// What a request for idle signals was for.
struct Wanted {
    after: Duration,
    signal: Signal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    Usual,
    Once,
    Input,
}

#[derive(Default)]
struct State {
    events: VecDeque<manager::Event>,
    usual_idle: bool,
    input_idle: bool,
    /// Whether the manager thinks that an app keeps the computer awake.
    held: bool,
}

impl State {
    /// Compares the two signals, once all that came together were read.
    fn compare(&mut self) {
        let held = self.input_idle && !self.usual_idle;
        if held != self.held {
            self.held = held;
            self.events.push_back(manager::Event::Holds {
                source: Source::Compositor,
                holders: held.then(Holder::default).into_iter().collect(),
            });
        }
    }
}

impl IdleWatch {
    pub fn connect(when: When) -> Result<Self, Box<dyn Error>> {
        let connection = Connection::connect_to_env()
            .map_err(|error| format!("couldn't connect to the Wayland compositor: {error}"))?;
        let (globals, queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        let notifier: ExtIdleNotifierV1 = globals
            .bind(&handle, 1..=2, ())
            .map_err(|error| format!("this compositor doesn't offer ext-idle-notify: {error}"))?;
        let seat: WlSeat = globals
            .bind(&handle, 1..=1, ())
            .map_err(|error| format!("this compositor has no seat: {error}"))?;
        let fd = connection.as_fd().try_clone_to_owned()?;
        // SAFETY: an `OwnedFd` stays open, and is the same descriptor, until
        // the `AsyncFd` that owns it is dropped.
        let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE)? };

        let (usual, input) = timers(&notifier, &seat, &handle, when);
        Ok(Self {
            notifier,
            seat,
            usual,
            input,
            inhibitors: when.inhibitors,
            fd,
            queue,
            state: State::default(),
        })
    }

    /// Signals idle at another time from now on. The time without input counts
    /// from now, too.
    pub fn change(&mut self, when: When) {
        self.usual.destroy();
        if let Some(input) = &self.input {
            input.destroy();
        }
        // An idle signal from an old timer would never be followed by input.
        self.state.events.clear();
        self.state.usual_idle = false;
        self.state.input_idle = false;
        self.inhibitors = when.inhibitors;
        let handle = self.queue.handle();
        (self.usual, self.input) = timers(&self.notifier, &self.seat, &handle, when);
    }

    /// Also signals the next input that comes after a short break, so that a
    /// screen the user just turned off doesn't stay off.
    pub fn watch_soon(&self) {
        let wanted = Wanted {
            after: SOON,
            signal: Signal::Once,
        };
        // An app that doesn't count must not look like input either.
        let ask = if self.inhibitors || !can_ignore(&self.notifier) {
            want
        } else {
            want_input
        };
        ask(&self.notifier, &self.seat, &self.queue.handle(), wanted);
    }

    /// Waits for the next event. Safe to cancel: no event is lost.
    pub async fn next(&mut self) -> Result<manager::Event, Box<dyn Error>> {
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            self.state.compare();
            if let Some(event) = self.state.events.pop_front() {
                return Ok(event);
            }
            self.queue.flush()?;
            let Some(read) = self.queue.prepare_read() else {
                continue;
            };
            let mut ready = self.fd.readable().await?;
            match read.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                    ready.clear_ready();
                }
                Err(error) => return Err(format!("lost the compositor: {error}").into()),
            }
        }
    }
}

/// Whether the compositor can tell input from what apps ask for.
fn can_ignore(notifier: &ExtIdleNotifierV1) -> bool {
    notifier.version() >= 2
}

/// The usual timer, and the one to compare it with if that makes sense.
fn timers(
    notifier: &ExtIdleNotifierV1,
    seat: &WlSeat,
    handle: &QueueHandle<State>,
    When { after, inhibitors }: When,
) -> (ExtIdleNotificationV1, Option<ExtIdleNotificationV1>) {
    let can_ignore = can_ignore(notifier);
    if !inhibitors && !can_ignore {
        log!(
            "wayland: this compositor always lets apps keep the computer awake, whatever \
             keep-awake says"
        );
    }
    let usual = Wanted {
        after,
        signal: Signal::Usual,
    };
    let input = Wanted {
        after: after + LATER,
        signal: Signal::Input,
    };
    if inhibitors {
        let input = can_ignore.then(|| want_input(notifier, seat, handle, input));
        (want(notifier, seat, handle, usual), input)
    } else if can_ignore {
        (want_input(notifier, seat, handle, usual), None)
    } else {
        (want(notifier, seat, handle, usual), None)
    }
}

fn want(
    notifier: &ExtIdleNotifierV1,
    seat: &WlSeat,
    handle: &QueueHandle<State>,
    wanted: Wanted,
) -> ExtIdleNotificationV1 {
    notifier.get_idle_notification(millis(wanted.after), seat, handle, wanted)
}

/// The same, but apps that want to keep the computer awake make no difference.
fn want_input(
    notifier: &ExtIdleNotifierV1,
    seat: &WlSeat,
    handle: &QueueHandle<State>,
    wanted: Wanted,
) -> ExtIdleNotificationV1 {
    notifier.get_input_idle_notification(millis(wanted.after), seat, handle, wanted)
}

fn millis(time: Duration) -> u32 {
    u32::try_from(time.as_millis()).unwrap_or(u32::MAX)
}

impl Dispatch<ExtIdleNotificationV1, Wanted> for State {
    fn event(
        state: &mut Self,
        notification: &ExtIdleNotificationV1,
        event: Event,
        wanted: &Wanted,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let idle = matches!(event, Event::Idled);
        match wanted.signal {
            Signal::Usual => state.usual_idle = idle,
            Signal::Once => {}
            Signal::Input => {
                state.input_idle = idle;
                return;
            }
        }
        match event {
            Event::Idled => {
                let now = Instant::now();
                state.events.push_back(manager::Event::Idle {
                    last_input: now.checked_sub(wanted.after).unwrap_or(now),
                });
            }
            Event::Resumed => {
                state.events.push_back(manager::Event::Active);
                if wanted.signal == Signal::Once {
                    notification.destroy();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ExtIdleNotifierV1);
delegate_noop!(State: ignore WlSeat);
