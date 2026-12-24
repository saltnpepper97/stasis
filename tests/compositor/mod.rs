//! A pretend compositor with just enough Wayland for Stasis: a seat, and idle
//! timers that fire like real ones.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

pub struct Compositor {
    happens: Sender<Happens>,
    counts: Arc<Counts>,
}

enum Happens {
    Input,
    /// An app asks for the computer to stay awake, or no longer does.
    Inhibited(bool),
}

#[derive(Default)]
struct Counts {
    timers: AtomicUsize,
    idle: AtomicUsize,
}

impl Compositor {
    /// Serves one program, until it leaves or this is dropped.
    pub fn start(socket: &Path) -> Self {
        Self::with_version(socket, 2)
    }

    /// Only from version 2 on can Stasis tell input from what apps ask for.
    pub fn with_version(socket: &Path, version: u32) -> Self {
        let listener = UnixListener::bind(socket).unwrap();
        let (happens, news) = channel();
        let counts = Arc::new(Counts::default());
        let shared = counts.clone();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            // Short enough to be on time with input and timers.
            let wait = Some(Duration::from_millis(5));
            stream.set_read_timeout(wait).unwrap();
            let mut client = Client {
                stream,
                objects: vec![(1, Object::Display)],
                last_input: Instant::now(),
                inhibited: false,
                version,
            };
            // An error means that Stasis left.
            let _ = client.serve(&news, &shared);
        });
        Self { happens, counts }
    }

    /// Someone touches the keyboard or mouse.
    pub fn input(&self) {
        let _ = self.happens.send(Happens::Input);
    }

    /// An app asks for the computer to stay awake, or no longer does.
    pub fn inhibit(&self, inhibited: bool) {
        let _ = self.happens.send(Happens::Inhibited(inhibited));
    }

    /// How many idle timers Stasis has, not counting the one that
    /// only checks for input.
    pub fn timers(&self) -> usize {
        self.counts.timers.load(Ordering::Relaxed)
    }

    /// How many of them have told Stasis that the user is idle.
    pub fn idle_timers(&self) -> usize {
        self.counts.idle.load(Ordering::Relaxed)
    }
}

enum Object {
    Display,
    Registry,
    Seat,
    Notifier,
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
    version: u32,
}

impl Client {
    fn serve(&mut self, news: &Receiver<Happens>, counts: &Counts) -> std::io::Result<()> {
        let mut unread = Vec::new();
        loop {
            match news.try_recv() {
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
                self.answer(object, header & 0xffff, &message[8..])?;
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
            // If all of them are for input only, those are the usual ones.
            let timers = timers(timers(false).next().is_none());
            let idle = timers.clone().filter(|idle| *idle).count();
            counts.timers.store(timers.count(), Ordering::Relaxed);
            counts.idle.store(idle, Ordering::Relaxed);
        }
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

    fn answer(&mut self, id: u32, request: u32, body: &[u8]) -> std::io::Result<()> {
        let Some(place) = self.objects.iter().position(|(object, _)| *object == id) else {
            panic!("a request for an object that isn't there: {id}");
        };
        let new = match (&self.objects[place].1, request) {
            // wl_display.sync: done, and the callback is gone again.
            (Object::Display, 0) => {
                let callback = number(body, 0);
                send(&mut self.stream, callback, 0, &[0; 4])?;
                return send(&mut self.stream, 1, 1, &callback.to_ne_bytes());
            }
            // wl_display.get_registry: this is what there is.
            (Object::Display, _) => {
                let registry = number(body, 0);
                for (name, interface, version) in
                    [(1, "wl_seat", 1), (2, "ext_idle_notifier_v1", self.version)]
                {
                    let global = global(name, interface, version);
                    send(&mut self.stream, registry, 0, &global)?;
                }
                (registry, Object::Registry)
            }
            // wl_registry.bind: the new object's number comes last.
            (Object::Registry, _) => {
                let object = match number(body, 0) {
                    1 => Object::Seat,
                    _ => Object::Notifier,
                };
                (number(body, body.len() / 4 - 1), object)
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
            // Everything else that Stasis sends is a goodbye.
            _ => {
                self.objects.remove(place);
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
    let mut text = interface.as_bytes().to_vec();
    text.push(0);
    let length = u32::try_from(text.len()).unwrap();
    text.resize(text.len().next_multiple_of(4), 0);
    let mut body = Vec::new();
    body.extend(name.to_ne_bytes());
    body.extend(length.to_ne_bytes());
    body.extend(text);
    body.extend(version.to_ne_bytes());
    body
}
