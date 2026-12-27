//! How to recognise a game. Nothing here looks at the computer.

use std::path::{Path, PathBuf};

use crate::pattern;

#[derive(Clone, Debug)]
pub struct Game {
    pub name: String,
    pub launcher: &'static str,
    id: String,
    program: PathBuf,
}

impl Game {
    pub fn same(&self, other: &Self) -> bool {
        if self.launcher == other.launcher && self.id.eq_ignore_ascii_case(&other.id) {
            return true;
        }
        // An extra window can also belong to a game we already found.
        let window = |game: &Self| game.launcher == "Extra games" && game.program.is_relative();
        (window(self) || window(other))
            && basename(&self.program).eq_ignore_ascii_case(basename(&other.program))
    }

    pub fn matches(&self, patterns: &[String]) -> bool {
        let app = if self.launcher == "Steam" {
            format!("steam_app_{}", self.id)
        } else {
            String::new()
        };
        fits(
            patterns,
            &self.program,
            &[&self.name, &self.id, self.launcher, &app],
        )
    }
}

fn folder<'a>(rule: &str, program: &'a Path) -> Option<&'a Path> {
    let rule = rule.trim_end_matches('/');
    let rule = if rule.is_empty() { "/" } else { rule };
    program
        .ancestors()
        .skip(1)
        .find(|path| pattern::matches(rule, &path.to_string_lossy()))
}

fn fits(patterns: &[String], program: &Path, names: &[&str]) -> bool {
    patterns.iter().any(|rule| {
        if rule.starts_with('/') {
            return folder(rule, program).is_some();
        }
        let matches = |name: &str| !name.is_empty() && pattern::matches(rule, name);
        let file = basename(program);
        matches(file)
            || matches(file.trim_end_matches(".exe"))
            || names.iter().any(|name| matches(name))
    })
}

fn basename(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

fn steam(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u64>().is_ok_and(|n| n > 0)
}

pub fn window(app: &str, extra: &[String]) -> Option<Game> {
    if app.is_empty() || helper(app) || app.contains('/') {
        return None;
    }
    let (launcher, id) = if let Some(id) = app.strip_prefix("steam_app_").filter(|id| steam(id)) {
        ("Steam", id)
    } else if fits(extra, Path::new(app), &[]) {
        ("Extra games", app)
    } else {
        return None;
    };
    Some(Game {
        name: app.into(),
        launcher,
        id: id.into(),
        program: app.into(),
    })
}

#[derive(serde::Deserialize)]
pub struct Receipt {
    classification: String,
    title: String,
    #[serde(default)]
    id: u64,
}

/// Only borrowed for the decision. Neither file goes into the watch.
pub struct Process<'a> {
    pub exe: &'a Path,
    pub cwd: &'a Path,
    pub args: &'a [u8],
    pub env: &'a [u8],
}

fn fields(bytes: &[u8]) -> impl Iterator<Item = &str> + Clone {
    bytes
        .split(|b| *b == 0)
        .map(|field| std::str::from_utf8(field).unwrap_or_default())
}

impl Process<'_> {
    fn value(&self, key: &str) -> Option<&str> {
        fields(self.env).find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
    }

    pub fn game(
        &self,
        extra: &[String],
        receipt: impl FnOnce(&Path) -> Option<Receipt>,
    ) -> Option<Game> {
        let mut args = fields(self.args);
        let first = args.next()?;
        let exe = basename(self.exe).to_ascii_lowercase();
        if helper(&exe) || helper(first.rsplit(['/', '\\']).next()?) {
            return None;
        }
        let mut program = self.exe.to_owned();
        let next = args
            .clone()
            .next()
            .filter(|arg| !arg.is_empty() && !arg.starts_with('-'));
        if exe.starts_with("wine") {
            let target = [Some(first), next]
                .into_iter()
                .flatten()
                .find(|arg| arg.to_ascii_lowercase().ends_with(".exe"))?;
            let path = target.replace('\\', "/");
            if path.to_ascii_lowercase().starts_with("c:/windows/") {
                return None;
            }
            program = match path.get(..3) {
                Some("Z:/" | "z:/") => PathBuf::from(&path[2..]),
                Some("C:/" | "c:/") if self.value("WINEPREFIX").is_some() => {
                    Path::new(self.value("WINEPREFIX")?)
                        .join("drive_c")
                        .join(&path[3..])
                }
                _ => self.cwd.join(path),
            };
        } else if matches!(
            exe.as_str(),
            "bash" | "sh" | "dash" | "zsh" | "python" | "python3" | "python2" | "perl" | "ruby"
        ) || exe.starts_with("python3.")
        {
            program = self.cwd.join(next?);
        }
        let file = basename(&program);
        if file.is_empty() || helper(file) {
            return None;
        }
        let make = |launcher, id: &str, name: &str| Game {
            launcher,
            id: if id.is_empty() { name } else { id }.into(),
            name: if name.is_empty() { file } else { name }.into(),
            program: program.clone(),
        };
        // Itch also runs tools through umu.
        if self.value("ITCHIO_APP").is_some() {
            let game = receipt(&program)?;
            let id = if game.id == 0 {
                String::new()
            } else {
                game.id.to_string()
            };
            return (game.classification == "game" && !game.title.is_empty())
                .then(|| make("Itch", &id, &game.title));
        }
        if matches!(exe.as_str(), "java" | "javaw" | "java.exe" | "javaw.exe") {
            if args
                .clone()
                .any(|arg| arg == "org.prismlauncher.EntryPoint")
                && let Some(id) = self.value("INST_ID")
            {
                return Some(make("Prism", id, self.value("INST_NAME").unwrap_or(id)));
            }
            let option = |key| {
                let mut rest = args.clone().skip_while(|arg| *arg != key);
                rest.nth(1)
                    .filter(|arg| !arg.is_empty() && !arg.starts_with('-'))
            };
            let legacy = args
                .clone()
                .any(|arg| arg.rsplit('.').next() == Some("LegacyMCLauncher"));
            if legacy || option("--gameDir").is_some() && option("--assetsDir").is_some() {
                let dir = self.cwd.join(option("--gameDir").unwrap_or("."));
                let instance = if basename(&dir) == ".minecraft" {
                    dir.parent()?
                } else {
                    &dir
                };
                let mut game = make(
                    "ATLauncher",
                    &instance.to_string_lossy(),
                    basename(instance),
                );
                game.program = dir.join(file);
                return Some(game);
            }
            return None;
        }
        let parent = program
            .ancestors()
            .find(|path| path.parent().is_some_and(|p| basename(p) == "common"))
            .or_else(|| program.parent())?;
        let name = basename(parent);
        if let Some(id) = self.value("SteamAppId").filter(|id| steam(id)) {
            // Proton's own programs run from its folder, not from the game's.
            let folder = self.value("STEAM_COMPAT_INSTALL_PATH").map(Path::new);
            let installed = folder.map(basename).filter(|name| !name.is_empty());
            Some(make("Steam", id, installed.unwrap_or(name)))
        } else if let Some(id) = self.value("LUTRIS_GAME_UUID") {
            Some(make("Lutris", id, self.value("GAME_NAME").unwrap_or(name)))
        } else if let Some(id) = self.value("HEROIC_APP_NAME") {
            Some(make("Heroic", id, name))
        } else if let Some(id) = self.value("UMU_ID") {
            Some(make("umu", id, name))
        } else {
            // One bottle can start several programs.
            if let Some(dir) = extra
                .iter()
                .filter(|rule| rule.starts_with('/'))
                .find_map(|rule| folder(rule, &program))
            {
                return Some(make("Extra games", &dir.to_string_lossy(), file));
            }
            fits(extra, &program, &[]).then(|| make("Extra games", file, file))
        }
    }
}

fn helper(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let name = lower.trim_end_matches(".exe");
    matches!(
        name,
        "steam"
            | "steamwebhelper"
            | "steamservice"
            | "lutris"
            | "heroic"
            | "bottles"
            | "bottles-cli"
            | "prismlauncher"
            | "atlauncher"
            | "itch"
            | "butler"
            | "reaper"
            | "steam-launch-wrapper"
            | "gameoverlayui"
            | "gamemoderun"
            | "mangohud"
            | "faugus-launcher"
            | "umu-run"
            | "umu"
            | "proton"
            | "wineserver"
            | "wineserver64"
            | "wineboot"
            | "services"
            | "explorer"
            | "winedevice"
            | "rundll32"
            | "conhost"
            | "rpcss"
            | "svchost"
            | "plugplay"
            | "wineconsole"
            | "xalia"
            | "firefox"
            | "firefox-bin"
            | "firefox-esr"
            | "librewolf"
            | "chromium"
            | "chromium-browser"
            | "chrome"
            | "google-chrome"
            | "google-chrome-stable"
            | "brave"
            | "brave-browser"
            | "vivaldi"
            | "msedge"
            | "opera"
            | "zen"
            | "foot"
            | "footclient"
            | "kitty"
            | "alacritty"
            | "wezterm"
            | "wezterm-gui"
            | "konsole"
            | "xterm"
            | "gnome-terminal"
            | "gnome-terminal-server"
            | "ghostty"
            | "xfce4-terminal"
            | "tilix"
            | "urxvt"
            | "kgx"
    ) || name.starts_with("pressure-vessel")
        || name.starts_with("steam-runtime-")
        || name.starts_with("srt-")
        || name.starts_with("pv-")
        || name.starts_with("fossilize")
        || name.starts_with("gamescope")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(exe: &str, args: &str, env: &str) -> Option<Game> {
        let line = format!("{exe}\0{args}");
        Process {
            exe: Path::new(exe),
            cwd: Path::new("/games/Old"),
            args: line.as_bytes(),
            env: env.as_bytes(),
        }
        .game(&[], |_| None)
    }

    /// As Proton starts them, with a game on another drive.
    #[test]
    fn a_proton_game_has_its_own_name_and_not_that_of_a_helper() {
        let common = "/home/me/.local/share/Steam/steamapps/common";
        let exe = format!("{common}/Proton - Experimental/files/lib/wine/wine64-preloader");
        let env = "SteamAppId=3341650\0STEAM_COMPAT_INSTALL_PATH=/mnt/steamapps/common/PIGFACE";
        let find = |program: &str| {
            Process {
                exe: Path::new(&exe),
                cwd: Path::new("/mnt/steamapps/common/PIGFACE"),
                args: program.as_bytes(),
                env: env.as_bytes(),
            }
            .game(&[], |_| None)
        };
        let proton = r"\\?\Z:\home\me\.local\share\Steam\steamapps\common\Proton - Experimental";
        let xalia = format!(r"{proton}\files\share\wine/../xalia/xalia.exe");
        assert!(find(&xalia).is_none());
        // Proton may bring others that nobody knows of yet.
        let other = find(&format!(r"{proton}\files\other.exe")).unwrap();
        let game = find(r"S:\steamapps\common\PIGFACE\Pigface.exe").unwrap();
        assert_eq!((&*other.name, &*game.name), ("PIGFACE", "PIGFACE"));
        assert!(game.same(&other));
    }

    #[test]
    fn a_steam_id_is_a_positive_number() {
        for id in ["0", "", "-1", "+3", "2x", " 2", "18446744073709551616"] {
            assert!(find("/games/One/play", "", &format!("SteamAppId={id}")).is_none());
            assert!(window(&format!("steam_app_{id}"), &[]).is_none());
        }
        let game = find("/steamapps/common/Hades II/bin/play", "", "SteamAppId=42").unwrap();
        assert_eq!(game.name, "Hades II");
        assert!(game.same(&window("steam_app_42", &[]).unwrap()));
        for pattern in [
            "42",
            "steam_app_4?",
            "steam",
            "HADES*",
            "/SteamApps/*/Hades II/",
        ] {
            assert!(game.matches(&[pattern.into()]), "{pattern}");
        }
    }

    #[test]
    fn launchers_leave_different_signs() {
        for (env, launcher, name) in [
            ("LUTRIS_GAME_UUID=a\0GAME_NAME=One", "Lutris", "One"),
            ("HEROIC_APP_NAME=a\0UMU_ID=b", "Heroic", "Two"),
            ("UMU_ID=a", "umu", "Two"),
        ] {
            let game = find("/games/Two/play", "", env).unwrap();
            assert_eq!((game.launcher, game.name.as_str()), (launcher, name));
            assert!(game.matches(&["A".into()]));
        }
        assert!(find("/games/Two/play", "", "BOTTLE_NAME=Two").is_none());
    }

    #[test]
    fn java_alone_or_a_server_or_a_mod_tool_is_not_minecraft() {
        let prism = "org.prismlauncher.EntryPoint";
        let instance = "INST_ID=1\0INST_NAME=Sky";
        assert_eq!(find("/bin/java", prism, instance).unwrap().name, "Sky");
        assert!(find("/bin/java", prism, "").is_none());
        assert!(find("/bin/play", prism, instance).is_none());
        for args in [
            "-jar\0server.jar",
            "-jar\0ATLauncher.jar",
            "--gameDir\0/a",
            "--assetsDir\0/b",
            "--gameDir\0--assetsDir\0/b",
        ] {
            assert!(find("/bin/java", args, instance).is_none());
        }
        let args = "--gameDir\0/instances/New/.minecraft\0--assetsDir\0/b";
        assert_eq!(find("/bin/java", args, "").unwrap().name, "New");
        assert!(find("/bin/play", args, "").is_none());
        assert_eq!(
            find("/bin/java", "com.atlauncher.LegacyMCLauncher", "")
                .unwrap()
                .name,
            "Old"
        );
    }

    #[test]
    fn an_inherited_id_does_not_turn_a_helper_into_a_game() {
        for name in [
            "steam",
            "steamwebhelper",
            "steamservice",
            "steam-runtime-launcher-service",
            "pressure-vessel-wrap",
            "reaper",
            "steam-launch-wrapper",
            "srt-bwrap",
            "pv-adverb",
            "gameoverlayui",
            "fossilize_replay",
            "gamescope",
            "gamemoderun",
            "mangohud",
            "lutris",
            "heroic",
            "bottles",
            "bottles-cli",
            "prismlauncher",
            "atlauncher",
            "itch",
            "faugus-launcher",
            "umu-run",
            "wineserver",
            "wineboot.exe",
            "services.exe",
            "explorer.exe",
            "winedevice.exe",
            "rundll32.exe",
            "conhost.exe",
            "rpcss.exe",
            "svchost.exe",
            "plugplay.exe",
            "Firefox",
            "chromium",
            "google-chrome",
            "foot",
            "kitty",
            "alacritty",
            "gnome-terminal-server",
        ] {
            assert!(
                find(&format!("/games/{name}"), "", "SteamAppId=1").is_none(),
                "{name}"
            );
            assert!(window(name, &["*".into()]).is_none());
        }
        assert!(find("/bin/wine", r"C:\windows\services.exe", "UMU_ID=x").is_none());
        assert!(find("/bin/python3", "/bin/proton", "SteamAppId=1").is_none());
        assert!(
            find(
                "/bin/wine",
                r"C:\windows\system32\tabtip.exe",
                "SteamAppId=1"
            )
            .is_none()
        );
    }

    #[test]
    fn a_folder_means_what_runs_inside_it() {
        let extra = &["/Games/Old/".into()];
        let process = Process {
            exe: Path::new("/bin/sh"),
            cwd: Path::new("/games/Old"),
            args: b"sh\0./play",
            env: b"",
        };
        assert_eq!(process.game(extra, |_| None).unwrap().name, "play");
        let other = Process {
            exe: Path::new("/games/Older/play"),
            args: b"play",
            ..process
        };
        assert!(other.game(extra, |_| None).is_none());
        assert!(other.game(&["pl?Y".into()], |_| None).is_some());
        let wine = Process {
            exe: Path::new("/bin/wine64"),
            args: br"C:\play.exe",
            env: b"WINEPREFIX=/games/Old",
            ..process
        };
        assert!(wine.game(extra, |_| None).is_some());
    }

    #[test]
    fn itch_decides_alone_even_through_umu() {
        let process = Process {
            exe: Path::new("/bin/wine"),
            cwd: Path::new("/custom"),
            args: b"wine\0Tool.exe",
            env: b"ITCHIO_APP=1\0UMU_ID=x\0SteamAppId=1",
        };
        assert!(process.game(&["*".into()], |_| None).is_none());
        for kind in ["tool", "game"] {
            let game = process.game(&[], |path| {
                assert_eq!(path, Path::new("/custom/Tool.exe"));
                Some(Receipt {
                    classification: kind.into(),
                    title: "One".into(),
                    id: 123,
                })
            });
            assert_eq!(game.map(|g| g.name), (kind == "game").then(|| "One".into()));
        }
    }
}
