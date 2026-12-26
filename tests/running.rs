//! Starts the real program with a pretend compositor and pretend commands.
//! Nothing here touches the session it runs in.

mod bus;
mod compositor;

use std::fs::Permissions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::sleep;
use std::time::{Duration, Instant};

use bus::{App, Bus, Desktop, Logind, Notice, Notifications, Order, Portal, Session, UPower};
use compositor::{Compositor, EXT_WINDOWS, Power::*, Screen::*, WLR_WINDOWS};

/// How long to wait for something that should happen right away. Only a slow
/// computer or a bug takes this long.
const PATIENCE: Duration = Duration::from_secs(5);

const fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// A folder that goes away with the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("stasis-{}-run-{name}", std::process::id());
        let folder = Self(std::env::temp_dir().join(name));
        std::fs::create_dir_all(&folder.0).unwrap();
        std::fs::write(folder.0.join("log"), "").unwrap();
        folder
    }

    fn config(&self) -> PathBuf {
        self.0.join(".config/stasis/stasis.kugi")
    }

    fn write_config(&self, config: &str) {
        let config = format!(":: version 1\n{config}");
        let path = self.config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, config).unwrap();
    }

    /// What the daemon had to say.
    fn messages(&self) -> String {
        std::fs::read_to_string(self.0.join("messages")).unwrap_or_default()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A running Stasis, in a folder of its own.
struct Stasis {
    folder: Folder,
    compositor: Compositor,
    daemon: Child,
}

impl Stasis {
    /// Commands in the config can write to `$LOG`.
    fn start(name: &str, config: &str) -> Self {
        Self::start_in(Folder::new(name), config)
    }

    fn start_in(folder: Folder, config: &str) -> Self {
        folder.write_config(config);
        Self::launch_in(folder)
    }

    fn launch_in(folder: Folder) -> Self {
        let (compositor, daemon) = launch(&folder);
        let stasis = Self {
            folder,
            compositor,
            daemon,
        };
        stasis.wait_until_ready();
        stasis
    }

    /// Doesn't wait until it is ready.
    fn launch_with(folder: Folder, compositor: Compositor) -> Self {
        let messages = std::fs::File::create(folder.0.join("messages")).unwrap();
        let daemon = command(&folder, &[]).stderr(messages).spawn().unwrap();
        Self {
            folder,
            compositor,
            daemon,
        }
    }

    fn restart(&mut self) {
        self.tell(&["stop"]);
        self.daemon.wait().unwrap();
        std::fs::remove_file(self.folder.0.join("wayland")).unwrap();
        (self.compositor, self.daemon) = launch(&self.folder);
        self.wait_until_ready();
    }

    fn wait_until_ready(&self) {
        wait_for("Stasis to answer", || self.ask(&["info"]).status.success());
        // It may answer before the compositor has seen its idle timer.
        wait_for("the idle timer", || self.compositor.timers() == 1);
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
        let log = std::fs::read_to_string(self.folder.0.join("log")).unwrap();
        log.lines().map(Into::into).collect()
    }

    fn wait_for_log(&self, expected: &[&str]) {
        wait_for(&format!("{expected:?}"), || self.log() == expected);
    }

    /// Follows `stasis watch`, one line at a time.
    fn watch(&self) -> Receiver<String> {
        self.follow(&["watch"])
    }

    fn follow(&self, args: &[&str]) -> Receiver<String> {
        let mut watch = command(&self.folder, args)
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
        if std::thread::panicking() {
            eprintln!("Stasis said:\n{}", self.folder.messages());
        }
    }
}

fn launch(folder: &Folder) -> (Compositor, Child) {
    let compositor = Compositor::start(&folder.0.join("wayland"));
    let messages = std::fs::File::create(folder.0.join("messages")).unwrap();
    let daemon = command(folder, &[]).stderr(messages).spawn().unwrap();
    (compositor, daemon)
}

fn command(folder: &Folder, args: &[&str]) -> Command {
    let folder = &folder.0;
    // With programs of its own, a test never runs a real locker by accident.
    let programs = folder.join("bin");
    let path = if programs.exists() {
        programs.into_os_string()
    } else {
        std::env::var_os("PATH").unwrap()
    };
    let bus = format!("unix:path={}/bus", folder.display());
    let mut command = Command::new(env!("CARGO_BIN_EXE_stasis"));
    command
        .args(args)
        .env("LOG", folder.join("log"))
        .env("STASIS_TEST_GAME_DIR", folder.join("games"))
        .env("PATH", path)
        .env("XDG_RUNTIME_DIR", folder)
        .env("HOME", folder)
        .env("XDG_CONFIG_HOME", folder.join(".config"))
        .env("XDG_STATE_HOME", folder.join(".local/state"))
        .env("WAYLAND_DISPLAY", folder.join("wayland"))
        .env_remove("WAYLAND_SOCKET")
        // The same goes for sound.
        .env("PIPEWIRE_REMOTE", folder.join("pipewire"))
        .env("PULSE_SERVER", format!("unix:{}/pulse", folder.display()))
        // Never the real ones. Nothing is there unless the test starts it.
        .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .stderr(Stdio::piped());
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
step "dim" { at 1500ms, run "echo dim >> $LOG", resume "echo undim >> $LOG" }
screen-off { at 1800ms, run "echo off >> $LOG", resume "echo on >> $LOG" }
"#,
    );
    let input = Instant::now();
    stasis.compositor.input();
    stasis.wait_for_log(&["dim"]);
    let dimmed = input.elapsed();
    // Counting from the idle signal instead of the input takes 3 seconds.
    assert!(dimmed >= ms(1500) && dimmed < ms(2700), "{dimmed:?}");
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
step "dim" { at 2s, run "true" }
lock { at 4s, run "echo lock >> $LOG; sleep 1" }
"#,
    );
    // The first idle signal comes after 2 seconds, so there are runs on both
    // sides of it.
    let input = Instant::now();
    stasis.compositor.input();
    while stasis.log().is_empty() {
        assert!(input.elapsed() < PATIENCE * 2, "the screen never locked");
        stasis.tell(&["run", "dim"]);
        sleep(ms(200));
    }
    let locked = input.elapsed();
    // Counting from the last `run` takes 6 seconds or more.
    assert!(locked >= ms(4000) && locked < ms(5500), "{locked:?}");
}

#[test]
fn a_screen_turned_off_by_hand_comes_back_on_input() {
    let stasis = Stasis::start(
        "by-hand",
        r#"
screen-off { at 1h, run "echo off >> $LOG", resume "echo on >> $LOG" }
keep-awake { games false }
"#,
    );
    assert_eq!(stasis.tell(&["run", "screen-off"]), "Running screen-off");
    stasis.wait_for_log(&["off"]);
    let asked = Instant::now();
    wait_for("an idle signal", || {
        stasis.compositor.idle_input_timers() > 0
    });
    // The usual one takes 5 seconds.
    assert!(asked.elapsed() < ms(4000), "the signal came late");
    stasis.compositor.input();
    stasis.wait_for_log(&["off", "on"]);
    assert_eq!(stasis.compositor.connections(), 1);
    wait_for("the extra timer to go", || {
        stasis.compositor.input_timers() == 1
    });
}

fn with_screens(folder: Folder, config: &str) -> Stasis {
    folder.write_config(config);
    let compositor = Compositor::with_screens(&folder.0.join("wayland"));
    let stasis = Stasis::launch_with(folder, compositor);
    stasis.wait_until_ready();
    stasis
}

#[test]
fn screens_come_back_without_waiting_for_a_slow_command() {
    let stasis = with_screens(
        Folder::new("screens"),
        r#"
screen-off { at 300ms }
step "slow" { at 300ms, run "echo slow >> $LOG; sleep 3" }
"#,
    );
    let desk = &stasis.compositor;
    stasis.wait_for_log(&["slow"]);
    wait_for("both screens off", || desk.power() == [Off(5), Off(6)]);
    desk.screen(Lit(5));
    desk.screen(Plug(7));
    wait_for("the new screen off", || desk.power().contains(&Off(7)));
    let start = Instant::now();
    desk.input();
    wait_for("all screens on", || desk.power().contains(&On(7)));
    assert!(start.elapsed() < ms(1000));
    assert_eq!(desk.power(), [Off(5), Off(6), Off(7), On(5), On(6), On(7)]);
}

#[test]
fn losing_two_screens_does_not_stop_the_third_coming_back() {
    let mut stasis = with_screens(Folder::new("unplug"), "screen-off { at 1h }");
    let desk = &stasis.compositor;
    stasis.tell(&["run", "screen-off"]);
    wait_for("both screens off", || desk.power().len() == 2);
    desk.screen(Plug(7));
    desk.screen(Unplug(5));
    desk.screen(Failed(6));
    wait_for("both controls gone", || desk.power().contains(&Destroy(6)));
    assert_eq!(
        desk.power(),
        [Off(5), Off(6), Off(7), Destroy(5), Destroy(6)]
    );
    terminate(&stasis.daemon);
    assert!(stasis.daemon.wait().unwrap().success());
    wait_for("the last screen on", || desk.power().contains(&On(7)));
    assert!(!desk.power().contains(&On(5)));
}

#[test]
fn screens_come_back_on_stop() {
    let mut stasis = with_screens(Folder::new("lights"), "screen-off { at 1h }");
    stasis.tell(&["run", "screen-off"]);
    wait_for("both screens off", || stasis.compositor.power().len() == 2);
    stasis.tell(&["stop"]);
    assert!(stasis.daemon.wait().unwrap().success());
    wait_for("the connection to close", || {
        stasis.compositor.power().contains(&Disconnected)
    });
    assert_eq!(
        stasis.compositor.power(),
        [Off(5), Off(6), On(5), On(6), Disconnected]
    );
}

#[test]
fn stopping_does_not_wait_forever_for_the_compositor() {
    let mut stasis = with_screens(Folder::new("no-sync"), "screen-off { at 1h }");
    stasis.tell(&["run", "screen-off"]);
    wait_for("both screens off", || stasis.compositor.power().len() == 2);
    stasis.compositor.stop_answering_sync();
    terminate(&stasis.daemon);
    wait_for("Stasis to stop", || {
        stasis.daemon.try_wait().unwrap().is_some()
    });
    assert!(
        stasis
            .folder
            .messages()
            .contains("didn't confirm it got the requests")
    );
    assert!(
        stasis
            .compositor
            .power()
            .starts_with(&[Off(5), Off(6), On(5), On(6)])
    );
}

#[test]
fn only_the_settings_without_commands_need_screen_controls() {
    let folder = Folder::new("outputs");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::start(&bus);
    let stasis = with_screens(
        folder,
        r#"
screen-off { at 1h }
keep-awake { games false }
on-battery { screen-off { run "echo off >> $LOG", resume "echo on >> $LOG" } }
"#,
    );
    wait_for("the power source", || {
        stasis.tell(&["info", "--json"]).contains(r#""power":"ac""#)
    });
    stasis.tell(&["run", "screen-off"]);
    let desk = &stasis.compositor;
    wait_for("both screens off", || desk.power().len() == 2);
    upower.order(Order::Battery(true));
    wait_for("the connection to close", || {
        desk.power().contains(&Disconnected)
    });
    stasis.tell(&["run", "screen-off"]);
    stasis.tell(&["pause"]);
    stasis.wait_for_log(&["off", "on"]);
    assert_eq!(desk.power(), [Off(5), Off(6), On(5), On(6), Disconnected]);
    assert_eq!(desk.connections(), 2);
}

#[test]
fn a_compositor_without_screen_controls_needs_commands() {
    let stasis = Stasis::start("no-power", "screen-off { at 1h }");
    for _ in 0..2 {
        stasis.tell(&["run", "screen-off"]);
        stasis.tell(&["reload"]);
    }
    let message = "screen-off needs run and resume on this compositor";
    assert_eq!(stasis.folder.messages().matches(message).count(), 1);
}

#[test]
fn waybar_can_start_first_and_outlive_stasis() {
    let folder = Folder::new("bar");
    folder.write_config(
        r#"lock { at 1h, run "true" }
profile "tv" { lock { at 2h } }"#,
    );
    let offline = serde_json::json!({
        "text": "", "alt": "not_running", "class": "not_running",
        "tooltip": "Stasis not running"
    });
    let watch = ["watch", "--waybar"];
    let output = command(&folder, &watch).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        offline
    );
    let stasis = Stasis::launch_in(folder);
    let info =
        || serde_json::from_str::<serde_json::Value>(&stasis.tell(&["info", "--json"])).unwrap();
    let active = info();
    assert_eq!(active["profile"], "default");
    assert_eq!(active["class"], "idle_active");
    assert_eq!(active["text"], "active");
    assert_eq!(active["v"], 1);

    stasis.tell(&["pause"]);
    let lines = stasis.follow(&watch);
    let next = || {
        let line = lines.recv_timeout(PATIENCE).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let check = |text: &str, class: &str, profile: &str| {
        let line = next();
        assert_eq!(line.as_object().unwrap().len(), 4);
        assert_eq!(line["class"], class);
        assert_eq!(line["alt"], class);
        assert_eq!(line["text"], text);
        assert!(line["tooltip"].as_str().unwrap().contains(&format!(
            "Profile: {}",
            if profile == "default" {
                "none"
            } else {
                profile
            }
        )));
        let snapshot = info();
        assert_eq!(snapshot["profile"], profile);
        for field in ["text", "alt", "class", "tooltip"] {
            assert_eq!(line[field], snapshot[field]);
        }
    };
    check("manual", "manually_inhibited", "default");
    stasis.tell(&["profile", "tv"]);
    check("manual", "manually_inhibited", "tv");
    stasis.tell(&["run", "lock"]);
    check("locked", "locked", "tv");
    stasis.tell(&["stop"]);
    assert_eq!(next(), offline);
    assert_eq!(
        lines.recv_timeout(PATIENCE),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    let mut stopped = offline;
    stopped["profile"] = serde_json::Value::Null;
    assert_eq!(info(), stopped);
}

#[test]
fn waybar_shows_a_full_hold_as_inhibited() {
    let stasis = Stasis::start("held", r#"step "dim" { at 500ms, run "echo dim >> $LOG" }"#);
    stasis.wait_for_log(&["dim"]);
    stasis.compositor.inhibit(true);
    wait_for("the hold", || {
        stasis.tell(&["info"]).starts_with("Kept awake")
    });
    let line = stasis
        .follow(&["watch", "--waybar"])
        .recv_timeout(PATIENCE)
        .unwrap();
    let bar: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(bar["class"], "idle_inhibited");
    assert_eq!(bar["text"], "inhibited");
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
        r#"lock { at 1h, run "echo locked >> $LOG; sleep 2; echo unlocked >> $LOG" }"#,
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
        r#"lock { at 1500ms, run "echo lock >> $LOG; sleep 1" }"#,
    );
    stasis.compositor.input();
    let paused = Instant::now();
    stasis.tell(&["pause", "for", "2s"]);
    stasis.wait_for_log(&["lock"]);
    assert!(paused.elapsed() >= ms(3500), "locked too early");
}

#[test]
fn a_second_stasis_does_not_start() {
    let stasis = Stasis::start("second", "");
    let messages = stasis.folder.0.join("second");
    let mut second = command(&stasis.folder, &[])
        .stderr(std::fs::File::create(&messages).unwrap())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while second.try_wait().unwrap().is_none() && started.elapsed() < PATIENCE {
        sleep(ms(10));
    }
    let _ = second.kill();
    assert!(!second.wait().unwrap().success());
    let error = std::fs::read_to_string(messages).unwrap();
    assert!(error.contains("already running"), "{error}");
}

// Ctrl+C in a terminal goes to the whole group, and must not stop a locker.
#[test]
fn a_locker_is_in_a_process_group_of_its_own() {
    let stasis = Stasis::start(
        "group",
        r#"lock { at 1h, run "cut -d ' ' -f 1,5 /proc/$$/stat >> $LOG" }"#,
    );
    stasis.tell(&["run", "lock"]);
    wait_for("the locker", || !stasis.log().is_empty());
    let log = stasis.log();
    let (process, group) = log[0].split_once(' ').unwrap();
    assert_eq!(process, group);
}

#[test]
fn a_reload_replaces_the_steps_and_a_mistake_changes_nothing() {
    let stasis = Stasis::start(
        "reload",
        r#"step "dim" { at 500ms, run "echo dim >> $LOG", resume "echo undim >> $LOG" }"#,
    );
    let lines = stasis.watch();
    stasis.wait_for_log(&["dim"]);
    while lines.recv_timeout(ms(300)).is_ok() {}

    stasis.folder.write_config("lok { at 5m }");
    let refused = stasis.ask(&["reload"]);
    assert!(!refused.status.success());
    let error = String::from_utf8(refused.stderr).unwrap();
    assert!(error.contains("stasis.kugi:2"), "{error}");
    assert!(lines.recv_timeout(ms(300)).is_err(), "nothing changed");
    let info = stasis.tell(&["info"]);
    assert!(info.ends_with("Steps: dim at 1s"), "{info}");

    stasis.folder.write_config(
        r#"
! lock { at 5m, at 6m }
step "new" { at 1s, run "echo new >> $LOG", resume "echo back >> $LOG" }
"#,
    );
    let reloaded = Instant::now();
    let answer = stasis.tell(&["reload"]);
    assert!(answer.contains("defined twice"), "{answer}");
    assert!(answer.contains("Steps: new at 1s"), "{answer}");
    let line = lines.recv_timeout(PATIENCE).unwrap();
    assert!(line.contains(r#""step":"new""#), "{line}");
    // Later ones come from the new timer.
    assert!(line.contains(r#""state":"awake""#), "{line}");
    assert!(stasis.folder.messages().contains("defined twice"));

    // The old config undoes its own step, and the new timer counts from now.
    stasis.wait_for_log(&["dim", "undim", "new"]);
    let ran = reloaded.elapsed();
    // The usual idle signal takes 5 seconds.
    assert!(ran >= ms(1000) && ran < ms(4000), "{ran:?}");
    assert_eq!(stasis.compositor.timers(), 1);
    stasis.compositor.input();
    stasis.wait_for_log(&["dim", "undim", "new", "back"]);
    stasis.wait_for_log(&["dim", "undim", "new", "back", "new"]);
}

#[test]
fn a_profile_changes_the_steps_until_it_is_gone() {
    let main = r#"step "dim" { at 500ms, run "echo dim >> $LOG", resume "echo undim >> $LOG" }"#;
    let profile = r#"
profile "tv" {
  step "dim" { enabled false }
  step "new" { at 1s, run "echo new >> $LOG" }
}
"#;
    let stasis = Stasis::start("profile", &format!("{main}{profile}"));
    let lines = stasis.watch();
    stasis.wait_for_log(&["dim"]);
    while lines.recv_timeout(ms(300)).is_ok() {}

    assert!(!stasis.ask(&["profile", "gone"]).status.success());
    assert_eq!(stasis.tell(&["profile"]).trim(), "none (in use)\ntv");
    assert!(lines.recv_timeout(ms(300)).is_err(), "nothing changed");

    let answer = stasis.tell(&["profile", "tv"]);
    assert!(answer.contains("Steps: new at 1s"), "{answer}");
    let line = lines.recv_timeout(PATIENCE).unwrap();
    assert!(line.contains(r#""profile":"tv""#), "{line}");
    stasis.wait_for_log(&["dim", "undim", "new"]);
    while lines.recv_timeout(ms(300)).is_ok() {}

    // Asking for the same one again doesn't start another countdown.
    stasis.tell(&["profile", "tv"]);
    assert!(lines.recv_timeout(ms(300)).is_err(), "nothing changed");

    stasis.folder.write_config(main);
    let answer = stasis.tell(&["reload"]);
    assert!(answer.contains("\"tv\" is gone"), "{answer}");
    assert!(!stasis.tell(&["info"]).contains("Profile"));
    stasis.wait_for_log(&["dim", "undim", "new", "dim"]);
}

#[test]
fn a_power_change_counts_only_if_it_changes_a_setting() {
    let folder = Folder::new("power");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::start(&bus);
    let stasis = Stasis::start_in(
        folder,
        r#"
step "dim" { at 500ms, run "echo dim >> $LOG", resume "echo undim >> $LOG" }
on-battery { notifications { icon "battery" }, step "dim" { at 600ms, resume "echo low >> $LOG" } }
profile "same" {
  inherit false
  step "dim" { at 500ms, run "echo same >> $LOG", resume "echo back >> $LOG" }
}
"#,
    );
    let on_battery = || stasis.tell(&["info"]).contains("On battery");
    wait_for("the power source", || {
        stasis.tell(&["info", "--json"]).contains(r#""power":"ac""#)
    });
    stasis.wait_for_log(&["dim"]);

    upower.order(Order::Battery(true));
    stasis.wait_for_log(&["dim", "undim", "dim"]);
    assert!(on_battery());

    // Neither a profile nor a reload forgets the battery.
    stasis.tell(&["profile", "same"]);
    stasis.wait_for_log(&["dim", "undim", "dim", "low", "same"]);
    assert!(on_battery());
    upower.order(Order::Battery(false));
    wait_for("the plug", || !on_battery());
    upower.order(Order::Battery(true));
    wait_for("the battery", on_battery);
    // Long enough for another countdown.
    sleep(ms(800));
    assert_eq!(stasis.log().len(), 5, "nothing changed for this profile");
    for command in [&["profile", "none"] as &[&str], &["reload"]] {
        stasis.tell(command);
        let info = stasis.tell(&["info", "--json"]);
        assert!(info.contains(r#""after_ms":600"#), "{info}");
    }
}

#[test]
fn trouble_with_upower_passes() {
    let folder = Folder::new("upower");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::start(&bus);
    let stasis = Stasis::start_in(folder, "");
    let on_battery = || stasis.tell(&["info"]).contains("On battery");

    upower.order(Order::Fail);
    wait_for("the message", || {
        stasis.folder.messages().contains("couldn't ask UPower")
    });
    upower.order(Order::Battery(true));
    wait_for("the battery after an error", on_battery);

    upower.order(Order::Repeat(1000));
    upower.order(Order::Battery(false));
    wait_for("the plug after many signals", || !on_battery());

    upower.order(Order::Stop);
    upower.order(Order::Start(true));
    wait_for("the battery after a restart", on_battery);
}

#[test]
fn a_mistake_at_the_start_brings_back_the_last_config() {
    let config = r#"
step "dim" { at 1h, run "echo dim >> $LOG" }
profile "tv" { step "dim" { at 2h } }
on-battery { step "dim" { at 3h } }
"#;
    let mut stasis = Stasis::start("last", config);
    stasis.folder.write_config("lok { at 5m }");
    stasis.restart();

    let info = stasis.tell(&["info"]);
    assert!(info.contains("Steps: dim at 1h"), "{info}");
    assert!(info.contains("stasis.kugi:2"), "{info}");
    assert!(
        stasis
            .folder
            .messages()
            .contains("the last one that worked")
    );
    stasis.tell(&["run", "dim"]);
    stasis.wait_for_log(&["dim"]);
    assert!(stasis.tell(&["profile", "tv"]).contains("dim at 2h"));
    let lines = stasis.watch();
    assert!(lines.recv_timeout(PATIENCE).unwrap().contains("kugi:2"));
    while lines.recv_timeout(ms(300)).is_ok() {}
    stasis.folder.write_config("\nlok { at 5m }");
    assert!(!stasis.ask(&["reload"]).status.success());
    assert!(lines.recv_timeout(PATIENCE).unwrap().contains("kugi:3"));
    assert!(!stasis.ask(&["reload"]).status.success());
    assert!(lines.recv_timeout(ms(300)).is_err(), "nothing changed");
    let info = stasis.tell(&["info"]);
    assert!(info.contains("stasis.kugi:3"), "{info}");

    // The mistake must not have replaced the copy.
    stasis.restart();
    stasis.folder.write_config("suspend { at 4h }");
    stasis.tell(&["reload"]);
    let info = stasis.tell(&["info"]);
    assert!(info.ends_with("Steps: suspend at 4h"), "{info}");

    std::fs::remove_file(stasis.folder.config()).unwrap();
    stasis.restart();
    let info = stasis.tell(&["info"]);
    assert!(info.contains("Steps: suspend at 4h"), "{info}");
    assert!(info.contains("there is no config"), "{info}");
}

/// A folder without a config, where these are the only lockers.
fn first_start(name: &str, lockers: &[&str]) -> Folder {
    let folder = Folder::new(name);
    let programs = folder.0.join("bin");
    std::fs::create_dir(&programs).unwrap();
    std::os::unix::fs::symlink("/bin/sh", programs.join("sh")).unwrap();
    for locker in lockers {
        let script = format!("#!/bin/sh\necho {locker} >> $LOG; exec /bin/sleep 3\n");
        let file = programs.join(locker);
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o755)).unwrap();
    }
    folder
}

#[test]
fn the_first_start_writes_a_config_that_locks() {
    let mut stasis = Stasis::launch_in(first_start("first", &["swaylock"]));
    let file = stasis.folder.config();
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("run \"swaylock\""), "{written}");
    let info = stasis.tell(&["info"]);
    assert!(info.ends_with("Steps: lock at 5m"), "{info}");
    stasis.tell(&["run", "lock"]);
    stasis.wait_for_log(&["swaylock"]);

    // From now on there is a copy, so Stasis writes no new one.
    std::fs::remove_file(&file).unwrap();
    stasis.restart();
    assert!(stasis.tell(&["info"]).contains("Steps: lock at 5m"));
    assert!(!file.exists());
}

#[test]
fn hyprlock_comes_first_only_with_a_config_of_its_own() {
    if std::path::Path::new("/etc/xdg/hypr/hyprlock.conf").exists() {
        return;
    }
    let lockers = &["hyprlock", "swaylock"];
    let without = Stasis::launch_in(first_start("hypr-no", lockers));
    let written = std::fs::read_to_string(without.folder.config()).unwrap();
    assert!(written.contains("run \"swaylock\""), "{written}");

    let folder = first_start("hypr", lockers);
    std::fs::create_dir_all(folder.0.join(".config/hypr")).unwrap();
    std::fs::write(folder.0.join(".config/hypr/hyprlock.conf"), "").unwrap();
    let with = Stasis::launch_in(folder);
    let written = std::fs::read_to_string(with.folder.config()).unwrap();
    assert!(written.contains("run \"hyprlock\""), "{written}");
}

/// Starts with a config of its own, named as seen from the folder of the test.
fn launch_given(folder: Folder, file: &str) -> Stasis {
    let compositor = Compositor::start(&folder.0.join("wayland"));
    let messages = std::fs::File::create(folder.0.join("messages")).unwrap();
    let daemon = command(&folder, &["--config", file])
        .current_dir(&folder.0)
        .stderr(messages)
        .spawn()
        .unwrap();
    let stasis = Stasis {
        folder,
        compositor,
        daemon,
    };
    stasis.wait_until_ready();
    stasis
}

fn restart_given(stasis: &mut Stasis, file: &str) {
    stasis.tell(&["stop"]);
    stasis.daemon.wait().unwrap();
    let wayland = stasis.folder.0.join("wayland");
    std::fs::remove_file(&wayland).unwrap();
    stasis.compositor = Compositor::start(&wayland);
    let messages = std::fs::File::create(stasis.folder.0.join("messages")).unwrap();
    stasis.daemon = command(&stasis.folder, &["-c", file])
        .current_dir(&stasis.folder.0)
        .stderr(messages)
        .spawn()
        .unwrap();
    stasis.wait_until_ready();
}

fn write_given(folder: &Folder, name: &str, config: &str) {
    std::fs::write(folder.0.join(name), format!(":: version 1\n{config}")).unwrap();
}

#[test]
fn another_config_has_a_copy_of_its_own() {
    // None of the lockers that Stasis knows is there.
    let folder = first_start("given", &[]);
    folder.write_config("lock { at 7m, run \"true\" }");
    write_given(&folder, "a.kugi", "lock { at 9m, run \"echo a >> $LOG\" }");
    write_given(&folder, "b.kugi", "lock { at 6m, run \"true\" }");
    let mut stasis = launch_given(folder, "a.kugi");
    assert!(stasis.tell(&["info"]).contains("lock at 9m"));
    write_given(
        &stasis.folder,
        "a.kugi",
        "lock { at 8m, run \"echo a >> $LOG\" }",
    );
    assert!(stasis.tell(&["reload"]).contains("lock at 8m"));
    restart_given(&mut stasis, "b.kugi");
    assert!(stasis.tell(&["info"]).contains("lock at 6m"));
    // The usual config never loaded, so it has no copy to mix up.
    let state = stasis.folder.0.join(".local/state/stasis");
    assert!(!state.join("last-config.json").exists());

    write_given(&stasis.folder, "a.kugi", "lok { at 5m }");
    // The usual config can be gone, too.
    std::fs::remove_file(stasis.folder.config()).unwrap();
    for _ in 0..2 {
        restart_given(&mut stasis, "a.kugi");
        let info = stasis.tell(&["info"]);
        assert!(info.contains("lock at 8m"), "{info}");
        assert!(info.contains("a.kugi"), "{info}");
        // The second time, the file is gone.
        let _ = std::fs::remove_file(stasis.folder.0.join("a.kugi"));
    }
    stasis.tell(&["run", "lock"]);
    stasis.wait_for_log(&["a"]);
    assert!(!stasis.folder.config().exists());
}

#[test]
fn another_config_without_a_copy_falls_back_to_the_usual_one() {
    let folder = first_start("given-usual", &[]);
    let usual = "lock { at 7m, run \"echo usual >> $LOG\" }";
    folder.write_config(usual);
    let mut stasis = Stasis::launch_in(folder);
    write_given(&stasis.folder, "new.kugi", "lok { at 5m }");
    restart_given(&mut stasis, "new.kugi");
    let info = stasis.tell(&["info"]);
    assert!(
        info.contains("lock at 7m") && info.contains("new.kugi"),
        "{info}"
    );
    stasis.tell(&["run", "lock"]);
    stasis.wait_for_log(&["usual"]);
}

#[test]
fn another_config_with_nothing_to_go_back_to_uses_a_known_locker() {
    let folder = first_start("given-none", &["swaylock"]);
    let stasis = launch_given(folder, "missing.kugi");
    let info = stasis.tell(&["info"]);
    assert!(
        info.contains("lock at 5m") && info.contains("missing.kugi"),
        "{info}"
    );
    stasis.tell(&["run", "lock"]);
    stasis.wait_for_log(&["swaylock"]);
    // Stasis writes a first config only in the usual place, and wasn't asked to.
    assert!(!stasis.folder.config().exists());
}

#[test]
fn every_step_can_run_at_once() {
    let stasis = Stasis::start(
        "all",
        r#"
        suspend { at 3h, run "echo suspend >> $LOG" }
        step "dim" { at 1h, run "echo dim >> $LOG" }
        step "off" { at 2h, run "echo off >> $LOG", enabled false }
        "#,
    );
    assert_eq!(stasis.tell(&["trigger", "all"]), "Running dim, suspend");
    stasis.wait_for_log(&["dim", "suspend"]);

    let own = r#"
        step "dim" { at 1h, run "echo dim >> $LOG" }
        step "all" { at 2h, run "echo own >> $LOG" }
    "#;
    let stasis = Stasis::start("own-all", own);
    assert_eq!(stasis.tell(&["run", "all"]), "Running all");
    stasis.wait_for_log(&["own"]);
}

#[test]
fn a_mistake_at_the_first_start_still_locks_and_stays_as_it_is() {
    let folder = first_start("mistake", &["swaylock"]);
    folder.write_config("lok { at 5m }");
    let mut stasis = Stasis::launch_in(folder);
    for _ in 0..2 {
        let info = stasis.tell(&["info"]);
        assert!(info.contains("Steps: lock at 5m"), "{info}");
        assert!(info.contains("stasis.kugi:2"), "{info}");
        // It isn't the user's config, so it isn't a copy of it either.
        assert!(!stasis.folder.0.join(".local/state").exists());
        stasis.restart();
    }
    let text = std::fs::read_to_string(stasis.folder.config()).unwrap();
    assert_eq!(text, ":: version 1\nlok { at 5m }");
}

#[test]
fn a_start_without_a_locker_is_not_worth_going_back_to() {
    let folder = first_start("no-locker", &[]);
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    let mut stasis = Stasis::launch_in(folder);
    assert!(stasis.folder.messages().contains("the screen won't lock"));
    let Notice::Shown { title, text, .. } = notifications.next() else {
        panic!("nothing showed");
    };
    assert_eq!(title, "The screen won't lock, as there is no locker");
    assert!(
        text.contains("swaylock") && text.contains("write its name in"),
        "{text}"
    );
    // The config itself is fine.
    assert!(stasis.tell(&["info"]).ends_with("Steps: none"));
    assert!(
        stasis
            .tell(&["info", "--json"])
            .contains(r#""config_error":null"#)
    );
    stasis.tell(&["reload"]);

    // Installing one and making a typo must not bring back "never lock".
    let programs = stasis.folder.0.join("bin");
    std::os::unix::fs::symlink("/bin/true", programs.join("gtklock")).unwrap();
    stasis.folder.write_config("lok { at 5m }");
    stasis.restart();
    let info = stasis.tell(&["info"]);
    assert!(info.contains("Steps: lock at 5m"), "{info}");
}

#[test]
fn a_first_config_that_cannot_be_written_still_locks() {
    let folder = first_start("no-write", &["swaylock"]);
    std::fs::write(folder.0.join(".config"), "in the way").unwrap();
    let stasis = Stasis::launch_in(folder);
    let info = stasis.tell(&["info"]);
    assert!(info.contains("Steps: lock at 5m"), "{info}");
    assert!(info.contains("couldn't write a first one"), "{info}");
    drop(stasis);

    let folder = first_start("link", &["swaylock"]);
    std::fs::create_dir_all(folder.config().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("gone", folder.config()).unwrap();
    let stasis = Stasis::launch_in(folder);
    let info = stasis.tell(&["info"]);
    assert!(info.contains("Steps: lock at 5m"), "{info}");
    assert!(info.contains("a link to a file that isn't there"), "{info}");
}

#[test]
fn trouble_with_the_copy_stops_nothing() {
    let mut stasis = Stasis::start("copy", "suspend { at 1h }");
    let copy = stasis.folder.0.join(".local/state/stasis/last-config.json");
    std::fs::remove_file(&copy).unwrap();
    std::fs::create_dir(&copy).unwrap();
    stasis.restart();
    let messages = stasis.folder.messages();
    let place = copy.to_str().unwrap();
    assert!(messages.contains("couldn't save a copy"), "{messages}");
    assert!(messages.contains(place), "{messages}");
    assert!(stasis.tell(&["info"]).ends_with("suspend at 1h"));
}

#[test]
fn a_warning_shows_before_the_step_and_closes_with_it() {
    let folder = Folder::new("warn");
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    let stasis = Stasis::start_in(
        folder,
        r#"
step "dim" {
  at 1500ms, run "echo dim >> $LOG", resume "echo undim >> $LOG"
  warn { before 1s, message "Dimming soon" }
}
"#,
    );
    let shown = |icon: &str| Notice::Shown {
        icon: icon.into(),
        title: "Dimming soon".into(),
        text: String::new(),
        lasts: 1000,
    };
    assert_eq!(notifications.next(), shown("stasis"));
    assert!(stasis.log().is_empty());
    stasis.compositor.input();
    let input = Instant::now();
    assert_eq!(notifications.next(), Notice::Closed(7));

    assert_eq!(notifications.next(), shown("stasis"));
    assert!(input.elapsed() >= ms(500), "warned too early");
    stasis.wait_for_log(&["dim"]);
    assert!(input.elapsed() >= ms(1500), "dimmed too early");
    assert_eq!(notifications.next(), Notice::Closed(8));
    assert!(notifications.is_quiet());
}

#[test]
fn a_step_runs_without_a_notification_service() {
    let stasis = Stasis::start(
        "no-warn",
        r#"step "dim" { at 1s, run "echo dim >> $LOG", warn { before 500ms, message "x" } }"#,
    );
    stasis.wait_for_log(&["dim"]);
    wait_for("the message", || {
        stasis
            .folder
            .messages()
            .contains("trouble with the notification")
    });
}

#[test]
fn a_slow_notification_service_holds_up_nothing() {
    let folder = Folder::new("slow");
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    notifications.answers(false);
    let stasis = Stasis::start_in(
        folder,
        r#"step "dim" { at 1500ms, run "echo dim >> $LOG", warn { before 500ms, message "x" } }"#,
    );
    assert!(matches!(notifications.next(), Notice::Shown { .. }));
    let warned = Instant::now();
    stasis.wait_for_log(&["dim"]);
    assert!(warned.elapsed() < ms(1500), "the step waited");
    assert!(stasis.tell(&["info"]).contains("Idle"));

    // It answers long after the step ran, and must not stay open.
    sleep(ms(5200));
    assert!(stasis.folder.messages().contains("doesn't answer"));
    assert!(notifications.is_quiet());
    notifications.answers(true);
    assert_eq!(notifications.next(), Notice::Closed(7));
}

#[test]
fn each_warning_closes_by_itself_and_none_outlives_stasis() {
    let folder = Folder::new("two");
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    let stasis = Stasis::start_in(
        folder,
        r#"
step "late" { at 1h, run "true", warn { before 3599s, message "late", icon "own" } }
notifications { icon "all" }
step "early" { at 2s, run "true", warn { before 500ms, message "early" } }
"#,
    );
    let shown = |icon: &str, title: &str, lasts| Notice::Shown {
        icon: icon.into(),
        title: title.into(),
        text: String::new(),
        lasts,
    };
    assert_eq!(notifications.next(), shown("own", "late", 3_599_000));
    assert_eq!(notifications.next(), shown("all", "early", 500));
    assert_eq!(notifications.next(), Notice::Closed(8));
    sleep(ms(300));
    assert!(notifications.is_quiet());
    stasis.tell(&["stop"]);
    assert_eq!(notifications.next(), Notice::Closed(7));
}

#[test]
fn a_config_mistake_shows_until_a_reload_works() {
    let folder = first_start("mistakes", &["swaylock"]);
    let bus = Bus::start(&folder.0.join("bus"));
    folder.write_config("lock { at 5m, run \"<b>&\", att 1 }");
    let stasis = Stasis::launch_in(folder);
    // The service starts after Stasis, as it may at login.
    wait_for("the first try", || {
        stasis
            .folder
            .messages()
            .contains("can't show a notification yet")
    });
    let notifications = Notifications::start(&bus);
    let mistake = |title: &str, line: u32| {
        let Notice::Shown {
            title: shown,
            text,
            icon,
            lasts,
        } = notifications.next()
        else {
            panic!("closed too early");
        };
        assert_eq!((&*shown, &*icon, lasts), (title, "stasis", 0));
        assert!(text.contains("att") && text.contains("hint: "), "{text}");
        assert!(text.contains(&format!("stasis.kugi:{line}")), "{text}");
        assert!(
            !text.contains(['<', '>']) && text.lines().count() == 3,
            "{text}"
        );
    };
    mistake(
        "Your config can't be used, so Stasis only locks the screen",
        2,
    );
    sleep(ms(300));
    assert!(notifications.is_quiet(), "it didn't stay open");

    stasis.folder.write_config("\nstep \"a\\n<b>&\" { at 5m }");
    assert!(!stasis.ask(&["reload"]).status.success());
    let next = [notifications.next(), notifications.next()];
    assert!(next.contains(&Notice::Closed(7)), "{next:?}");
    let Some(Notice::Shown { title, text, .. }) = next
        .iter()
        .find(|notice| matches!(notice, Notice::Shown { .. }))
    else {
        panic!("{next:?}");
    };
    assert_eq!(title, "Not reloaded, so nothing changed");
    assert!(text.contains("stasis.kugi:3"), "{text}");
    assert!(text.contains("&lt;b&gt;&amp;"), "{text}");

    // Another service knows nothing of it, so it shows there again.
    drop(notifications);
    let notifications = Notifications::start(&bus);
    assert!(matches!(notifications.next(), Notice::Shown { title: again, .. } if again == *title));
    stasis.folder.write_config("suspend { at 5m }");
    stasis.tell(&["reload"]);
    assert_eq!(notifications.next(), Notice::Closed(7));
}

#[test]
fn only_a_pause_that_runs_out_says_so() {
    let folder = Folder::new("pause-end");
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    let config = "suspend { at 1h }\nnotifications { icon \"own\" }";
    let off = "profile \"quiet\" { notifications { resume false } }";
    let stasis = Stasis::start_in(folder, &format!("{config}\n{off}"));
    stasis.tell(&["pause", "for", "1h"]);
    stasis.tell(&["resume"]);
    stasis.tell(&["profile", "quiet"]);
    stasis.tell(&["pause", "for", "1s"]);
    sleep(ms(1300));
    assert!(notifications.is_quiet());

    stasis.tell(&["profile", "none"]);
    stasis.tell(&["pause", "for", "1s"]);
    let over = Notice::Shown {
        title: "The pause is over".into(),
        text: String::new(),
        icon: "own".into(),
        lasts: 5000,
    };
    assert_eq!(notifications.next(), over);
    // Not every service does so by itself.
    sleep(ms(2000));
    assert!(notifications.is_quiet());
    assert_eq!(notifications.next(), Notice::Closed(7));
}

/// Lets the bus start a notification service, which adds a line to a file and
/// then runs this. Returns the file.
fn startable_service(folder: &Folder, then: &str) -> PathBuf {
    let services = folder.0.join("bus-services");
    std::fs::create_dir(&services).unwrap();
    let (starts, program) = (folder.0.join("starts"), folder.0.join("service"));
    let script = format!(
        "#!/bin/sh\necho start >> {}\nexec {then}\n",
        starts.display()
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    let service = format!(
        "[D-BUS Service]\nName=org.freedesktop.Notifications\nExec={}\n",
        program.display()
    );
    std::fs::write(services.join("test.service"), service).unwrap();
    starts
}

#[test]
fn a_mistake_shows_once_in_a_service_that_starts_for_it() {
    let folder = first_start("starts", &["swaylock"]);
    let starts = startable_service(&folder, "/bin/sleep 5");
    let bus = Bus::start(&folder.0.join("bus"));
    folder.write_config("lok { at 5m }");
    let _stasis = Stasis::launch_in(folder);
    wait_for("the service to start", || starts.exists());
    // It takes the name on behalf of the program that the bus started.
    let notifications = Notifications::start(&bus);
    assert!(matches!(notifications.next(), Notice::Shown { .. }));
    sleep(ms(500));
    assert!(notifications.is_quiet(), "it showed twice");
}

#[test]
fn a_notification_service_that_crashes_is_not_started_again() {
    let folder = first_start("crash", &["swaylock"]);
    // It takes its name and is gone before it answers.
    let crash = "/usr/bin/dbus-send --bus=\"$DBUS_STARTER_ADDRESS\" --print-reply \
                 --dest=org.freedesktop.DBus /org/freedesktop/DBus \
                 org.freedesktop.DBus.RequestName string:org.freedesktop.Notifications uint32:0";
    let starts = startable_service(&folder, crash);
    let bus = Bus::start(&folder.0.join("bus"));
    folder.write_config("lok { at 5m }");
    let stasis = Stasis::launch_in(folder);
    wait_for("the first try", || {
        let messages = stasis.folder.messages();
        messages.contains("can't show a notification yet")
    });
    sleep(ms(1000));
    assert_eq!(std::fs::read_to_string(&starts).unwrap(), "start\n");

    // One that works is still noticed.
    let notifications = Notifications::start(&bus);
    assert!(matches!(notifications.next(), Notice::Shown { .. }));
}

#[test]
fn a_mistake_that_is_fixed_before_it_shows_never_does() {
    let folder = Folder::new("fixed");
    let bus = Bus::start(&folder.0.join("bus"));
    let mut stasis = Stasis::start_in(folder, "suspend { at 1h }\nnotifications { icon \"own\" }");
    stasis.folder.write_config("lok { at 5m }");
    stasis.restart();
    wait_for("the first try", || {
        let messages = stasis.folder.messages();
        messages.contains("can't show a notification yet")
    });
    let notifications = Notifications::start(&bus);
    let Notice::Shown { title, icon, .. } = notifications.next() else {
        panic!("nothing showed");
    };
    let expected = "Your config can't be used, so Stasis uses the last one that worked";
    assert_eq!((&*title, &*icon), (expected, "own"));

    drop(notifications);
    stasis.folder.write_config("suspend { at 1h }");
    stasis.tell(&["reload"]);
    let notifications = Notifications::start(&bus);
    sleep(ms(500));
    assert!(notifications.is_quiet());
}

#[test]
fn a_loose_plug_does_not_put_off_a_step_for_an_icon() {
    let folder = Folder::new("plug");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::start(&bus);
    let stasis = Stasis::start_in(
        folder,
        r#"
step "dim" { at 1500ms, run "echo dim >> $LOG" }
on-battery { notifications { icon "battery" } }
"#,
    );
    let started = Instant::now();
    for on_battery in [true, false, true, false, true] {
        upower.order(Order::Battery(on_battery));
        sleep(ms(300));
    }
    stasis.wait_for_log(&["dim"]);
    assert!(started.elapsed() < ms(2500), "the plug put it off");

    // What to do around sleep is worth a fresh start, though.
    stasis.folder.write_config(
        r#"
step "dim" { at 500ms, run "echo dim >> $LOG" }
on-battery { sleep { lock-first false } }
"#,
    );
    stasis.tell(&["reload"]);
    stasis.wait_for_log(&["dim", "dim"]);
    upower.order(Order::Battery(false));
    stasis.wait_for_log(&["dim", "dim", "dim"]);

    // So is what keeps the computer awake.
    stasis.folder.write_config(
        r#"
step "dim" { at 500ms, run "echo dim >> $LOG" }
on-battery { keep-awake { inhibitors false } }
"#,
    );
    stasis.tell(&["reload"]);
    stasis.wait_for_log(&["dim"; 4]);
    upower.order(Order::Battery(true));
    stasis.wait_for_log(&["dim"; 5]);
}

#[test]
fn no_mistake_stays_on_screen_after_stasis() {
    for end in ["TERM", "compositor"] {
        let folder = first_start(end, &["swaylock"]);
        let bus = Bus::start(&folder.0.join("bus"));
        let notifications = Notifications::start(&bus);
        folder.write_config("lok { at 5m }");
        let mut stasis = Stasis::launch_in(folder);
        assert!(matches!(notifications.next(), Notice::Shown { .. }));
        if end == "compositor" {
            stasis.compositor = Compositor::start(&stasis.folder.0.join("other"));
        } else {
            terminate(&stasis.daemon);
        }
        assert_eq!(notifications.next(), Notice::Closed(7), "{end}");
        let status = stasis.daemon.wait().unwrap();
        assert_eq!(status.success(), end != "compositor", "{end}");
    }
}

/// What the system does to stop a program.
fn terminate(program: &Child) {
    let sent = Command::new("kill").arg(program.id().to_string()).status();
    assert!(sent.unwrap().success());
}

#[test]
fn another_stasis_can_start_while_one_says_goodbye() {
    let folder = first_start("goodbye", &["swaylock"]);
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    notifications.answers(false);
    folder.write_config("lok { at 5m }");
    let mut stasis = Stasis::launch_in(folder);
    assert!(matches!(notifications.next(), Notice::Shown { .. }));
    terminate(&stasis.daemon);
    wait_for("the signal", || {
        stasis.folder.messages().contains("stopped by the system")
    });
    assert!(stasis.daemon.try_wait().unwrap().is_none(), "no goodbye");

    std::fs::remove_file(stasis.folder.0.join("wayland")).unwrap();
    let (compositor, daemon) = launch(&stasis.folder);
    let mut old = std::mem::replace(&mut stasis.daemon, daemon);
    stasis.compositor = compositor;
    stasis.wait_until_ready();
    // The service never answers, which must not keep the old one.
    wait_for("the old one to leave", || old.try_wait().unwrap().is_some());

    // This command waits, so that the next one can start a new Stasis.
    let asked = Instant::now();
    stasis.tell(&["stop"]);
    assert!(asked.elapsed() >= ms(400), "it didn't wait");
}

#[test]
fn steps_still_run_when_nobody_reads_the_log_any_more() {
    let folder = Folder::new("no-log");
    folder.write_config(
        r#"
lock { at 1s, run "echo lock >> $LOG; exec sleep 3" }
step "dim" { at 1h, run "echo dim >> $LOG" }
"#,
    );
    let compositor = Compositor::start(&folder.0.join("wayland"));
    let mut daemon = command(&folder, &[]).spawn().unwrap();
    drop(daemon.stderr.take());
    let stasis = Stasis {
        folder,
        compositor,
        daemon,
    };
    stasis.wait_until_ready();
    stasis.wait_for_log(&["lock"]);
    stasis.tell(&["run", "dim"]);
    stasis.wait_for_log(&["lock", "dim"]);
}

#[test]
fn an_app_can_keep_the_computer_awake_through_the_compositor() {
    let config = r#"step "dim" { at 1s, run "echo dim >> $LOG", resume "echo undim >> $LOG" }"#;
    let stasis = Stasis::start("film", config);
    stasis.wait_for_log(&["dim"]);
    stasis.compositor.inhibit(true);
    stasis.wait_for_log(&["dim", "undim"]);
    wait_for("the hold", || {
        stasis
            .tell(&["info", "--json"])
            .contains(r#""state":"held""#)
    });
    let info = stasis.tell(&["info"]);
    assert!(
        info.starts_with("Kept awake by an app, through the compositor"),
        "{info}"
    );
    assert!(
        stasis
            .tell(&["blame"])
            .contains("an app, through the compositor, for")
    );
    sleep(ms(1500));
    assert_eq!(stasis.log().len(), 2);

    // Afterwards comes a full countdown.
    stasis.compositor.inhibit(false);
    let end = Instant::now();
    stasis.wait_for_log(&["dim", "undim", "dim"]);
    assert!(end.elapsed() >= ms(900), "it didn't start over");
    wait_for("the end", || stasis.tell(&["blame"]).starts_with("Nothing"));

    // Input alone never looks like an app.
    let lines = stasis.watch();
    stasis.compositor.input();
    stasis.wait_for_log(&["dim", "undim", "dim", "undim", "dim"]);
    sleep(ms(1500));
    while let Ok(line) = lines.recv_timeout(ms(100)) {
        assert!(line.contains(r#""holds":[]"#), "{line}");
    }
}

#[test]
fn apps_can_be_ignored() {
    let step = r#"step "dim" { at 1s, run "echo dim >> $LOG" }"#;
    let ignore = "keep-awake { inhibitors false }";
    let stasis = Stasis::start("ignore", step);
    stasis.compositor.inhibit(true);
    sleep(ms(1500));
    assert!(stasis.log().is_empty());
    stasis.folder.write_config(&format!("{step}\n{ignore}"));
    stasis.tell(&["reload"]);
    stasis.wait_for_log(&["dim"]);

    // An older compositor decides by itself, and Stasis says so.
    let folder = Folder::new("old");
    folder.write_config(&format!("{step}\n{ignore}"));
    let compositor = Compositor::with(&folder.0.join("wayland"), 1, None);
    let stasis = Stasis::launch_with(folder, compositor);
    wait_for("Stasis to answer", || {
        stasis.ask(&["info"]).status.success()
    });
    assert!(stasis.folder.messages().contains("always lets apps"));
    stasis.wait_for_log(&["dim"]);
}

#[test]
fn a_program_can_hold_off_suspend_through_logind() {
    let folder = Folder::new("render");
    let bus = Bus::start(&folder.0.join("bus"));
    let logind = Logind::start(&bus);
    logind.inhibitors(&[
        ["idle", "Blender", "Rendering", "block"],
        ["sleep", "NetworkManager", "", "delay"],
    ]);
    let stasis = Stasis::start_in(
        folder,
        r#"
step "dim" { at 1s, run "echo dim >> $LOG" }
suspend { at 1500ms, run "echo suspend >> $LOG" }
profile "now" { keep-awake { inhibitors false } }
"#,
    );
    wait_for("the hold", || stasis.tell(&["blame"]).contains("Blender"));
    stasis.wait_for_log(&["dim"]);
    sleep(ms(1000));
    assert_eq!(stasis.log(), ["dim"]);
    let blame = stasis.tell(&["blame"]);
    assert!(blame.contains("Blender (Rendering), for"), "{blame}");
    assert!(blame.ends_with(", suspend only"), "{blame}");
    assert!(stasis.tell(&["info"]).contains("Suspend waits for Blender"));
    let json = stasis.tell(&["blame", "--json"]);
    let hold = r#"[{"kind":"app","name":"Blender","source":"logind","blocks":"suspend","#;
    assert!(json.starts_with(hold), "{json}");

    logind.inhibitors(&[]);
    stasis.wait_for_log(&["dim", "suspend"]);
    assert!(stasis.tell(&["blame"]).starts_with("Nothing"));

    logind.inhibitors(&[["idle", "Blender", "Rendering", "block"]]);
    wait_for("the hold", || stasis.tell(&["blame"]).contains("Blender"));
    stasis.tell(&["profile", "now"]);
    stasis.wait_for_log(&["dim", "suspend", "dim", "suspend"]);
}

#[test]
fn an_ignored_app_cannot_stop_steps_after_one_run_by_hand() {
    let stasis = Stasis::start(
        "ignored-hand",
        r#"
step "now" { at 1h, run "true" }
step "first" { at 1500ms, run "echo first >> $LOG" }
step "late" { at 2500ms, run "echo late >> $LOG" }
keep-awake { inhibitors false }
"#,
    );
    stasis.tell(&["run", "now"]);
    // By now the usual signal came, and the extra one that the step asked for.
    stasis.wait_for_log(&["first"]);
    stasis.compositor.inhibit(true);
    stasis.wait_for_log(&["first", "late"]);
}

#[test]
fn a_logind_that_is_gone_or_silent_holds_off_nothing() {
    let folder = Folder::new("silent");
    let bus = Bus::start(&folder.0.join("bus"));
    let logind = Logind::start(&bus);
    logind.inhibitors(&[["idle", "Blender", "", "block"]]);
    let stasis = Stasis::start_in(folder, "suspend { at 1h, run \"true\" }");
    let held = || stasis.tell(&["blame"]).contains("Blender");
    wait_for("the hold", held);

    logind.answers(false);
    logind.inhibitors(&[["idle", "Blender", "Still", "block"]]);
    sleep(ms(3000));
    assert!(held(), "it gave up too soon");
    wait_for("the end of patience", || !held());
    logind.answers(true);
    wait_for("the late answer", held);

    drop(logind);
    wait_for("the end of logind", || !held());
    let _logind = Logind::start(&bus);
    assert!(!held());
}

#[test]
fn an_app_can_ask_stasis_itself_to_wait() {
    let folder = Folder::new("asks");
    let bus = Bus::start(&folder.0.join("bus"));
    let stasis = Stasis::start_in(folder, r#"step "dim" { at 1s, run "echo dim >> $LOG" }"#);
    let browser = App::start(&bus);
    let mut film = None;
    wait_for("the service", || {
        film = browser.inhibit("Firefox", "Playing video").ok();
        film.is_some()
    });
    let film = film.unwrap();
    wait_for("the hold", || stasis.tell(&["blame"]).contains("Firefox"));
    let blame = stasis.tell(&["blame"]);
    assert!(blame.contains("  Firefox (Playing video), for"), "{blame}");
    assert!(!blame.contains("suspend only"), "{blame}");
    assert!(stasis.tell(&["info"]).starts_with("Kept awake by Firefox"));

    // Another app can't end it, and has one of its own.
    let player = App::start(&bus);
    assert!(player.uninhibit(film).is_err());
    let music = player.inhibit("mpv", "").unwrap();
    assert_ne!(music, film);
    browser.uninhibit(film).unwrap();
    assert!(browser.uninhibit(film).is_err());
    let before = stasis.log().len();
    sleep(ms(1500));
    assert_eq!(stasis.log().len(), before);
    assert!(stasis.tell(&["blame"]).contains("  mpv, for"));

    // It is gone without a word, as after a crash.
    drop(player);
    let end = Instant::now();
    wait_for("the end", || stasis.tell(&["blame"]).starts_with("Nothing"));
    wait_for("the step", || stasis.log().len() == before + 1);
    assert!(end.elapsed() >= ms(900), "it didn't start over");
}

#[test]
fn a_desktop_can_take_over_what_apps_ask() {
    let folder = Folder::new("desktop");
    let bus = Bus::start(&folder.0.join("bus"));
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    wait_for("the service", || app.inhibit("app", "").is_ok());
    wait_for("the hold", || stasis.tell(&["blame"]).contains("app"));

    // It takes the name and leaves at once, so Stasis is back after that.
    let replace = "uint32:2";
    let taken = Command::new("dbus-send")
        .arg(format!("--bus=unix:path={}/bus", stasis.folder.0.display()))
        .args([
            "--print-reply",
            "--dest=org.freedesktop.DBus",
            "/org/freedesktop/DBus",
        ])
        .args([
            "org.freedesktop.DBus.RequestName",
            "string:org.freedesktop.ScreenSaver",
            replace,
        ])
        .stdout(Stdio::null())
        .status();
    assert!(taken.unwrap().success());
    wait_for("the end", || stasis.tell(&["blame"]).starts_with("Nothing"));
    wait_for("the service again", || app.inhibit("again", "").is_ok());
    wait_for("the hold", || stasis.tell(&["blame"]).contains("again"));
}

#[test]
fn an_app_can_ask_again_and_again() {
    let folder = Folder::new("again");
    let bus = Bus::start(&folder.0.join("bus"));
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    let mut first = None;
    wait_for("the service", || {
        first = app.inhibit("first", "").ok();
        first.is_some()
    });
    // With nothing left to watch, Stasis could forget the app each time.
    app.uninhibit(first.unwrap()).unwrap();
    for _ in 0..1000 {
        let film = app.inhibit("film", "").unwrap();
        app.uninhibit(film).unwrap();
    }
    // Like a browser with two videos.
    app.inhibit("last", "one").unwrap();
    app.inhibit("last", "two").unwrap();
    // These are gone before Stasis can look.
    for _ in 0..20 {
        let _ = App::start(&bus).inhibit("quick", "");
    }
    let blame = || stasis.tell(&["blame"]);
    wait_for("the quick ones to end", || !blame().contains("quick"));
    let blame = blame();
    assert!(
        blame.contains("  last (one)") && blame.contains("  last (two)"),
        "{blame}"
    );
}

#[test]
fn what_an_app_could_never_end_holds_off_nothing() {
    let folder = Folder::new("never");
    let bus = Bus::start(&folder.0.join("bus"));
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    wait_for("the service", || app.inhibit("first", "").is_ok());
    let long = app.inhibit(&"long ".repeat(10_000), "").unwrap();
    assert!(stasis.tell(&["blame"]).len() < 1000);
    app.uninhibit(long).unwrap();
    app.inhibit_silently();
    app.inhibit("second", "").unwrap();
    wait_for("the hold", || stasis.tell(&["blame"]).contains("second"));
    assert!(!stasis.tell(&["blame"]).contains("silent"));

    let program = app.owner();
    let desktop = App::start(&bus);
    desktop.take_over();
    wait_for("the end", || stasis.tell(&["blame"]).starts_with("Nothing"));
    assert!(app.inhibit_at(&program).is_err());

    drop(desktop);
    wait_for("the service again", || app.owner() == program);
    // There is a limit, so a broken app can't fill the memory.
    let asked = (0..1000).take_while(|_| app.inhibit("many", "").is_ok());
    assert_eq!(asked.count(), 100);
}

#[test]
fn stasis_hears_what_apps_ask_the_desktop() {
    let folder = Folder::new("hears");
    let bus = Bus::start(&folder.0.join("bus"));
    let desktop = Desktop::start(&bus);
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let browser = App::start(&bus);
    let blame = || stasis.tell(&["blame"]);
    wait_for("Stasis to listen", || {
        browser.inhibit("Firefox", "Playing video").unwrap();
        blame().contains("  Firefox (Playing video), for")
    });

    let player = App::start(&bus);
    assert!(player.inhibit("refused", "").is_err());
    let film = player.inhibit("mpv", "film").unwrap();
    let music = player.inhibit("mpv", "music").unwrap();
    wait_for("both", || {
        blame().contains("(film)") && blame().contains("(music)")
    });
    assert!(!blame().contains("refused"));

    // Only the app itself can end it.
    browser.uninhibit(film).unwrap();
    player.uninhibit(music).unwrap();
    wait_for("the end of the music", || !blame().contains("(music)"));
    assert!(blame().contains("(film)"), "{}", blame());
    drop(player);
    wait_for("the end of the player", || !blame().contains("mpv"));
    assert!(blame().contains("Firefox"));

    // Now Stasis answers, and knows nothing of what the desktop was asked.
    drop(desktop);
    wait_for("the end of the desktop", || blame().starts_with("Nothing"));
    let new = browser.inhibit("Firefox", "Again").unwrap();
    wait_for("the hold", || blame().contains("(Again)"));
    assert_eq!(blame().matches("Firefox").count(), 1, "{}", blame());
    browser.uninhibit(new).unwrap();
    wait_for("the end", || blame().starts_with("Nothing"));
}

#[test]
fn stasis_keeps_what_the_desktop_keeps() {
    let folder = Folder::new("keeps");
    let bus = Bus::start(&folder.0.join("bus"));
    let _desktop = Desktop::start(&bus);
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    let blame = || stasis.tell(&["blame"]);
    let mut asked = Vec::new();
    wait_for("Stasis to listen", || {
        asked.push(app.inhibit("early", "").unwrap());
        blame().contains("early")
    });

    // Each app is still there, but wants nothing any more.
    let apps: Vec<_> = (0..60).map(|_| App::start(&bus)).collect();
    for app in &apps {
        let film = app.inhibit("film", "").unwrap();
        app.uninhibit(film).unwrap();
    }
    // However many there were, the last one still counts.
    asked.extend((0..150).map(|_| app.inhibit("many", "").unwrap()));
    let late = App::start(&bus);
    let last = late.inhibit("last", "").unwrap();
    for cookie in asked {
        app.uninhibit_briefly("org.freedesktop.ScreenSaver", cookie)
            .unwrap();
    }
    // This program is no desktop, so it says nothing about the film.
    late.uninhibit_silently_at(&apps[1].name(), last);
    wait_for("the others to end", || {
        !blame().contains("many") && !blame().contains("early") && !blame().contains("film")
    });
    sleep(ms(200));
    assert!(blame().contains("  last, for"), "{}", blame());
    late.uninhibit(last).unwrap();
    wait_for("the end", || blame().starts_with("Nothing"));
}

#[test]
fn stasis_hears_what_apps_ask_a_session_manager() {
    const LOGOUT: u32 = 1;
    const SUSPEND: u32 = 4;
    const IDLE: u32 = 8;
    let folder = Folder::new("session");
    let bus = Bus::start(&folder.0.join("bus"));
    let session = Session::start(&bus);
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    let blame = || stasis.tell(&["blame"]);
    let mut asked = Vec::new();
    wait_for("Stasis to listen", || {
        asked.push(app.inhibit_session("film", IDLE));
        blame().contains("  film (busy), for")
    });
    app.inhibit_session("editor", LOGOUT);
    let copy = app.inhibit_session("copy", SUSPEND);
    wait_for("the copy", || blame().contains("copy (busy)"));
    assert!(blame().contains("suspend only"), "{}", blame());
    assert!(!blame().contains("editor"), "{}", blame());

    for cookie in asked {
        app.uninhibit_session(cookie);
    }
    wait_for("the end of the film", || !blame().contains("film"));
    app.uninhibit_session(copy);
    wait_for("the end of the copy", || blame().starts_with("Nothing"));

    app.inhibit_session("last", IDLE);
    wait_for("the last one", || blame().contains("last"));
    drop(session);
    wait_for("the end of the session", || blame().starts_with("Nothing"));
}

#[test]
fn one_program_can_answer_for_two_services() {
    let folder = Folder::new("two-services");
    let bus = Bus::start(&folder.0.join("bus"));
    let _session = Session::with_screensaver(&bus);
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    let blame = || stasis.tell(&["blame"]);
    let mut asked = Vec::new();
    wait_for("Stasis to listen", || {
        asked.push(app.inhibit_session("session", 8));
        blame().contains("session")
    });
    // Both services count from 1.
    let films: Vec<_> = asked
        .iter()
        .map(|_| app.inhibit("saver", "").unwrap())
        .collect();
    assert_eq!(asked, films);
    wait_for("both", || blame().contains("saver"));
    for cookie in asked {
        app.uninhibit_session(cookie);
    }
    wait_for("the end of one", || !blame().contains("session"));
    assert!(blame().contains("saver"), "{}", blame());
    for cookie in films {
        app.uninhibit(cookie).unwrap();
    }
    wait_for("the end", || blame().starts_with("Nothing"));
}

#[test]
fn stasis_hears_what_apps_ask_the_portal() {
    const LOGOUT: u32 = 1;
    const SUSPEND: u32 = 4;
    const IDLE: u32 = 8;
    let folder = Folder::new("portal");
    let bus = Bus::start(&folder.0.join("bus"));
    let portal = Portal::start(&bus);
    let stasis = Stasis::start_in(folder, r#"suspend { at 1h, run "true" }"#);
    let app = App::start(&bus);
    let blame = || stasis.tell(&["blame"]);
    let mut asked = Vec::new();
    wait_for("Stasis to listen", || {
        asked.push(app.inhibit_portal(IDLE, "Playing"));
        blame().contains("(Playing), for")
    });
    // It has no name, so this is the one of its program.
    let program = std::fs::read_to_string("/proc/self/comm").unwrap();
    let named = format!("  {} (Playing), for", program.trim_end());
    wait_for("the name", || blame().contains(&named));

    app.inhibit_portal(LOGOUT, "Saving");
    let download = app.inhibit_portal(SUSPEND, "Downloading");
    wait_for("the download", || blame().contains("(Downloading)"));
    assert!(!blame().contains("Saving"), "{}", blame());
    assert!(stasis.tell(&["info"]).starts_with("Kept awake by"));
    // Only the last is sure to be known. Only the app itself can end it.
    let film = asked.pop().unwrap();
    App::start(&bus).close_portal(&film);
    for path in &asked {
        app.close_portal(path);
    }
    wait_for("the others to end", || {
        blame().matches("Playing").count() == 1
    });
    app.close_portal(&film);
    wait_for("the end of the film", || !blame().contains("Playing"));
    let left = blame();
    assert!(
        left.contains("(Downloading)") && left.contains("suspend only"),
        "{left}"
    );
    assert!(stasis.tell(&["info"]).contains("Suspend waits for"));

    app.close_portal(&download);
    wait_for("the end", || blame().starts_with("Nothing"));
    // However many wait with suspend, a film still counts.
    let many = App::start(&bus);
    for _ in 0..120 {
        many.inhibit_portal(SUSPEND, "Many");
    }
    many.inhibit_portal(IDLE, "Film");
    wait_for("the film", || blame().contains("Film"));
    drop(many);
    wait_for("the app to leave", || blame().starts_with("Nothing"));

    app.inhibit_portal(IDLE, "Again");
    wait_for("the hold", || blame().contains("Again"));
    drop(portal);
    wait_for("the end of the portal", || blame().starts_with("Nothing"));
}

#[test]
fn an_app_in_the_config_counts_while_it_has_a_window() {
    let config = r#"
step "dim" { at 1s, run "echo dim >> $LOG" }
keep-awake { inhibitors false, games false, apps ["mpv"] }
no-suspend { apps ["*handbrake*"] }
profile "quiet" {
  keep-awake { apps [] }
  no-suspend { apps [] }
}
profile "terminal" { keep-awake { apps ["FOOT"] } }
profile "render" { keep-awake { apps [] } }
"#;
    for list in [EXT_WINDOWS, WLR_WINDOWS] {
        let folder = Folder::new(if list == EXT_WINDOWS { "ext" } else { "wlr" });
        folder.write_config(config);
        let compositor = Compositor::with(&folder.0.join("wayland"), 2, Some(list));
        let film = compositor.open("mpv");
        compositor.open("foot");
        let stasis = Stasis::launch_with(folder, compositor);
        stasis.wait_until_ready();
        let blame = || stasis.tell(&["blame"]);
        wait_for("the film", || blame().contains("  mpv, for"));
        // A second window is the same app.
        let second = stasis.compositor.open("mpv");
        sleep(ms(200));
        assert_eq!(blame().matches("mpv").count(), 1, "{}", blame());
        stasis.compositor.close(film);
        sleep(ms(1500));
        assert_eq!(blame().matches("mpv").count(), 1, "{}", blame());
        assert!(!blame().contains("foot"), "{}", blame());
        let before = stasis.log().len();
        assert_eq!(before, 0, "{list}");

        stasis.compositor.close(second);
        wait_for("the end", || blame().starts_with("Nothing"));
        stasis.wait_for_log(&["dim"]);
        let encoder = stasis.compositor.open("fr.handbrake.ghb");
        let render =
            || blame().contains("  fr.handbrake.ghb, for") && blame().contains("suspend only");
        wait_for("the render", render);

        // A window can go to another app, but not halfway through.
        stasis.compositor.rename(encoder, "foot", false);
        sleep(ms(200));
        assert!(render(), "{}", blame());
        stasis.compositor.rename(encoder, "foot", true);
        wait_for("the other app", || blame().starts_with("Nothing"));
        stasis.compositor.rename(encoder, "fr.handbrake.ghb", true);
        wait_for("the render once more", render);

        // Without apps in the settings, there is no reason to listen.
        assert_eq!(stasis.compositor.window_lists(), 1);
        stasis.tell(&["profile", "quiet"]);
        assert!(blame().starts_with("Nothing"), "{}", blame());
        wait_for("the end of listening", || {
            stasis.compositor.window_lists() == 0
        });
        stasis.tell(&["profile", "none"]);
        wait_for("the render again", render);
        // One list is enough to listen.
        stasis.tell(&["profile", "render"]);
        sleep(ms(200));
        assert!(render(), "{}", blame());
        assert_eq!(stasis.compositor.window_lists(), 1);
        // Other apps count at once, as their windows are known.
        stasis.tell(&["profile", "terminal"]);
        assert!(blame().contains("  foot, for"), "{}", blame());

        // What closes while nobody listens is gone too.
        stasis.tell(&["profile", "quiet"]);
        wait_for("the end of listening", || {
            stasis.compositor.window_lists() == 0
        });
        stasis.compositor.close(encoder);
        stasis.tell(&["profile", "none"]);
        wait_for("listening", || stasis.compositor.window_lists() == 1);
        sleep(ms(200));
        assert!(blame().starts_with("Nothing"), "{}", blame());
    }
}

#[test]
fn stasis_says_if_it_cannot_see_windows() {
    let folder = Folder::new("no-list");
    folder.write_config(r#"keep-awake { apps ["mpv"] }"#);
    let compositor = Compositor::with(&folder.0.join("wayland"), 2, None);
    let stasis = Stasis::launch_with(folder, compositor);
    stasis.wait_until_ready();
    wait_for("the message", || {
        stasis
            .folder
            .messages()
            .contains("doesn't say which windows are open")
    });
    assert!(stasis.tell(&["blame"]).starts_with("Nothing"));
}

/// Writes a program that Stasis finds before the real one.
fn write_program(folder: &Folder, name: &str, script: &str) {
    let path = folder.0.join("bin").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("#!/bin/sh\nPATH=/usr/bin:/bin\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
}

/// Adds a line to a file that a pretend program follows.
fn append(folder: &Folder, name: &str, line: &str) {
    let path = folder.0.join(name);
    let mut file = std::fs::OpenOptions::new();
    let mut file = file.append(true).create(true).open(path).unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}

/// One node as `pw-dump` shows it.
fn node(id: u32, app: &str, state: &str) -> String {
    format!(
        r#"[{{"id":{id},"type":"PipeWire:Interface:Node","info":{{"state":"{state}","props":{{
        "media.class":"Stream/Output/Audio","application.name":"{app}"}},"params":{{}}}}}}
]"#
    )
}

const MEDIA: &str = r#"
step "dim" { at 1s, run "echo dim >> $LOG" }
no-suspend { media ["spotify"] }
profile "quiet" { ignore { media ["mpv"] } }
profile "off" { keep-awake { media false }, no-suspend { media [] } }
"#;

#[test]
fn what_plays_in_pipewire_keeps_the_computer_awake() {
    let folder = Folder::new("pipewire");
    folder.write_config(MEDIA);
    // Commands need it, too, as only this folder has programs.
    write_program(&folder, "sh", "exec /bin/sh \"$@\"");
    write_program(
        &folder,
        "pw-dump",
        "echo $$ >> $HOME/started; exec tail -n +1 -f $HOME/nodes",
    );
    append(&folder, "nodes", &node(5, "mpv", "running"));
    let stasis = Stasis::launch_in(folder);
    let blame = || stasis.tell(&["blame"]);
    let started = || std::fs::read_to_string(stasis.folder.0.join("started")).unwrap_or_default();
    wait_for("the film", || blame().contains("  mpv, for"));
    sleep(ms(1300));
    assert_eq!(stasis.log(), [""; 0]);

    // Music that is only for no-suspend doesn't stop the steps.
    append(&stasis.folder, "nodes", &node(6, "Spotify", "running"));
    append(&stasis.folder, "nodes", &node(5, "mpv", "idle"));
    wait_for("only music", || !blame().contains("mpv"));
    assert!(
        blame().contains("Spotify") && blame().contains("suspend only"),
        "{}",
        blame()
    );
    stasis.wait_for_log(&["dim"]);

    // Settings count at once.
    append(&stasis.folder, "nodes", &node(5, "mpv", "running"));
    wait_for("the film again", || blame().contains("mpv"));
    stasis.tell(&["profile", "quiet"]);
    assert!(!blame().contains("mpv"), "{}", blame());
    assert_eq!(started().lines().count(), 1, "it keeps listening");
    stasis.tell(&["profile", "off"]);
    assert!(blame().starts_with("Nothing"), "{}", blame());
    // Nothing listens any more, so nothing wakes Stasis.
    let process = PathBuf::from("/proc").join(started().trim());
    wait_for("pw-dump to go", || !process.exists());
    stasis.tell(&["profile", "none"]);
    wait_for("the film once more", || blame().contains("mpv"));

    // PipeWire can restart. Until then, nothing plays.
    let pid = started().lines().last().unwrap().to_owned();
    std::fs::write(stasis.folder.0.join("nodes"), "").unwrap();
    Command::new("kill").arg(&pid).status().unwrap();
    wait_for("the end", || blame().starts_with("Nothing"));
    append(&stasis.folder, "nodes", &node(7, "VLC", "running"));
    wait_for("the next film", || blame().contains("VLC"));
}

#[test]
fn what_plays_in_pulseaudio_keeps_the_computer_awake() {
    let folder = Folder::new("pulse");
    folder.write_config(MEDIA);
    write_program(&folder, "sh", "exec /bin/sh \"$@\"");
    write_program(
        &folder,
        "pactl",
        r#"case "$*" in
*info) echo '{"server_name":"pulseaudio"}' ;;
*sink-inputs) cat $HOME/inputs ;;
*source-outputs) echo '[]' ;;
subscribe) exec tail -n +1 -f $HOME/events ;;
esac"#,
    );
    let playing = r#"[{"corked":false,"mute":false,"properties":{"application.name":"mpv"}}]"#;
    std::fs::write(folder.0.join("inputs"), playing).unwrap();
    append(&folder, "events", "Event 'new' on client #3");
    let path = folder.0.clone();
    let stasis = Stasis::launch_in(folder);
    let blame = || stasis.tell(&["blame"]);
    wait_for("the film", || blame().contains("  mpv, for"));
    // Past the second look at the start.
    sleep(ms(1300));
    std::fs::write(path.join("inputs"), playing.replacen("false", "true", 1)).unwrap();
    append(&stasis.folder, "events", "Event 'change' on sink-input #5");
    wait_for("the pause", || blame().starts_with("Nothing"));
}

#[test]
fn the_log_level_follows_the_settings_in_use() {
    let stasis = Stasis::start(
        "levels",
        r#"
log "error"
step "test" { at 1h, run "false private" }
profile "more" { log "debug" }
"#,
    );
    stasis.tell(&["run", "test"]);
    wait_for("the failure", || {
        stasis.folder.messages().contains("the command failed")
    });
    let messages = stasis.folder.messages();
    assert!(!messages.contains("ready") && !messages.contains("running"));
    assert!(!messages.contains("power:"));
    stasis.tell(&["profile", "more"]);
    stasis.tell(&["run", "test"]);
    wait_for("the command", || {
        stasis.folder.messages().contains("step \"test\": running")
    });
    assert!(
        stasis
            .folder
            .messages()
            .contains("switched to profile more")
    );
    stasis
        .folder
        .write_config(r#"profile "more" { log "warn" }"#);
    stasis.tell(&["reload"]);
    let messages = stasis.folder.messages();
    assert!(!messages.contains("reloaded") && !messages.contains("private"));
}

#[test]
fn the_log_shows_what_stasis_said_but_not_what_it_ran() {
    let stasis = Stasis::start(
        "recent",
        r#"
log "debug"
! step "off" { at 1h, at 2h, run "echo secret" }
step "test" { at 1h, run "false private" }
"#,
    );
    stasis.tell(&["run", "test"]);
    wait_for("the failure", || {
        stasis.folder.messages().contains("the command failed")
    });
    let log = stasis.tell(&["log"]);
    assert!(log.contains("defined twice"));
    assert!(log.contains("stasis: ready"));
    assert!(log.contains("the command failed"));
    // A mistake comes with its place.
    assert!(log.contains("stasis.kugi:"), "{log}");
    assert!(!log.contains("private"), "{log}");
    assert_eq!(stasis.tell(&["log"]), log);
    assert_eq!(log, stasis.folder.messages().trim());
}

#[test]
fn an_empty_log_prints_nothing() {
    let stasis = Stasis::start("quiet", r#"log "error""#);
    let answer = stasis.ask(&["log"]);
    assert!(answer.status.success());
    assert!(answer.stdout.is_empty());
}

#[test]
fn even_a_full_log_fits_in_one_reply() {
    use stasis::protocol::Request;

    let name = "é".repeat(600);
    let config = format!(
        r#"
step "{name}" {{ at 1h, run "true" }}
profile "tv" {{ log "info" }}
"#
    );
    let stasis = Stasis::start("full", &config);
    let folder = stasis.folder.0.join("stasis");
    for name in ["tv", "none"].into_iter().cycle().take(502) {
        let request = Request::Profile {
            name: Some(name.into()),
        };
        assert!(stasis::socket::ask(&folder, &request).unwrap().ok);
    }
    let log = stasis.tell(&["log"]);
    assert_eq!(log.lines().count(), 500);
    for (line, name) in log.lines().zip(["tv", "none"].into_iter().cycle()) {
        assert!(line.contains(&format!("profile {name}.")));
        assert!((1023..=1024).contains(&line.len()));
    }
}

#[test]
fn run_on_uses_the_new_settings_once() {
    let folder = Folder::new("once");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::start(&bus);
    let config = r#"
run-on {
  start "sleep 0.1; echo start >> $LOG"
  ac "echo ac >> $LOG"
  battery "echo wrong >> $LOG"
}
on-battery { run-on { ac "echo wrong >> $LOG", battery "echo low >> $LOG" } }
profile "tv" { run-on { battery "echo tv >> $LOG" } }
"#;
    let stasis = Stasis::start_in(folder, config);
    assert!(!upower.answer());
    stasis.wait_for_log(&["start", "ac"]);
    upower.order(Order::Stop);
    upower.order(Order::Start(false));
    assert!(!upower.answer());
    upower.order(Order::Battery(true));
    stasis.wait_for_log(&["start", "ac", "low"]);

    stasis
        .folder
        .write_config(&config.replace("echo ac", "echo new"));
    stasis.tell(&["reload"]);
    stasis.tell(&["profile", "tv"]);
    upower.order(Order::Battery(false));
    stasis.wait_for_log(&["start", "ac", "low", "new"]);
    upower.order(Order::Battery(true));
    stasis.wait_for_log(&["start", "ac", "low", "new", "tv"]);
}

#[test]
fn the_first_power_command_waits_for_upower() {
    let folder = Folder::new("late");
    let bus = Bus::start(&folder.0.join("bus"));
    let stasis = Stasis::start_in(
        folder,
        r#"
run-on { start "echo start >> $LOG", ac "echo ac >> $LOG" }
step "test" { at 1h, run "true" }
on-battery { step "test" { at 2h }, run-on { battery "echo battery >> $LOG" } }
"#,
    );
    stasis.wait_for_log(&["start"]);
    let upower = UPower::with_battery(&bus, true);
    stasis.wait_for_log(&["start", "battery"]);
    upower.order(Order::Battery(false));
    stasis.wait_for_log(&["start", "battery", "ac"]);
}

#[test]
fn a_restarted_upower_answers_even_if_the_old_one_never_did() {
    let folder = Folder::new("restart");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::start(&bus);
    let stasis = Stasis::start_in(folder, "");
    wait_for("the power source", || {
        stasis.tell(&["info", "--json"]).contains(r#""power":"ac""#)
    });
    upower.order(Order::RestartDuringRead);
    wait_for("the new UPower", || {
        stasis.tell(&["info"]).contains("On battery")
    });
}

#[test]
fn the_lid_follows_the_current_settings() {
    let folder = Folder::new("lid");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::with_lid(&bus, Some(false));
    let stasis = Stasis::start_in(
        folder,
        r#"
keep-awake { inhibitors false }
lid { on-close "echo close >> $LOG", on-open "echo open >> $LOG" }
step "dim" { at 1h, run "echo dim >> $LOG", resume "echo back >> $LOG" }
on-battery { lid { when-closed "run" } }
profile "desk" { lid { when-closed "pause" } }
"#,
    );
    wait_for("the power source", || {
        stasis.tell(&["info", "--json"]).contains(r#""power":"ac""#)
    });
    let held = || stasis.tell(&["blame"]).contains("the lid is closed");
    upower.order(Order::Lid(Some(true)));
    wait_for("the lid", held);
    stasis.wait_for_log(&["close"]);
    assert!(
        stasis
            .tell(&["blame", "--json"])
            .contains(r#""source":"lid","blocks":"everything""#)
    );
    upower.order(Order::Battery(true));
    wait_for("the countdown", || !held());
    stasis.tell(&["profile", "desk"]);
    assert!(held());
    stasis.tell(&["profile", "none"]);
    assert!(!held());
    stasis.folder.write_config(
        r#"
lid { on-open "echo open >> $LOG" }
step "dim" { at 500ms, run "echo dim >> $LOG", resume "echo back >> $LOG" }
lock { at 1h, run "echo lock >> $LOG; false" }
"#,
    );
    stasis.tell(&["reload"]);
    assert!(held());
    stasis.tell(&["run", "lock"]);
    stasis.wait_for_log(&["close", "lock"]);
    let config = r#"
lid { when-closed "run", on-open "echo open >> $LOG" }
step "dim" { at 500ms, run "echo dim >> $LOG", resume "echo back >> $LOG" }
"#;
    stasis.folder.write_config(config);
    stasis.tell(&["reload"]);
    assert!(!held());
    stasis.wait_for_log(&["close", "lock", "dim"]);
    upower.order(Order::Lid(Some(false)));
    stasis.wait_for_log(&["close", "lock", "dim", "open", "back"]);
}

#[test]
fn the_first_lid_reading_counts_only_as_a_starting_point() {
    let folder = Folder::new("dock");
    let bus = Bus::start(&folder.0.join("bus"));
    let upower = UPower::with_lid(&bus, Some(true));
    let stasis = Stasis::start_in(
        folder,
        r#"
lid { on-close "echo close >> $LOG", on-open "echo open >> $LOG" }
"#,
    );
    wait_for("the power source", || {
        stasis.tell(&["info", "--json"]).contains(r#""power":"ac""#)
    });
    let held = || stasis.tell(&["blame"]).contains("the lid is closed");
    assert!(!held());
    upower.order(Order::Lid(Some(false)));
    stasis.wait_for_log(&["open"]);
    upower.order(Order::Lid(Some(true)));
    wait_for("the lid", held);
    upower.order(Order::Stop);
    wait_for("UPower to leave", || !held());
    upower.order(Order::Start(true));
    wait_for("UPower to return", || {
        stasis.tell(&["info"]).contains("On battery")
    });
    assert!(!held());
    upower.order(Order::Lid(None));
    upower.order(Order::Battery(false));
    wait_for("the plug", || {
        !stasis.tell(&["info"]).contains("On battery")
    });
    upower.order(Order::Lid(Some(true)));
    upower.order(Order::Battery(true));
    wait_for("the battery", || {
        stasis.tell(&["info"]).contains("On battery")
    });
    assert!(!held());
    upower.order(Order::Lid(Some(false)));
    stasis.wait_for_log(&["open", "close", "open"]);
}

#[test]
fn a_quiet_time_wakes_nothing() {
    let folder = Folder::new("quiet-time");
    let bus = Bus::start(&folder.0.join("bus"));
    let _upower = UPower::start(&bus);
    folder.write_config(
        r#"
keep-awake { apps ["mpv"] }
step "dim" { at 1s, run "echo dim >> $LOG" }
lock { at 1h, run "true" }
"#,
    );
    write_program(&folder, "sh", "exec /bin/sh \"$@\"");
    write_program(&folder, "pw-dump", "exec tail -n +1 -f $HOME/nodes");
    append(&folder, "nodes", &node(5, "foot", "idle"));
    let stasis = Stasis::launch_in(folder);
    stasis.compositor.open("foot");
    stasis.wait_for_log(&["dim"]);
    // How often it went to sleep, which is once for every time it woke up.
    let sleeps = || -> u64 {
        let tasks = std::fs::read_dir(format!("/proc/{}/task", stasis.daemon.id())).unwrap();
        let count = |task: std::io::Result<std::fs::DirEntry>| {
            let status = std::fs::read_to_string(task.unwrap().path().join("status")).unwrap();
            let line = status
                .lines()
                .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"));
            line.unwrap().trim().parse::<u64>().unwrap()
        };
        tasks.map(count).sum()
    };
    // The last idle signal and the helpers of the step need a moment.
    sleep(ms(5500));
    let before = sleeps();
    sleep(ms(4000));
    assert_eq!(sleeps() - before, 0);
}

#[test]
fn hyprland_reports_a_lock_that_stasis_did_not_start() {
    let folder = Folder::new("hyprland");
    folder.write_config(r#"lock { at 5m, run "false", resume "echo back >> $LOG" }"#);
    let compositor = Compositor::locked(&folder.0.join("wayland"));
    let stasis = Stasis::launch_with(folder, compositor);
    stasis.wait_until_ready();
    let locked = || stasis.tell(&["info"]).starts_with("Locked");
    wait_for("the lock at the start", locked);
    stasis.compositor.lock(false);
    wait_for("the unlock", || !locked());
    stasis.compositor.lock(true);
    wait_for("another lock", locked);
    stasis.compositor.remove_lock();
    wait_for("the lock signal to go away", || !locked());
    assert!(stasis.log().is_empty());
}

#[test]
fn pause_until_uses_the_next_time_on_the_local_clock() {
    let stasis = Stasis::start("until", r#"lock { at 5m, run "true" }"#);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let day = 86400;
    // Put the local clock just after noon, well away from each time below.
    let offset = (now % day / 3600) as i64 - 12;
    let zone = format!("UTC{offset:+}");
    let midnight = now - now % 3600 - 12 * 3600;
    for (clock, seconds) in [("0:00", 0), ("17:00", 17 * 3600), ("7:03", 7 * 3600 + 180)] {
        let answer = command(&stasis.folder, &["pause", "until", clock])
            .env("TZ", &zone)
            .output()
            .unwrap();
        assert!(answer.status.success(), "{answer:?}");
        assert_eq!(
            String::from_utf8(answer.stdout).unwrap().trim(),
            format!("Paused until {clock}")
        );
        let info: serde_json::Value =
            serde_json::from_str(&stasis.tell(&["info", "--json"])).unwrap();
        let until = info["paused_until_ms"].as_u64().unwrap();
        let today = midnight + seconds;
        let expected = if today <= now { today + day } else { today };
        assert!(until.abs_diff(expected * 1000) < 2000, "{info}");
    }
}

#[test]
fn pause_until_needs_date_but_pause_for_does_not() {
    let stasis = Stasis::start_in(first_start("no-date", &[]), r#"lock { at 5m, run "true" }"#);
    let answer = stasis.ask(&["pause", "until", "17:00"]);
    assert!(!answer.status.success());
    assert!(String::from_utf8(answer.stderr).unwrap().contains("date"));
    assert_eq!(stasis.tell(&["pause", "for", "30m"]), "Paused for 30m");
}

#[test]
fn a_first_config_next_to_rune_says_where_to_find_it_once() {
    let folder = first_start("rune", &[]);
    let path = folder.config();
    let old = path.with_extension("rune");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&old, b"old config\xff").unwrap();
    let bus = Bus::start(&folder.0.join("bus"));
    let notifications = Notifications::start(&bus);
    let mut stasis = Stasis::launch_in(folder);
    assert!(path.is_file());
    assert_eq!(std::fs::read(&old).unwrap(), b"old config\xff");
    assert!(
        stasis
            .tell(&["info", "--json"])
            .contains(r#""config_error":null"#)
    );

    let shown = [notifications.next(), notifications.next()];
    assert!(
        shown.contains(&Notice::Shown {
            icon: "stasis".into(),
            title: "Stasis no longer reads stasis.rune".into(),
            text: format!(
                "Your old file is untouched. Your new config is at {}",
                path.display()
            ),
            lasts: 0,
        }),
        "{shown:?}"
    );
    assert!(shown.iter().any(
        |notice| matches!(notice, Notice::Shown { title, .. } if title.contains("no locker"))
    ));

    stasis.restart();
    for _ in 0..2 {
        assert!(matches!(notifications.next(), Notice::Closed(_)));
    }
    stasis.tell(&["stop"]);
    stasis.daemon.wait().unwrap();
    assert!(notifications.is_quiet());
}

#[test]
fn switching_gamepads_on_and_off_keeps_listening_for_input() {
    let folder = Folder::new("pad");
    let _bus = Bus::start(&folder.0.join("bus"));
    let stasis = Stasis::start_in(
        folder,
        r#"
keep-awake { gamepad true, media false }
profile "off" { keep-awake { gamepad false } }
step "dim" { at 500ms, run "echo dim >> $LOG", resume "echo back >> $LOG" }
suspend { at 1h, run "true" }
"#,
    );
    // Even without a controller, the directory watch starts and stops.
    let listening = || {
        let fds = format!("/proc/{}/fd", stasis.daemon.id());
        std::fs::read_dir(fds).unwrap().flatten().any(|fd| {
            std::fs::read_link(fd.path())
                .is_ok_and(|target| target == std::path::Path::new("anon_inode:inotify"))
        })
    };
    wait_for("the gamepad watch", listening);
    stasis.tell(&["profile", "off"]);
    wait_for("the gamepad watch to stop", || !listening());
    stasis.wait_for_log(&["dim"]);
    stasis.tell(&["profile", "none"]);
    wait_for("the gamepad watch again", listening);
    stasis.wait_for_log(&["dim", "back", "dim"]);
    stasis.compositor.input();
    stasis.wait_for_log(&["dim", "back", "dim", "back"]);
}

struct Game(Child);

impl Game {
    fn start(folder: &Folder, name: &str, env: &[(&str, &str)]) -> Self {
        let exe = folder.0.join("games").join(name);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        if !exe.exists() {
            std::fs::copy("/usr/bin/sleep", &exe).unwrap();
        }
        let mut play = Command::new(exe);
        play.env_clear().envs(env.iter().copied()).arg("40");
        // A concurrent fork can briefly inherit the copy's writing end.
        let start = Instant::now();
        loop {
            match play.spawn() {
                Ok(child) => return Self(child),
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && start.elapsed() < PATIENCE =>
                {
                    sleep(ms(10))
                }
                Err(error) => panic!("couldn't start the game: {error}"),
            }
        }
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

#[test]
fn a_game_lasts_until_its_last_process_exits() {
    let folder = Folder::new("games");
    let _bus = Bus::start(&folder.0.join("bus"));
    let env = &[("LUTRIS_GAME_UUID", "123"), ("GAME_NAME", "Hades II")];
    let first = Game::start(&folder, "one", env);
    let browser = Game::start(&folder, "firefox", env);
    let stasis = Stasis::start_in(
        folder,
        r#"
keep-awake { inhibitors false, apps ["video"] }
profile "off" { keep-awake { games false } }
profile "quiet" { ignore { games ["12?"] } }
suspend { at 1h, run "true" }
"#,
    );
    let blame = || stasis.tell(&["blame"]);
    let playing = || blame().matches("Hades II (Lutris)").count() == 1;
    wait_for("the game at startup", playing);
    stasis.compositor.open("launcher");
    sleep(ms(450));
    stasis.compositor.open("launcher");
    sleep(ms(60));
    let second = Game::start(&stasis.folder, "two", env);
    sleep(ms(500));
    drop(first);
    sleep(ms(250));
    assert!(playing(), "{}", blame());
    stasis.tell(&["profile", "quiet"]);
    assert!(blame().starts_with("Nothing"));
    stasis.tell(&["profile", "none"]);
    wait_for("the same game", playing);
    drop(second);
    wait_for("the game to end despite the browser", || {
        blame().starts_with("Nothing")
    });
    drop(browser);
    stasis.tell(&["profile", "off"]);
    let _third = Game::start(&stasis.folder, "three", env);
    stasis.compositor.open("video");
    wait_for("the video", || blame().contains("video"));
    sleep(ms(500));
    assert!(!playing());
    assert_eq!(stasis.compositor.window_lists(), 1);
    stasis.tell(&["profile", "none"]);
    wait_for("games to count again", playing);
}

#[test]
fn a_window_can_be_the_only_sign_of_a_game() {
    let stasis = Stasis::start(
        "game-id",
        r#"
keep-awake { extra-games ["org.?.Game"] }
suspend { at 1h, run "true" }
"#,
    );
    let blame = || stasis.tell(&["blame"]);
    stasis.compositor.open("steam_app_0");
    let game = stasis.compositor.open("steam_app_42");
    wait_for("Steam", || blame().contains("steam_app_42 (Steam)"));
    let player = Game::start(&stasis.folder, "Hades II/play", &[("SteamAppId", "42")]);
    stasis.compositor.open("other");
    wait_for("the folder name", || blame().contains("Hades II (Steam)"));
    assert_eq!(blame().matches("(Steam)").count(), 1);
    stasis.compositor.close(game);
    sleep(ms(350));
    assert!(blame().contains("Hades II (Steam)"));
    drop(player);
    wait_for("the game to end", || blame().starts_with("Nothing"));
    let extra = stasis.compositor.open("org.X.game");
    wait_for("an extra game", || blame().contains("org.X.game"));
    stasis.compositor.close(extra);
    wait_for("the last window", || blame().starts_with("Nothing"));
}

fn itch(folder: &Folder, name: &str, kind: &str) -> Game {
    let install = folder.0.join("games").join(name);
    let dir = install.join(".itch");
    std::fs::create_dir_all(&dir).unwrap();
    let receipt = format!(r#"{{"game":{{"classification":"{kind}","title":"{name}"}}}}"#);
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(std::fs::File::create(dir.join("receipt.json.gz")).unwrap())
        .spawn()
        .unwrap();
    gzip.stdin
        .take()
        .unwrap()
        .write_all(receipt.as_bytes())
        .unwrap();
    assert!(gzip.wait().unwrap().success());
    Game::start(
        folder,
        &format!("{name}/bin/play"),
        &[("ITCHIO_APP", "1"), ("UMU_ID", "test")],
    )
}

#[test]
fn games_off_never_looks_even_when_apps_need_the_list() {
    let folder = Folder::new("scans");
    write_program(&folder, "gzip", "echo scan >> \"$LOG\"; exec gzip -dc");
    let _game = itch(&folder, "Custom", "game");
    let stasis = Stasis::start_in(
        folder,
        r#"
keep-awake { apps ["video"], games false, media false }
profile "play" { keep-awake { games true } }
suspend { at 1h, run "true" }
"#,
    );
    stasis.compositor.open("video");
    wait_for("the video", || stasis.tell(&["blame"]).contains("video"));
    sleep(ms(600));
    assert!(stasis.log().is_empty());
    stasis.tell(&["profile", "play"]);
    wait_for("the Itch game", || {
        stasis.tell(&["blame"]).contains("Custom (Itch)")
    });
    let _tool = itch(&stasis.folder, "Tool", "tool");
    sleep(ms(1200));
    assert_eq!(stasis.log(), ["scan"]);
    stasis.compositor.open("video");
    stasis.wait_for_log(&["scan", "scan", "scan"]);
    sleep(ms(350));
    assert_eq!(stasis.log().len(), 3);
    let blame = stasis.tell(&["blame"]);
    assert!(
        blame.contains("Custom (Itch)") && !blame.contains("Tool") && !blame.contains("umu"),
        "{blame}"
    );
}

#[test]
fn games_need_a_window_list() {
    let folder = Folder::new("no-games");
    folder.write_config(r#"suspend { at 1h, run "true" }"#);
    let _game = Game::start(&folder, "One/play", &[("SteamAppId", "42")]);
    let compositor = Compositor::with(&folder.0.join("wayland"), 2, None);
    let stasis = Stasis::launch_with(folder, compositor);
    stasis.wait_until_ready();
    wait_for("the message", || {
        stasis.folder.messages().contains("windows: games")
    });
    stasis.tell(&["reload"]);
    sleep(ms(500));
    assert_eq!(
        stasis
            .folder
            .messages()
            .matches("doesn't say which windows are open")
            .count(),
        1
    );
    assert!(stasis.tell(&["blame"]).starts_with("Nothing"));
}

#[test]
fn one_game_can_match_its_program_folder_and_window() {
    let folder = Folder::new("extra");
    let _game = Game::start(&folder, "Bottle/Example", &[]);
    let _other = Game::start(&folder, "Bottle/other", &[]);
    let path = folder.0.join("games/Bottle");
    let config = format!(
        r#"
keep-awake {{ extra-games ["{}", "example"] }}
profile "quiet" {{ ignore {{ games ["{}"] }} }}
suspend {{ at 1h, run "true" }}
"#,
        path.display(),
        path.display()
    );
    let stasis = Stasis::start_in(folder, &config);
    let blame = || stasis.tell(&["blame"]);
    wait_for("the extra game", || {
        blame().contains("Example (Extra games)")
    });
    stasis.compositor.open("example");
    sleep(ms(450));
    assert_eq!(blame().matches("Extra games").count(), 1, "{}", blame());
    stasis.tell(&["profile", "quiet"]);
    assert!(blame().starts_with("Nothing"), "{}", blame());
}

#[test]
fn a_stuck_gzip_cannot_hold_up_other_games() {
    let folder = Folder::new("slow-itch");
    write_program(&folder, "gzip", "echo reading >> \"$LOG\"; exec sleep 4");
    let _itch = itch(&folder, "One", "game");
    let _steam = Game::start(&folder, "Two/play", &[("SteamAppId", "42")]);
    let stasis = Stasis::start_in(
        folder,
        r#"
keep-awake { media false }
suspend { at 1h, run "true" }
"#,
    );
    stasis.wait_for_log(&["reading"]);
    let started = Instant::now();
    wait_for("the other game", || {
        stasis.tell(&["blame"]).contains("Two (Steam)")
    });
    assert!(started.elapsed() < ms(3000));
}

#[test]
fn coming_back_calls_off_a_suspend_that_still_waits() {
    let stasis = Stasis::start(
        "called-off",
        r#"
step "dim" { at 500ms, run "echo dim >> $LOG; sleep 1", resume "echo back >> $LOG" }
suspend { at 700ms, run "echo suspend >> $LOG" }
keep-awake { games false }
"#,
    );
    stasis.wait_for_log(&["dim"]);
    // Late enough for the suspend to be next in line.
    sleep(ms(500));
    stasis.compositor.input();
    wait_for("the end of the dimming", || {
        stasis.log().contains(&"back".to_owned())
    });
    assert_eq!(stasis.log()[..2], ["dim", "back"]);
}

#[test]
fn a_screen_turned_off_by_hand_comes_back_during_a_film() {
    let stasis = Stasis::start(
        "film-by-hand",
        r#"
screen-off { at 1h, run "echo off >> $LOG", resume "echo on >> $LOG" }
step "never" { at 2s, run "echo never >> $LOG" }
keep-awake { games false }
"#,
    );
    stasis.compositor.inhibit(true);
    stasis.tell(&["run", "screen-off"]);
    stasis.wait_for_log(&["off"]);
    sleep(ms(1500));
    stasis.compositor.input();
    stasis.wait_for_log(&["off", "on"]);
    sleep(ms(2500));
    assert_eq!(stasis.log(), ["off", "on"]);
}

#[test]
fn a_compositor_that_hangs_does_not_hang_stasis() {
    let stasis = Stasis::start(
        "hangs",
        r#"
step "test" { at 1h, run "echo test >> $LOG" }
keep-awake { games false }
profile "apps" { keep-awake { apps ["mpv"] } }
"#,
    );
    stasis.compositor.stop_answering_sync();
    stasis.tell(&["profile", "apps"]);
    stasis.tell(&["run", "test"]);
    stasis.wait_for_log(&["test"]);
}

#[test]
fn ending_a_pause_says_so() {
    let stasis = Stasis::start("unpause", r#"step "test" { at 1h, run "true" }"#);
    for end in ["resume", "toggle"] {
        stasis.tell(&["pause"]);
        assert_eq!(stasis.tell(&[end]), "Stasis is no longer paused");
    }
}

#[test]
fn a_reload_names_the_profile_in_use() {
    let stasis = Stasis::start(
        "reload-profile",
        r#"
step "test" { at 1h, run "true" }
profile "tv" { step "test" { at 2h } }
"#,
    );
    let reload = || stasis.tell(&["reload"]);
    assert_eq!(reload(), "Reloaded. Steps: test at 1h");
    stasis.tell(&["profile", "tv"]);
    assert_eq!(reload(), "Reloaded, using profile tv. Steps: test at 2h");
}
