//! What Stasis uses when there is neither a config that works nor a copy of
//! one: it locks the screen, and nothing else.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{self, Config};
use crate::notify::{Lasts, Notification};

/// Those that run until you unlock, which is how Stasis knows.
const LOCKERS: [&str; 3] = ["hyprlock", "swaylock", "gtklock"];

/// The first locker that is there to use. Newer versions of hyprlock refuse to
/// lock without a config of their own, so without one the others come first.
pub fn locker() -> Option<&'static str> {
    let mut lockers = LOCKERS;
    if !hyprlock_has_config() {
        lockers.rotate_left(1);
    }
    first_in(&std::env::var_os("PATH")?, lockers)
}

fn hyprlock_has_config() -> bool {
    let name = "hypr/hyprlock.conf";
    let own = config::folder("XDG_CONFIG_HOME", ".config").map(|own| own.with_file_name(name));
    own.is_ok_and(|own| own.exists()) || Path::new("/etc/xdg").join(name).exists()
}

fn first_in(path: &OsStr, lockers: [&'static str; 3]) -> Option<&'static str> {
    let folders: Vec<_> = std::env::split_paths(path).collect();
    let runs = |name: &&str| {
        folders.iter().any(|folder| {
            let file = fs::metadata(folder.join(name));
            file.is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
        })
    };
    lockers.into_iter().find(runs)
}

/// Writes a first config for a new user, and returns where. `None` if there is
/// a file already, whatever is in it.
pub fn write(locker: Option<&str>) -> Result<Option<PathBuf>, String> {
    let path = config::path()?;
    let explain = |error| format!("{}: {error}", path.display());
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(explain)?;
    }
    let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(None),
        file => file.map_err(explain)?,
    };
    if let Err(error) = file.write_all(text(locker).as_bytes()) {
        // Half a config would only be in the way of the next try.
        let _ = fs::remove_file(&path);
        return Err(explain(error));
    }
    Ok(Some(path))
}

fn text(locker: Option<&str>) -> String {
    let (note, off) = match locker {
        Some(_) => (String::new(), ""),
        None => (
            format!(
                "// Nothing locks the screen yet, as Stasis found none of these: {}.\n\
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

/// Only the presence of the old file matters. Its contents belong to 1.7.
pub fn migration(path: &Path) -> Option<Notification> {
    path.with_extension("rune").is_file().then(|| Notification {
        title: "Stasis no longer reads stasis.rune".into(),
        body: format!(
            "Your old file is untouched. Your new config is at {}",
            path.display()
        ),
        icon: config::Notifications::default().icon,
        lasts: Lasts::UntilClosed,
    })
}

/// What to do after a first config was written without a locker.
pub fn no_locker_yet(path: &Path) -> String {
    format!(
        "Stasis found none of these: {}. Install one, write its name in {}, remove the \"!\" there, and run: stasis reload",
        LOCKERS.join(", "),
        path.display()
    )
}

/// What to say if nothing can lock the screen.
pub fn no_locker() -> String {
    format!(
        "lock: the screen won't lock, as none of these is in PATH: {}. Install one, or write its \
         full path in your config, and run: stasis reload",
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
        let first = || first_in(&path, LOCKERS);
        assert_eq!(first(), None);
        add("a/gtklock", 0o755);
        add("a/hyprlock", 0o644);
        fs::create_dir_all(folder.join("b/hyprlock")).unwrap();
        let mut found = vec![first()];
        add("b/swaylock", 0o755);
        found.push(first());
        add("a/hyprlock", 0o755);
        found.push(first());
        fs::remove_dir_all(&folder).unwrap();
        let expected = ["gtklock", "swaylock", "hyprlock"];
        assert_eq!(found, expected.map(Some));
    }

    #[test]
    fn only_an_old_file_next_to_the_new_one_counts() {
        let folder = std::env::temp_dir().join(format!("stasis-{}-rune", std::process::id()));
        let path = folder.join("stasis.kugi");
        let old = folder.join("stasis.rune");
        fs::create_dir_all(&old).unwrap();
        assert!(migration(&path).is_none());
        fs::remove_dir(&old).unwrap();
        assert!(migration(&path).is_none());
        fs::write(&old, "").unwrap();
        assert!(migration(&path).is_some());
        fs::remove_dir_all(folder).unwrap();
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
