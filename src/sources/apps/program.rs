//! What an app that doesn't give its name is called.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use tokio::sync::oneshot;
use zbus::Connection;

use crate::sources::bus::{BUS, BUS_PATH};

/// The id of a Flatpak app, or else the name of the program.
pub async fn name(bus: &Connection, client: &str) -> Option<String> {
    let ask = (client,);
    let reply = bus
        .call_method(
            Some(BUS),
            BUS_PATH,
            Some(BUS),
            "GetConnectionUnixProcessID",
            &ask,
        )
        .await;
    // It may be gone already, and then its request ends too.
    let id: u32 = reply.ok()?.body().deserialize().ok()?;
    let process = Path::new("/proc").join(id.to_string());
    // The app decides what is there, so reading it may take forever. Neither the
    // lock nor the end of Stasis may wait for this thread.
    let (sender, name) = oneshot::channel();
    std::thread::spawn(move || sender.send(name_in(&process)));
    name.await.ok()?
}

fn name_in(process: &Path) -> Option<String> {
    // Flatpak apps talk to the bus through a helper, which has the same file.
    let flatpak = read(&process.join("root/.flatpak-info")).and_then(|info| {
        let lines = info.lines().skip_while(|line| *line != "[Application]");
        let mut section = lines.skip(1).take_while(|line| !line.starts_with('['));
        section.find_map(|line| line.strip_prefix("name=").map(str::to_owned))
    });
    flatpak.or_else(|| Some(read(&process.join("comm"))?.trim_end().to_owned()))
}

/// The start of a file. The app may have made it, so it can be anything, and
/// reading a pipe or a device could take forever.
fn read(path: &Path) -> Option<String> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut start = Vec::new();
    let file = File::open(path).ok()?;
    file.take(16 * 1024).read_to_end(&mut start).ok()?;
    Some(String::from_utf8_lossy(&start).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flatpak_app_has_its_id_as_its_name() {
        let process = std::env::temp_dir().join(format!("stasis-{}-program", std::process::id()));
        std::fs::create_dir_all(process.join("root")).unwrap();
        let name = |file: &str, text: &str| {
            std::fs::write(process.join(file), text).unwrap();
            name_in(&process)
        };
        assert_eq!(name_in(&process), None);
        assert_eq!(
            name("comm", "xdg-dbus-proxy\n"),
            Some("xdg-dbus-proxy".into())
        );
        let info = "[Instance]\nname=no\n[Application]\nname=org.mozilla.firefox\n";
        let name = name("root/.flatpak-info", info);
        assert_eq!(name, Some("org.mozilla.firefox".into()));

        // This has no name, and the next section is about something else.
        let info = "[Application]\nruntime=x\n[Extra]\nname=no\n";
        std::fs::write(process.join("root/.flatpak-info"), info).unwrap();
        assert_eq!(name_in(&process), Some("xdg-dbus-proxy".into()));
        std::fs::remove_dir_all(&process).unwrap();
    }

    #[test]
    fn an_odd_file_does_not_hold_up_stasis() {
        let process = std::env::temp_dir().join(format!("stasis-{}-odd", std::process::id()));
        std::fs::create_dir_all(process.join("root")).unwrap();
        std::fs::write(process.join("comm"), "odd\n").unwrap();
        let pipe = process.join("root/.flatpak-info");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let (sender, name) = std::sync::mpsc::channel();
        let folder = process.clone();
        std::thread::spawn(move || sender.send(name_in(&folder)));
        let name = name.recv_timeout(std::time::Duration::from_secs(5));
        std::fs::remove_dir_all(&process).unwrap();
        assert_eq!(name, Ok(Some("odd".into())));
    }
}
