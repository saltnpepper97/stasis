//! Turns all screens off and back on through the compositor.

use std::error::Error;
use std::future::pending;
use std::time::Duration;

use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_callback::WlCallback,
    wl_output::WlOutput,
    wl_registry::{self, WlRegistry},
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{Event, Mode, ZwlrOutputPowerV1},
};

use super::wayland::Link;

#[derive(Default)]
pub(crate) struct Screens {
    connected: Option<(Link<State>, State)>,
    unsupported: bool,
    needed: bool,
}

struct State {
    manager: ZwlrOutputPowerManagerV1,
    outputs: Vec<Output>,
    /// What to do with screens plugged in before the step resumes.
    off: bool,
    /// Closing before the compositor answers can lose the last requests.
    turning_on: Option<WlCallback>,
}

struct Output {
    name: u32,
    output: WlOutput,
    // Giving up control while the screen is off could turn it back on.
    control: Option<ZwlrOutputPowerV1>,
}

impl Screens {
    pub fn watch(&mut self, needed: bool) {
        self.needed = needed;
        if !needed {
            self.on();
        } else if self.connected.is_none()
            && !self.unsupported
            && let Err(error) = self.connect()
        {
            log!(Warn, "screen-off: {error}");
        }
    }

    pub async fn stop(&mut self) {
        self.watch(false);
        if self.connected.is_some()
            && tokio::time::timeout(Duration::from_secs(1), self.listen())
                .await
                .is_err()
        {
            log!(
                Warn,
                "screen-off: the compositor didn't confirm it got the requests"
            );
        }
    }

    fn connect(&mut self) -> Result<(), Box<dyn Error>> {
        let (globals, link) = Link::<State>::connect_soon()?;
        let handle = link.queue.handle();
        let Ok(manager) = globals.bind(&handle, 1..=1, ()) else {
            self.unsupported = true;
            log!(
                Warn,
                "wayland: screen-off needs run and resume on this compositor"
            );
            return Ok(());
        };
        let mut state = State {
            manager,
            outputs: Vec::new(),
            off: false,
            turning_on: None,
        };
        for global in globals.contents().clone_list() {
            if global.interface == WlOutput::interface().name {
                state.add(globals.registry(), global.name, global.version, &handle);
            }
        }
        self.connected = Some((link, state));
        Ok(())
    }

    pub fn off(&mut self) {
        self.set(Mode::Off);
    }

    pub fn on(&mut self) {
        if self.connected.as_ref().is_some_and(|(_, state)| state.off) {
            self.set(Mode::On);
        }
    }

    fn set(&mut self, mode: Mode) {
        let Some((link, state)) = &mut self.connected else {
            return;
        };
        // Always ask, even if the last mode reported already matches. Another
        // client can have changed it since then.
        state.off = mode == Mode::Off;
        let handle = link.queue.handle();
        for output in &mut state.outputs {
            output.set(&state.manager, &handle, mode);
        }
        if mode == Mode::On {
            state.turning_on = Some(link.display.sync(&handle, ()));
        }
        // Input shouldn't have to wait for the next read.
        if let Err(error) = link.queue.flush() {
            log!(Warn, "screen-off: couldn't change screen power: {error}");
        }
    }

    /// Follows screens as they come and go. Safe to cancel.
    pub async fn listen(&mut self) {
        let Some((link, state)) = &mut self.connected else {
            return pending().await;
        };
        loop {
            if let Err(error) = link.queue.dispatch_pending(state) {
                log!(Warn, "screen-off: {error}");
                break;
            }
            if !self.needed && state.turning_on.is_none() {
                break;
            }
            if let Err(error) = link.read().await {
                log!(Warn, "screen-off: {error}");
                break;
            }
        }
        self.on();
        self.connected = None;
    }
}

impl Output {
    fn set(&mut self, manager: &ZwlrOutputPowerManagerV1, handle: &QueueHandle<State>, mode: Mode) {
        // After a failure try again only when asked, or a screen that doesn't
        // support power saving would keep Stasis busy forever.
        let control = self
            .control
            .get_or_insert_with(|| manager.get_output_power(&self.output, handle, ()));
        control.set_mode(mode);
    }
}

impl State {
    fn add(&mut self, registry: &WlRegistry, name: u32, version: u32, handle: &QueueHandle<Self>) {
        let mut output = Output {
            name,
            output: registry.bind(name, version.min(3), handle, ()),
            control: None,
        };
        if self.off {
            output.set(&self.manager, handle, Mode::Off);
        }
        self.outputs.push(output);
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
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                state.add(registry, name, version, handle);
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(index) = state.outputs.iter().position(|output| output.name == name) {
                    let output = state.outputs.remove(index);
                    if let Some(control) = output.control {
                        control.destroy();
                    }
                    if output.output.version() >= 3 {
                        output.output.release();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for State {
    fn event(
        state: &mut Self,
        control: &ZwlrOutputPowerV1,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::Failed = event
            && let Some(output) = state
                .outputs
                .iter_mut()
                .find(|output| output.control.as_ref() == Some(control))
        {
            control.destroy();
            output.control = None;
            log!(
                Warn,
                "screen-off: the compositor can't control screen {}",
                output.name
            );
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        callback: &WlCallback,
        _: <WlCallback as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.turning_on.as_ref() == Some(callback) {
            state.turning_on = None;
        }
    }
}

delegate_noop!(State: ZwlrOutputPowerManagerV1);
delegate_noop!(State: ignore WlOutput);
