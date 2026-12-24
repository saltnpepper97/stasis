//! Puts times and steps into words.

use std::time::Duration;

/// All steps in one line, in the order given.
pub fn show_steps<'a>(steps: impl Iterator<Item = (&'a str, Duration)>) -> String {
    let steps: Vec<_> = steps
        .map(|(name, at)| format!("{name} at {}", show_time(at)))
        .collect();
    if steps.is_empty() {
        "none".into()
    } else {
        steps.join(" → ")
    }
}

/// Shows the two largest units, such as `3m 20s`. Rounds up, so a step that is
/// still to come is never 0 seconds away.
pub fn show_time(time: Duration) -> String {
    let seconds = time.as_millis().div_ceil(1000);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (h, m, s) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, 0, _) => format!("{h}h"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}
