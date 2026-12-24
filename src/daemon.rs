//! Runs Stasis: hears about events, asks the manager and carries out its answers.

use std::error::Error;
use std::fs::File;
use std::future::pending;
use std::time::{Duration, Instant, SystemTime};

use crate::commands::{Job, Runner, Work};
use crate::config::{
    self, Config, KeepAwake, Mode, NO_PROFILE, NoSuspend, Power, Settings, StepConfig,
};
use crate::first;
use crate::log;
use crate::manager::{Action, Blocks, Event, Holder, Manager, Rules, Source, State, Status};
use crate::notify::{Lasts, Notification, Notifier};
use crate::pattern;
use crate::protocol::{Info, Reply, Request};
use crate::saved;
use crate::socket::{self, Asked, OpenError};
use crate::sources::idle::{IdleWatch, When};
use crate::sources::screens::Screens;
use crate::sources::{apps, inhibitors, logind, upower, windows};
use crate::step::{Step, StepName};
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// Long enough not to fire between keystrokes.
const IDLE_SIGNAL: Duration = Duration::from_secs(5);

/// How long the notification at the end of a pause shows.
const PAUSE_END: Duration = Duration::from_secs(5);
/// The name of the notification about a config mistake.
const MISTAKE: &str = "config";

#[tokio::main(flavor = "current_thread")]
pub async fn start() -> Result<(), Box<dyn Error>> {
    let (claim, listener) = open_socket()?;
    let (config, problem) = first_load();
    // A profile that was forgotten shouldn't outlive a restart.
    let mode = Mode::default();
    let settings = config.settings(&mode);
    let manager = Manager::new(steps(settings), rules(settings));
    let idle = IdleWatch::connect(idle_when(&manager, settings))?;
    log!(Info, "stasis: ready. Steps: {}", settings.order());

    let (sender, events) = mpsc::unbounded_channel();
    let (allow_sleep, sleep_allowed) = mpsc::unbounded_channel();
    tokio::spawn(inhibitors::watch(sender.clone()));
    tokio::spawn(apps::watch(sender.clone()));
    tokio::spawn(logind::watch(sender, sleep_allowed));
    let (sender, power) = mpsc::unbounded_channel();
    tokio::spawn(upower::watch(sender));
    let (window_news, open_apps) = mpsc::unbounded_channel();
    let (asked, requests) = mpsc::unbounded_channel();
    let (states, state) = watch::channel(String::new());
    let mut daemon = Daemon {
        shown: manager.status(),
        config,
        config_error: None,
        mode,
        manager,
        idle,
        screens: Screens::default(),
        runner: Runner::default(),
        notifier: Notifier::default(),
        allow_sleep,
        states,
        windows: None,
        window_news,
        open_apps: Vec::new(),
    };
    daemon.watch_screens();
    let actions = daemon.manager.handle(Event::Started, Instant::now());
    daemon.carry_out(actions);
    daemon.watch_windows();
    if let Some(problem) = problem {
        daemon.show_mistake(problem.title, &problem.error);
        daemon.config_error = problem.not_in_use.then_some(problem.error);
    }
    daemon.publish();
    let server = listener.map(|listener| tokio::spawn(socket::serve(listener, asked, state)));

    let stopped_by = tokio::select! {
        by = daemon.run(events, power, open_apps, requests) => by,
        () = system_stops() => Ok("the system"),
    };
    daemon.screens.stop().await;
    // Another Stasis may start from here on, even while a slow notification
    // service keeps this one waiting.
    if let Some(server) = server {
        server.abort();
        let _ = server.await;
    }
    drop(claim);
    if let Ok(by) = &stopped_by {
        log!(Info, "stasis: stopped by {by}");
    }
    daemon.notifier.stop().await;
    stopped_by.map(drop)
}

/// What the user has to know about the config at the start.
struct Problem {
    title: &'static str,
    error: String,
    /// Whether Stasis uses another config than the one in the file.
    not_in_use: bool,
}

/// Finds a config to start with, whatever state the file is in.
fn first_load() -> (Config, Option<Problem>) {
    let mut error = match load(&Mode::default()) {
        Ok(config) => {
            saved::save(&config);
            return (config, None);
        }
        Err(error) => error,
    };
    if let Some(config) = saved::load() {
        log::set(config.settings(&Mode::default()).log);
        log!(
            Error,
            "config: using the last one that worked, as this one can't be used\n{error}"
        );
        let title = "Your config can't be used, so Stasis uses the last one that worked";
        return (
            config,
            Some(Problem {
                title,
                error,
                not_in_use: true,
            }),
        );
    }

    let locker = first::locker();
    match first::write(locker) {
        Ok(Some(path)) => {
            log!(
                Info,
                "config: there was none, so Stasis wrote {}",
                path.display()
            );
            match load(&Mode::default()) {
                Ok(config) => {
                    saved::save(&config);
                    let problem = locker.is_none().then(|| {
                        let error = first::no_locker_yet(&path);
                        log!(Error, "lock: the screen won't lock. {error}");
                        Problem {
                            title: "The screen won't lock, as there is no locker",
                            error,
                            not_in_use: false,
                        }
                    });
                    return (config, problem);
                }
                Err(problem) => error = problem,
            }
        }
        // The file has a mistake, which is what to say.
        Ok(None) => {}
        Err(problem) => error = format!("{error}\nStasis couldn't write a first one: {problem}"),
    }
    let title = match locker {
        Some(locker) => {
            log!(
                Error,
                "config: only locking the screen, with {locker}, as your config can't be used\n{error}"
            );
            "Your config can't be used, so Stasis only locks the screen"
        }
        None => {
            log!(
                Error,
                "config: yours can't be used\n{error}\n{}",
                first::no_locker()
            );
            "Your config can't be used and there is no locker, so the screen won't lock"
        }
    };
    (
        first::config(locker),
        Some(Problem {
            title,
            error,
            not_in_use: true,
        }),
    )
}

fn load(mode: &Mode) -> Result<Config, String> {
    let config = config::load(&config::find()?).map_err(|error| error.to_string())?;
    log::set(config.settings(mode).log);
    for warning in &config.warnings {
        log!(Warn, "config: {warning}");
    }
    Ok(config)
}

fn steps(settings: &Settings) -> Vec<Step> {
    let steps = settings.steps.iter();
    steps
        .map(|step| Step {
            name: step.name.clone(),
            at: step.at,
            enabled: step.enabled,
            warn: step.warn.as_ref().map(|warn| warn.before),
        })
        .collect()
}

fn rules(settings: &Settings) -> Rules {
    Rules {
        lock_first: settings.sleep.lock_first,
        before: settings.sleep.before.is_some(),
        inhibitors: settings.keep_awake.inhibitors,
        pause_on_close: settings.lid.when_closed == config::WhenClosed::Pause,
    }
}

/// Settings that affect the countdown.
fn what_runs(
    settings: &Settings,
) -> (
    &[StepConfig],
    &config::Sleep,
    &config::Lid,
    &KeepAwake,
    &NoSuspend,
) {
    let Settings {
        steps,
        sleep,
        lid,
        keep_awake,
        no_suspend,
        notifications: _,
        log: _,
        run_on: _,
    } = settings;
    (steps, sleep, lid, keep_awake, no_suspend)
}

/// What the open windows of these apps hold off. In both lists, everything
/// wins.
fn held_by(settings: &Settings, apps: &[String]) -> Event {
    let fits = |patterns: &[String], app: &str| {
        let mut patterns = patterns.iter();
        patterns.any(|pattern| pattern::matches(pattern, app))
    };
    let holders = apps.iter().filter_map(|app| {
        let blocks = if fits(&settings.keep_awake.apps, app) {
            Blocks::Everything
        } else if fits(&settings.no_suspend.apps, app) {
            Blocks::Suspend
        } else {
            return None;
        };
        Some(Holder::new(app, "", blocks))
    });
    Event::Holds {
        source: Source::Window,
        holders: holders.collect(),
    }
}

/// A step sooner than the usual signal needs the signal sooner too.
fn idle_when(manager: &Manager, settings: &Settings) -> When {
    let shortest = manager.shortest_wait();
    When {
        after: shortest.map_or(IDLE_SIGNAL, |wait| wait.min(IDLE_SIGNAL)),
        inhibitors: settings.keep_awake.inhibitors,
    }
}

/// Makes sure this is the only Stasis, and opens the socket. Stasis works
/// without a socket, so only a second Stasis is an error.
fn open_socket() -> Result<(Option<File>, Option<UnixListener>), &'static str> {
    let unavailable = |problem: String| {
        log!(
            Error,
            "socket: not available, so commands such as \"stasis info\" won't work: {problem}"
        );
    };
    let folder = match socket::folder() {
        Ok(folder) => folder,
        Err(error) => {
            unavailable(error.into());
            return Ok((None, None));
        }
    };
    let explain = |error| unavailable(format!("{}: {error}", folder.display()));
    match socket::claim(&folder) {
        Ok(claim) => Ok((Some(claim), socket::listen(&folder).map_err(explain).ok())),
        Err(OpenError::AlreadyRunning) => Err("Stasis is already running"),
        Err(OpenError::Io(error)) => {
            explain(error);
            Ok((None, None))
        }
    }
}

/// Everything that changes while Stasis runs.
struct Daemon {
    config: Config,
    /// Why this isn't the config that the file has now, if so since the start.
    config_error: Option<String>,
    /// A profile in here is always one from the config.
    mode: Mode,
    manager: Manager,
    idle: IdleWatch,
    screens: Screens,
    runner: Runner,
    notifier: Notifier,
    /// Tells logind which sleep may go ahead.
    allow_sleep: mpsc::UnboundedSender<u32>,
    /// The state as subscribers get it, and what it was made from.
    states: watch::Sender<String>,
    shown: Status,
    /// Follows the open windows, and tells about them.
    windows: Option<JoinHandle<()>>,
    window_news: mpsc::UnboundedSender<Vec<String>>,
    /// The apps with a window open, as far as the settings need them.
    open_apps: Vec<String>,
}

impl Daemon {
    /// Does everything until a command stops it or the compositor is gone.
    async fn run(
        &mut self,
        mut events: mpsc::UnboundedReceiver<Event>,
        mut power: mpsc::UnboundedReceiver<upower::Reading>,
        mut open_apps: mpsc::UnboundedReceiver<Vec<String>>,
        mut requests: mpsc::UnboundedReceiver<Asked>,
    ) -> Result<&'static str, Box<dyn Error>> {
        loop {
            let event = tokio::select! {
                () = self.screens.listen() => continue,
                event = self.idle.next() => Some(event?),
                Some(event) = events.recv() => Some(event),
                Some(reading) = power.recv() => {
                    if let Some(power) = reading.power && self.mode.power != Some(power) {
                        self.power(power);
                        let event = Event::PowerChanged(power);
                        let actions = self.manager.handle(event, Instant::now());
                        self.carry_out(actions);
                    }
                    Some(Event::Lid(reading.closed))
                }
                Some(apps) = open_apps.recv() => {
                    self.open_apps = apps;
                    Some(held_by(self.settings(), &self.open_apps))
                }
                succeeded = self.runner.lock.exited() => {
                    Some(Event::LockCommandExited { succeeded })
                }
                _ = self.runner.before_sleep.exited() => Some(Event::BeforeSleepExited),
                Some((request, reply)) = requests.recv() => {
                    if request == (Request::Stop {}) {
                        return Ok("a command");
                    }
                    if request == (Request::Reload {}) {
                        let _ = reply.send(self.reload());
                        continue;
                    }
                    if let Request::Profile { name } = request {
                        let _ = reply.send(self.profile(name));
                        continue;
                    }
                    if request == (Request::Info {}) {
                        let _ = reply.send(Reply::info(self.info()));
                        continue;
                    }
                    let (event, answer) = answer(request, &self.manager, Instant::now());
                    // An error means that the other program left.
                    let _ = reply.send(answer);
                    let Some(event) = event else { continue };
                    Some(event)
                }
                () = until(self.manager.next_wake()) => None,
            };
            // The clock that counts stops during sleep, so all times shown
            // before are too early now.
            let woke = event == Some(Event::Woke);
            if let Some(Event::StepRequested(_)) = event {
                self.idle.watch_soon();
            }
            let now = Instant::now();
            let actions = match event {
                Some(event) => self.manager.handle(event, now),
                None => self.manager.wake(now),
            };
            self.carry_out(actions);
            if self.manager.status() != self.shown || woke {
                self.publish();
            }
        }
    }

    /// Tells subscribers the state.
    fn publish(&mut self) {
        self.shown = self.manager.status();
        // Plain numbers and text always fit into JSON.
        let line = serde_json::to_string(&self.info()).unwrap_or_default();
        self.states.send_replace(line + "\n");
    }

    /// Starts to use the config as it is now. With a mistake in it, nothing
    /// changes.
    fn reload(&mut self) -> Reply {
        let new = match load(&self.mode) {
            Ok(new) => new,
            Err(error) => {
                if self.config_error.as_ref().is_some_and(|old| *old != error) {
                    self.config_error = Some(error.clone());
                    self.publish();
                }
                self.show_mistake("Not reloaded, so nothing changed", &error);
                let error = format!("not reloaded, so nothing changed\n{error}");
                log!(Error, "config: {error}");
                return Reply::error(error);
            }
        };
        let mut warnings = new.warnings.clone();
        let mut mode = self.mode.clone();
        if let Some(gone) = mode.profile.take_if(|name| !new.has_profile(name)) {
            let warning =
                format!("the profile \"{gone}\" is gone, so your main settings are in use");
            log!(Warn, "config: {warning}");
            warnings.push(warning);
        }
        saved::save(&new);
        self.config_error = None;
        self.notifier.close(MISTAKE);
        self.change_settings(Some(new), mode);
        log!(Info, "stasis: reloaded. Steps: {}", self.settings().order());
        Reply {
            warnings,
            ..Reply::info(self.info())
        }
    }

    /// Switches to a profile, or only lists them.
    fn profile(&mut self, name: Option<String>) -> Reply {
        if let Some(name) = name {
            let profile = Some(name).filter(|name| name != NO_PROFILE);
            if let Some(name) = &profile
                && !self.config.has_profile(name)
            {
                let error = format!("there is no profile \"{name}\" in your config");
                return Reply::error(error);
            }
            // A script that keeps asking for the same one mustn't keep
            // restarting the clock, or the screen would never lock.
            if profile != self.mode.profile {
                let mode = Mode {
                    profile,
                    ..self.mode
                };
                self.change_settings(None, mode);
                let name = self.mode.profile.as_deref().unwrap_or(NO_PROFILE);
                let order = self.settings().order();
                log!(Info, "stasis: switched to profile {name}. Steps: {order}");
            }
        }
        Reply {
            profiles: self.config.profiles().map(Into::into).collect(),
            ..Reply::info(self.info())
        }
    }

    fn power(&mut self, power: Power) {
        let mode = Mode {
            power: Some(power),
            ..self.mode.clone()
        };
        // Without a change to what runs and when, a loose plug shouldn't restart
        // the clock.
        if what_runs(self.config.settings(&mode)) == what_runs(self.settings()) {
            log::set(self.config.settings(&mode).log);
            self.mode = mode;
            self.publish();
            return;
        }
        self.change_settings(None, mode);
        let source = match power {
            Power::Ac => "plugged in",
            Power::Battery => "on battery",
        };
        log!(Info, "stasis: {source}. Steps: {}", self.settings().order());
    }

    /// Follows another config, mode or both from now on.
    fn change_settings(&mut self, config: Option<Config>, mode: Mode) {
        let new = config.as_ref().unwrap_or(&self.config);
        let new = new.settings(&mode);
        log::set(new.log);
        let actions = self
            .manager
            .reconfigure(steps(new), rules(new), Instant::now());
        // Whatever the old settings started is undone by their own commands.
        self.carry_out(actions);
        if let Some(config) = config {
            self.config = config;
        }
        self.mode = mode;
        self.watch_screens();
        self.watch_windows();
        let held = held_by(self.settings(), &self.open_apps);
        let actions = self.manager.handle(held, Instant::now());
        self.carry_out(actions);
        self.idle.change(idle_when(&self.manager, self.settings()));
        self.publish();
    }

    fn watch_screens(&mut self) {
        let needed = self
            .settings()
            .steps
            .iter()
            .any(|step| step.name == StepName::ScreenOff && step.run.is_none());
        self.screens.watch(needed);
    }

    /// Asks for open windows only if the settings have a use for it, as every
    /// new title wakes Stasis up.
    fn watch_windows(&mut self) {
        let settings = self.settings();
        let is_needed =
            !settings.keep_awake.apps.is_empty() || !settings.no_suspend.apps.is_empty();
        if !is_needed {
            if let Some(windows) = self.windows.take() {
                windows.abort();
            }
            self.open_apps.clear();
        } else if self.windows.as_ref().is_none_or(JoinHandle::is_finished) {
            let watch = windows::watch(self.window_news.clone());
            self.windows = Some(tokio::spawn(watch));
        }
    }

    fn settings(&self) -> &Settings {
        self.config.settings(&self.mode)
    }

    fn info(&self) -> Info {
        let (now, clock) = (Instant::now(), SystemTime::now());
        let error = self.config_error.as_deref();
        Info::new(&self.manager, &self.mode, error, now, clock)
    }

    /// Shows a config mistake until you close it or a reload works. Nobody reads
    /// the log of a program that starts by itself.
    fn show_mistake(&mut self, title: &str, error: &str) {
        // The rest only lines up in a terminal.
        let mut lines = Vec::new();
        let mut has_place = false;
        for line in error.lines().map(str::trim) {
            if let Some(hint) = line.strip_prefix("= ") {
                lines.push(hint);
            } else if !has_place {
                let place = line.strip_prefix("--> ");
                has_place = place.is_some();
                lines.push(place.unwrap_or(line));
            }
        }
        let notification = Notification {
            title: title.into(),
            body: lines.join("\n"),
            icon: self.settings().notifications.icon.clone(),
            lasts: Lasts::UntilClosed,
        };
        self.notifier.show(MISTAKE.into(), notification);
    }

    fn carry_out(&mut self, actions: Vec<Action>) {
        let settings = self.config.settings(&self.mode);
        let step = |name: &StepName| settings.steps.iter().find(|step| step.name == *name);
        let mut jobs = Vec::new();
        for action in actions {
            let mut queue = |label: &str, command: &Option<String>| {
                if let Some(command) = command {
                    jobs.push(Job {
                        label: label.into(),
                        work: Work::Command(command.clone()),
                    });
                }
            };
            match action {
                Action::RunOnStart => queue("run-on start", &settings.run_on.start),
                Action::RunOnPower(Power::Ac) => queue("run-on ac", &settings.run_on.ac),
                Action::RunOnPower(Power::Battery) => {
                    queue("run-on battery", &settings.run_on.battery)
                }
                Action::Run(name) => {
                    let Some(step) = step(&name) else { continue };
                    if name == StepName::ScreenOff && step.run.is_none() {
                        self.screens.off();
                        continue;
                    }
                    let Some(work) = work(step) else { continue };
                    let job = Job {
                        label: name.to_string(),
                        work,
                    };
                    if name == StepName::Lock {
                        self.runner.lock.start(job);
                    } else {
                        jobs.push(job);
                    }
                }
                Action::Resume(name) => {
                    if name == StepName::ScreenOff {
                        self.screens.on();
                    }
                    if let Some(command) = step(&name).and_then(|step| step.resume.clone()) {
                        jobs.push(Job {
                            label: format!("{name} resume"),
                            work: Work::Command(command),
                        });
                    }
                }
                Action::Warn(name) => {
                    if let Some(warn) = step(&name).and_then(|step| step.warn.as_ref()) {
                        let icon = warn.icon.as_ref();
                        let notification = Notification {
                            title: warn.message.clone(),
                            body: String::new(),
                            icon: icon.unwrap_or(&settings.notifications.icon).clone(),
                            lasts: Lasts::For(warn.before),
                        };
                        self.notifier.show(name.to_string(), notification);
                    }
                }
                Action::EndWarning(name) => self.notifier.close(&name.to_string()),
                Action::ExplainPauseEnd => {
                    if settings.notifications.resume {
                        let notification = Notification {
                            title: "The pause is over".into(),
                            body: String::new(),
                            icon: settings.notifications.icon.clone(),
                            lasts: Lasts::For(PAUSE_END),
                        };
                        self.notifier.show("pause".into(), notification);
                    }
                }
                Action::RunOnClose | Action::RunOnOpen => {
                    let (label, command) = if action == Action::RunOnClose {
                        ("lid on-close", &settings.lid.on_close)
                    } else {
                        ("lid on-open", &settings.lid.on_open)
                    };
                    if let Some(command) = command {
                        jobs.push(Job {
                            label: label.into(),
                            work: Work::Command(command.clone()),
                        });
                    }
                }
                Action::RunBeforeSleep => {
                    if let Some(command) = settings.sleep.before.clone() {
                        self.runner.start_before_sleep(Job {
                            label: "sleep before".into(),
                            work: Work::Command(command),
                        });
                    }
                }
                Action::RunAfterSleep => queue("sleep after", &settings.sleep.after),
                Action::AllowSleep { id } => {
                    // Without logind there is nobody to tell.
                    let _ = self.allow_sleep.send(id);
                }
                Action::ExplainUnsureSleep => log!(
                    Error,
                    "sleep: nothing confirmed the lock in time, so your screen may be visible after \
                 waking"
                ),
                Action::ExplainUnconfirmedLock => log!(
                    Error,
                    "lock: the command finished within 2 seconds and nothing confirmed the lock, so \
                 the screen counts as unlocked. If you didn't unlock it yourself, use a command \
                 that runs until you do, without \"&\" or a daemon option"
                ),
            }
        }
        self.runner.start(jobs);
    }
}

/// What a request changes, if anything, and what to say.
fn answer(request: Request, manager: &Manager, now: Instant) -> (Option<Event>, Reply) {
    match request {
        Request::Log {} => (
            None,
            Reply {
                lines: Some(log::recent()),
                ..Reply::done()
            },
        ),
        Request::Pause { for_ms: None } => (Some(Event::Paused { until: None }), Reply::done()),
        Request::Pause { for_ms: Some(0) } => (None, Reply::error("for_ms must be more than 0")),
        Request::Pause { for_ms: Some(ms) } => match now.checked_add(Duration::from_millis(ms)) {
            Some(until) => (Some(Event::Paused { until: Some(until) }), Reply::done()),
            None => (None, Reply::error("for_ms is too long")),
        },
        Request::Resume {} => (Some(Event::Unpaused), Reply::done()),
        Request::Toggle {} if manager.pause().is_some() => {
            (Some(Event::Unpaused), Reply::paused(false))
        }
        Request::Toggle {} => (Some(Event::Paused { until: None }), Reply::paused(true)),
        Request::Run { step }
            if step == StepName::Lock.as_str() && manager.state() == State::Locked =>
        {
            (None, Reply::error("the screen is already locked"))
        }
        Request::Run { step } => match manager.steps().iter().find(|s| s.name.as_str() == step) {
            Some(step) => (Some(Event::StepRequested(step.name.clone())), Reply::done()),
            None => (
                None,
                Reply::error(format!("there is no step \"{step}\" in your config")),
            ),
        },
        // The socket and the main loop take care of these.
        Request::Info {}
        | Request::Subscribe {}
        | Request::Reload {}
        | Request::Profile { .. }
        | Request::Stop {} => (None, Reply::done()),
    }
}

/// What a step does: its own command, or what Stasis can do without one.
fn work(step: &StepConfig) -> Option<Work> {
    match (&step.run, &step.name) {
        (Some(command), _) => Some(Work::Command(command.clone())),
        (None, StepName::Suspend) => Some(Work::Suspend),
        (None, _) => None,
    }
}

/// Waits until the system asks Stasis to stop, as `systemctl stop` does. Not
/// Ctrl+C: noticing it would also stop a Stasis that a script started in the
/// background, where it is ignored on purpose.
async fn system_stops() {
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            terminate.recv().await;
        }
        // It still stops, only without closing its notifications.
        Err(error) => {
            log!(
                Warn,
                "stasis: can't notice when the system wants it to stop: {error}"
            );
            pending().await
        }
    }
}

async fn until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_suspend_needs_a_job_without_a_command() {
        let step = |name, run: Option<&str>| StepConfig {
            name,
            at: Duration::from_secs(1),
            run: run.map(Into::into),
            resume: None,
            enabled: true,
            warn: None,
        };
        let custom = StepName::Custom("suspend".into());
        for name in [StepName::Lock, StepName::ScreenOff, custom] {
            assert_eq!(work(&step(name, None)), None);
        }
        assert_eq!(work(&step(StepName::Suspend, None)), Some(Work::Suspend));
        assert_eq!(
            work(&step(StepName::Suspend, Some("zzz"))),
            Some(Work::Command("zzz".into()))
        );
    }

    #[test]
    fn requests_become_what_was_asked_for() {
        let rules = Rules {
            lock_first: true,
            before: false,
            inhibitors: true,
            pause_on_close: true,
        };
        let lock = Step {
            name: StepName::Lock,
            at: Duration::from_secs(300),
            enabled: true,
            warn: None,
        };
        let mut manager = Manager::new(vec![lock], rules);
        let now = Instant::now();
        let pause = |for_ms| answer(Request::Pause { for_ms }, &manager, now);

        let until = Some(now + Duration::from_secs(5));
        assert_eq!(
            pause(Some(5000)),
            (Some(Event::Paused { until }), Reply::done())
        );
        assert_eq!(
            pause(None),
            (Some(Event::Paused { until: None }), Reply::done())
        );
        let (event, reply) = pause(Some(0));
        assert_eq!((event, reply.ok), (None, false));
        assert_eq!(
            answer(Request::Resume {}, &manager, now),
            (Some(Event::Unpaused), Reply::done())
        );

        let run = |step: &str| answer(Request::Run { step: step.into() }, &manager, now);
        let requested = Event::StepRequested(StepName::Lock);
        assert_eq!(run("lock"), (Some(requested), Reply::done()));
        let (event, reply) = run("dim");
        assert_eq!((event, reply.ok), (None, false));

        let (event, reply) = answer(Request::Toggle {}, &manager, now);
        assert_eq!(reply, Reply::paused(true));
        manager.handle(event.unwrap(), now);
        assert_eq!(
            answer(Request::Toggle {}, &manager, now),
            (Some(Event::Unpaused), Reply::paused(false))
        );

        // Saying that it runs would be wrong, as a second locker never starts.
        manager.handle(Event::LockedHint { locked: true }, now);
        let (event, reply) = answer(
            Request::Run {
                step: "lock".into(),
            },
            &manager,
            now,
        );
        assert_eq!((event, reply.ok), (None, false));
    }
}
