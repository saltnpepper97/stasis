//! A copy of the last config that loaded, for when the next one has a mistake
//! as Stasis starts. Without it, a typo would leave a computer that never
//! locks.

use std::fs::{self, File};
use std::io::{Error, Write};
use std::path::Path;

use crate::config::{self, Config};

/// Keeps a copy of a config that loaded. The profiles and every included file
/// are worked out already, so it needs nothing else.
pub fn save(config: &Config) {
    let saved = config::folder("XDG_STATE_HOME", ".local/state")
        .map_err(Error::other)
        .and_then(|folder| write(config, &folder));
    if let Err(error) = saved {
        eprintln!("config: couldn't save a copy for when the next one has a mistake: {error}");
    }
}

/// The copy, if there is one that this version can read.
pub fn load() -> Option<Config> {
    let folder = config::folder("XDG_STATE_HOME", ".local/state").ok()?;
    let copy = fs::read(folder.join(NAME)).ok()?;
    serde_json::from_slice(&copy).ok()
}

const NAME: &str = "last-config.json";

fn write(config: &Config, folder: &Path) -> Result<(), Error> {
    let copy = serde_json::to_vec(config)?;
    let path = folder.join(NAME);
    if fs::read(&path).is_ok_and(|old| old == copy) {
        return Ok(());
    }
    fs::create_dir_all(folder)?;
    // Losing power halfway must not leave half a copy.
    let unfinished = folder.join("last-config.new");
    let mut file = File::create(&unfinished)?;
    file.write_all(&copy)?;
    file.sync_all()?;
    fs::rename(unfinished, path)
}
