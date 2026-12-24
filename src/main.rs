use std::process::ExitCode;

fn main() -> ExitCode {
    match stasis::daemon::start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("stasis: {error}");
            ExitCode::FAILURE
        }
    }
}
