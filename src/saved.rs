//! A copy of the last config that loaded, for when the next one has a mistake
//! as Stasis starts. Without it, a typo would leave a computer that never
//! locks.

use std::fs::{self, OpenOptions};
use std::io::{Error, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{self, Config};

/// Goes up when a copy means something else than before. An older one could
/// otherwise load without its lock command.
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Copy<C> {
    v: u32,
    config: C,
}

/// Keeps a copy of a config that loaded. The profiles and every included file
/// are worked out already, so it needs nothing else. `file` is where it came
/// from, if that isn't the usual place. Each has a copy of its own.
pub fn save(config: &Config, file: Option<&str>) {
    // Going back to a config without steps would leave the screen unlocked,
    // where a first config could lock it.
    if config.is_empty() {
        return;
    }
    let saved = path(file).and_then(|path| {
        write(config, &path).map_err(|error| format!("{}: {error}", path.display()))
    });
    if let Err(error) = saved {
        log!(
            Warn,
            "config: couldn't save a copy for when the next one has a mistake: {error}"
        );
    }
}

/// The copy, if there is one that this version can read.
pub fn load(file: Option<&str>) -> Option<Config> {
    let read = path(file)
        .and_then(|path| read(&path).map_err(|error| format!("{}: {error}", path.display())));
    read.unwrap_or_else(|error| {
        log!(
            Warn,
            "config: can't use the copy of the last one that worked: {error}"
        );
        None
    })
}

fn path(file: Option<&str>) -> Result<PathBuf, String> {
    let folder = config::folder("XDG_STATE_HOME", ".local/state")?;
    let Some(file) = file else {
        return Ok(folder.join("last-config.json"));
    };
    let file = std::path::absolute(file).map_err(|error| format!("{file}: {error}"))?;
    Ok(folder.join(name_for(&file)))
}

/// A different name for each path.
fn name_for(file: &Path) -> String {
    let file = file.to_string_lossy();
    let file = file.replace('%', "%25").replace('/', "%2F");
    format!("last-config-{file}.json")
}

fn read(path: &Path) -> Result<Option<Config>, Error> {
    let copy = match fs::read(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        copy => copy?,
    };
    let copy: Copy<Config> = serde_json::from_slice(&copy)?;
    if copy.v != VERSION {
        return Err(Error::other("it's from another version of Stasis"));
    }
    Ok(Some(copy.config))
}

fn write(config: &Config, path: &Path) -> Result<(), Error> {
    let copy = serde_json::to_vec(&Copy { v: VERSION, config })?;
    if fs::read(path).is_ok_and(|old| old == copy) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    // Losing power halfway must not leave half a copy.
    let unfinished = path.with_extension("new");
    if let Err(error) = fs::remove_file(&unfinished)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(error);
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        // The config may be private, as commands can hold secrets.
        .mode(0o600)
        .open(&unfinished)?;
    file.write_all(&copy)?;
    file.sync_all()?;
    fs::rename(unfinished, path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// Runs a test in a folder of its own.
    fn in_folder(name: &str, test: impl FnOnce(&Path)) {
        let folder = std::env::temp_dir().join(format!("stasis-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        test(&folder);
        fs::remove_dir_all(&folder).unwrap();
    }

    fn some_config(folder: &Path) -> Config {
        let file = folder.join("stasis.kugi");
        let text = r#":: version 1
step "a \"b\"" { at 5m, run "a", resume "b", warn { before 9s, message "w", icon "i" } }
lock { at 5m, run "c", resume "d", enabled false }
suspend { at 6m }
screen-off { at 5m, run "e" }
sleep { lock-first false, before "f", after "g" }
notifications { resume false, icon "j" }
log "debug"
run-on { start "true", ac "echo ac", battery "echo battery" }
on-battery { lock { at 1m, enabled true } }
profile "tv" { inherit false, sleep { before "h" } }
"#;
        fs::write(&file, text).unwrap();
        config::load(file.to_str().unwrap()).unwrap()
    }

    #[test]
    fn different_files_never_share_a_copy() {
        let name = |file: &str| name_for(Path::new(file));
        assert_eq!(name("/a/b.kugi"), "last-config-%2Fa%2Fb.kugi.json");
        assert_ne!(name("/a/b"), name("/a%2Fb"));
    }

    #[test]
    fn a_copy_keeps_every_setting_to_itself() {
        in_folder("saved", |folder| {
            let config = some_config(folder);
            let path = folder.join("state/last-config.json");
            assert_eq!(read(&path).unwrap(), None);
            write(&config, &path).unwrap();
            assert_eq!(read(&path).unwrap(), Some(config));
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        });
    }

    #[test]
    fn a_copy_from_before_newer_settings_still_works() {
        in_folder("before", |folder| {
            let path = folder.join("last-config.json");
            write(&some_config(folder), &path).unwrap();
            let now = fs::read_to_string(&path).unwrap();
            let without_games = now
                .replace(r#","games":true,"extra_games":[]"#, "")
                .replace(r#","games":[]"#, "");
            assert!(!without_games.contains("games"));
            fs::write(&path, &without_games).unwrap();
            let config = read(&path).unwrap().unwrap();
            assert!(config.settings(&Default::default()).keep_awake.games);
            // Empty commands weren't mistakes yet.
            fs::write(&path, now.replace(r#""start":"true""#, r#""start":"""#)).unwrap();
            assert!(read(&path).unwrap().is_some());
            let before = without_games
                .replace(r#","log":"debug""#, "")
                .replace(r#","log":"info""#, "")
                .replace(
                    r#","run_on":{"start":"true","ac":"echo ac","battery":"echo battery"}"#,
                    "",
                )
                .replace(r#","run_on":{"start":null,"ac":null,"battery":null}"#, "")
                .replace(r#","notifications":{"resume":false,"icon":"j"}"#, "")
                .replace(r#","notifications":{"resume":true,"icon":"stasis"}"#, "");
            assert!(!before.contains("run_on") && !before.contains("log"));
            // The one in between had no apps, media or gamepads yet.
            let between = before
                .replace(r#","gamepad":true"#, "")
                .replace(r#","apps":[],"media":true}"#, "}")
                .replace(r#","no_suspend":{"apps":[],"media":[]}"#, "")
                .replace(r#","ignore":{"media":[],"remote_media":true}"#, "");
            for new in ["apps", "media", "ignore", "gamepad"] {
                assert!(!between.contains(new), "{between}");
            }
            fs::write(&path, &between).unwrap();
            let config = read(&path).unwrap().unwrap();
            assert!(config.settings(&Default::default()).keep_awake.gamepad);
            let before = between.replace(r#","keep_awake":{"inhibitors":true}"#, "");
            assert!(!before.contains("notifications"), "{before}");
            assert!(!before.contains("keep_awake"), "{before}");
            fs::write(&path, before).unwrap();
            let config = read(&path).unwrap().unwrap();
            let settings = config.settings(&Default::default());
            assert!(settings.notifications.resume && settings.keep_awake.media);
            assert_eq!(settings.log, config::Level::Info);
            assert_eq!(settings.run_on, Default::default());
        });
    }

    #[test]
    fn a_copy_that_may_mean_something_else_is_not_used() {
        in_folder("strange", |folder| {
            let path = folder.join("last-config.json");
            write(&some_config(folder), &path).unwrap();
            let good = fs::read_to_string(&path).unwrap();
            for strange in [
                String::new(),
                good[..good.len() / 2].into(),
                good.replace("\"v\":1", "\"v\":2"),
                good.replace("\"run\"", "\"command\""),
            ] {
                assert_ne!(strange, good);
                fs::write(&path, &strange).unwrap();
                assert!(read(&path).is_err(), "{strange}");
            }
        });
    }

    #[test]
    fn an_unfinished_copy_leaves_the_last_one_alone() {
        in_folder("unfinished", |folder| {
            let config = some_config(folder);
            let path = folder.join("last-config.json");
            fs::write(&path, "old").unwrap();
            fs::create_dir(folder.join("last-config.new")).unwrap();
            assert!(write(&config, &path).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"old");

            fs::remove_dir(folder.join("last-config.new")).unwrap();
            fs::write(folder.join("last-config.new"), "half").unwrap();
            write(&config, &path).unwrap();
            assert_eq!(read(&path).unwrap(), Some(config));
        });
    }
}
