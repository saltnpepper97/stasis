//! What Stasis has to say while it runs.

use std::cell::Cell;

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

/// Writes a line to the log. Unlike `eprintln!`, it doesn't panic once nobody
/// reads the log any more: the screen still has to lock.
macro_rules! log {
    ($level:ident, $($line:tt)*) => {{
        if crate::log::enabled(crate::log::Level::$level) {
            use std::io::Write;
            // There is nowhere left to say that this failed.
            let _ = writeln!(std::io::stderr(), $($line)*);
        }
    }};
}
