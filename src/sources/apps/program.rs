//! What an app that doesn't give its name is called.

use std::path::Path;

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
    name_in(&Path::new("/proc").join(id.to_string()))
}

fn name_in(process: &Path) -> Option<String> {
    let read = |path| std::fs::read_to_string(process.join(path)).ok();
    // Flatpak apps talk to the bus through a helper, which has the same file.
    let flatpak = read("root/.flatpak-info").and_then(|info| {
        let mut lines = info.lines().skip_while(|line| *line != "[Application]");
        lines.find_map(|line| line.strip_prefix("name=").map(str::to_owned))
    });
    flatpak.or_else(|| Some(read("comm")?.trim_end().to_owned()))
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
        std::fs::remove_dir_all(&process).unwrap();
        assert_eq!(name, Some("org.mozilla.firefox".into()));
    }
}
