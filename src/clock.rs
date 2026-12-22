//! Decides when idle steps run. It never reads the time itself: callers pass
//! it in, so every rule can be tested without waiting.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    /// How long to wait after the previous step, or after the last input for
    /// the first step.
    pub after: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run(String),
    Resume(String),
}

#[derive(Debug)]
pub struct Clock {
    steps: Vec<Step>,
    /// When the current wait began: the last input, or when the previous step
    /// was due.
    waiting_since: Instant,
    /// How many steps, from the front, have run since the last input.
    ran: usize,
}

impl Clock {
    /// Steps run in the order given.
    pub fn new(steps: Vec<Step>, now: Instant) -> Self {
        Self {
            steps,
            waiting_since: now,
            ran: 0,
        }
    }

    /// Restarts the clock and undoes the steps that ran, latest first, so the
    /// screen is back on before its brightness is restored.
    pub fn input(&mut self, now: Instant) -> Vec<Action> {
        let resumed = self.steps[..self.ran]
            .iter()
            .rev()
            .map(|step| Action::Resume(step.name.clone()))
            .collect();
        self.waiting_since = now;
        self.ran = 0;
        resumed
    }

    /// Runs every step that is due and hasn't run yet.
    pub fn advance(&mut self, now: Instant) -> Vec<Action> {
        let first = self.ran;
        while let Some(due) = self.next_due()
            && due <= now
        {
            // Counting from `due`, not `now`, stops late wakeups adding up.
            self.waiting_since = due;
            self.ran += 1;
        }
        self.steps[first..self.ran]
            .iter()
            .map(|step| Action::Run(step.name.clone()))
            .collect()
    }

    /// When to call `advance` next. `None` means there is nothing to wait for.
    pub fn next_due(&self) -> Option<Instant> {
        self.steps
            .get(self.ran)
            .map(|step| self.waiting_since + step.after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn clock(steps: &[(&str, u64)], now: Instant) -> Clock {
        let steps = steps
            .iter()
            .map(|&(name, after)| Step {
                name: name.into(),
                after: secs(after),
            })
            .collect();
        Clock::new(steps, now)
    }

    fn run(name: &str) -> Action {
        Action::Run(name.into())
    }

    fn resume(name: &str) -> Action {
        Action::Resume(name.into())
    }

    #[test]
    fn each_step_counts_from_the_one_before() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 240), ("lock", 60)], start);

        assert_eq!(clock.advance(start + secs(239)), []);
        assert_eq!(clock.advance(start + secs(240)), [run("dim")]);
        assert_eq!(clock.advance(start + secs(299)), []);
        assert_eq!(clock.advance(start + secs(300)), [run("lock")]);
    }

    #[test]
    fn a_step_runs_once_until_you_come_back() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10)], start);

        assert_eq!(clock.advance(start + secs(10)), [run("dim")]);
        assert_eq!(clock.advance(start + secs(500)), []);

        let back = start + secs(600);
        clock.input(back);
        assert_eq!(clock.advance(back + secs(10)), [run("dim")]);
    }

    #[test]
    fn input_restarts_the_countdown() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10)], start);

        assert_eq!(clock.input(start + secs(9)), []);
        assert_eq!(clock.advance(start + secs(18)), []);
        assert_eq!(clock.advance(start + secs(19)), [run("dim")]);
    }

    #[test]
    fn input_resumes_only_the_steps_that_ran_latest_first() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10), ("lock", 10), ("suspend", 10)], start);

        clock.advance(start + secs(20));
        assert_eq!(
            clock.input(start + secs(25)),
            [resume("lock"), resume("dim")]
        );
        assert_eq!(clock.input(start + secs(26)), []);
    }

    #[test]
    fn steps_run_in_file_order_whatever_their_times() {
        let start = Instant::now();
        let mut clock = clock(&[("lock", 30), ("screen-off", 10), ("suspend", 0)], start);

        assert_eq!(clock.advance(start + secs(30)), [run("lock")]);
        assert_eq!(
            clock.advance(start + secs(40)),
            [run("screen-off"), run("suspend")]
        );
    }

    #[test]
    fn a_late_wakeup_does_not_delay_the_next_step() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10), ("lock", 10)], start);

        assert_eq!(clock.advance(start + secs(13)), [run("dim")]);
        assert_eq!(clock.next_due(), Some(start + secs(20)));
    }

    #[test]
    fn next_due_follows_the_steps_and_ends_after_the_last() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10), ("lock", 10)], start);

        assert_eq!(clock.next_due(), Some(start + secs(10)));
        clock.advance(start + secs(10));
        assert_eq!(clock.next_due(), Some(start + secs(20)));
        clock.advance(start + secs(20));
        assert_eq!(clock.next_due(), None);

        clock.input(start + secs(50));
        assert_eq!(clock.next_due(), Some(start + secs(60)));
    }

    #[test]
    fn no_steps_means_nothing_to_wait_for() {
        let start = Instant::now();
        let mut clock = clock(&[], start);

        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }
}
