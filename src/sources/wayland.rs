//! What everything on the Wayland connection shares.

use std::error::Error;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc;
use std::time::Duration;

use tokio::io::{Interest, unix::AsyncFd};
use tokio::runtime::Handle;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_display::WlDisplay, wl_registry::WlRegistry};
use wayland_client::{Connection, Dispatch, EventQueue};

/// Far longer than a compositor needs that works.
const SOON: Duration = Duration::from_secs(1);

/// A connection to the compositor.
pub struct Link<State> {
    pub display: WlDisplay,
    pub queue: EventQueue<State>,
    fd: AsyncFd<OwnedFd>,
}

impl<State: Dispatch<WlRegistry, GlobalListContents> + 'static> Link<State> {
    /// The same as `connect`, for when Stasis already runs. A compositor that
    /// hangs must not hang Stasis too.
    pub fn connect_soon() -> Result<(GlobalList, Self), Box<dyn Error>> {
        let (sender, link) = mpsc::channel();
        let runtime = Handle::current();
        std::thread::spawn(move || {
            let _runtime = runtime.enter();
            let _ = sender.send(Self::connect().map_err(|error| error.to_string()));
        });
        let link = link.recv_timeout(SOON);
        Ok(link.map_err(|_| "the compositor doesn't answer")??)
    }

    /// Also returns what the compositor offers.
    pub fn connect() -> Result<(GlobalList, Self), Box<dyn Error>> {
        let connection = Connection::connect_to_env()
            .map_err(|error| format!("couldn't connect to the Wayland compositor: {error}"))?;
        let (globals, queue) = registry_queue_init(&connection)?;
        let fd = connection.as_fd().try_clone_to_owned()?;
        // SAFETY: an `OwnedFd` stays open, and is the same descriptor, until
        // the `AsyncFd` that owns it is dropped.
        let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE)? };
        let display = connection.display();
        Ok((globals, Self { display, queue, fd }))
    }

    /// Waits until there may be something to dispatch. Safe to cancel: nothing
    /// is lost.
    pub async fn read(&mut self) -> Result<(), Box<dyn Error>> {
        self.queue.flush()?;
        let Some(read) = self.queue.prepare_read() else {
            return Ok(());
        };
        let mut ready = self.fd.readable().await?;
        match read.read() {
            Ok(_) => {}
            Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                ready.clear_ready();
            }
            Err(error) => return Err(format!("lost the compositor: {error}").into()),
        }
        Ok(())
    }
}
