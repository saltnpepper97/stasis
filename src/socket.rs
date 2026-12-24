//! Lets other programs ask Stasis things, and Stasis's own commands too.

use std::fs::{DirBuilder, File, TryLockError};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream as BlockingStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

use crate::protocol::{Reply, Request};

/// The longest request, so nobody can fill the memory.
const LONGEST: u64 = 64 * 1024;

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

/// The open socket. Only one Stasis can have it.
#[derive(Debug)]
pub struct Socket {
    listener: UnixListener,
    /// Held for as long as Stasis runs. The system lets go of it even after a
    /// crash, unlike the socket's file, which stays behind.
    _lock: File,
}

impl Socket {
    /// Opens the socket in `folder`, which only this user can enter.
    pub fn open(folder: &Path) -> Result<Self, OpenError> {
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
        let path = path_in(folder);
        // Stasis 1.7 has the same socket, but no lock.
        if BlockingStream::connect(&path).is_ok() {
            return Err(OpenError::AlreadyRunning);
        }
        match std::fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        Ok(Self {
            listener: UnixListener::bind(&path)?,
            _lock: lock,
        })
    }

    /// Passes on every request, until Stasis stops.
    pub async fn serve(self, asked: mpsc::UnboundedSender<Asked>) {
        loop {
            match self.listener.accept().await {
                Ok((stream, _)) => {
                    let asked = asked.clone();
                    // An error here means that the other program left.
                    tokio::spawn(async move {
                        let _ = talk(stream, asked).await;
                    });
                }
                Err(error) => {
                    eprintln!("socket: couldn't take a connection: {error}");
                    // Too many open files, for one, needs time to pass.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

/// Answers one program, line by line, until it leaves.
async fn talk(stream: UnixStream, asked: mpsc::UnboundedSender<Asked>) -> io::Result<()> {
    let (from, mut to) = stream.into_split();
    let mut from = tokio::io::BufReader::new(from);
    loop {
        let mut line = Vec::new();
        (&mut from)
            .take(LONGEST)
            .read_until(b'\n', &mut line)
            .await?;
        if line.is_empty() {
            return Ok(());
        }
        let too_long = line.len() as u64 == LONGEST && !line.ends_with(b"\n");
        let reply = if too_long {
            Reply::error("the request is too long")
        } else {
            answer(&line, &asked).await
        };
        let mut reply = serde_json::to_vec(&reply)?;
        reply.push(b'\n');
        to.write_all(&reply).await?;
        if too_long {
            return Ok(());
        }
    }
}

async fn answer(line: &[u8], asked: &mpsc::UnboundedSender<Asked>) -> Reply {
    let request = match serde_json::from_slice(line) {
        Ok(request) => request,
        Err(error) => return Reply::error(error),
    };
    let (sender, reply) = oneshot::channel();
    let _ = asked.send((request, sender));
    reply
        .await
        .unwrap_or_else(|_| Reply::error("Stasis is stopping"))
}

/// Asks the running Stasis something, and waits for the answer.
pub fn ask(folder: &Path, request: &Request) -> Result<Reply, String> {
    let mut stream = BlockingStream::connect(path_in(folder)).map_err(|error| {
        use io::ErrorKind::{ConnectionRefused, NotFound};
        match error.kind() {
            NotFound | ConnectionRefused => "Stasis isn't running".to_owned(),
            _ => format!("couldn't reach Stasis: {error}"),
        }
    })?;
    let mut exchange = || -> io::Result<Reply> {
        stream.set_read_timeout(Some(PATIENCE))?;
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        stream.write_all(&line)?;
        let mut reply = String::new();
        BufReader::new(&stream).read_line(&mut reply)?;
        Ok(serde_json::from_str(&reply)?)
    };
    let reply = exchange().map_err(|error| match error.kind() {
        io::ErrorKind::WouldBlock => "Stasis didn't answer".to_owned(),
        _ => format!("couldn't understand the answer from Stasis: {error}"),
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
    fn serve(folder: &Folder) {
        let socket = Socket::open(&folder.0).unwrap();
        let (sender, mut asked) = mpsc::unbounded_channel::<Asked>();
        tokio::spawn(socket.serve(sender));
        tokio::spawn(async move {
            while let Some((request, reply)) = asked.recv().await {
                let _ = reply.send(match request {
                    Request::Info => Reply::error("not now"),
                    _ => Reply::done(),
                });
            }
        });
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
        serve(&folder);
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
        serve(&folder);
        let replies = say(&folder, &[b'x'; LONGEST as usize], 1).await;
        assert!(replies[0].contains("too long"));
    }

    #[tokio::test]
    async fn only_one_stasis_can_run() {
        let folder = Folder::new("one");
        let first = Socket::open(&folder.0).unwrap();
        let second = Socket::open(&folder.0);
        assert!(matches!(second, Err(OpenError::AlreadyRunning)));

        // The socket's file stays, as after a crash.
        drop(first);
        assert!(path_in(&folder.0).exists());
        Socket::open(&folder.0).unwrap();
    }

    #[tokio::test]
    async fn stasis_1_7_counts_as_running() {
        let folder = Folder::new("old");
        std::fs::create_dir(&folder.0).unwrap();
        let _old = UnixListener::bind(path_in(&folder.0)).unwrap();
        let new = Socket::open(&folder.0);
        assert!(matches!(new, Err(OpenError::AlreadyRunning)));
    }

    #[test]
    fn asking_without_a_stasis_says_so() {
        let error = ask(&Folder::new("nobody").0, &Request::Info).unwrap_err();
        assert_eq!(error, "Stasis isn't running");
    }
}
