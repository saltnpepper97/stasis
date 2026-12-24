//! Starts the real program with a pretend compositor and pretend commands.
//! Nothing here touches the session it runs in.

mod compositor;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::sleep;
use std::time::{Duration, Instant};

use compositor::Compositor;

/// How long to wait for something that should happen right away. Only a slow
/// computer or a bug takes this long.
const PATIENCE: Duration = Duration::from_secs(5);

const fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// A running Stasis, in a folder of its own.
struct Stasis {
    folder: PathBuf,
    compositor: Compositor,
    daemon: Child,
}

impl Stasis {
    /// Commands in the config can write to `$LOG`.
    fn start(name: &str, config: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("stasis-{}-run-{name}", std::process::id()));
        std::fs::create_dir_all(folder.join("stasis")).unwrap();
        std::fs::write(
            folder.join("stasis/stasis.kugi"),
            format!(":: version 1\n{config}"),
        )
        .unwrap();
        std::fs::write(folder.join("log"), "").unwrap();
        let compositor = Compositor::start(&folder.join("wayland"));
        let daemon = command(&folder, &[]).spawn().unwrap();
        let stasis = Self {
            folder,
            compositor,
            daemon,
        };
        wait_for("Stasis to answer", || {
            stasis.ask(&["info"]).status.success()
        });
        // It may answer before the compositor has seen its idle timer.
        wait_for("the idle timer", || stasis.compositor.timers() == 1);
        stasis
    }

    fn ask(&self, args: &[&str]) -> Output {
        command(&self.folder, args).output().unwrap()
    }

    /// Runs a command that has to work, and returns what it printed.
    fn tell(&self, args: &[&str]) -> String {
        let output = self.ask(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn log(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.folder.join("log")).unwrap();
        log.lines().map(Into::into).collect()
    }

    fn wait_for_log(&self, expected: &[&str]) {
        wait_for(&format!("{expected:?}"), || self.log() == expected);
    }

    /// Follows `stasis watch`, one line at a time.
    fn watch(&self) -> Receiver<String> {
        let mut watch = command(&self.folder, &["watch"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(watch.stdout.take().unwrap()).lines();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                let _ = sender.send(line);
            }
            // It ends together with Stasis.
            let _ = watch.wait();
        });
        receiver
    }
}

impl Drop for Stasis {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn command(folder: &PathBuf, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stasis"));
    command
        .args(args)
        .env("LOG", folder.join("log"))
        .env("XDG_CONFIG_HOME", folder)
        .env("XDG_RUNTIME_DIR", folder)
        .env("WAYLAND_DISPLAY", folder.join("wayland"))
        .env_remove("WAYLAND_SOCKET")
        // Nothing is there, so the real logind never hears from these tests.
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}/no-bus", folder.display()),
        )
        .stderr(Stdio::null());
    command
}

fn wait_for(what: &str, mut happened: impl FnMut() -> bool) {
    let started = Instant::now();
    while !happened() {
        assert!(started.elapsed() < PATIENCE, "waited too long for {what}");
        sleep(ms(10));
    }
}

#[test]
fn steps_run_after_input_ends_and_resume_when_it_is_back() {
    let stasis = Stasis::start(
        "steps",
        r#"
step "dim" { at 600ms, run "echo dim >> $LOG", resume "echo undim >> $LOG" }
screen-off { at 900ms, run "echo off >> $LOG", resume "echo on >> $LOG" }
"#,
    );
    stasis.compositor.input();
    let input = Instant::now();
    stasis.wait_for_log(&["dim"]);
    assert!(input.elapsed() >= ms(600), "dimmed too early");
    stasis.wait_for_log(&["dim", "off"]);

    stasis.compositor.input();
    stasis.wait_for_log(&["dim", "off", "on", "undim"]);
    stasis.wait_for_log(&["dim", "off", "on", "undim", "dim", "off"]);
}

#[test]
fn running_a_step_never_puts_off_the_lock() {
    let stasis = Stasis::start(
        "put-off",
        r#"
step "dim" { at 1s, run "true" }
lock { at 3s, run "echo lock >> $LOG; sleep 1" }
"#,
    );
    // The first idle signal comes after 1 second, so there are runs on both
    // sides of it.
    stasis.compositor.input();
    let input = Instant::now();
    while stasis.log().is_empty() {
        assert!(input.elapsed() < ms(4000), "the lock is late");
        stasis.tell(&["run", "dim"]);
        sleep(ms(300));
    }
    assert!(input.elapsed() >= ms(3000), "the lock is early");
}

#[test]
fn a_screen_turned_off_by_hand_comes_back_on_input() {
    let stasis = Stasis::start(
        "by-hand",
        r#"screen-off { at 1h, run "echo off >> $LOG", resume "echo on >> $LOG" }"#,
    );
    assert_eq!(stasis.tell(&["run", "screen-off"]), "Running screen-off");
    stasis.wait_for_log(&["off"]);
    // Much sooner than the usual idle signal, which takes 5 seconds.
    sleep(ms(1500));
    stasis.compositor.input();
    stasis.wait_for_log(&["off", "on"]);
    wait_for("the extra timer to go", || stasis.compositor.timers() == 1);
}

#[test]
fn a_watcher_hears_every_change_once() {
    let stasis = Stasis::start("watch", r#"lock { at 1s, run "sleep 0.1; false" }"#);
    let lines = stasis.watch();
    let next = || {
        let line = lines.recv_timeout(PATIENCE).expect("a new state");
        let start = line.find(r#""state":""#).unwrap() + 9;
        line[start..].split('"').next().unwrap().to_owned()
    };
    // It may be idle already, so start from a pause.
    stasis.tell(&["pause"]);
    while next() != "paused" {}
    // Going idle and coming back changes nothing during a pause.
    stasis.compositor.input();
    assert!(lines.recv_timeout(ms(1200)).is_err(), "nothing changed");
    stasis.compositor.input();
    assert!(lines.recv_timeout(ms(200)).is_err(), "nothing changed");

    stasis.tell(&["toggle"]);
    let mut seen = vec![next()];
    while seen.last().unwrap() != "locked" {
        seen.push(next());
    }
    assert!(
        seen == ["awake", "counting", "locked"] || seen == ["counting", "locked"],
        "{seen:?}"
    );
    // The lock command failed, so the screen isn't locked after all.
    assert_eq!(next(), "counting");
    stasis.tell(&["stop"]);
    wait_for("the watcher to end", || {
        lines.try_recv() == Err(std::sync::mpsc::TryRecvError::Disconnected)
    });
}

#[test]
fn stopping_leaves_the_locker_running() {
    let mut stasis = Stasis::start(
        "stop",
        r#"lock { at 1h, run "echo locked >> $LOG; sleep 1; echo unlocked >> $LOG" }"#,
    );
    stasis.tell(&["run", "lock"]);
    stasis.wait_for_log(&["locked"]);
    assert_eq!(stasis.tell(&["stop"]), "Stopped");
    let mut exit = None;
    wait_for("Stasis to stop", || {
        exit = stasis.daemon.try_wait().unwrap();
        exit.is_some()
    });
    assert!(exit.unwrap().success());
    assert_eq!(stasis.log(), ["locked"]);
    stasis.wait_for_log(&["locked", "unlocked"]);
}

#[test]
fn a_timed_pause_holds_the_lock_off_and_then_ends() {
    let stasis = Stasis::start(
        "pause",
        r#"lock { at 500ms, run "echo lock >> $LOG; sleep 1" }"#,
    );
    stasis.compositor.input();
    stasis.tell(&["pause", "for", "2s"]);
    let paused = Instant::now();
    stasis.wait_for_log(&["lock"]);
    assert!(paused.elapsed() >= ms(2400), "locked during the pause");
}

#[test]
fn a_second_stasis_does_not_start() {
    let stasis = Stasis::start("second", "");
    let second = command(&stasis.folder, &[])
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!second.status.success());
    let error = String::from_utf8(second.stderr).unwrap();
    assert!(error.contains("already running"), "{error}");
}
