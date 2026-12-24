//! Asks the compositor when the user goes idle and comes back.

use std::collections::VecDeque;
use std::error::Error;
use std::time::{Duration, Instant};

use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{Event, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};

use super::hyprland::{
    hyprland_lock_notification_v1::{
        Event as LockEvent, HyprlandLockNotificationV1 as Notification,
    },
    hyprland_lock_notifier_v1::HyprlandLockNotifierV1 as LockNotifier,
};
use super::wayland::Link;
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
    link: Link<State>,
    state: State,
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
    lock: Option<(u32, Notification)>,
    usual_idle: bool,
    input_idle: bool,
    /// Whether the manager thinks that an app keeps the computer awake.
    held: bool,
}

impl State {
    fn watch_lock(
        &mut self,
        registry: &WlRegistry,
        name: u32,
        interface: &str,
        handle: &QueueHandle<Self>,
    ) {
        if interface == LockNotifier::interface().name && self.lock.is_none() {
            let notifier: LockNotifier = registry.bind(name, 1, handle, ());
            self.lock = Some((name, notifier.get_lock_notification(handle, ())));
            notifier.destroy();
        }
    }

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
        let (globals, link) = Link::connect()?;
        let handle = link.queue.handle();
        let notifier: ExtIdleNotifierV1 = globals
            .bind(&handle, 1..=2, ())
            .map_err(|error| format!("this compositor doesn't offer ext-idle-notify: {error}"))?;
        let seat: WlSeat = globals
            .bind(&handle, 1..=1, ())
            .map_err(|error| format!("this compositor has no seat: {error}"))?;
        let (usual, input) = timers(&notifier, &seat, &handle, when);
        let mut state = State::default();
        for global in globals.contents().clone_list() {
            state.watch_lock(globals.registry(), global.name, &global.interface, &handle);
        }
        Ok(Self {
            notifier,
            seat,
            usual,
            input,
            inhibitors: when.inhibitors,
            link,
            state,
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
        self.state.events.retain(|event| {
            matches!(
                event,
                manager::Event::LockSignal { .. } | manager::Event::LockNotifierLost
            )
        });
        self.state.usual_idle = false;
        self.state.input_idle = false;
        self.inhibitors = when.inhibitors;
        let handle = self.link.queue.handle();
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
        ask(
            &self.notifier,
            &self.seat,
            &self.link.queue.handle(),
            wanted,
        );
    }

    /// Waits for the next event. Safe to cancel: no event is lost.
    pub async fn next(&mut self) -> Result<manager::Event, Box<dyn Error>> {
        loop {
            self.link.queue.dispatch_pending(&mut self.state)?;
            self.state.compare();
            if let Some(event) = self.state.events.pop_front() {
                return Ok(event);
            }
            self.link.read().await?;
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
            Warn,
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
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name, interface, ..
            } => {
                state.watch_lock(registry, name, &interface, handle);
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some((_, notification)) = state.lock.take_if(|(id, _)| *id == name) {
                    notification.destroy();
                    state.events.push_back(manager::Event::LockNotifierLost);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<Notification, ()> for State {
    fn event(
        state: &mut Self,
        notification: &Notification,
        event: LockEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state
            .lock
            .as_ref()
            .is_some_and(|(_, current)| current == notification)
        {
            let locked = matches!(event, LockEvent::Locked);
            state
                .events
                .push_back(manager::Event::LockSignal { locked });
        }
    }
}

delegate_noop!(State: LockNotifier);
delegate_noop!(State: ExtIdleNotifierV1);
delegate_noop!(State: ignore WlSeat);
