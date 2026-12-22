//! Decides when idle steps run. It never reads the time itself: callers pass
//! it in, so every rule can be tested without waiting.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    /// How long after the last input the step runs.
    pub at: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run(String),
    Resume(String),
}

#[derive(Debug)]
pub struct Clock {
    /// Sorted by `at`.
    steps: Vec<Step>,
    last_input: Instant,
    /// How many steps, from the front, have run since the last input.
    ran: usize,
}

impl Clock {
    pub fn new(mut steps: Vec<Step>, now: Instant) -> Self {
        // The sort is stable, so steps at the same time keep their file order.
        steps.sort_by_key(|step| step.at);
        Self {
            steps,
            last_input: now,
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
        self.last_input = self.last_input.max(now);
        self.ran = 0;
        resumed
    }

    /// Runs every step that is due and hasn't run yet.
    pub fn advance(&mut self, now: Instant) -> Vec<Action> {
        let idle = now.saturating_duration_since(self.last_input);
        let due = self.steps.partition_point(|step| step.at <= idle);
        let first = self.ran;
        // An earlier `now` must not make finished steps run again.
        self.ran = due.max(first);
        self.steps[first..self.ran]
            .iter()
            .map(|step| Action::Run(step.name.clone()))
            .collect()
    }

    /// When to call `advance` next. `None` means there is nothing to wait for.
    pub fn next_due(&self) -> Option<Instant> {
        self.steps
            .get(self.ran)
            .and_then(|step| self.last_input.checked_add(step.at))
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
            .map(|&(name, at)| Step {
                name: name.into(),
                at: secs(at),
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
    fn steps_run_at_their_time_after_the_last_input() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 240), ("lock", 300)], start);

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
        let mut clock = clock(&[("dim", 10), ("lock", 20), ("suspend", 30)], start);

        clock.advance(start + secs(20));
        assert_eq!(
            clock.input(start + secs(25)),
            [resume("lock"), resume("dim")]
        );
        assert_eq!(clock.input(start + secs(26)), []);
    }

    #[test]
    fn file_order_matters_only_for_steps_at_the_same_time() {
        let start = Instant::now();
        let mut clock = clock(&[("suspend", 30), ("b", 10), ("a", 10)], start);

        assert_eq!(
            clock.advance(start + secs(30)),
            [run("b"), run("a"), run("suspend")]
        );
    }

    #[test]
    fn next_due_follows_the_steps_and_ends_after_the_last() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10), ("lock", 20)], start);

        assert_eq!(clock.next_due(), Some(start + secs(10)));
        clock.advance(start + secs(10));
        assert_eq!(clock.next_due(), Some(start + secs(20)));
        clock.advance(start + secs(20));
        assert_eq!(clock.next_due(), None);

        clock.input(start + secs(50));
        assert_eq!(clock.next_due(), Some(start + secs(60)));
    }

    #[test]
    fn a_time_too_long_to_represent_never_comes() {
        let start = Instant::now();
        let step = Step {
            name: "lock".into(),
            at: Duration::MAX,
        };
        let mut clock = Clock::new(vec![step], start);

        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }

    #[test]
    fn late_news_of_older_input_changes_nothing() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10)], start);

        clock.input(start + secs(9));
        clock.input(start);
        assert_eq!(clock.next_due(), Some(start + secs(19)));
    }

    #[test]
    fn an_earlier_time_does_not_run_steps_again() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10), ("lock", 20)], start);

        clock.advance(start + secs(20));
        assert_eq!(clock.advance(start + secs(5)), []);
        assert_eq!(clock.advance(start + secs(30)), []);
    }

    #[test]
    fn input_beats_a_step_that_was_due_but_had_not_run() {
        let start = Instant::now();
        let mut clock = clock(&[("dim", 10)], start);

        assert_eq!(clock.input(start + secs(11)), []);
        assert_eq!(clock.advance(start + secs(12)), []);
    }

    #[test]
    fn no_steps_means_nothing_to_wait_for() {
        let start = Instant::now();
        let mut clock = clock(&[], start);

        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }
}
