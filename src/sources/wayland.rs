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

use crate::manager;

/// How soon to look for input after a step that the user ran. Long enough to
/// let go of the keys that ran it.
const SOON: Duration = Duration::from_secs(1);

pub struct IdleWatch {
    notifier: ExtIdleNotifierV1,
    seat: WlSeat,
    /// The timer for all steps.
    usual: ExtIdleNotificationV1,
    queue: EventQueue<State>,
    state: State,
    fd: AsyncFd<OwnedFd>,
}

/// What a request for idle signals was for.
struct Wanted {
    after: Duration,
    once: bool,
}

struct State {
    events: VecDeque<manager::Event>,
}

impl IdleWatch {
    /// Signals idle once there has been no input for `after`.
    pub fn connect(after: Duration) -> Result<Self, Box<dyn Error>> {
        let connection = Connection::connect_to_env()
            .map_err(|error| format!("couldn't connect to the Wayland compositor: {error}"))?;
        let (globals, queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        let notifier: ExtIdleNotifierV1 = globals
            .bind(&handle, 1..=1, ())
            .map_err(|error| format!("this compositor doesn't offer ext-idle-notify: {error}"))?;
        let seat: WlSeat = globals
            .bind(&handle, 1..=1, ())
            .map_err(|error| format!("this compositor has no seat: {error}"))?;
        let fd = connection.as_fd().try_clone_to_owned()?;
        // SAFETY: an `OwnedFd` stays open, and is the same descriptor, until
        // the `AsyncFd` that owns it is dropped.
        let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE)? };

        let usual = want(&notifier, &seat, &handle, Wanted { after, once: false });
        Ok(Self {
            notifier,
            seat,
            usual,
            fd,
            queue,
            state: State {
                events: VecDeque::new(),
            },
        })
    }

    /// Signals idle after another time from now on. The time without input
    /// counts from now, too.
    pub fn change(&mut self, after: Duration) {
        self.usual.destroy();
        // An idle signal from the old timer would never be followed by input.
        self.state.events.clear();
        self.usual = self.want(Wanted { after, once: false });
    }

    /// Also signals the next input that comes after a short break, so that a
    /// screen the user just turned off doesn't stay off.
    pub fn watch_soon(&self) {
        self.want(Wanted {
            after: SOON,
            once: true,
        });
    }

    fn want(&self, wanted: Wanted) -> ExtIdleNotificationV1 {
        want(&self.notifier, &self.seat, &self.queue.handle(), wanted)
    }

    /// Waits for the next event. Safe to cancel: no event is lost.
    pub async fn next(&mut self) -> Result<manager::Event, Box<dyn Error>> {
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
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

fn want(
    notifier: &ExtIdleNotifierV1,
    seat: &WlSeat,
    handle: &QueueHandle<State>,
    wanted: Wanted,
) -> ExtIdleNotificationV1 {
    let millis = u32::try_from(wanted.after.as_millis()).unwrap_or(u32::MAX);
    notifier.get_idle_notification(millis, seat, handle, wanted)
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
        match event {
            Event::Idled => {
                let now = Instant::now();
                state.events.push_back(manager::Event::Idle {
                    last_input: now.checked_sub(wanted.after).unwrap_or(now),
                });
            }
            Event::Resumed => {
                state.events.push_back(manager::Event::Active);
                if wanted.once {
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
