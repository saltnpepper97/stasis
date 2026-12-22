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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Idle { last_input: Instant },
    Active,
}

pub struct IdleWatch {
    queue: EventQueue<State>,
    state: State,
    fd: AsyncFd<OwnedFd>,
}

struct State {
    after: Duration,
    signals: VecDeque<Signal>,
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
        let millis = u32::try_from(after.as_millis()).unwrap_or(u32::MAX);
        notifier.get_idle_notification(millis, &seat, &handle, ());

        let fd = connection.as_fd().try_clone_to_owned()?;
        // SAFETY: an `OwnedFd` stays open, and is the same descriptor, until
        // the `AsyncFd` that owns it is dropped.
        let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE)? };

        Ok(Self {
            fd,
            queue,
            state: State {
                after,
                signals: VecDeque::new(),
            },
        })
    }

    /// Waits for the next signal. Safe to cancel: no signal is lost.
    pub async fn next(&mut self) -> Result<Signal, Box<dyn Error>> {
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            if let Some(signal) = self.state.signals.pop_front() {
                return Ok(signal);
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

impl Dispatch<ExtIdleNotificationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            Event::Idled => {
                let now = Instant::now();
                state.signals.push_back(Signal::Idle {
                    last_input: now.checked_sub(state.after).unwrap_or(now),
                });
            }
            Event::Resumed => state.signals.push_back(Signal::Active),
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
