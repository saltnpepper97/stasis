//! What Stasis has to say while it runs.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::Write;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
}

// Stasis runs on one thread.
thread_local! {
    static LINES: RefCell<VecDeque<Box<str>>> = const { RefCell::new(VecDeque::new()) };
    static LEVEL: Cell<Level> = const { Cell::new(Level::Info) };
}

pub fn set(level: Level) {
    LEVEL.set(level);
}

pub fn enabled(level: Level) -> bool {
    level <= LEVEL.get()
}

// At most 500 KiB of text, even if every line is as long as it can be.
const KEEP: usize = 500;
const LONGEST: usize = 1024;

pub fn recent() -> Vec<String> {
    LINES.with_borrow(|lines| lines.iter().map(ToString::to_string).collect())
}

/// Writes a message, which can have several lines, such as a config mistake.
pub fn write(message: &str) {
    for line in message.lines() {
        let line = short(line);
        // There is nowhere left to say that this failed.
        let _ = writeln!(std::io::stderr(), "{line}");
        remember(line);
    }
}

/// Other programs can send any text.
fn short(line: &str) -> String {
    let mut short = String::new();
    for c in line.chars() {
        if short.len() + c.len_utf8() > LONGEST {
            break;
        }
        short.push(if c.is_control() { ' ' } else { c });
    }
    short
}

fn remember(line: String) {
    LINES.with_borrow_mut(|lines| {
        if lines.len() == KEEP {
            lines.pop_front();
        }
        lines.push_back(line.into_boxed_str());
    });
}

/// Unlike `eprintln!`, this doesn't panic once nobody reads the log any
/// more: the screen still has to lock.
macro_rules! log {
    ($level:ident, $($line:tt)*) => {{
        if crate::log::enabled(crate::log::Level::$level) {
            crate::log::write(&format!($($line)*));
        }
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_500_lines_stay_in_order() {
        for n in 0..510 {
            remember(n.to_string());
        }
        let expected: Vec<_> = (10..510).map(|n| n.to_string()).collect();
        assert_eq!(recent(), expected);
    }

    #[test]
    fn a_line_stays_short_and_harmless() {
        assert_eq!(short("a\x1b[31mb"), "a [31mb");
        let long = short(&format!("a{}", "é".repeat(LONGEST)));
        assert_eq!(long, format!("a{}", "é".repeat(511)));
    }
}
