//! Lets other programs ask Stasis things, and Stasis's own commands too.

use std::fs::{DirBuilder, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream as BlockingStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

use crate::protocol::{Reply, Request};

/// The longest request, so nobody can fill the memory.
const LONGEST: u64 = 64 * 1024;

/// How many programs can be connected at once. Each one is an open file, and
/// without any left Stasis couldn't start the lock command. Many systems allow
/// 1024.
const MOST: usize = 64;

/// How long a command waits for Stasis to answer.
const PATIENCE: Duration = Duration::from_secs(5);

/// A request, and where to send the reply.
pub type Asked = (Request, oneshot::Sender<Reply>);

#[derive(Debug)]
pub enum OpenError {
    AlreadyRunning,
    Io(io::Error),
}

impl From<io::Error> for OpenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Makes sure that no other Stasis runs, for as long as the file stays open.
/// The system closes it even after a crash. `folder` is for this user only.
pub fn claim(folder: &Path) -> Result<File, OpenError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let lock = File::create(folder.join("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(OpenError::AlreadyRunning),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    // Stasis 1.7 has the same socket, but another lock.
    if BlockingStream::connect(path_in(folder)).is_ok() {
        return Err(OpenError::AlreadyRunning);
    }
    Ok(lock)
}

/// Opens the socket. Only for the Stasis that has claimed the folder, as it
/// replaces the socket that an earlier one left behind.
pub fn listen(folder: &Path) -> io::Result<UnixListener> {
    let path = path_in(folder);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    UnixListener::bind(&path)
}

/// Passes on every request, until Stasis stops. `state` is a line of JSON for
/// those who subscribe.
pub async fn serve(
    listener: UnixListener,
    asked: mpsc::UnboundedSender<Asked>,
    state: watch::Receiver<String>,
) {
    let places = Arc::new(Semaphore::new(MOST));
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let Ok(place) = places.clone().try_acquire_owned() else {
                    refuse(&stream);
                    continue;
                };
                let (asked, state) = (asked.clone(), state.clone());
                tokio::spawn(async move {
                    // An error here means that the other program left.
                    let _ = talk(stream, asked, state).await;
                    drop(place);
                });
            }
            Err(error) => {
                log!(Warn, "socket: couldn't take a connection: {error}");
                // Too many open files, for one, needs time to pass.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

fn refuse(stream: &UnixStream) {
    let reply = Reply::error(
        "too many programs are connected to Stasis. One of them may not be closing its connections",
    );
    if let Ok(mut line) = serde_json::to_vec(&reply) {
        line.push(b'\n');
        // It fits in the empty buffer, or the other program already left.
        let _ = stream.try_write(&line);
    }
}

/// Answers one program, line by line, until it leaves. A subscriber also gets
/// every new state, or only the newest if it reads slowly.
async fn talk(
    stream: UnixStream,
    asked: mpsc::UnboundedSender<Asked>,
    mut state: watch::Receiver<String>,
) -> io::Result<()> {
    let (from, mut to) = stream.into_split();
    let mut from = tokio::io::BufReader::new(from);
    let mut line = Vec::new();
    let mut subscribed = false;
    loop {
        // What was read so far stays in `line` when a new state comes first.
        let left = LONGEST - line.len() as u64;
        let mut rest = (&mut from).take(left);
        tokio::select! {
            read = rest.read_until(b'\n', &mut line) => {
                read?;
            }
            Ok(()) = state.changed(), if subscribed => {
                let new = state.borrow_and_update().clone();
                to.write_all(new.as_bytes()).await?;
                continue;
            }
        }
        if line.is_empty() {
            return Ok(());
        }
        if line.len() as u64 == LONGEST && !line.ends_with(b"\n") {
            return say(&mut to, &Reply::error("the request is too long")).await;
        }
        match serde_json::from_slice(&line) {
            Ok(Request::Subscribe {}) => {
                say(&mut to, &Reply::done()).await?;
                subscribed = true;
                state.mark_changed();
            }
            Ok(request) => {
                let stop = request == Request::Stop {};
                if stop {
                    // Afterwards there is nobody left to say it. Whoever asked
                    // may be gone already, and still wants Stasis to stop.
                    let _ = say(&mut to, &Reply::done()).await;
                }
                let (sender, reply) = oneshot::channel();
                let _ = asked.send((request, sender));
                let stopping = |_| Reply::error("Stasis is stopping");
                let reply = reply.await.unwrap_or_else(stopping);
                if !stop {
                    say(&mut to, &reply).await?;
                }
            }
            Err(error) => say(&mut to, &Reply::error(error)).await?,
        }
        line.clear();
    }
}

async fn say(to: &mut OwnedWriteHalf, reply: &Reply) -> io::Result<()> {
    let mut line = serde_json::to_vec(reply)?;
    line.push(b'\n');
    to.write_all(&line).await
}

/// Asks the running Stasis something, and waits for the answer.
pub fn ask(folder: &Path, request: &Request) -> Result<Reply, String> {
    let mut stream = connect(folder)?;
    let reply = exchange(&mut stream, request)?;
    if *request == (Request::Stop {}) {
        // It hangs up when it is gone, and then another one can start.
        let _ = stream.read_to_end(&mut Vec::new());
    }
    Ok(reply)
}

pub(crate) const STOPPED: &str = "Stasis stopped";
pub(crate) const ABSENT: &str = "Stasis isn't running";

/// Passes on the state, and every new one as a line of JSON, until `show` has
/// had enough or Stasis stops.
pub fn subscribe(folder: &Path, mut show: impl FnMut(&str) -> bool) -> Result<(), String> {
    let mut stream = connect(folder)?;
    exchange(&mut stream, &Request::Subscribe {})?;
    // The next change may be hours away.
    let lost = |error: io::Error| format!("lost Stasis: {error}");
    stream.get_ref().set_read_timeout(None).map_err(lost)?;
    for line in stream.lines() {
        if !show(&line.map_err(lost)?) {
            return Ok(());
        }
    }
    Err(STOPPED.into())
}

fn connect(folder: &Path) -> Result<BufReader<BlockingStream>, String> {
    let stream = BlockingStream::connect(path_in(folder)).map_err(|error| {
        use io::ErrorKind::{ConnectionRefused, NotFound};
        match error.kind() {
            NotFound | ConnectionRefused => ABSENT.to_owned(),
            _ => format!("couldn't reach Stasis: {error}"),
        }
    })?;
    Ok(BufReader::new(stream))
}

fn exchange(stream: &mut BufReader<BlockingStream>, request: &Request) -> Result<Reply, String> {
    let mut exchange = || -> io::Result<Reply> {
        stream.get_ref().set_read_timeout(Some(PATIENCE))?;
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        // Stasis may have refused and hung up already. The reason is still
        // there to read, and without one, reading fails as well.
        let _ = stream.get_mut().write_all(&line);
        let mut reply = String::new();
        stream.read_line(&mut reply)?;
        Ok(serde_json::from_str(&reply)?)
    };
    let reply = exchange().map_err(|error| {
        use io::ErrorKind::{ConnectionReset, UnexpectedEof, WouldBlock};
        match error.kind() {
            WouldBlock => "Stasis didn't answer".to_owned(),
            ConnectionReset | UnexpectedEof => "Stasis stopped before it answered".to_owned(),
            _ => format!("couldn't understand the answer from Stasis: {error}"),
        }
    })?;
    match reply.error {
        Some(error) => Err(error),
        None => Ok(reply),
    }
}

/// Where the socket lives.
pub fn folder() -> Result<PathBuf, &'static str> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|folder| !folder.is_empty())
        .map(|folder| PathBuf::from(folder).join("stasis"))
        .ok_or("XDG_RUNTIME_DIR isn't set")
}

fn path_in(folder: &Path) -> PathBuf {
    folder.join("stasis.sock")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use super::*;

    /// A folder that goes away with the test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("stasis-{}-{name}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Opens a socket that answers `info` with an error and the rest with ok.
    fn serve(folder: &Folder) -> watch::Sender<String> {
        std::fs::create_dir(&folder.0).unwrap();
        let (sender, mut asked) = mpsc::unbounded_channel::<Asked>();
        let (states, state) = watch::channel("first\n".to_owned());
        tokio::spawn(super::serve(listen(&folder.0).unwrap(), sender, state));
        tokio::spawn(async move {
            while let Some((request, reply)) = asked.recv().await {
                let _ = reply.send(match request {
                    Request::Info {} => Reply::error("not now"),
                    _ => Reply::done(),
                });
            }
        });
        states
    }

    async fn say(folder: &Folder, text: &[u8], replies: usize) -> Vec<String> {
        let stream = UnixStream::connect(path_in(&folder.0)).await.unwrap();
        let (from, mut to) = stream.into_split();
        to.write_all(text).await.unwrap();
        let mut lines = tokio::io::BufReader::new(from).lines();
        let mut got = Vec::new();
        // The sending side stays open, which 1.7 never answered.
        while got.len() < replies {
            let line = tokio::time::timeout(PATIENCE, lines.next_line()).await;
            got.push(line.unwrap().unwrap().unwrap());
        }
        got
    }

    #[tokio::test]
    async fn every_line_gets_one_line_back() {
        let folder = Folder::new("lines");
        let _states = serve(&folder);
        let text = b"{\"cmd\":\"resume\"}\n{\"cmd\":\"dance\"}\nnot json\n{\"cmd\":\"info\"}\n";
        let replies = say(&folder, text, 4).await;
        assert_eq!(replies[0], r#"{"ok":true}"#);
        assert!(replies[1].starts_with(r#"{"ok":false,"error":"unknown variant `dance`"#));
        assert!(replies[2].starts_with(r#"{"ok":false,"#));
        assert_eq!(replies[3], r#"{"ok":false,"error":"not now"}"#);
    }

    #[tokio::test]
    async fn an_endless_line_is_refused() {
        let folder = Folder::new("endless");
        let _states = serve(&folder);
        let replies = say(&folder, &[b'x'; LONGEST as usize], 1).await;
        assert!(replies[0].contains("too long"));
    }

    #[test]
    fn only_one_stasis_can_run() {
        let folder = Folder::new("one");
        let first = claim(&folder.0).unwrap();
        // The lock alone has to do, as the socket opens later or not at all.
        assert!(matches!(claim(&folder.0), Err(OpenError::AlreadyRunning)));
        let mode = std::fs::metadata(&folder.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        drop(first);
        // Another test may be starting a command, which has a copy of every
        // open file for a moment.
        let started = Instant::now();
        while claim(&folder.0).is_err() {
            assert!(started.elapsed() < PATIENCE);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[tokio::test]
    async fn a_socket_left_by_a_crash_is_replaced() {
        let folder = Folder::new("crash");
        std::fs::create_dir(&folder.0).unwrap();
        drop(listen(&folder.0).unwrap());
        assert!(path_in(&folder.0).exists());
        let _new = listen(&folder.0).unwrap();
        assert!(BlockingStream::connect(path_in(&folder.0)).is_ok());
    }

    #[tokio::test]
    async fn stasis_1_7_counts_as_running() {
        let folder = Folder::new("old");
        std::fs::create_dir(&folder.0).unwrap();
        let _old = UnixListener::bind(path_in(&folder.0)).unwrap();
        assert!(matches!(claim(&folder.0), Err(OpenError::AlreadyRunning)));
    }

    #[test]
    fn asking_without_a_stasis_says_so() {
        let error = ask(&Folder::new("nobody").0, &Request::Info {}).unwrap_err();
        assert_eq!(error, "Stasis isn't running");
    }

    // Every open file counts, and without any left no command can start.
    #[tokio::test]
    async fn a_program_that_leaks_connections_runs_into_a_limit() {
        let folder = Folder::new("leak");
        let _states = serve(&folder);
        let mut leaked = Vec::new();
        for _ in 0..200 {
            leaked.push(UnixStream::connect(path_in(&folder.0)).await.unwrap());
        }
        let refused = tokio::io::BufReader::new(leaked.pop().unwrap());
        let line = tokio::time::timeout(PATIENCE, refused.lines().next_line()).await;
        assert!(line.unwrap().unwrap().unwrap().contains("too many"));

        drop(leaked);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let replies = say(&folder, b"{\"cmd\":\"resume\"}\n", 1).await;
        assert_eq!(replies[0], r#"{"ok":true}"#);
    }

    #[test]
    fn a_refusal_is_read_even_if_stasis_already_hung_up() {
        let (ours, theirs) = BlockingStream::pair().unwrap();
        (&theirs)
            .write_all(b"{\"ok\":false,\"error\":\"full\"}\n")
            .unwrap();
        drop(theirs);
        let refused = exchange(&mut BufReader::new(ours), &Request::Info {});
        assert_eq!(refused, Err("full".into()));
    }

    #[tokio::test]
    async fn a_subscriber_gets_the_state_and_every_change() {
        let folder = Folder::new("subscribe");
        let states = serve(&folder);
        let stream = UnixStream::connect(path_in(&folder.0)).await.unwrap();
        let (from, mut to) = stream.into_split();
        let mut lines = tokio::io::BufReader::new(from).lines();
        let mut next = async || {
            let line = tokio::time::timeout(PATIENCE, lines.next_line()).await;
            line.unwrap().unwrap().unwrap()
        };

        to.write_all(b"{\"cmd\":\"subscribe\"}\n").await.unwrap();
        assert_eq!(next().await, r#"{"ok":true}"#);
        assert_eq!(next().await, "first");

        // A change in the middle of a request doesn't lose its first half.
        to.write_all(b"{\"cmd\":\"re").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        states.send("second\n".into()).unwrap();
        assert_eq!(next().await, "second");
        to.write_all(b"sume\"}\n").await.unwrap();
        assert_eq!(next().await, r#"{"ok":true}"#);
    }

    #[tokio::test]
    async fn only_a_subscriber_hears_about_changes() {
        let folder = Folder::new("quiet");
        let states = serve(&folder);
        let stream = UnixStream::connect(path_in(&folder.0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        states.send("second\n".into()).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let read = stream.try_read(&mut [0; 10]);
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    #[tokio::test]
    async fn stop_works_even_if_nobody_waits_for_the_answer() {
        let folder = Folder::new("stop");
        std::fs::create_dir(&folder.0).unwrap();
        let (sender, mut asked) = mpsc::unbounded_channel::<Asked>();
        let (_states, state) = watch::channel(String::new());
        let mut stream = BlockingStream::connect({
            tokio::spawn(super::serve(listen(&folder.0).unwrap(), sender, state));
            path_in(&folder.0)
        })
        .unwrap();
        stream.write_all(b"{\"cmd\":\"stop\"}\n").unwrap();
        drop(stream);
        let request = tokio::time::timeout(Duration::from_secs(1), asked.recv()).await;
        assert_eq!(request.unwrap().unwrap().0, Request::Stop {});
    }
}
