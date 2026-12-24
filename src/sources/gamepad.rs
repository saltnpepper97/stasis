//! Listens to game controllers, which Wayland knows nothing about.

mod controls;

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

use evdev::{AbsoluteAxisEvent, EventSummary, SynchronizationCode, raw_stream::RawDevice};
use rustix::fs::{
    OFlags,
    inotify::{self, CreateFlags, WatchFlags},
};
use tokio::io::{Interest, unix::AsyncFd};
use tokio::sync::{mpsc::UnboundedSender, watch::Receiver};
use tokio::task::{AbortHandle, JoinSet};

use controls::{Controls, controller_capabilities};

pub(crate) const MAX_REST: Duration = Duration::from_secs(2);
const INPUT: &str = "/dev/input";

#[derive(Clone, Copy)]
pub(crate) struct Input {
    pub at: Instant,
    pub until: Option<Instant>,
}

pub(crate) async fn watch(news: UnboundedSender<Option<Input>>, delay: Receiver<Duration>) {
    if let Err(error) = listen(news, delay).await {
        explain(error);
    }
}

fn explain(error: io::Error) {
    static DENIED: Once = Once::new();
    match error.kind() {
        ErrorKind::NotFound => {}
        _ if error.raw_os_error() == Some(rustix::io::Errno::NODEV.raw_os_error()) => {}
        ErrorKind::PermissionDenied => DENIED.call_once(|| {
            log!(
                Warn,
                "gamepad: no permission to read some controllers in /dev/input"
            );
        }),
        _ => log!(Warn, "gamepad: couldn't listen for controllers: {error}"),
    }
}

struct Reader {
    inode: u64,
    task: AbortHandle,
    until: Option<Instant>,
}

async fn listen(news: UnboundedSender<Option<Input>>, delay: Receiver<Duration>) -> io::Result<()> {
    let mut readers = HashMap::<PathBuf, Reader>::new();
    let mut tasks = JoinSet::new();
    let mut changes = watch_folder(Path::new(INPUT))?;
    let mut scan = true;
    loop {
        let mut used = None;
        if scan {
            scan = false;
            used = discover(&mut readers, &mut tasks, &delay)?;
        } else {
            let result = tokio::select! {
                change = changed(&changes) => {
                    change?;
                    changes = watch_folder(Path::new(INPUT))?;
                    scan = true;
                    continue;
                }
                Some(result) = tasks.join_next_with_id() => result,
            };
            let (id, result) = match result {
                Ok(done) => done,
                Err(error) if error.is_cancelled() => continue,
                Err(error) => return Err(io::Error::other(error)),
            };
            // A new controller may already have taken the same name.
            let Some((path, reader)) = readers.iter_mut().find(|(_, r)| r.task.id() == id) else {
                continue;
            };
            match result {
                Ok((pad, at)) => {
                    used = Some(at);
                    reader.until = pad.controls.until();
                    reader.task = tasks.spawn(pad.next(delay.clone(), true));
                }
                Err(error) => {
                    explain(error);
                    let now = Instant::now();
                    if reader.until > Some(now) {
                        used = Some(now);
                    }
                    let path = path.clone();
                    readers.remove(&path);
                }
            }
        }
        if let Some(at) = used {
            let until = readers.values().filter_map(|r| r.until).max();
            if news.send(Some(Input { at, until })).is_err() {
                return Ok(());
            }
        }
    }
}

/// Keep readers through permission changes, but never across a replacement.
fn discover(
    readers: &mut HashMap<PathBuf, Reader>,
    tasks: &mut JoinSet<io::Result<(Pad, Instant)>>,
    delay: &Receiver<Duration>,
) -> io::Result<Option<Instant>> {
    let mut used = None;
    let now = Instant::now();
    readers.retain(|path, reader| {
        if path.metadata().is_ok_and(|file| file.ino() == reader.inode) {
            return true;
        }
        reader.task.abort();
        if reader.until > Some(now) {
            used = Some(now);
        }
        false
    });
    for path in controllers(Path::new("/sys/class/input"), Path::new(INPUT))? {
        if readers.contains_key(&path) {
            continue;
        }
        let pad = match Pad::open(&path, now) {
            Ok(pad) => pad,
            Err(error) => {
                explain(error);
                continue;
            }
        };
        let until = pad.controls.until();
        if until.is_some() {
            used = Some(now);
        }
        let inode = pad.inode;
        let task = tasks.spawn(pad.next(delay.clone(), false));
        readers.insert(path, Reader { inode, task, until });
    }
    Ok(used)
}

fn watch_folder(folder: &Path) -> io::Result<AsyncFd<OwnedFd>> {
    let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
    let names = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVE;
    let flags = names | WatchFlags::ATTRIB | WatchFlags::DELETE_SELF | WatchFlags::MOVE_SELF;
    if let Err(error) = inotify::add_watch(&fd, folder, flags) {
        if error != rustix::io::Errno::NOENT {
            return Err(error.into());
        }
        // The first device can bring the directory with it.
        inotify::add_watch(&fd, folder.parent().unwrap(), names)?;
        if folder.exists() {
            inotify::add_watch(&fd, folder, flags)?;
        }
    }
    // SAFETY: the OwnedFd stays open and unchanged until deregistration.
    unsafe { Ok(AsyncFd::register_with_interest(fd, Interest::READABLE)?) }
}

async fn changed(fd: &AsyncFd<OwnedFd>) -> io::Result<()> {
    // One scan covers all changes, even if the queue overflowed.
    fd.async_io(Interest::READABLE, |fd| {
        rustix::io::read(fd, &mut [0u8; 4096])
            .map(|_| ())
            .map_err(Into::into)
    })
    .await
}

fn controllers(sys: &Path, input: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let entries = match fs::read_dir(sys) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(paths),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b"event") || !input.join(&name).exists() {
            continue;
        }
        // Never open a keyboard, mouse or a controller's companion sensors.
        let keys = fs::read_to_string(entry.path().join("device/capabilities/key"));
        match keys {
            Ok(keys) if controller_capabilities(&keys) => paths.push(input.join(name)),
            Err(error) => explain(error),
            _ => {}
        }
    }
    Ok(paths)
}

struct Pad {
    device: RawDevice,
    inode: u64,
    controls: Controls,
}

impl Pad {
    fn open(path: &Path, now: Instant) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let fd = rustix::fs::open(path, flags, rustix::fs::Mode::empty())?;
        let file = fs::File::from(fd);
        let inode = file.metadata()?.ino();
        let device = RawDevice::from_fd(file.into())?;
        let mut controls = Controls::new(device.get_absinfo()?);
        controls.pressed(device.get_key_state()?.iter(), now);
        Ok(Self {
            device,
            inode,
            controls,
        })
    }

    async fn next(
        mut self,
        mut delay: Receiver<Duration>,
        rest: bool,
    ) -> io::Result<(Self, Instant)> {
        if rest {
            // Keep the kernel queue, but take the fd out of epoll while playing.
            let wait = *delay.borrow_and_update();
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                _ = delay.changed() => {}
            }
        }
        // SAFETY: RawDevice owns its fd and never replaces it while reading.
        let mut device =
            unsafe { AsyncFd::register_with_interest(self.device, Interest::READABLE)? };
        let at = device
            .async_io_mut(Interest::READABLE, |fd| read(fd, &mut self.controls))
            .await?;
        self.device = device.into_inner();
        Ok((self, at))
    }
}

fn read(device: &mut RawDevice, controls: &mut Controls) -> io::Result<Instant> {
    let mut used = None;
    let mut dropped = false;
    loop {
        let events = match device.fetch_events() {
            Ok(events) => events,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        };
        let mut empty = true;
        for event in events {
            empty = false;
            if matches!(
                event.destructure(),
                EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _)
            ) {
                dropped = true;
                continue;
            }
            let now = Instant::now();
            let age = event.timestamp().elapsed().unwrap_or_default();
            let at = now.checked_sub(age.min(MAX_REST)).unwrap_or(now);
            if controls.update(event, at) {
                used = Some(at);
            }
        }
        if empty {
            return Err(ErrorKind::UnexpectedEof.into());
        }
    }
    if dropped {
        // A busy stick can fill the queue during the break. Recover lost
        // releases without treating an unchanged position as fresh motion.
        let now = Instant::now();
        let mut changed = controls.pressed(device.get_key_state()?.iter(), now);
        for (code, info) in device.get_absinfo()? {
            changed |= controls.update(*AbsoluteAxisEvent::new(code, info.value()), now);
        }
        if changed {
            used = Some(now);
        }
    }
    used.ok_or_else(|| ErrorKind::WouldBlock.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test]
    async fn a_device_can_appear_before_its_permissions_change() {
        let root = std::env::temp_dir().join(format!("pad-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let input = root.join("input");
        let changes = watch_folder(&input).unwrap();
        let wait = Duration::from_secs(1);
        fs::create_dir(&input).unwrap();
        timeout(wait, changed(&changes)).await.unwrap().unwrap();
        let changes = watch_folder(&input).unwrap();
        let pad = input.join("event0");
        fs::write(&pad, []).unwrap();
        timeout(wait, changed(&changes)).await.unwrap().unwrap();
        // Setting both times sends ATTRIB too, without changing permissions.
        let time = std::time::SystemTime::now();
        let times = fs::FileTimes::new().set_accessed(time).set_modified(time);
        fs::File::open(&pad).unwrap().set_times(times).unwrap();
        timeout(wait, changed(&changes)).await.unwrap().unwrap();
        fs::remove_file(pad).unwrap();
        timeout(wait, changed(&changes)).await.unwrap().unwrap();
        assert!(
            timeout(Duration::from_millis(50), changed(&changes))
                .await
                .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }
}
