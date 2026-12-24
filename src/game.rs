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
}
