//! Decides when idle steps run. It never reads the time itself: callers pass
//! it in, so every rule can be tested without waiting.

use std::fmt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepName {
    Lock,
    ScreenOff,
    Suspend,
    Custom(String),
}

impl fmt::Display for StepName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lock => f.write_str("lock"),
            Self::ScreenOff => f.write_str("screen-off"),
            Self::Suspend => f.write_str("suspend"),
            Self::Custom(name) => write!(f, "step \"{name}\""),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: StepName,
    /// How long after the last input the step runs.
    pub at: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run(StepName),
    Resume(StepName),
}

#[derive(Debug)]
pub struct Clock {
    /// Sorted by `at`.
    steps: Vec<Step>,
    /// The last input, or `None` while the computer is in use.
    idle_since: Option<Instant>,
    /// How many steps, from the front, have run and not been resumed.
    ran: usize,
    locked: Option<Locked>,
}

#[derive(Debug)]
struct Locked {
    /// How many steps, from the front, belong to the time before the lock.
    /// The `lock` step is the last of them.
    before: usize,
    /// Whether there was input on the lock screen. From then on, steps count
    /// from the `lock` step instead of from zero.
    input: bool,
}

impl Clock {
    /// The clock doesn't count until `idle` is called.
    pub fn new(mut steps: Vec<Step>) -> Self {
        // The sort is stable, so steps at the same time keep their file order.
        steps.sort_by_key(|step| step.at);
        Self {
            steps,
            idle_since: None,
            ran: 0,
            locked: None,
        }
    }

    /// The shortest time without input that a step waits for, so the caller
    /// knows how early it has to hear about idleness.
    pub fn shortest_wait(&self) -> Option<Duration> {
        let first = self.steps.first()?.at;
        let lock = self.steps.iter().position(|s| s.name == StepName::Lock);
        // Steps at the same time as `lock` have no gap to be exact about, and
        // asking for zero would signal between keystrokes.
        let after_lock = lock.and_then(|lock| {
            self.steps[lock..]
                .iter()
                .map(|step| step.at - self.steps[lock].at)
                .find(|gap| !gap.is_zero())
        });
        Some(after_lock.map_or(first, |gap| gap.min(first)))
    }

    /// Starts counting from the last input, which may be a little in the past.
    pub fn idle(&mut self, last_input: Instant) {
        self.idle_since = Some(last_input);
    }

    /// Stops counting and undoes the steps that ran. On the lock screen, that
    /// is only the steps after `lock`: the rest wait until you unlock.
    pub fn active(&mut self) -> Vec<Action> {
        self.idle_since = None;
        let keep = self.locked.as_mut().map_or(0, |locked| {
            locked.input = true;
            locked.before
        });
        self.undo(keep)
    }

    /// The user unlocked the screen, so they are back.
    pub fn unlocked(&mut self, now: Instant) -> Vec<Action> {
        if self.locked.take().is_none() {
            return Vec::new();
        }
        // Unlocking without input, as with a fingerprint, brings no new idle
        // signal, so the countdown has to restart here.
        if self.idle_since.is_some() {
            self.idle_since = Some(now);
        }
        self.undo(0)
    }

    /// The screen turned out not to be locked. That doesn't mean the user is
    /// back, so without input the countdown carries on.
    pub fn lock_failed(&mut self, now: Instant) -> Vec<Action> {
        if self.locked.as_ref().is_some_and(|locked| locked.input) {
            return self.unlocked(now);
        }
        self.locked = None;
        Vec::new()
    }

    /// Undoes all but the first `keep` steps, latest first, so the screen is
    /// back on before its brightness is restored.
    fn undo(&mut self, keep: usize) -> Vec<Action> {
        let resumed = self.steps[keep..self.ran]
            .iter()
            .rev()
            .map(|step| Action::Resume(step.name.clone()))
            .collect();
        self.ran = keep;
        resumed
    }

    /// Runs every step that is due and hasn't run yet. Running `lock` counts
    /// as locking the screen, until the caller says otherwise.
    pub fn advance(&mut self, now: Instant) -> Vec<Action> {
        let first = self.ran;
        while self.next_due().is_some_and(|due| due <= now) {
            self.ran += 1;
            if self.steps[self.ran - 1].name == StepName::Lock {
                self.locked = Some(Locked {
                    before: self.ran,
                    input: false,
                });
            }
        }
        self.steps[first..self.ran]
            .iter()
            .map(|step| Action::Run(step.name.clone()))
            .collect()
    }

    /// When to call `advance` next. `None` means there is nothing to wait for.
    pub fn next_due(&self) -> Option<Instant> {
        let step = self.steps.get(self.ran)?;
        let counted_from = match &self.locked {
            Some(locked) if locked.input => self.steps[locked.before - 1].at,
            _ => Duration::ZERO,
        };
        // A time too far away to represent never comes.
        self.idle_since?.checked_add(step.at - counted_from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn name(name: &str) -> StepName {
        StepName::Custom(name.into())
    }

    fn run(step: &str) -> Action {
        Action::Run(name(step))
    }

    fn resume(step: &str) -> Action {
        Action::Resume(name(step))
    }

    /// A clock whose last input was at `start`.
    fn idle_clock(steps: &[(&str, u64)], start: Instant) -> Clock {
        let steps = steps
            .iter()
            .map(|&(step, at)| Step {
                name: name(step),
                at: secs(at),
            })
            .collect();
        let mut clock = Clock::new(steps);
        clock.idle(start);
        clock
    }

    #[test]
    fn steps_run_at_their_time_after_the_last_input() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 240), ("lock", 300)], start);

        assert_eq!(clock.advance(start + secs(239)), []);
        assert_eq!(clock.advance(start + secs(240)), [run("dim")]);
        assert_eq!(clock.advance(start + secs(299)), []);
        assert_eq!(clock.advance(start + secs(300)), [run("lock")]);
    }

    #[test]
    fn nothing_runs_while_the_computer_is_in_use() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        assert_eq!(clock.active(), []);
        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }

    #[test]
    fn a_step_runs_once_until_you_come_back() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        assert_eq!(clock.advance(start + secs(10)), [run("dim")]);
        assert_eq!(clock.advance(start + secs(500)), []);

        let back = start + secs(600);
        clock.active();
        clock.idle(back);
        assert_eq!(clock.advance(back + secs(9)), []);
        assert_eq!(clock.advance(back + secs(10)), [run("dim")]);
    }

    #[test]
    fn coming_back_resumes_only_the_steps_that_ran_latest_first() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10), ("lock", 20), ("suspend", 30)], start);

        clock.advance(start + secs(20));
        assert_eq!(clock.active(), [resume("lock"), resume("dim")]);
        assert_eq!(clock.active(), []);
    }

    #[test]
    fn file_order_matters_only_for_steps_at_the_same_time() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("suspend", 30), ("b", 10), ("a", 10)], start);

        assert_eq!(
            clock.advance(start + secs(30)),
            [run("b"), run("a"), run("suspend")]
        );
    }

    #[test]
    fn next_due_follows_the_steps_and_ends_after_the_last() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10), ("lock", 20)], start);

        assert_eq!(clock.next_due(), Some(start + secs(10)));
        clock.advance(start + secs(10));
        assert_eq!(clock.next_due(), Some(start + secs(20)));
        clock.advance(start + secs(20));
        assert_eq!(clock.next_due(), None);
    }

    #[test]
    fn a_time_too_long_to_represent_never_comes() {
        let start = Instant::now();
        let mut clock = Clock::new(vec![Step {
            name: StepName::Lock,
            at: Duration::MAX,
        }]);
        clock.idle(start);

        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }

    #[test]
    fn an_earlier_time_does_not_run_steps_again() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10), ("lock", 20)], start);

        clock.advance(start + secs(20));
        assert_eq!(clock.advance(start + secs(5)), []);
        assert_eq!(clock.advance(start + secs(30)), []);
    }

    #[test]
    fn no_steps_means_nothing_to_wait_for() {
        let start = Instant::now();
        let mut clock = idle_clock(&[], start);

        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }

    fn step(name: StepName, at: u64) -> Step {
        Step { name, at: secs(at) }
    }

    /// Dim at 240, lock at 300, screen off at 360 and suspend at 1800, locked
    /// and idle since `start`.
    fn locked_clock(start: Instant) -> Clock {
        let mut clock = Clock::new(vec![
            step(name("dim"), 240),
            step(StepName::Lock, 300),
            step(StepName::ScreenOff, 360),
            step(StepName::Suspend, 1800),
        ]);
        clock.idle(start);
        assert_eq!(
            clock.advance(start + secs(300)),
            [run("dim"), Action::Run(StepName::Lock)]
        );
        clock
    }

    #[test]
    fn without_input_locking_does_not_move_later_steps() {
        let start = Instant::now();
        let mut clock = locked_clock(start);

        assert_eq!(clock.next_due(), Some(start + secs(360)));
        clock.advance(start + secs(360));
        assert_eq!(clock.next_due(), Some(start + secs(1800)));
    }

    #[test]
    fn input_on_the_lock_screen_restarts_only_the_steps_after_lock() {
        let start = Instant::now();
        let mut clock = locked_clock(start);
        clock.advance(start + secs(360));

        for input in [start + secs(400), start + secs(900)] {
            assert_eq!(clock.active(), [Action::Resume(StepName::ScreenOff)]);
            assert_eq!(clock.next_due(), None);

            clock.idle(input);
            assert_eq!(clock.advance(input + secs(59)), []);
            assert_eq!(
                clock.advance(input + secs(60)),
                [Action::Run(StepName::ScreenOff)]
            );
            assert_eq!(clock.next_due(), Some(input + secs(1500)));
        }
    }

    #[test]
    fn unlocking_resumes_the_rest_and_starts_a_full_countdown() {
        let start = Instant::now();
        let mut clock = locked_clock(start);

        assert_eq!(clock.active(), []);
        assert_eq!(
            clock.unlocked(start + secs(400)),
            [Action::Resume(StepName::Lock), resume("dim")]
        );
        assert_eq!(clock.next_due(), None);

        let input = start + secs(410);
        clock.idle(input);
        assert_eq!(clock.next_due(), Some(input + secs(240)));
    }

    #[test]
    fn unlocking_without_input_counts_from_the_unlock() {
        let start = Instant::now();
        let mut clock = locked_clock(start);

        let unlock = start + secs(330);
        assert_eq!(
            clock.unlocked(unlock),
            [Action::Resume(StepName::Lock), resume("dim")]
        );
        assert_eq!(clock.next_due(), Some(unlock + secs(240)));
    }

    #[test]
    fn a_failed_lock_does_not_stop_later_steps() {
        let start = Instant::now();
        let mut clock = locked_clock(start);

        assert_eq!(clock.lock_failed(start + secs(301)), []);
        assert_eq!(
            clock.advance(start + secs(360)),
            [Action::Run(StepName::ScreenOff)]
        );
        assert_eq!(
            clock.active(),
            [
                Action::Resume(StepName::ScreenOff),
                Action::Resume(StepName::Lock),
                resume("dim")
            ]
        );
    }

    #[test]
    fn input_before_the_lock_failed_means_you_are_back() {
        let start = Instant::now();
        let mut clock = locked_clock(start);

        assert_eq!(clock.active(), []);
        assert_eq!(
            clock.lock_failed(start + secs(302)),
            [Action::Resume(StepName::Lock), resume("dim")]
        );
        assert_eq!(clock.next_due(), None);
    }

    #[test]
    fn the_shortest_wait_includes_gaps_after_lock() {
        let wait = |steps: &[(StepName, u64)]| {
            let steps = steps.iter().map(|(name, at)| step(name.clone(), *at));
            Clock::new(steps.collect()).shortest_wait()
        };
        use StepName::{Lock, ScreenOff};

        assert_eq!(wait(&[]), None);
        assert_eq!(wait(&[(name("dim"), 240)]), Some(secs(240)));
        assert_eq!(wait(&[(Lock, 300), (ScreenOff, 302)]), Some(secs(2)));
        assert_eq!(wait(&[(Lock, 300), (ScreenOff, 300)]), Some(secs(300)));
        assert_eq!(wait(&[(Lock, 3), (ScreenOff, 300)]), Some(secs(3)));
    }
}
