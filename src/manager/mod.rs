//! Makes every decision. Events go in and actions come out. It never waits,
//! runs a command or reads the time, so every rule can be tested without a
//! desktop.

mod clock;
mod holds;
mod lock;
mod sleep;

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::Power;
use crate::step::{Step, StepName};

use clock::Clock;
pub use holds::{Blocks, Hold, Holder, Source};
use lock::{Change, Lock};
use sleep::{Preparing, Sleep};

/// Something that happened. Events say what is true, never what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Stasis has its first settings, before UPower has answered.
    Started,
    /// The first answer from UPower counts as a change too.
    PowerChanged(Power),
    /// There has been no input since `last_input`.
    Idle { last_input: Instant },
    /// There was input after a time without any.
    Active,
    /// Whether the lid is closed, or `None` if there is no reading.
    Lid(Option<bool>),
    /// Input the compositor cannot see, and how long a held control counts.
    Used { at: Instant, until: Option<Instant> },
    /// The lock command ended.
    LockCommandExited { succeeded: bool },
    /// What logind's `LockedHint` says about the screen.
    LockedHint { locked: bool },
    /// logind can't be heard any more, so its last `LockedHint` means nothing.
    LogindLost,
    /// The compositor saw the screen lock or unlock.
    LockSignal { locked: bool },
    /// The compositor stopped offering lock notifications.
    LockNotifierLost,
    /// Someone asked for the screen to be locked, as `loginctl lock-session`
    /// does.
    LockRequested,
    /// The computer is about to sleep. logind waits for `AllowSleep` with the
    /// same number, so an answer to an earlier sleep can't be mistaken for it.
    SleepComing { id: u32 },
    /// The command to run before sleep ended.
    BeforeSleepExited,
    /// The computer woke up, or didn't sleep after all.
    Woke,
    /// The user wants no steps to run, until a set time or until `Unpaused`.
    Paused { until: Option<Instant> },
    /// The user ended the pause.
    Unpaused,
    /// The user wants a step to run now.
    StepRequested(StepName),
    /// All programs that keep the computer awake, as far as one source knows.
    Holds {
        source: Source,
        holders: Vec<Holder>,
    },
}

/// The settings that aren't steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// Whether to lock before any sleep.
    pub lock_first: bool,
    /// Whether there is a command to run before sleep.
    pub before: bool,
    /// Whether other programs can ask for the computer to stay awake.
    pub inhibitors: bool,
    pub pause_on_close: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    RunOnStart,
    RunOnPower(Power),
    Run(StepName),
    Resume(StepName),
    /// Tell the user that a step is about to run.
    Warn(StepName),
    /// It ran, or won't run after all.
    EndWarning(StepName),
    /// Tell the user that a pause ran out.
    ExplainPauseEnd,
    /// Tell the user that nothing confirmed the lock.
    ExplainUnconfirmedLock,
    RunOnClose,
    RunOnOpen,
    RunBeforeSleep,
    RunAfterSleep,
    /// Let the computer sleep now.
    AllowSleep {
        id: u32,
    },
    /// Tell the user that the computer sleeps without a sure lock.
    ExplainUnsureSleep,
}

/// What Stasis is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// Someone is using the computer.
    Awake,
    /// The clock is running.
    Counting,
    /// Something keeps the computer awake.
    Held,
    Paused,
    /// Wins over `Paused`, as both can be true.
    Locked,
}

/// Stops the countdown, but not locking before sleep or when asked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    pub since: Instant,
    /// `None` lasts until the user ends it.
    pub until: Option<Instant>,
}

/// What other programs can see of Stasis. It changes only when something
/// happens, never just because time passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// The step that runs next and when.
    pub next: Option<(StepName, Instant)>,
    pub pause: Option<Pause>,
    pub holds: Vec<Hold>,
}

#[derive(Debug, PartialEq, Eq)]
enum Lid {
    Unknown,
    Open,
    /// A docked computer may have started like this.
    AlreadyClosed,
    Closed,
}

#[derive(Debug)]
pub struct Manager {
    clock: Clock,
    lock: Lock,
    sleep: Sleep,
    lid: Lid,
    rules: Rules,
    pause: Option<Pause>,
    /// Also those that don't count with these rules, as they may count later.
    holds: Vec<Hold>,
    /// The steps whose warnings show now.
    warned: Vec<StepName>,
}

impl Manager {
    pub fn new(steps: Vec<Step>, rules: Rules) -> Self {
        Self {
            clock: Clock::new(steps),
            lock: Lock::default(),
            sleep: Sleep::default(),
            lid: Lid::Unknown,
            rules,
            pause: None,
            holds: Vec::new(),
            warned: Vec::new(),
        }
    }

    pub fn status(&self) -> Status {
        Status {
            state: self.state(),
            next: self.next_step().map(|(name, at)| (name.clone(), at)),
            pause: self.pause,
            holds: self.holds().cloned().collect(),
        }
    }

    /// What keeps the computer awake.
    fn holds(&self) -> impl Iterator<Item = &Hold> {
        let counts = |hold: &&Hold| self.rules.inhibitors || !hold.source.asks();
        self.holds.iter().filter(counts)
    }

    fn is_held(&self, blocks: Blocks) -> bool {
        self.holds().any(|hold| hold.holder.blocks == blocks)
    }

    fn is_clock_held(&self) -> bool {
        self.holds().any(|hold| hold.stops_clock())
    }

    pub fn state(&self) -> State {
        if self.lock.is_locked() {
            State::Locked
        } else if self.pause.is_some() {
            State::Paused
        } else if self.is_held(Blocks::Everything) {
            State::Held
        } else if self.clock.is_counting() {
            State::Counting
        } else {
            State::Awake
        }
    }

    pub fn pause(&self) -> Option<Pause> {
        self.pause
    }

    /// All steps, the soonest first.
    pub fn steps(&self) -> &[Step] {
        self.clock.steps()
    }

    /// The step that runs next and when, unless something has to happen first.
    pub fn next_step(&self) -> Option<(&StepName, Instant)> {
        // No step runs on the way into sleep.
        let stopped = self.pause.is_some() || self.is_clock_held();
        if stopped || !matches!(self.sleep, Sleep::Awake) {
            return None;
        }
        self.clock.next()
    }

    /// The shortest time without input that a step or a warning waits for, so the caller
    /// knows how early it has to hear about idleness.
    pub fn shortest_wait(&self) -> Option<Duration> {
        self.clock.shortest_wait()
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> Vec<Action> {
        let mut actions = self.react(event, now);
        actions.extend(self.prepare_sleep(now));
        actions.extend(self.update_warnings(now));
        actions
    }

    fn react(&mut self, event: Event, now: Instant) -> Vec<Action> {
        match event {
            Event::Started => vec![Action::RunOnStart],
            Event::PowerChanged(power) => vec![Action::RunOnPower(power)],
            Event::Idle { last_input } => {
                self.clock.idle(last_input);
                Vec::new()
            }
            Event::Lid(closed) => self.lid_changed(closed, now),
            Event::Active => resume(self.clock.active(self.lock.is_locked())),
            Event::Used { at, until } => resume(self.clock.used(self.lock.is_locked(), at, until)),
            Event::LockCommandExited { succeeded } => {
                let change = self.lock.command_exited(succeeded, now);
                self.lock_changed(change, now)
            }
            Event::LockedHint { locked } => {
                let change = self.lock.hinted(locked);
                self.lock_changed(change, now)
            }
            Event::LockSignal { locked } => {
                let change = self.lock.reported(locked);
                self.lock_changed(change, now)
            }
            Event::LockNotifierLost => {
                let change = self.lock.notifier_lost();
                self.lock_changed(change, now)
            }
            Event::LogindLost => {
                // Nobody waits for Stasis any more, or tells it about waking.
                self.sleep = Sleep::Awake;
                let change = self.lock.hint_lost();
                self.lock_changed(change, now)
            }
            Event::LockRequested => {
                // `lock` may itself ask logind to lock, which ends up here.
                if self.lock.is_locked() {
                    return Vec::new();
                }
                let lock = self.clock.lock_now(now);
                lock.map(|step| self.run(step, now)).into_iter().collect()
            }
            Event::SleepComing { id } => {
                self.sleep = Sleep::Preparing(Preparing::new(id, self.rules, now));
                let before = self.rules.before.then_some(Action::RunBeforeSleep);
                before.into_iter().collect()
            }
            Event::BeforeSleepExited => {
                if let Sleep::Preparing(preparing) = &mut self.sleep {
                    preparing.before_runs = false;
                }
                Vec::new()
            }
            Event::Woke => {
                self.sleep = Sleep::Awake;
                let mut actions = vec![Action::RunAfterSleep];
                actions.extend(self.restart(now));
                actions
            }
            // Asking for a pause means being back, so a dimmed screen recovers.
            Event::Paused { until } => {
                self.pause = Some(Pause { since: now, until });
                self.restart(now)
            }
            Event::Unpaused => self.end_pause(now),
            Event::StepRequested(StepName::Lock) => self.react(Event::LockRequested, now),
            Event::StepRequested(name) => {
                let step = self.clock.run_now(&name);
                step.map(Action::Run).into_iter().collect()
            }
            Event::Holds { source, holders } => {
                self.replace_holds(source, holders, now);
                Vec::new()
            }
        }
    }

    fn lid_changed(&mut self, closed: Option<bool>, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        match (&self.lid, closed) {
            (_, None) => self.lid = Lid::Unknown,
            (Lid::Unknown, Some(true)) => self.lid = Lid::AlreadyClosed,
            (Lid::Unknown, Some(false)) => self.lid = Lid::Open,
            (Lid::Open, Some(true)) => {
                self.lid = Lid::Closed;
                actions.push(Action::RunOnClose);
                if !self.rules.pause_on_close {
                    self.clock.count_again(self.lock.is_locked(), now);
                }
            }
            (Lid::Closed | Lid::AlreadyClosed, Some(false)) => {
                actions.push(Action::RunOnOpen);
                if self.lid == Lid::Closed && !self.rules.pause_on_close {
                    actions.extend(self.restart(now));
                }
                self.lid = Lid::Open;
            }
            _ => return actions,
        }
        self.lid_hold(now);
        actions
    }

    fn lid_hold(&mut self, now: Instant) {
        let held = self.lid == Lid::Closed && self.rules.pause_on_close;
        let holders = held.then(Holder::default).into_iter().collect();
        self.replace_holds(Source::Lid, holders, now);
    }

    fn replace_holds(&mut self, source: Source, holders: Vec<Holder>, now: Instant) {
        let was_held = self.is_clock_held();
        holds::replace(&mut self.holds, source, holders, now);
        if was_held && !self.is_clock_held() {
            self.clock.count_again(self.lock.is_locked(), now);
        }
        self.clock.hold_suspend(self.is_held(Blocks::Suspend), now);
    }

    fn end_pause(&mut self, now: Instant) -> Vec<Action> {
        match self.pause.take() {
            Some(_) => self.restart(now),
            None => Vec::new(),
        }
    }

    /// Starts a full countdown on the plan for the current lock state.
    fn restart(&mut self, now: Instant) -> Vec<Action> {
        resume(self.clock.restart(self.lock.is_locked(), now))
    }

    /// Follows a new config from now on. The actions still belong to the old
    /// one. A pause, a lock and a coming sleep stay as they are.
    pub fn reconfigure(&mut self, steps: Vec<Step>, rules: Rules, now: Instant) -> Vec<Action> {
        self.rules = rules;
        self.lid_hold(now);
        let mut actions = resume(self.clock.replace(steps, self.lock.is_locked(), now));
        self.clock.hold_suspend(self.is_held(Blocks::Suspend), now);
        actions.extend(self.update_warnings(now));
        actions
    }

    /// Takes a coming sleep as far as it can go now.
    fn prepare_sleep(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        let Sleep::Preparing(mut preparing) = self.sleep else {
            return actions;
        };
        if preparing.lock_is_due(now) {
            preparing.lock_done = true;
            if !self.lock.is_locked()
                && let Some(lock) = self.clock.lock_now(now)
            {
                preparing.lock_ran = true;
                actions.push(self.run(lock, now));
            }
        }
        self.sleep = Sleep::Preparing(preparing);

        // Without a lock to wait for, or after a failed one, there is nothing
        // left to cover the screen.
        let sure = !self.rules.lock_first || !self.lock.is_locked() || self.lock.is_covered(now);
        if (sure && !preparing.before_runs) || preparing.out_of_time(now) {
            if !sure {
                actions.push(Action::ExplainUnsureSleep);
            }
            actions.push(Action::AllowSleep { id: preparing.id });
            self.sleep = Sleep::Allowed;
        }
        actions
    }

    fn lock_changed(&mut self, change: Option<Change>, now: Instant) -> Vec<Action> {
        match change {
            Some(Change::Locked) => {
                self.clock.locked(now);
                Vec::new()
            }
            Some(Change::Unlocked) => {
                if let Sleep::Preparing(preparing) = &mut self.sleep {
                    preparing.lock_done = !self.rules.lock_first;
                }
                resume(self.clock.restart(false, now))
            }
            Some(Change::Failed) => {
                if let Sleep::Preparing(preparing) = &mut self.sleep
                    && !preparing.lock_ran
                {
                    preparing.lock_done = !self.rules.lock_first;
                }
                resume(self.clock.lock_failed(now))
            }
            None => Vec::new(),
        }
    }

    fn run(&mut self, step: StepName, now: Instant) -> Action {
        if step == StepName::Lock {
            self.lock.command_started(now);
        }
        Action::Run(step)
    }

    /// Does what is due. Call it when `next_wake` comes.
    pub fn wake(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(change) = self.lock.give_up(now) {
            actions.push(Action::ExplainUnconfirmedLock);
            actions.extend(self.lock_changed(Some(change), now));
        }
        if self.pause_end().is_some_and(|end| end <= now) {
            actions.extend(self.end_pause(now));
            actions.push(Action::ExplainPauseEnd);
        }
        actions.extend(self.prepare_sleep(now));
        if self.next_step().is_some() {
            for step in self.clock.advance(now) {
                actions.push(self.run(step, now));
            }
        }
        actions.extend(self.update_warnings(now));
        actions
    }

    /// When to call `wake` next. `None` means there is nothing to wait for.
    pub fn next_wake(&self) -> Option<Instant> {
        let next = match &self.sleep {
            Sleep::Awake => self.next_step().map(|(_, at)| at),
            Sleep::Preparing(preparing) => Some(preparing.next_look(self.lock.covered_at())),
            Sleep::Allowed => None,
        };
        next.into_iter()
            .chain(self.lock.deadline())
            .chain(self.pause_end())
            .chain(self.next_warning())
            .min()
    }

    /// The steps to warn about before they run, and from when on. There are none
    /// while no step runs, or on the lock screen, where nobody could see them.
    fn warnings(&self) -> impl Iterator<Item = (&StepName, Instant)> {
        let shows = self.next_step().is_some() && !self.lock.is_locked();
        shows.then(|| self.clock.warnings()).into_iter().flatten()
    }

    /// Shows the warnings that apply now and ends all others, whatever the
    /// reason was.
    fn update_warnings(&mut self, now: Instant) -> Vec<Action> {
        let due = self.warnings().filter(|(_, at)| *at <= now);
        let due: Vec<_> = due.map(|(step, _)| step.clone()).collect();
        let shown = std::mem::replace(&mut self.warned, due.clone());
        let over = shown.iter().filter(|step| !due.contains(step)).cloned();
        let new = due.iter().filter(|step| !shown.contains(step)).cloned();
        over.map(Action::EndWarning)
            .chain(new.map(Action::Warn))
            .collect()
    }

    fn next_warning(&self) -> Option<Instant> {
        let new = self
            .warnings()
            .filter(|(step, _)| !self.warned.contains(step));
        new.map(|(_, at)| at).min()
    }

    fn pause_end(&self) -> Option<Instant> {
        self.pause?.until
    }
}

fn resume(steps: Vec<StepName>) -> Vec<Action> {
    steps.into_iter().map(Action::Resume).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::{
        EndWarning, ExplainPauseEnd, ExplainUnconfirmedLock, ExplainUnsureSleep, Resume, Run,
        RunAfterSleep, RunBeforeSleep, Warn,
    };
    use StepName::{Lock, ScreenOff, Suspend};

    const SLEEP: Event = Event::SleepComing { id: 7 };
    const ALLOW: Action = Action::AllowSleep { id: 7 };

    fn dim() -> StepName {
        StepName::Custom("dim".into())
    }

    /// Plays events at set times and collects what the manager does and when,
    /// waking it as the real loop does.
    struct Desk {
        manager: Manager,
        start: Instant,
        now: u64,
        done: Vec<(u64, Action)>,
    }

    impl Desk {
        /// Nobody has touched the computer since second 0.
        fn new(steps: &[(StepName, u64)]) -> Self {
            Self::with_sleep(steps, true, false)
        }

        fn with_sleep(steps: &[(StepName, u64)], lock_first: bool, before: bool) -> Self {
            let steps = steps.iter().map(|(name, at)| Step {
                name: name.clone(),
                at: Duration::from_secs(*at),
                enabled: true,
                warn: None,
            });
            let start = Instant::now();
            let mut desk = Self {
                manager: Manager::new(
                    steps.collect(),
                    Rules {
                        lock_first,
                        before,
                        inhibitors: true,
                        pause_on_close: true,
                    },
                ),
                start,
                now: 0,
                done: Vec::new(),
            };
            desk.send(Event::Idle { last_input: start });
            desk
        }

        fn at(&self, second: u64) -> Instant {
            self.start + Duration::from_secs(second)
        }

        fn send(&mut self, event: Event) {
            let actions = self.manager.handle(event, self.at(self.now));
            self.done
                .extend(actions.into_iter().map(|action| (self.now, action)));
        }

        fn wait_until(&mut self, second: u64) -> &mut Self {
            while let Some(wake) = self.manager.next_wake()
                && wake <= self.at(second)
            {
                self.now = self.now.max((wake - self.start).as_secs());
                let actions = self.manager.wake(self.at(self.now));
                self.done
                    .extend(actions.into_iter().map(|action| (self.now, action)));
            }
            self.now = second;
            self
        }

        /// One key press, after which the computer is left alone again.
        fn input(&mut self) -> &mut Self {
            self.send(Event::Active);
            let last_input = self.at(self.now);
            self.send(Event::Idle { last_input });
            self
        }

        fn lock_exits(&mut self, succeeded: bool) -> &mut Self {
            self.send(Event::LockCommandExited { succeeded });
            self
        }

        fn hint(&mut self, locked: bool) -> &mut Self {
            self.send(Event::LockedHint { locked });
            self
        }

        /// What happened since the last call.
        fn done(&mut self) -> Vec<(u64, Action)> {
            std::mem::take(&mut self.done)
        }
    }

    #[test]
    fn startup_and_power_commands_leave_the_countdown_alone() {
        let mut desk = Desk::new(&[(dim(), 10)]);
        desk.send(Event::Started);
        desk.wait_until(5).send(Event::PowerChanged(Power::Ac));
        desk.wait_until(7).send(Event::PowerChanged(Power::Battery));
        assert_eq!(
            desk.wait_until(10).done(),
            [
                (0, Action::RunOnStart),
                (5, Action::RunOnPower(Power::Ac)),
                (7, Action::RunOnPower(Power::Battery)),
                (10, Run(dim())),
            ]
        );
    }

    #[test]
    fn removing_a_screen_step_resumes_it_even_if_it_ran_by_hand() {
        let mut desk = Desk::new(&[(ScreenOff, 60)]);
        desk.send(Event::StepRequested(ScreenOff));
        desk.reload(&[]);
        assert_eq!(desk.done(), [(0, Run(ScreenOff)), (0, Resume(ScreenOff))]);
        assert!(desk.input().done().is_empty());
    }

    #[test]
    fn gamepad_input_restarts_the_clock_while_wayland_stays_idle() {
        let mut desk = desk_with_warnings(&[(Lock, 10)]);
        desk.wait_until(295).done();
        desk.send(Event::Used {
            at: desk.at(295),
            until: None,
        });
        assert_eq!(desk.done(), [(295, Resume(dim())), (295, EndWarning(Lock))]);
        desk.idle_from(0);
        assert_eq!(desk.wait_until(535).done(), [(535, Run(dim()))]);
        desk.send(Event::Active);
        assert_eq!(desk.wait_until(900).done(), [(535, Resume(dim()))]);
        desk.idle_from(900);
        assert_eq!(desk.wait_until(1140).done(), [(1140, Run(dim()))]);
    }

    #[test]
    fn a_gamepad_also_counts_on_the_lock_screen() {
        let mut desk = spec_desk();
        desk.wait_until(400).done();
        desk.send(Event::Used {
            at: desk.at(400),
            until: Some(desk.at(520)),
        });
        assert_eq!(
            desk.done(),
            [(400, Resume(ScreenOff)), (400, Resume(dim()))]
        );
        desk.wait_until(405).input();
        assert_eq!(desk.wait_until(580).done(), [(580, Run(ScreenOff))]);
        assert_eq!(desk.manager.state(), State::Locked);
    }

    #[test]
    fn a_queued_release_counts_from_the_release_not_the_read() {
        let mut desk = Desk::new(&[(dim(), 10)]);
        desk.wait_until(3);
        desk.send(Event::Used {
            at: desk.at(3),
            until: Some(desk.at(123)),
        });
        desk.wait_until(5);
        desk.send(Event::Used {
            at: desk.at(4),
            until: None,
        });
        assert_eq!(desk.wait_until(14).done(), [(14, Run(dim()))]);

        desk.send(Event::Active);
        desk.wait_until(16);
        desk.send(Event::Used {
            at: desk.at(16),
            until: None,
        });
        assert_eq!(desk.manager.next_wake(), None);
        desk.wait_until(19).idle_from(15);
        assert_eq!(
            desk.wait_until(26).done(),
            [(14, Resume(dim())), (26, Run(dim()))]
        );
    }

    /// The example config from the spec.
    fn spec_desk() -> Desk {
        Desk::new(&[(dim(), 240), (Lock, 300), (ScreenOff, 360), (Suspend, 1800)])
    }

    #[test]
    fn locking_does_not_move_later_steps() {
        let mut desk = spec_desk();
        assert_eq!(
            desk.wait_until(1800).done(),
            [
                (240, Run(dim())),
                (300, Run(Lock)),
                (360, Run(ScreenOff)),
                (1800, Run(Suspend)),
            ]
        );
    }

    #[test]
    fn input_on_the_lock_screen_restarts_the_steps_after_lock() {
        let mut desk = spec_desk();
        desk.wait_until(400).done();

        // Only the lock's own resume waits for the unlock.
        assert_eq!(
            desk.input().done(),
            [(400, Resume(ScreenOff)), (400, Resume(dim()))]
        );
        assert_eq!(desk.wait_until(600).done(), [(460, Run(ScreenOff))]);
        assert_eq!(desk.input().done(), [(600, Resume(ScreenOff))]);
        assert_eq!(
            desk.wait_until(2100).done(),
            [(660, Run(ScreenOff)), (2100, Run(Suspend))]
        );
    }

    // 1.7 issues #16 and #74: some people turn the screen off before locking.
    #[test]
    fn a_screen_turned_off_before_the_lock_comes_back_on_the_lock_screen() {
        let mut desk = Desk::new(&[(ScreenOff, 180), (Lock, 300)]);
        assert_eq!(
            desk.wait_until(400).done(),
            [(180, Run(ScreenOff)), (300, Run(Lock))]
        );
        assert_eq!(desk.input().done(), [(400, Resume(ScreenOff))]);
        assert_eq!(desk.wait_until(1000).done(), [(580, Run(ScreenOff))]);
    }

    #[test]
    fn unlocking_resumes_the_lock_and_starts_a_full_countdown() {
        let mut desk = spec_desk();
        desk.wait_until(330).input().wait_until(340).done();

        assert_eq!(desk.lock_exits(true).done(), [(340, Resume(Lock))]);
        assert_eq!(desk.wait_until(600).done(), [(580, Run(dim()))]);
    }

    #[test]
    fn unlocking_without_input_counts_as_being_back() {
        // A fingerprint reader isn't input to the compositor.
        let mut desk = spec_desk();
        desk.wait_until(330).done();

        assert_eq!(
            desk.lock_exits(true).done(),
            [(330, Resume(Lock)), (330, Resume(dim()))]
        );
        assert_eq!(desk.wait_until(600).done(), [(570, Run(dim()))]);
    }

    #[test]
    fn a_locker_that_crashed_leaves_the_screen_unlocked() {
        let mut desk = spec_desk();
        desk.wait_until(330).done();

        desk.lock_exits(false);
        desk.wait_until(630);
        assert_eq!(desk.done().last(), Some(&(630, Run(Lock))));
    }

    #[test]
    fn a_failed_lock_does_not_stop_later_steps() {
        let mut desk = spec_desk();
        desk.wait_until(301).done();

        assert_eq!(desk.lock_exits(false).done(), []);
        assert_eq!(desk.wait_until(400).done(), [(360, Run(ScreenOff))]);
        assert_eq!(
            desk.input().done(),
            [
                (400, Resume(ScreenOff)),
                (400, Resume(Lock)),
                (400, Resume(dim()))
            ]
        );
    }

    // 1.7 issues #74, #94 and #113: a command that only asks a shell to lock
    // exits at once, which isn't an unlock.
    #[test]
    fn a_lock_command_that_exits_at_once_does_not_wake_the_screen() {
        let mut desk = Desk::new(&[(ScreenOff, 10), (Lock, 20), (Suspend, 60)]);
        desk.wait_until(20).lock_exits(true);
        assert_eq!(
            desk.wait_until(60).done(),
            [
                (10, Run(ScreenOff)),
                (20, Run(Lock)),
                (25, ExplainUnconfirmedLock),
                (60, Run(Suspend)),
            ]
        );
    }

    #[test]
    fn input_while_the_lock_is_unconfirmed_means_you_are_back_once_it_fails() {
        let mut desk = spec_desk();
        desk.wait_until(300).lock_exits(true);
        desk.wait_until(302).done();

        assert_eq!(desk.input().done(), [(302, Resume(dim()))]);
        assert_eq!(
            desk.wait_until(600).done(),
            [
                (305, ExplainUnconfirmedLock),
                (305, Resume(Lock)),
                (545, Run(dim())),
            ]
        );
    }

    #[test]
    fn a_command_that_ran_for_more_than_two_seconds_was_the_locker() {
        let mut desk = spec_desk();
        desk.wait_until(302).done();
        assert_eq!(desk.lock_exits(true).done(), []);

        let mut desk = spec_desk();
        desk.wait_until(303).done();
        assert_eq!(
            desk.lock_exits(true).done(),
            [(303, Resume(Lock)), (303, Resume(dim()))]
        );
    }

    #[test]
    fn input_before_the_lock_command_failed_means_you_are_back() {
        let mut desk = spec_desk();
        desk.wait_until(301).input().wait_until(302).done();

        assert_eq!(desk.lock_exits(false).done(), [(302, Resume(Lock))]);
        assert_eq!(
            desk.wait_until(602).done(),
            [(542, Run(dim())), (602, Run(Lock))]
        );
    }

    #[test]
    fn lock_screen_steps_run_soonest_first() {
        let mut desk = Desk::new(&[(ScreenOff, 180), (Lock, 300), (Suspend, 330)]);
        desk.wait_until(320).input().done();
        assert_eq!(
            desk.wait_until(600).done(),
            [(350, Run(Suspend)), (500, Run(ScreenOff))]
        );
    }

    const LOCKED: Event = Event::LockSignal { locked: true };
    const UNLOCKED: Event = Event::LockSignal { locked: false };

    #[test]
    fn the_compositor_can_confirm_a_quick_command_before_sleep() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(SLEEP);
        desk.lock_exits(true).send(LOCKED);
        assert_eq!(
            desk.wait_until(110).done(),
            [(100, Run(Lock)), (100, ALLOW)]
        );
        assert_eq!(desk.manager.state(), State::Locked);
    }

    #[test]
    fn the_compositor_outweighs_the_locker_but_not_logind() {
        let mut desk = spec_desk();
        desk.wait_until(301).send(LOCKED);
        desk.hint(false).lock_exits(false).done();
        assert_eq!(desk.manager.state(), State::Locked);
        desk.hint(true).send(UNLOCKED);
        assert_eq!(desk.done(), []);
        assert_eq!(desk.manager.state(), State::Locked);
        desk.send(Event::LogindLost);
        assert_eq!(desk.done(), [(301, Resume(Lock)), (301, Resume(dim()))]);
    }

    #[test]
    fn losing_logind_leaves_the_compositor_in_charge_but_unlocking_does_not() {
        let mut desk = spec_desk();
        desk.hint(true).send(LOCKED);
        desk.send(Event::LogindLost);
        assert_eq!(desk.manager.state(), State::Locked);
        desk.hint(true).hint(false);
        assert_ne!(desk.manager.state(), State::Locked);
        desk.send(Event::LockRequested);
        desk.send(UNLOCKED);
        assert_eq!(desk.manager.state(), State::Locked);
    }

    #[test]
    fn losing_the_notifier_leaves_a_running_locker_in_charge() {
        let mut desk = spec_desk();
        desk.wait_until(310).send(LOCKED);
        desk.send(Event::LockNotifierLost);
        assert_eq!(desk.manager.state(), State::Locked);
        desk.done();
        assert_eq!(
            desk.lock_exits(true).done(),
            [(310, Resume(Lock)), (310, Resume(dim()))]
        );
    }

    // 1.7 issues #94 and #113: the command only asks a shell to lock, and the
    // hint arrives after it has exited.
    #[test]
    fn a_late_hint_confirms_the_lock_until_logind_says_otherwise() {
        let mut desk = spec_desk();
        desk.wait_until(300).lock_exits(true);
        desk.wait_until(301).hint(true).done();
        assert_eq!(desk.wait_until(400).done(), [(360, Run(ScreenOff))]);

        assert_eq!(
            desk.hint(false).done(),
            [
                (400, Resume(ScreenOff)),
                (400, Resume(Lock)),
                (400, Resume(dim()))
            ]
        );
        assert_eq!(desk.wait_until(700).done().last(), Some(&(700, Run(Lock))));
    }

    #[test]
    fn a_locker_that_exits_is_not_an_unlock_while_logind_says_locked() {
        let mut desk = spec_desk();
        desk.wait_until(301).hint(true).wait_until(310).done();

        assert_eq!(desk.lock_exits(true).done(), []);
        assert_eq!(desk.wait_until(400).done(), [(360, Run(ScreenOff))]);
    }

    #[test]
    fn a_locker_that_exits_after_the_hint_unlocks_only_once() {
        let mut desk = spec_desk();
        desk.wait_until(301).hint(true).wait_until(310).done();

        desk.hint(false).wait_until(311).done();
        assert_eq!(desk.lock_exits(true).done(), []);
        assert_eq!(desk.wait_until(600).done(), [(550, Run(dim()))]);
    }

    #[test]
    fn a_hint_that_never_said_locked_means_nothing() {
        let mut desk = spec_desk();
        desk.wait_until(310).done();
        assert_eq!(desk.hint(false).done(), []);
        assert_eq!(desk.wait_until(360).done(), [(360, Run(ScreenOff))]);
    }

    #[test]
    fn locking_by_hand_runs_the_steps_after_lock() {
        let mut desk = spec_desk();
        desk.wait_until(100).input().hint(true);
        assert_eq!(
            desk.wait_until(1600).done(),
            [(160, Run(ScreenOff)), (1600, Run(Suspend))]
        );
        // The lock step never ran, so there is nothing of it to resume.
        assert_eq!(
            desk.hint(false).done(),
            [(1600, Resume(Suspend)), (1600, Resume(ScreenOff))]
        );
    }

    #[test]
    fn locking_by_hand_while_idle_counts_from_the_lock() {
        let mut desk = spec_desk();
        desk.wait_until(100).hint(true);
        assert_eq!(
            desk.wait_until(1600).done(),
            [(160, Run(ScreenOff)), (1600, Run(Suspend))]
        );
    }

    #[test]
    fn locking_by_hand_after_a_step_ran_skips_none_after_lock() {
        let mut desk = spec_desk();
        desk.wait_until(250).hint(true).done();
        assert_eq!(desk.wait_until(310).done(), [(310, Run(ScreenOff))]);
    }

    #[test]
    fn losing_a_logind_that_never_said_locked_changes_nothing() {
        let mut desk = spec_desk();
        desk.wait_until(250).done();
        desk.send(Event::LogindLost);
        assert_eq!(desk.wait_until(300).done(), [(300, Run(Lock))]);
    }

    #[test]
    fn without_a_lock_step_a_lock_by_hand_changes_no_times() {
        let mut desk = Desk::new(&[(dim(), 60), (ScreenOff, 120), (Suspend, 300)]);
        desk.wait_until(90).hint(true);
        assert_eq!(
            desk.wait_until(300).done(),
            [(60, Run(dim())), (120, Run(ScreenOff)), (300, Run(Suspend))]
        );
    }

    #[test]
    fn losing_logind_while_locked_does_not_stop_the_next_lock() {
        let mut desk = spec_desk();
        desk.wait_until(100).hint(true).wait_until(200).done();

        desk.send(Event::LogindLost);
        assert_eq!(desk.done(), [(200, Resume(ScreenOff))]);
        assert_eq!(desk.wait_until(500).done().last(), Some(&(500, Run(Lock))));
    }

    #[test]
    fn losing_logind_leaves_a_running_locker_in_charge() {
        let mut desk = spec_desk();
        desk.wait_until(301).hint(true).wait_until(310).done();

        desk.send(Event::LogindLost);
        assert_eq!(desk.done(), []);
        assert_eq!(
            desk.lock_exits(true).done(),
            [(310, Resume(Lock)), (310, Resume(dim()))]
        );
    }

    #[test]
    fn a_lock_by_hand_resumes_each_step_once() {
        let mut desk = Desk::new(&[(ScreenOff, 60), (Lock, 300)]);
        desk.wait_until(100).hint(true).wait_until(200).done();
        assert_eq!(desk.input().done(), [(200, Resume(ScreenOff))]);
    }

    #[test]
    fn a_request_to_lock_starts_the_locker() {
        let mut desk = spec_desk();
        desk.wait_until(100).input().send(Event::LockRequested);
        assert_eq!(
            desk.wait_until(200).done(),
            [(100, Run(Lock)), (160, Run(ScreenOff))]
        );
        assert_eq!(
            desk.lock_exits(true).done(),
            [(200, Resume(ScreenOff)), (200, Resume(Lock))]
        );
    }

    // 1.7 issue #69: `run "loginctl lock-session"` would go round in circles.
    #[test]
    fn a_request_to_lock_changes_nothing_while_locked() {
        let mut desk = spec_desk();
        desk.wait_until(300).done();
        desk.send(Event::LockRequested);
        desk.hint(true).lock_exits(true);
        desk.send(Event::LockRequested);
        assert_eq!(desk.done(), []);
    }

    #[test]
    fn a_request_to_lock_without_a_lock_step_does_nothing() {
        let mut desk = Desk::new(&[(ScreenOff, 60)]);
        desk.wait_until(10).send(Event::LockRequested);
        assert_eq!(desk.wait_until(60).done(), [(60, Run(ScreenOff))]);
    }

    #[test]
    fn a_step_at_the_same_time_as_lock_waits_its_full_time_again() {
        for steps in [[(Lock, 300), (Suspend, 300)], [(Suspend, 300), (Lock, 300)]] {
            let mut desk = Desk::new(&steps);
            desk.wait_until(400).input().done();
            assert_eq!(desk.wait_until(1000).done(), [(700, Run(Suspend))]);
        }
    }

    #[test]
    fn the_shortest_wait_includes_the_lock_screen() {
        let wait = |steps: &[(StepName, u64)]| {
            let wait = Desk::new(steps).manager.shortest_wait();
            wait.map(|wait| wait.as_secs())
        };
        assert_eq!(wait(&[]), None);
        assert_eq!(wait(&[(dim(), 240)]), Some(240));
        assert_eq!(wait(&[(Lock, 300), (ScreenOff, 302)]), Some(2));
        assert_eq!(wait(&[(Lock, 300), (ScreenOff, 300)]), Some(300));
        assert_eq!(wait(&[(Lock, 3), (ScreenOff, 300)]), Some(3));
    }

    #[test]
    fn a_lock_that_never_came_gets_another_try_before_sleep() {
        let mut desk = spec_desk();
        // The command only asked for a lock, 4 seconds before the sleep.
        desk.wait_until(301).lock_exits(true);
        desk.wait_until(305).send(SLEEP);
        desk.done();
        assert_eq!(
            desk.wait_until(320).done(),
            [
                (306, ExplainUnconfirmedLock),
                (306, Run(Lock)),
                (307, ALLOW)
            ]
        );
    }

    #[test]
    fn sleep_waits_until_a_running_locker_has_covered_the_screen() {
        let mut desk = spec_desk();
        desk.wait_until(100).input().send(SLEEP);
        assert_eq!(
            desk.wait_until(110).done(),
            [(100, Run(Lock)), (101, ALLOW)]
        );
    }

    #[test]
    fn sleep_follows_at_once_when_logind_says_locked() {
        let mut desk = spec_desk();
        desk.wait_until(100).input().send(SLEEP);
        desk.lock_exits(true).hint(true);
        assert_eq!(desk.done(), [(100, Run(Lock)), (100, ALLOW)]);
    }

    #[test]
    fn a_locked_screen_is_not_locked_again_before_sleep() {
        let mut desk = spec_desk();
        desk.wait_until(320).done();
        desk.send(SLEEP);
        assert_eq!(desk.done(), [(320, ALLOW)]);
    }

    #[test]
    fn sleep_does_not_wait_forever_for_an_unsure_lock() {
        let mut desk = spec_desk();
        desk.wait_until(100).input().send(SLEEP);
        desk.lock_exits(true);
        assert_eq!(
            desk.wait_until(104).done(),
            [(100, Run(Lock)), (104, ExplainUnsureSleep), (104, ALLOW)]
        );
    }

    #[test]
    fn a_failed_lock_does_not_hold_up_sleep() {
        let mut desk = spec_desk();
        desk.wait_until(100).input().send(SLEEP);
        desk.done();
        assert!(desk.lock_exits(false).done().contains(&(100, ALLOW)));
    }

    #[test]
    fn the_command_before_sleep_goes_first() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], true, true);
        desk.wait_until(100).input().send(SLEEP);
        assert_eq!(desk.wait_until(101).done(), [(100, RunBeforeSleep)]);
        desk.send(Event::BeforeSleepExited);
        assert_eq!(
            desk.wait_until(110).done(),
            [(101, Run(Lock)), (102, ALLOW)]
        );
    }

    #[test]
    fn a_slow_command_before_sleep_does_not_stop_the_lock() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], true, true);
        desk.wait_until(100).input().send(SLEEP);
        assert_eq!(
            desk.wait_until(110).done(),
            [(100, RunBeforeSleep), (102, Run(Lock)), (104, ALLOW)]
        );
    }

    #[test]
    fn without_locking_sleep_waits_only_for_the_command() {
        for (steps, lock_first) in [(&[(Lock, 300)], false), (&[(ScreenOff, 300)], true)] {
            let mut desk = Desk::with_sleep(steps, lock_first, true);
            desk.wait_until(100).send(SLEEP);
            assert_eq!(desk.wait_until(103).done(), [(100, RunBeforeSleep)]);
            desk.send(Event::BeforeSleepExited);
            assert_eq!(desk.done(), [(103, ALLOW)]);

            let mut desk = Desk::with_sleep(steps, lock_first, false);
            desk.send(SLEEP);
            assert_eq!(desk.done(), [(0, ALLOW)]);
        }
    }

    #[test]
    fn no_step_runs_on_the_way_into_sleep() {
        let mut desk = Desk::with_sleep(&[(dim(), 10)], true, false);
        desk.wait_until(9).send(SLEEP);
        assert_eq!(desk.wait_until(50).done(), [(9, ALLOW)]);
    }

    // 1.7 issue #9: nothing ran any more after a sleep.
    #[test]
    fn waking_up_locked_starts_the_lock_screen_countdown() {
        let mut desk = spec_desk();
        desk.wait_until(1800).done();
        desk.send(SLEEP);
        desk.wait_until(5000).send(Event::Woke);
        assert_eq!(
            desk.done(),
            [
                (1800, ALLOW),
                (5000, RunAfterSleep),
                (5000, Resume(Suspend)),
                (5000, Resume(ScreenOff)),
                (5000, Resume(dim())),
            ]
        );
        assert_eq!(
            desk.wait_until(6500).done(),
            [(5060, Run(ScreenOff)), (6500, Run(Suspend))]
        );
    }

    #[test]
    fn a_sleep_that_was_called_off_leaves_nothing_behind() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], false, true);
        desk.wait_until(100).send(SLEEP);
        desk.wait_until(101).send(Event::Woke);
        desk.send(Event::BeforeSleepExited);
        assert_eq!(
            desk.wait_until(401).done(),
            [
                (100, RunBeforeSleep),
                (101, RunAfterSleep),
                (401, Run(Lock))
            ]
        );
    }

    #[test]
    fn losing_logind_on_the_way_into_sleep_brings_the_steps_back() {
        let mut desk = Desk::new(&[(Lock, 300)]);
        desk.wait_until(100).send(SLEEP);
        desk.wait_until(110)
            .lock_exits(true)
            .send(Event::LogindLost);
        desk.done();
        assert_eq!(desk.wait_until(410).done(), [(410, Run(Lock))]);
    }

    #[test]
    fn unlocking_on_the_way_into_sleep_locks_again() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], true, true);
        desk.wait_until(100).hint(true).wait_until(110).done();
        desk.send(SLEEP);
        desk.wait_until(113).hint(false);
        desk.send(Event::BeforeSleepExited);
        assert_eq!(
            desk.wait_until(120).done(),
            [(110, RunBeforeSleep), (113, Run(Lock)), (114, ALLOW)]
        );
    }

    #[test]
    fn a_step_that_falls_due_while_sleep_waits_does_not_run() {
        let mut desk = Desk::new(&[(ScreenOff, 102), (Lock, 300), (Suspend, 301)]);
        desk.wait_until(100).send(SLEEP);
        desk.lock_exits(true);
        assert_eq!(
            desk.wait_until(104).done(),
            [(100, Run(Lock)), (104, ExplainUnsureSleep), (104, ALLOW)]
        );
    }

    #[test]
    fn without_lock_first_a_lock_that_just_started_holds_up_nothing() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], false, false);
        desk.wait_until(300).send(SLEEP);
        assert_eq!(desk.done(), [(300, Run(Lock)), (300, ALLOW)]);
    }

    #[test]
    fn without_lock_first_an_unlock_before_sleep_is_left_alone() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], false, true);
        desk.wait_until(100).hint(true).send(SLEEP);
        desk.wait_until(101)
            .hint(false)
            .send(Event::BeforeSleepExited);
        assert_eq!(desk.done(), [(100, RunBeforeSleep), (101, ALLOW)]);
    }

    #[test]
    fn a_pause_stops_every_step_until_it_is_ended() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(Event::Paused { until: None });
        assert_eq!(desk.manager.state(), State::Paused);
        assert_eq!(desk.manager.next_step(), None);
        assert_eq!(desk.wait_until(9000).input().done(), []);

        desk.send(Event::Unpaused);
        assert_eq!(desk.manager.state(), State::Counting);
        assert_eq!(desk.wait_until(9240).done(), [(9240, Run(dim()))]);
    }

    #[test]
    fn a_timed_pause_ends_by_itself_with_a_full_countdown() {
        let mut desk = spec_desk();
        let until = Some(desk.at(1000));
        desk.wait_until(100).send(Event::Paused { until });
        assert_eq!(
            desk.wait_until(1299).done(),
            [(1000, ExplainPauseEnd), (1240, Run(dim()))]
        );
        assert_eq!(desk.manager.pause(), None);
    }

    #[test]
    fn pausing_brings_a_dimmed_screen_back_once() {
        let mut desk = spec_desk();
        desk.wait_until(250).done();
        desk.send(Event::Paused { until: None });
        assert_eq!(desk.done(), [(250, Resume(dim()))]);
        desk.send(Event::Unpaused);
        assert_eq!(desk.done(), []);
    }

    #[test]
    fn a_new_pause_replaces_the_old_one() {
        let mut desk = Desk::new(&[(Lock, 300)]);
        let until = Some(desk.at(50));
        desk.send(Event::Paused { until });
        desk.wait_until(10).send(Event::Paused { until: None });
        assert_eq!(desk.wait_until(9000).done(), []);
    }

    #[test]
    fn ending_a_pause_that_is_not_there_changes_nothing() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(Event::Unpaused);
        assert_eq!(desk.wait_until(240).done(), [(240, Run(dim()))]);
    }

    #[test]
    fn a_paused_computer_still_locks_before_sleep_and_when_asked() {
        for event in [SLEEP, Event::LockRequested] {
            let mut desk = spec_desk();
            desk.send(Event::Paused { until: None });
            desk.send(event);
            assert_eq!(desk.done(), [(0, Run(Lock))]);
            assert_eq!(desk.manager.state(), State::Locked);
        }
    }

    #[test]
    fn a_pause_on_the_lock_screen_keeps_the_screen_on_until_it_ends() {
        let mut desk = spec_desk();
        desk.wait_until(310).input().done();
        desk.send(Event::Paused { until: None });
        assert_eq!(desk.manager.state(), State::Locked);
        assert_eq!(desk.wait_until(9000).done(), []);
        desk.send(Event::Unpaused);
        assert_eq!(desk.wait_until(9060).done(), [(9060, Run(ScreenOff))]);
    }

    #[test]
    fn a_pause_that_runs_out_during_sleep_ends_once() {
        let mut desk = spec_desk();
        let until = Some(desk.at(20));
        desk.send(Event::Paused { until });
        desk.hint(true).send(SLEEP);
        desk.wait_until(50).send(Event::Woke);
        assert_eq!(
            desk.done(),
            [(0, ALLOW), (20, ExplainPauseEnd), (50, RunAfterSleep)]
        );
        assert_eq!(desk.wait_until(110).done(), [(110, Run(ScreenOff))]);
    }

    #[test]
    fn the_state_names_the_next_step() {
        let mut desk = spec_desk();
        assert_eq!(desk.manager.next_step(), Some((&dim(), desk.at(240))));
        desk.wait_until(300);
        assert_eq!(desk.manager.state(), State::Locked);
        assert_eq!(desk.manager.next_step(), Some((&ScreenOff, desk.at(360))));
        desk.lock_exits(false).send(Event::Active);
        assert_eq!(desk.manager.state(), State::Awake);
        assert_eq!(desk.manager.next_step(), None);
    }

    #[test]
    fn a_step_can_run_by_hand_and_resumes_on_input() {
        let mut desk = spec_desk();
        desk.send(Event::Active);
        desk.send(Event::StepRequested(ScreenOff));
        assert_eq!(desk.done(), [(0, Run(ScreenOff))]);
        assert_eq!(desk.input().done(), [(0, Resume(ScreenOff))]);
    }

    #[test]
    fn a_step_run_by_hand_does_not_run_again_until_you_are_back() {
        let mut desk = spec_desk();
        desk.send(Event::StepRequested(dim()));
        assert_eq!(desk.manager.next_step(), Some((&Lock, desk.at(300))));
        desk.wait_until(300);
        assert_eq!(desk.done(), [(0, Run(dim())), (300, Run(Lock))]);
        desk.wait_until(310).input().lock_exits(true).done();
        assert_eq!(desk.wait_until(550).done(), [(550, Run(dim()))]);
    }

    #[test]
    fn locking_by_hand_is_a_real_lock() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(Event::StepRequested(Lock));
        assert_eq!(desk.manager.state(), State::Locked);
        // A second one would only start another locker.
        desk.send(Event::StepRequested(Lock));
        assert_eq!(
            desk.wait_until(160).done(),
            [(100, Run(Lock)), (160, Run(ScreenOff))]
        );
    }

    #[test]
    fn a_step_can_run_by_hand_during_a_pause() {
        let mut desk = spec_desk();
        desk.send(Event::Paused { until: None });
        desk.send(Event::StepRequested(ScreenOff));
        assert_eq!(desk.wait_until(900).done(), [(0, Run(ScreenOff))]);
    }

    #[test]
    fn a_step_that_does_not_exist_does_nothing() {
        let mut desk = Desk::new(&[(Suspend, 300)]);
        desk.send(Event::StepRequested(dim()));
        desk.send(Event::StepRequested(Lock));
        assert_eq!(desk.done(), []);
        assert_eq!(desk.manager.state(), State::Counting);
    }

    // A new idle signal counts from when Stasis asked for it, not from input.
    #[test]
    fn a_second_idle_signal_does_not_put_off_the_lock() {
        let mut desk = spec_desk();
        desk.wait_until(200).send(Event::StepRequested(dim()));
        let last_input = desk.at(200);
        desk.wait_until(201).send(Event::Idle { last_input });
        assert_eq!(
            desk.wait_until(300).done(),
            [(200, Run(dim())), (300, Run(Lock))]
        );
    }

    #[test]
    fn the_earliest_idle_time_counts_whichever_signal_comes_first() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(Event::Active);
        for second in [102, 100] {
            let last_input = desk.at(second);
            desk.wait_until(105).send(Event::Idle { last_input });
        }
        assert_eq!(desk.wait_until(340).done(), [(340, Run(dim()))]);
    }

    // The compositor may have turned it back on without Stasis noticing.
    #[test]
    fn a_screen_turned_off_by_hand_is_turned_off_again_at_its_time() {
        let mut desk = Desk::new(&[(ScreenOff, 60)]);
        desk.send(Event::StepRequested(ScreenOff));
        assert_eq!(
            desk.wait_until(90).done(),
            [(0, Run(ScreenOff)), (60, Run(ScreenOff))]
        );
        assert_eq!(desk.input().done(), [(90, Resume(ScreenOff))]);
    }

    impl Desk {
        fn reload(&mut self, steps: &[(StepName, u64)]) {
            self.reload_with(steps, true, false);
        }

        fn reload_with(&mut self, steps: &[(StepName, u64)], lock_first: bool, before: bool) {
            let steps = steps.iter().map(|(name, at)| Step {
                name: name.clone(),
                at: Duration::from_secs(*at),
                enabled: true,
                warn: None,
            });
            let rules = Rules {
                lock_first,
                before,
                inhibitors: true,
                pause_on_close: true,
            };
            let actions = self
                .manager
                .reconfigure(steps.collect(), rules, self.at(self.now));
            self.done
                .extend(actions.into_iter().map(|action| (self.now, action)));
        }

        /// The new idle signal, which counts from the reload.
        fn idle_from(&mut self, second: u64) {
            let last_input = self.at(second);
            self.send(Event::Idle { last_input });
        }
    }

    #[test]
    fn new_steps_start_a_full_countdown_after_the_old_ones_resume() {
        let mut desk = spec_desk();
        desk.wait_until(250).done();
        desk.reload(&[(ScreenOff, 60)]);
        assert_eq!(desk.done(), [(250, Resume(dim()))]);
        assert_eq!(desk.manager.state(), State::Awake);

        // A signal from before the reload that was still on its way.
        desk.idle_from(0);
        desk.wait_until(255).idle_from(250);
        assert_eq!(desk.wait_until(400).done(), [(310, Run(ScreenOff))]);
    }

    #[test]
    fn new_steps_on_the_lock_screen_keep_the_lock() {
        let mut desk = spec_desk();
        desk.wait_until(400).done();
        desk.reload(&[(Lock, 100), (ScreenOff, 130)]);
        assert_eq!(
            desk.done(),
            [(400, Resume(ScreenOff)), (400, Resume(dim()))]
        );
        assert_eq!(desk.manager.state(), State::Locked);
        desk.wait_until(405).idle_from(400);
        assert_eq!(desk.wait_until(440).done(), [(430, Run(ScreenOff))]);
        // The lock from before the reload still gets its resume.
        assert_eq!(
            desk.lock_exits(true).done(),
            [(440, Resume(ScreenOff)), (440, Resume(Lock))]
        );
    }

    #[test]
    fn a_reload_during_a_pause_keeps_the_pause() {
        let mut desk = spec_desk();
        desk.send(Event::Paused { until: None });
        desk.reload(&[(ScreenOff, 60)]);
        desk.idle_from(0);
        assert_eq!(desk.wait_until(500).done(), []);
        desk.send(Event::Unpaused);
        assert_eq!(desk.wait_until(560).done(), [(560, Run(ScreenOff))]);
    }

    #[test]
    fn a_reload_on_the_way_into_sleep_does_not_stop_it() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(SLEEP);
        desk.reload(&[(Lock, 60)]);
        assert_eq!(
            desk.wait_until(110).done(),
            [(100, Run(Lock)), (101, ALLOW)]
        );
    }

    #[test]
    fn a_reload_brings_the_new_rules() {
        let mut desk = Desk::with_sleep(&[(Lock, 300)], false, false);
        desk.reload_with(&[(Lock, 300)], true, true);
        desk.send(SLEEP);
        desk.send(Event::BeforeSleepExited);
        assert_eq!(desk.done(), [(0, RunBeforeSleep), (0, Run(Lock))]);
    }

    #[test]
    fn a_reload_does_not_make_up_a_lock_that_ran() {
        let mut desk = spec_desk();
        desk.wait_until(100).hint(true);
        desk.reload(&[(Lock, 60)]);
        assert_eq!(desk.hint(false).done(), []);
    }

    /// The example config with one step turned off.
    fn desk_without(off: &StepName) -> Desk {
        let mut desk = spec_desk();
        let mut steps = desk.manager.steps().to_vec();
        for step in &mut steps {
            step.enabled = step.name != *off;
        }
        let rules = Rules {
            lock_first: true,
            before: false,
            inhibitors: true,
            pause_on_close: true,
        };
        desk.manager = Manager::new(steps, rules);
        desk.idle_from(0);
        desk
    }

    #[test]
    fn a_step_that_is_off_does_not_run_by_itself() {
        let mut desk = desk_without(&ScreenOff);
        assert_eq!(
            desk.wait_until(1800).done(),
            [(240, Run(dim())), (300, Run(Lock)), (1800, Run(Suspend))]
        );
        desk.input().done();
        assert_eq!(desk.wait_until(3300).done(), [(3300, Run(Suspend))]);
        desk.send(Event::StepRequested(ScreenOff));
        assert_eq!(desk.done(), [(3300, Run(ScreenOff))]);
    }

    #[test]
    fn a_lock_that_is_off_still_locks_before_sleep_and_when_asked() {
        for event in [SLEEP, Event::LockRequested, Event::StepRequested(Lock)] {
            let mut desk = desk_without(&Lock);
            assert_eq!(
                desk.wait_until(400).done(),
                [(240, Run(dim())), (360, Run(ScreenOff))]
            );
            desk.send(event);
            assert_eq!(desk.done(), [(400, Run(Lock))]);
        }
    }

    #[test]
    fn locking_by_hand_keeps_the_usual_gap_when_the_lock_is_off() {
        let mut desk = desk_without(&Lock);
        desk.send(Event::LockRequested);
        assert_eq!(
            desk.wait_until(60).done(),
            [(0, Run(Lock)), (60, Run(ScreenOff))]
        );
    }

    /// The example config, with warnings before some steps.
    fn desk_with_warnings(warnings: &[(StepName, u64)]) -> Desk {
        let mut desk = spec_desk();
        let mut steps = desk.manager.steps().to_vec();
        for (name, before) in warnings {
            let step = steps.iter_mut().find(|step| step.name == *name).unwrap();
            step.warn = Some(Duration::from_secs(*before));
        }
        let rules = Rules {
            lock_first: true,
            before: false,
            inhibitors: true,
            pause_on_close: true,
        };
        desk.manager = Manager::new(steps, rules);
        desk.idle_from(0);
        desk
    }

    #[test]
    fn a_warning_comes_before_the_step_and_does_not_move_it() {
        let mut desk = desk_with_warnings(&[(Lock, 10)]);
        assert_eq!(
            desk.wait_until(300).done(),
            [
                (240, Run(dim())),
                (290, Warn(Lock)),
                (300, Run(Lock)),
                (300, EndWarning(Lock)),
            ]
        );
    }

    #[test]
    fn input_ends_a_warning_and_the_next_one_comes_again() {
        let mut desk = desk_with_warnings(&[(Lock, 10)]);
        desk.wait_until(295).done();
        assert_eq!(
            desk.input().done(),
            [(295, Resume(dim())), (295, EndWarning(Lock))]
        );
        assert_eq!(
            desk.wait_until(585).done(),
            [(535, Run(dim())), (585, Warn(Lock))]
        );
    }

    #[test]
    fn a_warning_may_start_before_an_earlier_step_runs() {
        let mut desk = desk_with_warnings(&[(Lock, 90), (dim(), 5)]);
        assert_eq!(
            desk.wait_until(300).done(),
            [
                (210, Warn(Lock)),
                (235, Warn(dim())),
                (240, Run(dim())),
                (240, EndWarning(dim())),
                (300, Run(Lock)),
                (300, EndWarning(Lock)),
            ]
        );
    }

    #[test]
    fn whatever_stops_the_countdown_ends_the_warning() {
        let pause = Event::Paused { until: None };
        let hint = Event::LockedHint { locked: true };
        for event in [pause, hint, SLEEP, Event::Woke, Event::LockRequested] {
            let mut desk = desk_with_warnings(&[(Lock, 10)]);
            desk.wait_until(295).done();
            desk.send(event.clone());
            assert!(desk.done().contains(&(295, EndWarning(Lock))), "{event:?}");
            if matches!(event, Event::Paused { .. } | SLEEP) {
                let later = desk.wait_until(1000).done();
                assert!(!later.contains(&(585, Warn(Lock))), "{event:?}");
            }
        }
        let mut desk = desk_with_warnings(&[(Lock, 10)]);
        desk.wait_until(295).done();
        desk.reload(&[(Lock, 300)]);
        assert_eq!(desk.done(), [(295, Resume(dim())), (295, EndWarning(Lock))]);
    }

    #[test]
    fn there_are_no_warnings_on_the_lock_screen() {
        let mut desk = desk_with_warnings(&[(ScreenOff, 10), (Suspend, 60)]);
        assert_eq!(
            desk.wait_until(1800).done(),
            [
                (240, Run(dim())),
                (300, Run(Lock)),
                (360, Run(ScreenOff)),
                (1800, Run(Suspend)),
            ]
        );
    }

    #[test]
    fn a_step_run_by_hand_needs_no_warning() {
        let mut desk = desk_with_warnings(&[(dim(), 10)]);
        desk.wait_until(235).done();
        desk.send(Event::StepRequested(dim()));
        assert_eq!(desk.done(), [(235, Run(dim())), (235, EndWarning(dim()))]);
        assert_eq!(desk.wait_until(299).done(), []);
    }

    #[test]
    fn the_idle_signal_comes_in_time_for_a_warning() {
        let desk = desk_with_warnings(&[(dim(), 238)]);
        let wait = desk.manager.shortest_wait();
        assert_eq!(wait, Some(Duration::from_secs(2)));
    }

    #[test]
    fn a_warning_soon_after_the_lock_does_not_wake_stasis_on_every_input() {
        // Its time on the lock screen is only the gap of 60 seconds.
        let desk = desk_with_warnings(&[(ScreenOff, 60)]);
        let wait = desk.manager.shortest_wait();
        assert_eq!(wait, Some(Duration::from_secs(60)));
    }

    #[test]
    fn a_step_that_ran_does_not_warn_again() {
        let mut desk = Desk::new(&[(ScreenOff, 60), (Suspend, 600)]);
        let mut steps = desk.manager.steps().to_vec();
        steps[0].warn = Some(Duration::from_secs(10));
        let rules = Rules {
            lock_first: true,
            before: false,
            inhibitors: true,
            pause_on_close: true,
        };
        desk.manager = Manager::new(steps, rules);
        desk.idle_from(0);
        assert_eq!(
            desk.wait_until(500).done(),
            [
                (50, Warn(ScreenOff)),
                (60, Run(ScreenOff)),
                (60, EndWarning(ScreenOff)),
            ]
        );
    }

    fn requests(names: &[&str]) -> Event {
        let holder = |name: &&str| Holder {
            name: Some(name.to_string()),
            reason: None,
            blocks: Blocks::Suspend,
        };
        Event::Holds {
            source: Source::Logind,
            holders: names.iter().map(holder).collect(),
        }
    }

    #[test]
    fn a_program_that_holds_off_suspend_stops_only_that_wait() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(requests(&["render"]));
        assert_eq!(
            desk.wait_until(5000).done(),
            [(240, Run(dim())), (300, Run(Lock)), (360, Run(ScreenOff))]
        );
        assert_eq!(desk.manager.next_wake(), None);

        // Suspend still has 1700 of its 1800 seconds to wait.
        desk.send(requests(&[]));
        assert_eq!(desk.wait_until(9000).done(), [(6700, Run(Suspend))]);
    }

    #[test]
    fn only_the_time_without_input_counts_as_held() {
        let mut desk = spec_desk();
        desk.send(requests(&["render"]));
        desk.wait_until(100).input().done();
        desk.wait_until(200).send(requests(&["render", "backup"]));
        desk.wait_until(300).send(requests(&["backup"]));
        desk.wait_until(350).send(requests(&[]));
        desk.wait_until(400).send(requests(&["render"]));
        desk.wait_until(410).send(requests(&[]));
        // From 100 to 350 and from 400 to 410.
        let suspend = 100 + 1800 + 250 + 10;
        let done = desk.wait_until(5000).done();
        assert_eq!(done.last(), Some(&(suspend, Run(Suspend))));

        // Input makes up for all of it. On the lock screen, suspend comes 1500
        // seconds later.
        desk.input().done();
        let done = desk.wait_until(7000).done();
        assert_eq!(done.last(), Some(&(6500, Run(Suspend))));
    }

    #[test]
    fn a_later_step_does_not_wait_for_a_held_suspend() {
        let mut desk = Desk::new(&[(Suspend, 100), (dim(), 200)]);
        desk.send(requests(&["render"]));
        desk.wait_until(150).send(requests(&[]));
        assert_eq!(
            desk.wait_until(1000).done(),
            [(200, Run(dim())), (250, Run(Suspend))]
        );
    }

    #[test]
    fn a_held_suspend_does_not_warn() {
        let mut desk = desk_with_warnings(&[(Suspend, 60)]);
        // Only without the lock screen is there anyone to warn.
        desk.reload(&[(dim(), 240), (Suspend, 1800)]);
        let mut steps = desk.manager.steps().to_vec();
        steps[1].warn = Some(Duration::from_secs(60));
        desk.manager = Manager::new(steps, desk.manager.rules);
        desk.idle_from(0);
        desk.wait_until(1750).done();
        desk.send(requests(&["render"]));
        assert_eq!(desk.done(), [(1750, EndWarning(Suspend))]);
        desk.wait_until(1900).send(requests(&[]));
        assert_eq!(
            desk.wait_until(3000).done(),
            [
                (1900, Warn(Suspend)),
                (1950, Run(Suspend)),
                (1950, EndWarning(Suspend)),
            ]
        );
    }

    #[test]
    fn a_reload_keeps_what_holds_off_suspend_and_can_ignore_it() {
        let mut desk = Desk::new(&[(Suspend, 100)]);
        desk.send(requests(&["render"]));
        desk.reload(&[(Suspend, 100)]);
        desk.idle_from(0);
        assert_eq!(desk.wait_until(500).done(), []);
        assert_eq!(desk.manager.status().holds.len(), 1);

        let ignore = Rules {
            inhibitors: false,
            ..desk.manager.rules
        };
        let steps = desk.manager.steps().to_vec();
        desk.manager.reconfigure(steps, ignore, desk.at(500));
        assert_eq!(desk.manager.status().holds, []);
        desk.idle_from(500);
        assert_eq!(desk.wait_until(1000).done(), [(600, Run(Suspend))]);
    }

    #[test]
    fn the_state_names_what_keeps_the_computer_awake() {
        let mut desk = spec_desk();
        let app = |holders| Event::Holds {
            source: Source::Compositor,
            holders,
        };
        desk.send(requests(&["render"]));
        assert_eq!(desk.manager.state(), State::Counting);
        desk.send(Event::Active);
        desk.wait_until(10).send(app(vec![Holder::default()]));
        assert_eq!(desk.manager.state(), State::Held);
        desk.wait_until(20).send(app(vec![Holder::default()]));
        let holds = desk.manager.status().holds;
        let since: Vec<_> = holds.iter().map(|hold| hold.since).collect();
        assert_eq!(since, [desk.at(10), desk.at(0)]);
        desk.send(requests(&["render"]));
        assert_eq!(desk.manager.status().holds, holds, "nothing is new");
        desk.send(app(Vec::new()));
        assert_eq!(desk.manager.state(), State::Awake);
        assert_eq!(desk.manager.status().holds.len(), 1);
    }

    fn film(plays: bool) -> Event {
        Event::Holds {
            source: Source::App,
            holders: plays.then(Holder::default).into_iter().collect(),
        }
    }

    #[test]
    fn an_app_stops_the_clock_and_a_full_countdown_follows() {
        let mut desk = spec_desk();
        desk.wait_until(100).send(film(true));
        assert_eq!(desk.manager.state(), State::Held);
        assert_eq!(desk.wait_until(5000).done(), []);
        assert_eq!(desk.manager.next_wake(), None);
        desk.send(film(false));
        assert_eq!(
            desk.wait_until(5300).done(),
            [(5240, Run(dim())), (5300, Run(Lock))]
        );
    }

    #[test]
    fn a_game_stops_everything_even_when_requests_do_not_count() {
        let mut desk = spec_desk();
        desk.manager.rules.inhibitors = false;
        let games = |holders| Event::Holds {
            source: Source::Game,
            holders,
        };
        desk.send(games(vec![Holder::new(
            "Hades II",
            "Steam",
            Blocks::Everything,
        )]));
        assert_eq!(desk.manager.state(), State::Held);
        assert_eq!(desk.wait_until(1000).done(), []);
        desk.send(games(Vec::new()));
        assert_eq!(desk.wait_until(1240).done(), [(1240, Run(dim()))]);
    }

    #[test]
    fn an_app_in_the_config_counts_even_if_requests_do_not() {
        let mut desk = spec_desk();
        desk.manager.rules.inhibitors = false;
        let window = |holders| Event::Holds {
            source: Source::Window,
            holders,
        };
        desk.send(window(vec![Holder::default()]));
        assert_eq!(desk.manager.state(), State::Held);
        assert_eq!(desk.wait_until(1000).done(), []);
        desk.send(window(Vec::new()));
        assert_eq!(desk.wait_until(1240).done(), [(1240, Run(dim()))]);
    }

    #[test]
    fn the_compositor_stops_the_countdown_without_help() {
        // Its idle signal is what counts, even if the list is a moment behind.
        let mut desk = spec_desk();
        desk.wait_until(100).send(Event::Holds {
            source: Source::Compositor,
            holders: vec![Holder::default()],
        });
        assert_eq!(desk.wait_until(240).done(), [(240, Run(dim()))]);
    }

    #[test]
    fn an_app_that_ends_does_not_light_up_the_screen() {
        let mut desk = spec_desk();
        desk.wait_until(250).send(film(true));
        desk.wait_until(1000).send(film(false));
        // It is still dimmed, and dimming twice could lose the old brightness.
        assert_eq!(
            desk.wait_until(1300).done(),
            [(240, Run(dim())), (1300, Run(Lock))]
        );

        desk.wait_until(1400).send(film(true));
        assert_eq!(desk.manager.state(), State::Locked);
        assert_eq!(desk.wait_until(3000).done(), [(1360, Run(ScreenOff))]);
        desk.send(film(false));
        // Only the steps after the lock come again, with their gaps to it.
        assert_eq!(
            desk.wait_until(9000).done(),
            [(3060, Run(ScreenOff)), (4500, Run(Suspend))]
        );
    }

    #[test]
    fn an_app_that_ends_while_you_are_there_starts_nothing() {
        let mut desk = spec_desk();
        desk.wait_until(10).send(Event::Active);
        desk.send(film(true));
        desk.wait_until(20).send(film(false));
        assert_eq!(desk.wait_until(9000).done(), []);
    }

    #[test]
    fn an_app_stops_no_lock_that_someone_asked_for() {
        let mut desk = spec_desk();
        desk.send(film(true));
        desk.wait_until(10).send(Event::LockRequested);
        assert_eq!(desk.done(), [(10, Run(Lock))]);

        let mut desk = spec_desk();
        desk.send(film(true));
        desk.wait_until(10).send(SLEEP);
        assert_eq!(desk.done(), [(10, Run(Lock))]);
    }

    #[test]
    fn an_app_ends_a_warning_and_an_ignored_one_does_nothing() {
        let mut desk = desk_with_warnings(&[(Lock, 10)]);
        desk.wait_until(295).done();
        desk.send(film(true));
        assert_eq!(desk.done(), [(295, EndWarning(Lock))]);

        let mut desk = spec_desk();
        desk.manager.rules.inhibitors = false;
        desk.wait_until(100).send(film(true));
        desk.wait_until(200).send(film(false));
        assert_eq!(desk.wait_until(240).done(), [(240, Run(dim()))]);
    }

    const OPEN: Event = Event::Lid(Some(false));
    const CLOSED: Event = Event::Lid(Some(true));

    #[test]
    fn a_closed_lid_stops_the_clock_even_when_apps_cannot() {
        let mut desk = spec_desk();
        desk.manager.rules.inhibitors = false;
        desk.send(OPEN);
        desk.wait_until(200).send(CLOSED);
        desk.wait_until(300).send(CLOSED);
        assert_eq!(desk.manager.status().holds[0].since, desk.at(200));
        desk.wait_until(500).send(OPEN);
        assert_eq!(
            desk.wait_until(740).done(),
            [
                (200, Action::RunOnClose),
                (500, Action::RunOnOpen),
                (740, Run(dim()))
            ]
        );
    }

    #[test]
    fn running_with_the_lid_closed_counts_from_closing_until_opening() {
        let mut desk = spec_desk();
        desk.manager.rules.pause_on_close = false;
        desk.send(OPEN);
        desk.wait_until(200).send(CLOSED);
        desk.wait_until(450).send(OPEN);
        assert_eq!(
            desk.wait_until(690).done(),
            [
                (200, Action::RunOnClose),
                (440, Run(dim())),
                (450, Action::RunOnOpen),
                (450, Resume(dim())),
                (690, Run(dim()))
            ]
        );
    }

    #[test]
    fn a_lid_already_closed_does_nothing_even_after_a_reload() {
        let mut desk = spec_desk();
        desk.send(CLOSED);
        desk.reload(&[(dim(), 10)]);
        desk.idle_from(0);
        desk.send(CLOSED);
        assert_eq!(desk.wait_until(10).done(), [(10, Run(dim()))]);
        desk.send(OPEN);
        assert_eq!(desk.done(), [(10, Action::RunOnOpen)]);
    }

    #[test]
    fn a_closed_lid_stops_no_request_to_lock() {
        for request in [Event::StepRequested(Lock), Event::LockRequested, SLEEP] {
            let mut desk = spec_desk();
            desk.send(OPEN);
            desk.send(CLOSED);
            desk.send(request);
            assert_eq!(desk.done(), [(0, Action::RunOnClose), (0, Run(Lock))]);
        }
    }
}
