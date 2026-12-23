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
    /// How many steps, from the front, have run since the last input.
    ran: usize,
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
        }
    }

    /// Starts counting from the last input, which may be a little in the past.
    pub fn idle(&mut self, last_input: Instant) {
        self.idle_since = Some(last_input);
    }

    /// Stops counting and undoes the steps that ran, latest first, so the
    /// screen is back on before its brightness is restored.
    pub fn active(&mut self) -> Vec<Action> {
        let resumed = self.steps[..self.ran]
            .iter()
            .rev()
            .map(|step| Action::Resume(step.name.clone()))
            .collect();
        self.idle_since = None;
        self.ran = 0;
        resumed
    }

    /// Runs every step that is due and hasn't run yet.
    pub fn advance(&mut self, now: Instant) -> Vec<Action> {
        let first = self.ran;
        while self.next_due().is_some_and(|due| due <= now) {
            self.ran += 1;
        }
        self.steps[first..self.ran]
            .iter()
            .map(|step| Action::Run(step.name.clone()))
            .collect()
    }

    /// When to call `advance` next. `None` means there is nothing to wait for.
    pub fn next_due(&self) -> Option<Instant> {
        // A time too far away to represent never comes.
        self.idle_since?.checked_add(self.steps.get(self.ran)?.at)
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
}
