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
    inputs: Sender<()>,
    counts: Arc<Counts>,
}

#[derive(Default)]
struct Counts {
    timers: AtomicUsize,
    idle: AtomicUsize,
}

impl Compositor {
    /// Serves one program, until it leaves or this is dropped.
    pub fn start(socket: &Path) -> Self {
        let listener = UnixListener::bind(socket).unwrap();
        let (inputs, input) = channel();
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
            };
            // An error means that Stasis left.
            let _ = client.serve(&input, &shared);
        });
        Self { inputs, counts }
    }

    /// Someone touches the keyboard or mouse.
    pub fn input(&self) {
        let _ = self.inputs.send(());
    }

    /// How many idle timers Stasis has.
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
        after: Duration,
        since: Instant,
        idle: bool,
    },
}

struct Client {
    stream: UnixStream,
    objects: Vec<(u32, Object)>,
    last_input: Instant,
}

impl Client {
    fn serve(&mut self, input: &Receiver<()>, counts: &Counts) -> std::io::Result<()> {
        let mut unread = Vec::new();
        loop {
            let input = input.try_recv();
            if input == Err(TryRecvError::Disconnected) {
                return Ok(());
            }
            if input.is_ok() {
                self.last_input = Instant::now();
                self.tell_timers(false)?;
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
            let timers = self.objects.iter().filter_map(|(_, object)| match object {
                Object::Timer { idle, .. } => Some(*idle),
                _ => None,
            });
            let idle = timers.clone().filter(|idle| *idle).count();
            counts.timers.store(timers.count(), Ordering::Relaxed);
            counts.idle.store(idle, Ordering::Relaxed);
        }
    }

    /// Tells every timer that is due that the user is idle, or every idle one
    /// that the user is back.
    fn tell_timers(&mut self, now_idle: bool) -> std::io::Result<()> {
        let last_input = self.last_input;
        for (id, object) in &mut self.objects {
            let Object::Timer { after, since, idle } = object else {
                continue;
            };
            // As in real compositors, a new timer starts at zero.
            let due = last_input.max(*since).elapsed() >= *after;
            if *idle != now_idle && (due || !now_idle) {
                *idle = now_idle;
                send(&mut self.stream, *id, u32::from(!now_idle), &[])?;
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
                for (name, interface) in [(1, "wl_seat"), (2, "ext_idle_notifier_v1")] {
                    send(&mut self.stream, registry, 0, &global(name, interface))?;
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
            // ext_idle_notifier_v1.get_idle_notification
            (Object::Notifier, 1) => {
                let timer = Object::Timer {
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

/// The body of wl_registry.global, for version 1 of an interface.
fn global(name: u32, interface: &str) -> Vec<u8> {
    let mut text = interface.as_bytes().to_vec();
    text.push(0);
    let length = u32::try_from(text.len()).unwrap();
    text.resize(text.len().next_multiple_of(4), 0);
    let mut body = Vec::new();
    body.extend(name.to_ne_bytes());
    body.extend(length.to_ne_bytes());
    body.extend(text);
    body.extend(1_u32.to_ne_bytes());
    body
}
