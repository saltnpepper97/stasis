//! A pretend compositor with just enough Wayland for Stasis: a seat, idle
//! timers that fire like real ones, a list of windows and screens.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Compositor {
    /// One for each connection.
    happens: Arc<Mutex<Vec<Sender<Happens>>>>,
    counts: Arc<Counts>,
    windows: Windows,
}

type Windows = Arc<Mutex<Vec<Window>>>;

#[derive(Clone, PartialEq, Eq)]
struct Window {
    number: u32,
    /// The id of its app.
    app: String,
    /// Whether that is all there is to say for now.
    is_done: bool,
}

pub const EXT_WINDOWS: &str = "ext_foreign_toplevel_list_v1";
pub const WLR_WINDOWS: &str = "zwlr_foreign_toplevel_manager_v1";

/// Numbers from here on are for objects that the compositor makes.
const MADE_HERE: u32 = 0xff00_0000;

#[derive(Clone, Copy)]
enum Happens {
    Input,
    Screen(Screen),
    Locked(bool),
    RemoveLock,
    /// An app asks for the computer to stay awake, or no longer does.
    Inhibited(bool),
}

#[derive(Clone, Copy)]
pub enum Screen {
    Plug(u32),
    Unplug(u32),
    Failed(u32),
    Lit(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    Off(u32),
    On(u32),
    Destroy(u32),
    Disconnected,
}

#[derive(Default)]
struct Counts {
    power: Mutex<Vec<Power>>,
    silent: AtomicBool,
    lists: AtomicUsize,
    timers: AtomicUsize,
    input_timers: AtomicUsize,
    idle_input_timers: AtomicUsize,
}

impl Compositor {
    /// Serves one program, until it leaves or this is dropped.
    pub fn start(socket: &Path) -> Self {
        Self::with(socket, 2, Some(EXT_WINDOWS))
    }

    /// Only from version 2 on can Stasis tell input from what apps ask for. The
    /// windows are what the list of them is called, if there is one.
    pub fn with(socket: &Path, version: u32, window_list: Option<&'static str>) -> Self {
        Self::serve(socket, version, window_list, false, false)
    }

    pub fn with_screens(socket: &Path) -> Self {
        Self::serve(socket, 2, None, true, false)
    }

    pub fn screen(&self, change: Screen) {
        self.tell(Happens::Screen(change));
    }

    pub fn stop_answering_sync(&self) {
        self.counts.silent.store(true, Ordering::Relaxed);
    }

    pub fn power(&self) -> Vec<Power> {
        self.counts.power.lock().unwrap().clone()
    }

    pub fn connections(&self) -> usize {
        self.happens.lock().unwrap().len()
    }

    pub fn locked(socket: &Path) -> Self {
        Self::serve(socket, 2, Some(EXT_WINDOWS), false, true)
    }

    pub fn lock(&self, locked: bool) {
        self.tell(Happens::Locked(locked));
    }

    pub fn remove_lock(&self) {
        self.tell(Happens::RemoveLock);
    }

    fn serve(
        socket: &Path,
        version: u32,
        window_list: Option<&'static str>,
        screens: bool,
        lock_notify: bool,
    ) -> Self {
        let listener = UnixListener::bind(socket).unwrap();
        let new = Self {
            happens: Arc::default(),
            counts: Arc::default(),
            windows: Arc::default(),
        };
        let connections = Arc::downgrade(&new.happens);
        let (counts, windows) = (new.counts.clone(), new.windows.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                // Short enough to be on time with input and timers.
                let wait = Some(Duration::from_millis(5));
                stream.set_read_timeout(wait).unwrap();
                let mut client = Client {
                    stream,
                    objects: vec![(1, Object::Display)],
                    last_input: Instant::now(),
                    inhibited: false,
                    screens,
                    version,
                    window_list,
                    lock_notify,
                    windows: windows.clone(),
                    told: 0,
                };
                let (happens, news) = channel();
                let Some(connections) = connections.upgrade() else {
                    return;
                };
                connections.lock().unwrap().push(happens);
                let counts = counts.clone();
                std::thread::spawn(move || {
                    // An error means that Stasis left.
                    let _ = client.serve(&news, &counts);
                    if client.has(|object| matches!(object, Object::Manager)) {
                        counts.power.lock().unwrap().push(Power::Disconnected);
                    }
                    if client.has_list() {
                        counts.lists.fetch_sub(1, Ordering::Relaxed);
                    }
                });
            }
        });
        new
    }

    fn tell(&self, happens: Happens) {
        for connection in &*self.happens.lock().unwrap() {
            let _ = connection.send(happens);
        }
    }

    /// Opens a window of an app. Returns its number.
    pub fn open(&self, app: &str) -> u32 {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        self.windows.lock().unwrap().push(Window {
            number,
            app: app.into(),
            is_done: true,
        });
        number
    }

    /// Gives a window to another app. That only counts once it is done.
    pub fn rename(&self, window: u32, app: &str, is_done: bool) {
        let mut windows = self.windows.lock().unwrap();
        let window = windows.iter_mut().find(|open| open.number == window);
        let window = window.unwrap();
        (window.app, window.is_done) = (app.into(), is_done);
    }

    pub fn close(&self, window: u32) {
        let mut windows = self.windows.lock().unwrap();
        windows.retain(|open| open.number != window);
    }

    /// How many connections follow the windows.
    pub fn window_lists(&self) -> usize {
        self.counts.lists.load(Ordering::Relaxed)
    }

    /// Someone touches the keyboard or mouse.
    pub fn input(&self) {
        self.tell(Happens::Input);
    }

    /// An app asks for the computer to stay awake, or no longer does.
    pub fn inhibit(&self, inhibited: bool) {
        self.tell(Happens::Inhibited(inhibited));
    }

    /// How many idle timers Stasis has, not counting the one that
    /// only checks for input.
    pub fn timers(&self) -> usize {
        self.counts.timers.load(Ordering::Relaxed)
    }

    /// How many timers only check for input.
    pub fn input_timers(&self) -> usize {
        self.counts.input_timers.load(Ordering::Relaxed)
    }

    /// How many of those have told Stasis that there is none.
    pub fn idle_input_timers(&self) -> usize {
        self.counts.idle_input_timers.load(Ordering::Relaxed)
    }
}

enum Object {
    Display,
    Registry,
    Manager,
    Output(u32),
    Control(u32),
    Seat,
    Notifier,
    LockNotifier,
    LockNotification,
    WindowList,
    /// As this connection knows it.
    Window(Window),
    Timer {
        /// Whether it ignores what apps ask for.
        input_only: bool,
        after: Duration,
        since: Instant,
        idle: bool,
    },
}

struct Client {
    stream: UnixStream,
    objects: Vec<(u32, Object)>,
    last_input: Instant,
    inhibited: bool,
    screens: bool,
    version: u32,
    window_list: Option<&'static str>,
    lock_notify: bool,
    windows: Windows,
    /// How many windows this connection was told about.
    told: u32,
}

impl Client {
    fn serve(&mut self, news: &Receiver<Happens>, counts: &Counts) -> std::io::Result<()> {
        let mut unread = Vec::new();
        loop {
            match news.try_recv() {
                Ok(Happens::Screen(change)) => {
                    for (id, object) in &self.objects {
                        match (object, change) {
                            (Object::Registry, Screen::Plug(name)) => {
                                send(&mut self.stream, *id, 0, &global(name, "wl_output", 3))?
                            }
                            (Object::Registry, Screen::Unplug(name)) => {
                                send(&mut self.stream, *id, 1, &name.to_ne_bytes())?
                            }
                            (Object::Control(name), Screen::Failed(which)) if *name == which => {
                                send(&mut self.stream, *id, 1, &[])?
                            }
                            (Object::Control(name), Screen::Lit(which)) if *name == which => {
                                send(&mut self.stream, *id, 0, &1u32.to_ne_bytes())?
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Happens::Locked(locked)) => {
                    for (id, object) in &self.objects {
                        if matches!(object, Object::LockNotification) {
                            send(&mut self.stream, *id, u32::from(!locked), &[])?;
                        }
                    }
                }
                Ok(Happens::RemoveLock) => {
                    for (id, object) in &self.objects {
                        if matches!(object, Object::Registry) {
                            send(&mut self.stream, *id, 1, &8u32.to_ne_bytes())?;
                        }
                    }
                }
                Ok(Happens::Input) => {
                    self.last_input = Instant::now();
                    self.tell_timers(false)?;
                }
                Ok(Happens::Inhibited(inhibited)) => {
                    // As in wlroots, the usual timers start again at the end.
                    self.inhibited = inhibited;
                    self.tell_inhibited()?;
                }
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => {}
            }
            self.tell_timers(true)?;
            self.tell_windows()?;

            let mut part = [0; 4096];
            match self.stream.read(&mut part) {
                Ok(0) => return Ok(()),
                Ok(length) => unread.extend(&part[..length]),
                // Nothing yet, or a signal cut the wait short.
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(error) => return Err(error),
            }
            // Each message starts with its object, then its length and kind.
            while unread.len() >= 8 {
                let (object, header) = (number(&unread, 0), number(&unread, 1));
                let length = (header >> 16) as usize;
                if unread.len() < length {
                    break;
                }
                let message: Vec<u8> = unread.drain(..length).collect();
                self.answer(object, header & 0xffff, &message[8..], counts)?;
            }
            // The connection for windows has none.
            if !self.has(|object| matches!(object, Object::Notifier)) {
                continue;
            }
            let timers = |only_input: bool| {
                let objects = self.objects.iter();
                objects.filter_map(move |(_, object)| match object {
                    Object::Timer {
                        idle, input_only, ..
                    } if *input_only == only_input => Some(*idle),
                    _ => None,
                })
            };
            let input = timers(true);
            let idle = input.clone().filter(|idle| *idle).count();
            counts.idle_input_timers.store(idle, Ordering::Relaxed);
            counts.input_timers.store(input.count(), Ordering::Relaxed);
            // If all of them are for input only, those are the usual ones.
            let timers = timers(timers(false).next().is_none());
            counts.timers.store(timers.count(), Ordering::Relaxed);
        }
    }

    fn has(&self, which: impl Fn(&Object) -> bool) -> bool {
        self.objects.iter().any(|(_, object)| which(object))
    }

    fn has_list(&self) -> bool {
        self.has(|object| matches!(object, Object::WindowList))
    }

    /// Tells what opened or closed since the last time.
    fn tell_windows(&mut self) -> std::io::Result<()> {
        let list = self
            .objects
            .iter()
            .find_map(|(id, object)| matches!(object, Object::WindowList).then_some(*id));
        let Some(list) = list else { return Ok(()) };
        let windows = self.windows.lock().unwrap().clone();
        let is_ext = self.window_list == Some(EXT_WINDOWS);
        let (title, app_id, done, closed) = if is_ext { (2, 3, 1, 0) } else { (0, 1, 5, 6) };
        for window in &windows {
            let known = self
                .objects
                .iter_mut()
                .find_map(|(id, object)| match object {
                    Object::Window(known) if known.number == window.number => Some((*id, known)),
                    _ => None,
                });
            let (id, is_new) = match known {
                Some((_, known)) if known == window => continue,
                Some((id, known)) => {
                    known.clone_from(window);
                    (id, false)
                }
                None => {
                    // Each connection counts for itself.
                    let id = MADE_HERE + self.told;
                    self.told += 1;
                    self.objects.push((id, Object::Window(window.clone())));
                    (id, true)
                }
            };
            if is_new {
                send(&mut self.stream, list, 0, &id.to_ne_bytes())?;
                send(&mut self.stream, id, title, &text("A title"))?;
            }
            send(&mut self.stream, id, app_id, &text(&window.app))?;
            if window.is_done {
                send(&mut self.stream, id, done, &[])?;
            }
        }
        let is_gone = |object: &Object| match object {
            Object::Window(window) => windows.iter().all(|open| open.number != window.number),
            _ => false,
        };
        // Stasis says goodbye to it, but nobody waits for that.
        for (id, _) in self.objects.extract_if(.., |(_, object)| is_gone(object)) {
            send(&mut self.stream, id, closed, &[])?;
        }
        Ok(())
    }

    /// Tells every timer that is due that the user is idle, or every idle one
    /// that the user is back.
    fn tell_timers(&mut self, now_idle: bool) -> std::io::Result<()> {
        let (last_input, inhibited) = (self.last_input, self.inhibited);
        for (id, object) in &mut self.objects {
            let Object::Timer {
                input_only,
                after,
                since,
                idle,
            } = object
            else {
                continue;
            };
            // As in real compositors, a new timer starts at zero.
            let may_be_idle = *input_only || !inhibited;
            // Two timers never fire at exactly the same moment.
            let extra = Duration::from_millis(if *input_only { 0 } else { 10 });
            let due = may_be_idle && last_input.max(*since).elapsed() >= *after + extra;
            if *idle != now_idle && (due || !now_idle) {
                *idle = now_idle;
                send(&mut self.stream, *id, u32::from(!now_idle), &[])?;
            }
        }
        Ok(())
    }

    /// Tells every usual timer that the user is back, as far as it knows.
    fn tell_inhibited(&mut self) -> std::io::Result<()> {
        for (id, object) in &mut self.objects {
            if let Object::Timer {
                input_only: false,
                since,
                idle,
                ..
            } = object
            {
                *since = Instant::now();
                if std::mem::take(idle) {
                    send(&mut self.stream, *id, 1, &[])?;
                }
            }
        }
        Ok(())
    }

    fn answer(
        &mut self,
        id: u32,
        request: u32,
        body: &[u8],
        counts: &Counts,
    ) -> std::io::Result<()> {
        let Some(place) = self.objects.iter().position(|(object, _)| *object == id) else {
            assert!(
                id >= MADE_HERE,
                "a request for an object that isn't there: {id}"
            );
            return Ok(());
        };
        let new = match (&self.objects[place].1, request) {
            // wl_display.sync: done, and the callback is gone again.
            (Object::Display, 0) => {
                if counts.silent.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let callback = number(body, 0);
                send(&mut self.stream, callback, 0, &[0; 4])?;
                return send(&mut self.stream, 1, 1, &callback.to_ne_bytes());
            }
            // wl_display.get_registry: this is what there is.
            (Object::Display, _) => {
                let registry = number(body, 0);
                let mut globals =
                    vec![(1, "wl_seat", 1), (2, "ext_idle_notifier_v1", self.version)];
                if self.lock_notify {
                    globals.push((8, "hyprland_lock_notifier_v1", 1));
                }
                globals.extend(self.window_list.map(|list| (3, list, 1)));
                if self.screens {
                    globals.extend([
                        (5, "wl_output", 3),
                        (6, "wl_output", 2),
                        (4, "zwlr_output_power_manager_v1", 1),
                    ]);
                }
                for (name, interface, version) in globals {
                    let global = global(name, interface, version);
                    send(&mut self.stream, registry, 0, &global)?;
                }
                (registry, Object::Registry)
            }
            // wl_registry.bind: the new object's number comes last.
            (Object::Registry, _) => {
                let object = match number(body, 0) {
                    1 => Object::Seat,
                    8 => Object::LockNotifier,
                    3 => {
                        counts.lists.fetch_add(1, Ordering::Relaxed);
                        Object::WindowList
                    }
                    2 => Object::Notifier,
                    4 => Object::Manager,
                    name => Object::Output(name),
                };
                (number(body, body.len() / 4 - 1), object)
            }
            (Object::LockNotifier, 1) => {
                let notification = number(body, 0);
                send(&mut self.stream, notification, 0, &[])?;
                (notification, Object::LockNotification)
            }
            // ext_idle_notifier_v1.get_idle_notification, or the one for input
            (Object::Notifier, 1 | 2) => {
                let timer = Object::Timer {
                    input_only: request == 2,
                    after: Duration::from_millis(number(body, 1).into()),
                    since: Instant::now(),
                    idle: false,
                };
                (number(body, 0), timer)
            }
            (Object::Manager, 0) => {
                let output = number(body, 1);
                let (_, Object::Output(name)) =
                    self.objects.iter().find(|(id, _)| *id == output).unwrap()
                else {
                    panic!("expected a screen");
                };
                let control = number(body, 0);
                send(&mut self.stream, control, 0, &1u32.to_ne_bytes())?;
                (control, Object::Control(*name))
            }
            (Object::Control(name), 0) => {
                let mode = number(body, 0);
                let action = match mode {
                    0 => Power::Off(*name),
                    1 => Power::On(*name),
                    _ => panic!("unknown power mode"),
                };
                counts.power.lock().unwrap().push(action);
                return send(&mut self.stream, id, 0, &mode.to_ne_bytes());
            }
            // Everything else that Stasis sends is a goodbye.
            _ => {
                if let Object::Control(name) = self.objects.remove(place).1 {
                    counts.power.lock().unwrap().push(Power::Destroy(name));
                }
                return send(&mut self.stream, 1, 1, &id.to_ne_bytes());
            }
        };
        self.objects.push(new);
        Ok(())
    }
}

/// Reads the number at this place, counted in numbers.
fn number(bytes: &[u8], place: usize) -> u32 {
    let start = place * 4;
    u32::from_ne_bytes(bytes[start..start + 4].try_into().unwrap())
}

fn send(stream: &mut UnixStream, object: u32, event: u32, body: &[u8]) -> std::io::Result<()> {
    let length = 8 + u32::try_from(body.len()).unwrap();
    let mut message = Vec::new();
    message.extend(object.to_ne_bytes());
    message.extend((length << 16 | event).to_ne_bytes());
    message.extend(body);
    stream.write_all(&message)
}

/// The body of wl_registry.global.
fn global(name: u32, interface: &str, version: u32) -> Vec<u8> {
    let mut body = name.to_ne_bytes().to_vec();
    body.extend(text(interface));
    body.extend(version.to_ne_bytes());
    body
}

/// Text as Wayland has it: its length, and then zeros up to a full number.
fn text(text: &str) -> Vec<u8> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let length = u32::try_from(bytes.len()).unwrap();
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let mut body = length.to_ne_bytes().to_vec();
    body.extend(bytes);
    body
}
