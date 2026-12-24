//! What Stasis uses when there is neither a config that works nor a copy of
//! one: it locks the screen, and nothing else.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Error, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::{self, Config};

/// Those that run until you unlock, which is how Stasis knows.
const LOCKERS: [&str; 3] = ["hyprlock", "swaylock", "gtklock"];

/// The first locker that is installed.
pub fn locker() -> Option<&'static str> {
    locker_in(&std::env::var_os("PATH")?)
}

fn locker_in(path: &OsStr) -> Option<&'static str> {
    let folders: Vec<_> = std::env::split_paths(path).collect();
    let runs = |name: &&str| {
        folders.iter().any(|folder| {
            let file = fs::metadata(folder.join(name));
            file.is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
        })
    };
    LOCKERS.into_iter().find(runs)
}

/// Writes a first config for a new user, and returns where. Fails if there is
/// a file already, whatever is in it.
pub fn write(locker: Option<&str>) -> Result<PathBuf, Error> {
    let path = config::path().map_err(Error::other)?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(text(locker).as_bytes())?;
    Ok(path)
}

fn text(locker: Option<&str>) -> String {
    let (note, off) = match locker {
        Some(_) => (String::new(), ""),
        None => (
            format!(
                "// Nothing locks the screen yet, as none of these is installed: {}.\n\
                 // Install one, write its name here and remove the \"!\".\n",
                LOCKERS.join(", ")
            ),
            "! ",
        ),
    };
    let locker = locker.unwrap_or(LOCKERS[0]);
    format!(
        "\
:: version 1

// Stasis wrote this file, as there was none. It is yours to change.
// Times count from the moment you stop using the computer.
// To use your changes, run: stasis reload

{note}{off}lock {{
  at 5m
  run \"{locker}\"
}}
"
    )
}

/// The same settings, for when the file has a mistake or can't be written.
pub fn config(locker: Option<&str>) -> Config {
    Config::only_lock(Duration::from_secs(300), locker)
}

/// What to say if nothing can lock the screen.
pub fn no_locker() -> String {
    format!(
        "lock: the screen won't lock, as none of these is installed: {}. Install one, add it to \
         your config and run: stasis reload",
        LOCKERS.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_locker_that_can_run_is_used() {
        let folder = std::env::temp_dir().join(format!("stasis-{}-lockers", std::process::id()));
        let add = |place: &str, mode| {
            let file = folder.join(place);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        };
        let path = std::env::join_paths([folder.join("a"), folder.join("b")]).unwrap();
        assert_eq!(locker_in(&path), None);
        add("a/gtklock", 0o755);
        add("a/hyprlock", 0o644);
        fs::create_dir_all(folder.join("b/hyprlock")).unwrap();
        let only_gtklock = locker_in(&path);
        add("b/swaylock", 0o755);
        let better = locker_in(&path);
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!((only_gtklock, better), (Some("gtklock"), Some("swaylock")));
    }

    #[test]
    fn the_written_config_has_the_same_settings() {
        for locker in [Some("swaylock"), None] {
            let path = std::env::temp_dir().join(format!("stasis-{}-first", std::process::id()));
            fs::write(&path, text(locker)).unwrap();
            let loaded = config::load(path.to_str().unwrap());
            fs::remove_file(&path).unwrap();
            assert_eq!(loaded.unwrap(), config(locker));
        }
    }
}
