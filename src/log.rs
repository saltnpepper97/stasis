//! What Stasis has to say while it runs.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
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

/// A connection error includes the address from the environment. A reply
/// can contain anything the other program sent.
pub fn bus_error(error: &zbus::Error) -> &str {
    match error {
        zbus::Error::Address(_) => "invalid bus address",
        zbus::Error::MethodError(name, ..) => name.as_str(),
        _ => error.description().unwrap_or("no answer"),
    }
}

// At most 500 KiB of text, even if every line is as long as it can be.
const KEEP: usize = 500;
const LONGEST: usize = 1024;

pub fn recent() -> Vec<String> {
    LINES.with_borrow(|lines| lines.iter().map(ToString::to_string).collect())
}

/// Stop formatting as soon as the line is full. A step name can be as long
/// as the config, and can even have line breaks in it.
#[derive(Default)]
struct Line(String);

impl fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            let c = if c.is_control() { ' ' } else { c };
            if self.0.len() + c.len_utf8() > LONGEST {
                return Err(fmt::Error);
            }
            self.0.push(c);
        }
        Ok(())
    }
}

pub fn write(message: fmt::Arguments<'_>) {
    let mut line = Line::default();
    // A long line still has a useful beginning.
    let _ = fmt::write(&mut line, message);
    // There is nowhere left to say that this failed.
    let _ = writeln!(std::io::stderr(), "{}", line.0);
    remember(line.0);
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
            crate::log::write(format_args!($($line)*));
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
    fn even_a_long_message_fits_on_one_line() {
        let mut line = Line::default();
        let text = "é".repeat(1024);
        let _ = fmt::write(&mut line, format_args!("a\nb{text}"));
        assert_eq!(line.0, format!("a b{}", "é".repeat(510)));
    }
}
