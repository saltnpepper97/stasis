//! Asks the compositor which apps have a window open.

use std::collections::HashMap;
use std::error::Error;

use tokio::sync::mpsc::UnboundedSender;
use wayland_client::backend::ObjectId;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_callback::{self, WlCallback},
    wl_registry::WlRegistry,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self as ext_window, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self as ext_list, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as wlr_window, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self as wlr_list, ZwlrForeignToplevelManagerV1},
};

use super::wayland::Link;

/// Sends each app id once per list. An empty list means no windows are
/// open. `None` means the compositor can't tell us.
pub async fn watch(apps: UnboundedSender<Option<Vec<String>>>) {
    if let Err(error) = listen(&apps).await {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            log!(
                Warn,
                "windows: games and the apps in your config don't keep the computer awake: {error}"
            );
        });
    }
    // The receiver is only gone when Stasis stops.
    let _ = apps.send(None);
}

#[derive(Default)]
struct State {
    windows: HashMap<ObjectId, Window>,
    stopped: bool,
    /// Whether all windows open at the start are known.
    complete: bool,
    changed: bool,
}

/// The app that a window belongs to.
#[derive(Default)]
struct Window {
    app: Option<String>,
    open: bool,
    /// What it is about to be, once the compositor has said everything.
    next: Option<String>,
}

impl Window {
    fn settle(&mut self) -> bool {
        let first = !self.open;
        self.open = true;
        let Some(app) = self.next.take() else {
            return first;
        };
        let changed = self.app.as_ref() != Some(&app);
        self.app = Some(app);
        first || changed
    }
}

async fn listen(apps: &UnboundedSender<Option<Vec<String>>>) -> Result<(), Box<dyn Error>> {
    let (globals, mut link) = Link::<State>::connect_soon()?;
    let handle = link.queue.handle();
    // The first one says less that doesn't matter here, so it wakes Stasis less.
    let ext = globals.bind::<ExtForeignToplevelListV1, _, _>(&handle, 1..=1, ());
    if ext.is_err() {
        globals
            .bind::<ZwlrForeignToplevelManagerV1, _, _>(&handle, 1..=1, ())
            .map_err(|_| "this compositor doesn't say which windows are open")?;
    }
    let mut state = State::default();
    // Everything that is open now comes before the answer, so the first list is
    // complete.
    link.display.sync(&handle, ());
    loop {
        link.queue.dispatch_pending(&mut state)?;
        if state.stopped {
            return Err("the compositor no longer says which windows are open".into());
        }
        // Even a second window of the same app can be a new game. Titles
        // and focus changes say nothing about that.
        if state.complete && std::mem::take(&mut state.changed) {
            let mut open: Vec<_> = state
                .windows
                .values()
                .filter_map(|window| window.app.clone())
                .collect();
            open.sort();
            open.dedup();
            let _ = apps.send(Some(open));
        }
        link.read().await?;
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.complete = true;
        state.changed = true;
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_list::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.stopped |= matches!(event, ext_list::Event::Finished);
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        window: &ExtForeignToplevelHandleV1,
        event: ext_window::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_window::Event::AppId { app_id } => {
                state.windows.entry(window.id()).or_default().next = Some(app_id);
            }
            ext_window::Event::Done => {
                state.changed |= state.windows.entry(window.id()).or_default().settle();
            }
            ext_window::Event::Closed => {
                state.changed |= state.windows.remove(&window.id()).is_some();
                window.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: wlr_list::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.stopped |= matches!(event, wlr_list::Event::Finished);
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        wlr_list::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        window: &ZwlrForeignToplevelHandleV1,
        event: wlr_window::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wlr_window::Event::AppId { app_id } => {
                state.windows.entry(window.id()).or_default().next = Some(app_id);
            }
            wlr_window::Event::Done => {
                state.changed |= state.windows.entry(window.id()).or_default().settle();
            }
            wlr_window::Event::Closed => {
                state.changed |= state.windows.remove(&window.id()).is_some();
                window.destroy();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_window_counts_once_even_before_it_has_an_app_id() {
        for _ in 0..2 {
            let mut window = Window::default();
            assert!(window.settle());
            assert!(!window.settle());
            window.next = Some("game".into());
            assert!(window.settle());
            window.next = Some("game".into());
            assert!(!window.settle());
            assert!(!window.settle());
            assert_eq!(window.app.as_deref(), Some("game"));
        }
    }
}
