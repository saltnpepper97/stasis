//! What Stasis has to say while it runs.

/// Writes a line to the log. Unlike `eprintln!`, it doesn't panic once nobody
/// reads the log any more: the screen still has to lock.
macro_rules! log {
    ($($line:tt)*) => {{
        use std::io::Write;
        // There is nowhere left to say that this failed.
        let _ = writeln!(std::io::stderr(), $($line)*);
    }};
}
