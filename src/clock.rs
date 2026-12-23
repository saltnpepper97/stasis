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

#[derive(Debug)]
pub struct Clock {
    /// Sorted by `at`.
    steps: Vec<Step>,
    /// The last input, or `None` while the computer is in use. Only the
    /// compositor changes this.
    idle_since: Option<Instant>,
    /// The countdown starts here if the last input was earlier.
    not_before: Option<Instant>,
    /// When each step is due after the countdown starts, soonest first.
    plan: Vec<Due>,
    /// How many steps of the plan have run.
    done: usize,
    /// Steps that ran and haven't been resumed, in the order they ran.
    ran: Vec<usize>,
    /// Whether the plan is the one for the lock screen.
    on_lock_screen: bool,
}

#[derive(Debug, Clone, Copy)]
struct Due {
    after: Duration,
    step: usize,
}

impl Clock {
    /// The clock doesn't count until `idle` is called.
    pub fn new(mut steps: Vec<Step>) -> Self {
        // The sort is stable, so steps at the same time keep their file order.
        steps.sort_by_key(|step| step.at);
        Self {
            plan: usual_plan(&steps),
            steps,
            idle_since: None,
            not_before: None,
            done: 0,
            ran: Vec::new(),
            on_lock_screen: false,
        }
    }

    /// The shortest time without input that a step waits for.
    pub fn shortest_wait(&self) -> Option<Duration> {
        usual_plan(&self.steps)
            .iter()
            .chain(&lock_screen_plan(&self.steps))
            .map(|due| due.after)
            // A step at the same time as `lock` has no gap to be exact about,
            // and asking for zero would signal between keystrokes.
            .filter(|after| !after.is_zero())
            .min()
    }

    /// There has been no input since `last_input`.
    pub fn idle(&mut self, last_input: Instant) {
        self.idle_since = Some(last_input);
    }

    /// There was input. Returns the steps to resume. On the lock screen that
    /// leaves out `lock`, which waits until you unlock.
    pub fn active(&mut self, locked: bool) -> Vec<StepName> {
        self.idle_since = None;
        self.start_over(locked)
    }

    /// Starts a full countdown, as if there was input just now. Returns the
    /// steps to resume.
    pub fn restart(&mut self, now: Instant) -> Vec<StepName> {
        self.not_before = Some(now);
        self.start_over(false)
    }

    /// The screen turned out not to be locked. That doesn't mean the user is
    /// back, so without input the countdown carries on.
    pub fn lock_failed(&mut self, now: Instant) -> Vec<StepName> {
        if self.on_lock_screen {
            self.restart(now)
        } else {
            Vec::new()
        }
    }

    /// Returns every step that is due and hasn't run yet.
    pub fn advance(&mut self, now: Instant) -> Vec<StepName> {
        let mut run = Vec::new();
        while self.next_due().is_some_and(|due| due <= now) {
            let step = self.plan[self.done].step;
            self.done += 1;
            self.ran.push(step);
            run.push(self.steps[step].name.clone());
        }
        run
    }

    /// When to call `advance` next. `None` means there is nothing to wait for.
    pub fn next_due(&self) -> Option<Instant> {
        let start = self.idle_since?;
        let start = self
            .not_before
            .map_or(start, |earliest| earliest.max(start));
        // A time too far away to represent never comes.
        start.checked_add(self.plan.get(self.done)?.after)
    }

    /// Goes back to the start of a plan. Returns the steps to resume, latest
    /// first, so the screen is back on before its brightness is restored.
    fn start_over(&mut self, on_lock_screen: bool) -> Vec<StepName> {
        self.on_lock_screen = on_lock_screen;
        self.done = 0;
        self.plan = if on_lock_screen {
            lock_screen_plan(&self.steps)
        } else {
            usual_plan(&self.steps)
        };
        let (keep, resume): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ran)
            .into_iter()
            .partition(|&step| on_lock_screen && self.steps[step].name == StepName::Lock);
        self.ran = keep;
        resume
            .into_iter()
            .rev()
            .map(|step| self.steps[step].name.clone())
            .collect()
    }
}

fn usual_plan(steps: &[Step]) -> Vec<Due> {
    let due = |(step, Step { at, .. }): (usize, &Step)| Due { after: *at, step };
    steps.iter().enumerate().map(due).collect()
}

/// The steps that run again after input on the lock screen. Those after
/// `lock` keep their gap to it. `screen-off` runs again even if it comes
/// before `lock`, or the lock screen would stay lit.
fn lock_screen_plan(steps: &[Step]) -> Vec<Due> {
    let Some(lock) = steps.iter().position(|step| step.name == StepName::Lock) else {
        return Vec::new();
    };
    let mut plan: Vec<_> = usual_plan(steps)
        .into_iter()
        .filter_map(|due| {
            if due.step > lock {
                let after = due.after - steps[lock].at;
                Some(Due { after, ..due })
            } else {
                (steps[due.step].name == StepName::ScreenOff).then_some(due)
            }
        })
        .collect();
    plan.sort_by_key(|due| due.after);
    plan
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
        assert_eq!(clock.advance(start + secs(240)), [name("dim")]);
        assert_eq!(clock.advance(start + secs(299)), []);
        assert_eq!(clock.advance(start + secs(300)), [name("lock")]);
    }

    #[test]
    fn nothing_runs_while_the_computer_is_in_use() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        assert_eq!(clock.active(false), []);
        assert_eq!(clock.next_due(), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }

    #[test]
    fn a_step_runs_once_until_you_come_back() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        assert_eq!(clock.advance(start + secs(10)), [name("dim")]);
        assert_eq!(clock.advance(start + secs(500)), []);

        let back = start + secs(600);
        clock.active(false);
        clock.idle(back);
        assert_eq!(clock.advance(back + secs(9)), []);
        assert_eq!(clock.advance(back + secs(10)), [name("dim")]);
    }

    #[test]
    fn coming_back_resumes_only_the_steps_that_ran_latest_first() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10), ("lock", 20), ("suspend", 30)], start);

        clock.advance(start + secs(20));
        assert_eq!(clock.active(false), [name("lock"), name("dim")]);
        assert_eq!(clock.active(false), []);
    }

    #[test]
    fn file_order_matters_only_for_steps_at_the_same_time() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("suspend", 30), ("b", 10), ("a", 10)], start);

        assert_eq!(
            clock.advance(start + secs(30)),
            [name("b"), name("a"), name("suspend")]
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

    #[test]
    fn a_restart_counts_from_now_without_new_input() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        clock.advance(start + secs(10));
        assert_eq!(clock.restart(start + secs(15)), [name("dim")]);
        assert_eq!(clock.next_due(), Some(start + secs(25)));
    }

    #[test]
    fn a_restart_while_in_use_waits_for_idleness() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        clock.active(false);
        clock.restart(start + secs(5));
        assert_eq!(clock.next_due(), None);
        clock.idle(start + secs(8));
        assert_eq!(clock.next_due(), Some(start + secs(18)));
    }
}
