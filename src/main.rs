use std::io::Write;
use std::process::ExitCode;

use stasis::cli::{self, Command};
use stasis::daemon;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let result = match cli::parse(&args) {
        Ok(Command::Start { config }) => daemon::start(config).map_err(|error| error.to_string()),
        Ok(Command::Watch { waybar }) => cli::watch(waybar),
        Ok(Command::Check { file }) => cli::check(file.as_deref()).map(print),
        Ok(command) => cli::ask(&command).map(print),
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The exit code says it too.
            let _ = writeln!(std::io::stderr(), "stasis: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print(text: String) {
    if text.is_empty() {
        return;
    }
    // Nobody has to read it to the end, as with `stasis info | head -1`.
    let _ = writeln!(std::io::stdout(), "{text}");
}
