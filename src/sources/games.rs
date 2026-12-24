//! Look once when the compositor has news. From then on the kernel tells us
//! when a game ends, even if its window is long gone.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use rustix::process::{Pid, PidfdFlags, getuid, pidfd_open};
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest, unix::AsyncFd};
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::game::{Game, Process, Receipt};

pub async fn watch(
    mut windows: Receiver<()>,
    games: UnboundedSender<Vec<Game>>,
    extra: Vec<String>,
) {
    let mut running = BTreeMap::new();
    let mut exits = JoinSet::new();
    loop {
        // An exit mustn't cancel a scan, or have to wait for gzip.
        let next = next_scan(&mut windows, &games, &extra);
        tokio::pin!(next);
        let found = loop {
            tokio::select! {
                found = &mut next => break found,
                Some(ended) = exits.join_next(), if !exits.is_empty() => {
                    let Ok(pid) = ended else {
                        log!(Warn, "games: lost track of a game");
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
                log!(Warn, "games: couldn't listen for the end of a game");
                continue;
            };
            running.insert(pid, game);
            exits.spawn(async move {
                if let Err(error) = fd.readable().await {
                    log!(Warn, "games: couldn't wait for a game to end: {error}");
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
    let (done, found) = oneshot::channel();
    let runtime = Handle::current();
    // Tokio would keep a thread of its own around after every look.
    std::thread::spawn(move || done.send(scan(&rules, &sender, &runtime)));
    Some(found.await.unwrap_or_else(|_| {
        log!(Warn, "games: couldn't finish looking for games");
        Vec::new()
    }))
}

fn scan(
    extra: &[String],
    games: &UnboundedSender<Vec<Game>>,
    runtime: &Handle,
) -> Vec<(Pid, OwnedFd, Game)> {
    let Ok(entries) = fs::read_dir("/proc") else {
        log!(Warn, "games: can't read /proc to find games");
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
            let game = process.game(extra, |program| receipt(program, runtime))?;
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

fn receipt(program: &Path, runtime: &Handle) -> Option<Receipt> {
    // A working folder alone isn't evidence. A script or a Wine target can
    // point outside it, even through a symlink.
    let program = program.canonicalize().ok()?;
    let file = program.ancestors().skip(1).find_map(|folder| {
        let path = folder.join(".itch/receipt.json.gz");
        openat2(
            CWD,
            path,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .ok()
    })?;
    // Open only the regular file we checked, even if the path changes.
    let file = File::from(file);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let bytes = read(File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?)?;
    runtime.block_on(async { timeout(Duration::from_secs(1), unpack(bytes)).await.ok()? })
}

async fn unpack(bytes: Vec<u8>) -> Option<Receipt> {
    #[derive(serde::Deserialize)]
    struct Install {
        game: Receipt,
    }

    let mut gzip = Command::new("gzip")
        .arg("-dc")
        .env_remove("GZIP")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut input = gzip.stdin.take()?;
    let mut output = gzip.stdout.take()?.take(LIMIT + 1);
    let mut json = Vec::new();
    let write = async move { input.write_all(&bytes).await };
    let read = async {
        if output.read_to_end(&mut json).await? as u64 > LIMIT {
            return Err(std::io::Error::other("receipt too big"));
        }
        Ok(())
    };
    let (_, _, status) = tokio::try_join!(write, read, gzip.wait()).ok()?;
    if !status.success() {
        return None;
    }
    Some(serde_json::from_slice::<Install>(&json).ok()?.game)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_receipt_cannot_lead_elsewhere_or_be_too_large() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let runtime = runtime.handle();
        let folder = std::env::temp_dir().join(format!("stasis-{}-itch", std::process::id()));
        let install = folder.join("install");
        let program = install.join("game");
        let receipt_path = install.join(".itch/receipt.json.gz");
        fs::create_dir_all(install.join(".itch")).unwrap();
        fs::write(&program, "").unwrap();
        let other = folder.join("other");
        fs::write(&other, "wrong").unwrap();
        symlink(&other, &receipt_path).unwrap();
        assert!(receipt(&program, runtime).is_none());
        fs::remove_file(&receipt_path).unwrap();
        File::create(&receipt_path)
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        assert!(receipt(&program, runtime).is_none());
        fs::remove_dir_all(folder).unwrap();
    }
}
