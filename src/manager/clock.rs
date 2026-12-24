//! Counts the time without input and says which step is due.

use std::time::{Duration, Instant};

use crate::step::{Step, StepName};

#[derive(Debug)]
pub struct Clock {
    /// Sorted by `at`.
    steps: Vec<Step>,
    /// The last input, or `None` while the computer is in use. Only the
    /// compositor changes this.
    idle_since: Option<Instant>,
    /// The countdown starts here if the last input was earlier.
    not_before: Option<Instant>,
    /// A held control can be released early, unlike other reasons to wait.
    held_until: Option<Instant>,
    usual_plan: Vec<Due>,
    /// Takes over after input on the lock screen.
    lock_screen_plan: Vec<Due>,
    on_lock_screen: bool,
    /// The steps of the current plan that had their turn.
    done: Vec<usize>,
    /// Steps that ran and haven't been resumed, in the order they ran.
    ran: Vec<usize>,
    /// Since when something holds off `suspend`.
    suspend_held: Option<Instant>,
    /// How much later `suspend` runs in this countdown, as it was held off.
    suspend_delay: Duration,
}

/// When a step is due after the countdown starts. Plans list the soonest first.
#[derive(Debug, Clone, Copy)]
struct Due {
    after: Duration,
    /// Its place in `Clock::steps`.
    step: usize,
}

impl Clock {
    /// The clock doesn't count until `idle` is called.
    pub fn new(mut steps: Vec<Step>) -> Self {
        // The sort is stable, so steps at the same time keep their file order.
        steps.sort_by_key(|step| step.at);
        Self {
            usual_plan: usual_plan(&steps),
            lock_screen_plan: lock_screen_plan(&steps),
            steps,
            idle_since: None,
            not_before: None,
            held_until: None,
            on_lock_screen: false,
            done: Vec::new(),
            ran: Vec::new(),
            suspend_held: None,
            suspend_delay: Duration::ZERO,
        }
    }

    /// The shortest time without input that a step or its warning waits for.
    pub fn shortest_wait(&self) -> Option<Duration> {
        let warning = |due: &Due| due.after.checked_sub(self.steps[due.step].warn?);
        let usual = self.usual_plan.iter();
        // There are no warnings on the lock screen.
        let plans = usual.clone().chain(&self.lock_screen_plan);
        plans
            .map(|due| due.after)
            .chain(usual.filter_map(warning))
            .min()
    }

    /// There has been no input since `last_input`. The earliest time stands
    /// until there is input, as some signals only count from when Stasis asked
    /// for them.
    pub fn idle(&mut self, last_input: Instant) {
        let earliest = self.idle_since.map_or(last_input, |at| at.min(last_input));
        self.idle_since = Some(earliest);
    }

    /// There was input. Returns the steps to resume. On the lock screen that
    /// leaves out `lock`, which waits until you unlock.
    pub fn active(&mut self, locked: bool) -> Vec<StepName> {
        self.idle_since = None;
        self.start_over(locked)
    }

    /// Wayland may still say idle, and may never send another idle signal.
    pub fn used(&mut self, locked: bool, at: Instant, until: Option<Instant>) -> Vec<StepName> {
        self.held_until = until;
        self.not_before = self.not_before.max(Some(at));
        self.start_over(locked)
    }

    /// Starts a full countdown, as if there was input just now. Returns the
    /// steps to resume.
    pub fn restart(&mut self, locked: bool, now: Instant) -> Vec<StepName> {
        self.not_before = Some(now);
        self.start_over(locked)
    }

    /// Counts for other steps from now on. Returns the old steps to resume, and
    /// waits to hear again that the computer is idle.
    pub fn replace(&mut self, steps: Vec<Step>, locked: bool, now: Instant) -> Vec<StepName> {
        let resume = self.start_over(locked);
        // On the lock screen, only `lock` can be left. It waits for the unlock.
        let lock_ran = !self.ran.is_empty();
        *self = Self::new(steps);
        self.on_lock_screen = locked;
        self.not_before = Some(now);
        if lock_ran {
            self.ran.extend(self.lock_step());
        }
        resume
    }

    /// The screen turned out not to be locked. That doesn't mean the user is
    /// back, so the usual countdown carries on. The one for the lock screen
    /// can't, so it gives way to a full countdown.
    pub fn lock_failed(&mut self, now: Instant) -> Vec<StepName> {
        if self.on_lock_screen {
            self.restart(false, now)
        } else {
            Vec::new()
        }
    }

    /// The screen was just locked by something else. Steps that already ran
    /// stay as they are until there is input. Without a `lock` step nothing
    /// changes, as there is no gap to count.
    pub fn locked(&mut self, now: Instant) {
        if self.lock_step().is_none() {
            return;
        }
        self.not_before = Some(now);
        self.on_lock_screen = true;
        self.start_plan();
    }

    /// Starts a full countdown, but nobody is back: steps that ran stay as they
    /// are, so the screen doesn't light up. On the lock screen, `lock` isn't due
    /// again.
    pub fn count_again(&mut self, locked: bool, now: Instant) {
        self.not_before = Some(now);
        self.on_lock_screen = locked;
        self.start_plan();
    }

    /// Runs `lock` ahead of its time, if there is one.
    pub fn lock_now(&mut self, now: Instant) -> Option<StepName> {
        let lock = self.lock_step()?;
        self.locked(now);
        Some(self.run(lock))
    }

    /// Runs a step ahead of its time, if there is one with this name. A custom
    /// step then skips its turn in the countdown.
    pub fn run_now(&mut self, name: &StepName) -> Option<StepName> {
        let step = self.steps.iter().position(|s| s.name == *name)?;
        Some(self.run(step))
    }

    fn lock_step(&self) -> Option<usize> {
        self.steps.iter().position(|s| s.name == StepName::Lock)
    }

    /// Returns every step that is due and hasn't run yet.
    pub fn advance(&mut self, now: Instant) -> Vec<StepName> {
        let mut run = Vec::new();
        while let Some((step, due)) = self.upcoming()
            && due <= now
        {
            self.done.push(step);
            run.push(self.run(step));
        }
        run
    }

    /// Notes that a step ran, so it can be resumed once.
    fn run(&mut self, step: usize) -> StepName {
        self.ran.retain(|&ran| ran != step);
        self.ran.push(step);
        self.steps[step].name.clone()
    }

    /// The step that runs next and when, while the clock counts. That is when
    /// to call `advance`. `None` means there is nothing to wait for.
    pub fn next(&self) -> Option<(&StepName, Instant)> {
        let (step, due) = self.upcoming()?;
        Some((&self.steps[step].name, due))
    }

    /// The step that runs next, and when it is due. The first in the plan wins
    /// if there are more at that time.
    fn upcoming(&self) -> Option<(usize, Instant)> {
        self.to_come().min_by_key(|(_, due)| *due)
    }

    /// The steps that still run in this countdown, and when. Those that are held
    /// off have no time yet.
    fn to_come(&self) -> impl Iterator<Item = (usize, Instant)> {
        let plan = self.plan().iter();
        let left = plan.filter(|due| !self.done.contains(&due.step) && !self.is_spent(due.step));
        left.filter_map(|due| {
            // A time too far away to represent never comes.
            let at = self.start()?.checked_add(due.after)?;
            let at = match (&self.steps[due.step].name, self.suspend_held) {
                (StepName::Suspend, Some(_)) => return None,
                (StepName::Suspend, None) => at.checked_add(self.suspend_delay)?,
                _ => at,
            };
            Some((due.step, at))
        })
    }

    /// Stops the wait for `suspend`, or lets it go on. The time in between
    /// doesn't count, so a finished download doesn't suspend the computer on
    /// the spot.
    pub fn hold_suspend(&mut self, held: bool, now: Instant) {
        if held {
            self.suspend_held.get_or_insert(now);
        } else if let Some(since) = self.suspend_held.take()
            && let Some(start) = self.start()
        {
            self.suspend_delay += now.saturating_duration_since(since.max(start));
        }
    }

    /// When the countdown started. `None` while the computer is in use.
    fn start(&self) -> Option<Instant> {
        // `None` is less than any time, so `max` ignores a missing `not_before`.
        Some(self.idle_since?)
            .max(self.not_before)
            .max(self.held_until)
    }

    /// The steps still to come that have a warning, and when that starts.
    pub fn warnings(&self) -> impl Iterator<Item = (&StepName, Instant)> {
        self.to_come().filter_map(|(step, due)| {
            let step = &self.steps[step];
            Some((&step.name, due.checked_sub(step.warn?)?))
        })
    }

    /// Whether a step must not run again before its resume. A custom one could
    /// save the dimmed brightness as the usual one. The built-in ones are safe
    /// to repeat, and the compositor may have turned the screen back on.
    fn is_spent(&self, step: usize) -> bool {
        self.ran.contains(&step) && matches!(self.steps[step].name, StepName::Custom(_))
    }

    pub fn is_counting(&self) -> bool {
        self.idle_since.is_some()
    }

    /// All steps, the soonest first.
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    fn plan(&self) -> &[Due] {
        if self.on_lock_screen {
            &self.lock_screen_plan
        } else {
            &self.usual_plan
        }
    }

    fn start_plan(&mut self) {
        self.done.clear();
        self.suspend_delay = Duration::ZERO;
    }

    /// Goes back to the start of a plan. Returns the steps to resume, latest
    /// first, so the screen is back on before its brightness is restored.
    fn start_over(&mut self, on_lock_screen: bool) -> Vec<StepName> {
        self.on_lock_screen = on_lock_screen;
        self.start_plan();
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
    let steps = steps.iter().enumerate().filter(|(_, step)| step.enabled);
    let due = |(step, Step { at, .. }): (usize, &Step)| Due { after: *at, step };
    steps.map(due).collect()
}

/// The steps that run again after input on the lock screen. Those after
/// `lock` keep their gap to it. Those at the same time have no gap, so they
/// wait their full time, or they would run between two key presses.
/// `screen-off` runs again even if it comes before `lock`, or the lock screen
/// would stay lit.
fn lock_screen_plan(steps: &[Step]) -> Vec<Due> {
    let Some(lock) = steps.iter().find(|step| step.name == StepName::Lock) else {
        // Something else locks the screen, so there is no gap to keep.
        return usual_plan(steps);
    };
    let mut plan = usual_plan(steps);
    plan.retain_mut(|due| {
        let step = &steps[due.step];
        if step.at > lock.at {
            due.after = step.at - lock.at;
        }
        step.name != StepName::Lock && (step.at >= lock.at || step.name == StepName::ScreenOff)
    });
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
                enabled: true,
                warn: None,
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
        assert_eq!(clock.next().map(|(_, due)| due), None);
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

        assert_eq!(clock.next().map(|(_, due)| due), Some(start + secs(10)));
        clock.advance(start + secs(10));
        assert_eq!(clock.next().map(|(_, due)| due), Some(start + secs(20)));
        clock.advance(start + secs(20));
        assert_eq!(clock.next().map(|(_, due)| due), None);
    }

    #[test]
    fn a_time_too_long_to_represent_never_comes() {
        let start = Instant::now();
        let mut clock = Clock::new(vec![Step {
            name: StepName::Lock,
            at: Duration::MAX,
            enabled: true,
            warn: None,
        }]);
        clock.idle(start);

        assert_eq!(clock.next().map(|(_, due)| due), None);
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

        assert_eq!(clock.next().map(|(_, due)| due), None);
        assert_eq!(clock.advance(start + secs(1000)), []);
    }

    #[test]
    fn a_restart_counts_from_now_without_new_input() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        clock.advance(start + secs(10));
        assert_eq!(clock.restart(false, start + secs(15)), [name("dim")]);
        assert_eq!(clock.next().map(|(_, due)| due), Some(start + secs(25)));
    }

    #[test]
    fn a_restart_while_in_use_waits_for_idleness() {
        let start = Instant::now();
        let mut clock = idle_clock(&[("dim", 10)], start);

        clock.active(false);
        clock.restart(false, start + secs(5));
        assert_eq!(clock.next().map(|(_, due)| due), None);
        clock.idle(start + secs(8));
        assert_eq!(clock.next().map(|(_, due)| due), Some(start + secs(18)));
    }
}
