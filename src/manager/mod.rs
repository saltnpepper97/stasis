//! Makes every decision. Events go in and actions come out. It never waits,
//! runs a command or reads the time, so every rule can be tested without a
//! desktop.

mod clock;
mod lock;

use std::time::{Duration, Instant};

use crate::step::{Step, StepName};

use clock::Clock;
use lock::{Change, Lock};

/// Something that happened. Events say what is true, never what to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// There has been no input since `last_input`.
    Idle { last_input: Instant },
    /// There was input after a time without any.
    Active,
    /// The lock command ended.
    LockCommandExited { succeeded: bool },
    /// What logind's `LockedHint` says about the screen.
    LockedHint { locked: bool },
    /// logind can't be heard any more, so its last `LockedHint` means nothing.
    LogindLost,
    /// Someone asked for the screen to be locked, as `loginctl lock-session`
    /// does.
    LockRequested,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run(StepName),
    Resume(StepName),
    /// Tell the user that nothing confirmed the lock.
    ExplainUnconfirmedLock,
}

#[derive(Debug)]
pub struct Manager {
    clock: Clock,
    lock: Lock,
}

impl Manager {
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            clock: Clock::new(steps),
            lock: Lock::default(),
        }
    }

    /// The shortest time without input that a step waits for, so the caller
    /// knows how early it has to hear about idleness.
    pub fn shortest_wait(&self) -> Option<Duration> {
        self.clock.shortest_wait()
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> Vec<Action> {
        match event {
            Event::Idle { last_input } => {
                self.clock.idle(last_input);
                Vec::new()
            }
            Event::Active => resume(self.clock.active(self.lock.is_locked())),
            Event::LockCommandExited { succeeded } => {
                let change = self.lock.command_exited(succeeded, now);
                self.lock_changed(change, now)
            }
            Event::LockedHint { locked } => {
                let change = self.lock.hinted(locked);
                self.lock_changed(change, now)
            }
            Event::LogindLost => {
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
        }
    }

    fn lock_changed(&mut self, change: Option<Change>, now: Instant) -> Vec<Action> {
        match change {
            Some(Change::Locked) => {
                self.clock.locked(now);
                Vec::new()
            }
            Some(Change::Unlocked) => resume(self.clock.restart(now)),
            Some(Change::Failed) => resume(self.clock.lock_failed(now)),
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
        for step in self.clock.advance(now) {
            actions.push(self.run(step, now));
        }
        actions
    }

    /// When to call `wake` next. `None` means there is nothing to wait for.
    pub fn next_wake(&self) -> Option<Instant> {
        self.clock
            .next_due()
            .into_iter()
            .chain(self.lock.deadline())
            .min()
    }
}

fn resume(steps: Vec<StepName>) -> Vec<Action> {
    steps.into_iter().map(Action::Resume).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::{ExplainUnconfirmedLock, Resume, Run};
    use StepName::{Lock, ScreenOff, Suspend};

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
            let steps = steps.iter().map(|(name, at)| Step {
                name: name.clone(),
                at: Duration::from_secs(*at),
            });
            let start = Instant::now();
            let mut desk = Self {
                manager: Manager::new(steps.collect()),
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
}
