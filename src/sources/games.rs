//! Look once when the compositor has news. From then on the kernel tells us
//! when a game ends, even if its window is long gone.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;

use std::time::Duration;

use rustix::process::{Pid, PidfdFlags, getuid, pidfd_open};
use tokio::io::{Interest, unix::AsyncFd};

use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::timeout;

use crate::game::{Game, Process};

pub async fn watch(
    mut windows: Receiver<()>,
    games: UnboundedSender<Vec<Game>>,
    extra: Vec<String>,
) {
    let mut running = BTreeMap::new();
    let mut exits = JoinSet::new();
    loop {
        // An exit mustn't cancel a scan, or have to wait for it.
        let next = next_scan(&mut windows, &games, &extra);
        tokio::pin!(next);
        let found = loop {
            tokio::select! {
                found = &mut next => break found,
                Some(ended) = exits.join_next(), if !exits.is_empty() => {
                    let Ok(pid) = ended else {
                        log!("games: lost track of a game");
                        continue;
                    };
                    running.remove(&pid);
                    let _ = games.send(running.values().cloned().collect());
                }
            }
        };
        let Some(found) = found else { return };
        for (pid, fd, game) in found {
            let pid = pid.as_raw_pid();
            if let Some(known) = running.get_mut(&pid) {
                // A launcher can replace itself without changing pid.
                *known = game;
                continue;
            }
            // SAFETY: the pidfd stays open and unchanged while registered.
            let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) };
            let Ok(fd) = fd else {
                log!("games: couldn't listen for the end of a game");
                continue;
            };
            running.insert(pid, game);
            exits.spawn(async move {
                if let Err(error) = fd.readable().await {
                    log!("games: couldn't wait for a game to end: {error}");
                }
                pid
            });
        }
        if games.send(running.values().cloned().collect()).is_err() {
            return;
        }
    }
}

async fn next_scan(
    windows: &mut Receiver<()>,
    games: &UnboundedSender<Vec<Game>>,
    extra: &[String],
) -> Option<Vec<(Pid, OwnedFd, Game)>> {
    windows.recv().await?;
    // A launcher can show a window just before starting the game. Give
    // even the last window in a group time for that one launch.
    while let Ok(news) = timeout(Duration::from_millis(250), windows.recv()).await {
        news?;
    }
    let (rules, sender) = (extra.to_vec(), games.clone());
    match spawn_blocking(move || scan(&rules, &sender)).await {
        Ok(found) => Some(found),
        Err(error) => {
            log!("games: couldn't finish looking for games: {error}");
            Some(Vec::new())
        }
    }
}

fn scan(extra: &[String], games: &UnboundedSender<Vec<Game>>) -> Vec<(Pid, OwnedFd, Game)> {
    let Ok(entries) = fs::read_dir("/proc") else {
        log!("games: can't read /proc to find games");
        return Vec::new();
    };
    let user = getuid().as_raw();
    // Each pretend desktop has its own copies of sleep.
    let only = std::env::var_os("STASIS_TEST_GAME_DIR");
    entries
        .flatten()
        .take_while(|_| !games.is_closed())
        .filter_map(|entry| {
            let pid = Pid::from_raw(entry.file_name().to_str()?.parse().ok()?)?;
            if entry.metadata().ok()?.uid() != user {
                return None;
            }
            let dir = entry.path();
            let fd = pidfd_open(pid, PidfdFlags::empty()).ok()?;
            let exe = fs::read_link(dir.join("exe")).ok()?;
            if only.as_ref().is_some_and(|folder| !exe.starts_with(folder)) {
                return None;
            }
            let cwd = fs::read_link(dir.join("cwd")).ok()?;
            let process = Process {
                exe: &exe,
                cwd: &cwd,
                args: &read(File::open(dir.join("cmdline")).ok()?)?,
                env: &read(File::open(dir.join("environ")).ok()?)?,
            };
            let game = process.game(extra)?;
            Some((pid, fd, game))
        })
        .collect()
}

const LIMIT: u64 = 256 * 1024;

fn read(file: File) -> Option<Vec<u8>> {
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= LIMIT).then_some(bytes)
}
