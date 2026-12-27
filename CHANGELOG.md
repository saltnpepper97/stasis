# Changelog

What changed for people who use this project. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org).

<!-- Group lines under Added, Changed, Deprecated, Removed, Fixed or Security. Leave out groups with nothing in them.
Good: "The screen now locks before the computer sleeps."
Bad:  "Refactored SleepManager::prepare()." -->

## [Unreleased]

## [2.0.0-beta.1] - 2026-12-27

The first beta of the rewrite. Read [Moving from 1.7](docs/moving-from-1.7.md) before you switch, as your config needs rewriting.

### Added

- `stasis --config other.kugi` starts Stasis with another config, and `stasis reload` reads that one again. If it has a mistake at the start, Stasis uses the last version of it that worked, or else of your usual config.
- `stasis --version` shows the version.
- `stasis run all` runs every step now, including `suspend`. If you have a step called `all`, only that one runs. `stasis trigger all` and `stasis trigger lock-screen` from 1.7 work too.
- `stasis pause until 5:30pm` and `stasis pause for 1d` work.
- Apps that ask a session manager like GNOME's to stay awake count, if one is running.
- The Nix flake is back, with a package and modules for NixOS and Home Manager. The modules no longer have `extraArgs` or the tray. Only the Home Manager one still has `extraConfig`, which now takes Kugi.
- `man stasis` describes the commands and `man 5 stasis` the config.
- A systemd user service starts Stasis with your graphical session and restarts it after a crash.
- Use `stasis watch --waybar` for updates as they happen. `stasis info --json` keeps the bar fields from 1.7.
- Closing the lid pauses the countdown. Set `when-closed "run"` in `lid` to start a fresh countdown instead. Use `on-close` and `on-open` to run commands.
- Using a game controller restarts the countdown, even on the lock screen. To ignore it, use `keep-awake { gamepad false }`.
- `stasis dump`, `stasis trigger dpms` and `stasis trigger lock_screen` from 1.7 still work.
- Running games keep the computer awake on compositors that list windows. Itch games need `gzip`. `stasis blame` shows the game and launcher. Use `extra-games` for games Stasis misses and `ignore { games ["aseprite"] }` for tools.
- Runs your commands from `stasis.kugi` after you stop using the computer, and their `resume` commands when you come back.
- Knows the screen is locked while your `lock` command runs. Input on the lock screen turns the screen back on, and then off again after the usual time. The `resume` command of `lock` waits until you unlock.
- Follows the lock state that logind reports, so lock screens from shells such as Noctalia work when they report it. Locking by hand also turns the screen off at its usual time.
- Notices when you lock or unlock on Hyprland, even if the locker never tells logind.
- `loginctl lock-session` runs your `lock` command.
- Locks the screen before any sleep, whoever started it. `sleep { lock-first false }` turns that off, and `before` and `after` run your own commands around it.
- `screen-off` turns all screens off and back on without commands on compositors that support it. With a `run` command, only your own commands run.
- `suspend` works without a `run` command.
- Starts a fresh countdown after the computer wakes.
- `stasis info` shows what Stasis is doing, which step comes next and when. `stasis info --json` prints the same for scripts.
- `stasis pause` stops the countdown until `stasis resume`, and `stasis pause for 30m` for a while. The screen still locks before sleep.
- `stasis pause until 17:00` pauses until the next 17:00 on your clock.
- Other programs can ask for the same over a socket, at `$XDG_RUNTIME_DIR/stasis/stasis.sock`.
- `stasis watch` prints a line of JSON on every change, so bars don't have to ask again and again. On the socket, `subscribe` does the same.
- `stasis toggle` pauses or ends a pause, `stasis run <step>` runs a step now, and `stasis stop` stops Stasis but leaves a running lock screen alone. `toggle-inhibit` and `trigger` from 1.7 still work.
- `stasis reload` uses your changed config without a restart, and starts a fresh countdown. If there is a mistake in it, nothing changes and you see the line.
- `stasis check` looks for mistakes in your config, or in any other file, and shows the order the steps run in.
- A second Stasis no longer starts while one is running.
- Your own steps can't be called exactly `lock`, `screen-off` or `suspend`, as those are built in. Any other name works, such as `lock-a`.
- `enabled false` in a step stops it from running by itself. You can still run it with `stasis run`, and `lock` still locks before sleep and on `loginctl lock-session`.
- `profile "presenting" { … }` changes only the settings you write in it, or starts from nothing with `inherit false`. `stasis profile presenting` switches to it, `stasis profile none` switches back, and `stasis profile` shows them all. Switching starts a fresh countdown.
- `on-battery { … }` changes only the settings you write in it while the computer runs on battery. A profile wins over it. Plugging in or unplugging starts a fresh countdown if it changes a setting. This needs UPower.
- If your config has a mistake when Stasis starts, it uses the last one that worked, and `stasis info` shows what to fix. The copy is in `~/.local/state/stasis`.
- On the first start, Stasis writes a config that locks the screen after 5 minutes and before sleep, using `hyprlock`, `swaylock` or `gtklock`, whichever it finds first. If your first config has a mistake, it does the same without touching your file.
- When Stasis writes its first config next to `stasis.rune` from 1.7, a notification tells you where the new file is. The old one stays untouched.
- `warn { before 10s, message "Locking in 10 seconds" }` in a step shows a notification before it. The step still runs exactly at its time, and any input closes the notification. `icon` is optional.
- A mistake in your config also shows as a notification, with the file and line. It stays until you close it or `stasis reload` works.
- A notification says when a timed pause ends. `notifications { resume false }` turns that off, and `icon` there changes the icon of all notifications.
- If Stasis finds no locker when it starts for the first time, a notification says that the screen won't lock, and what to do.
- Steps, including the lock, still run when whatever reads Stasis's messages goes away.
- `stasis blame` shows what keeps the computer awake, such as a video player, and since when. `stasis info` and `stasis watch` say so too, with the new state `held`.
- A program that asks logind not to go idle now holds off `suspend`, but nothing else. The time it takes doesn't count, so the computer doesn't suspend as soon as it is done.
- `keep-awake { inhibitors false }` ignores what other programs ask for.
- Apps can ask Stasis to keep the computer awake through `org.freedesktop.ScreenSaver`, as some browsers and video players do. When the app is done, or is gone, a full countdown follows. If your desktop already offers this, Stasis listens to what apps ask there.
- Apps that ask the desktop portal, as many Flatpak apps do, keep the computer awake too. If one only asks not to suspend, only `suspend` waits. If one only asks not to log out, nothing does.
- `keep-awake { apps ["mpv", "steam_app_*"] }` keeps the computer awake while such an app has a window open. `no-suspend { apps [...] }` only holds off `suspend`. Your compositor has to share its list of windows, and Stasis logs it if it doesn't.
- Apps that play something keep the computer awake, through PipeWire or PulseAudio. `no-suspend { media ["spotify"] }` lets the screen lock and turn off during music, `ignore { media [...] }` leaves apps out, and `keep-awake { media false }` turns it off. A browser counts while it uses the microphone.
- `log "info"` sets how much Stasis says. Choose `error`, `warn`, `info` (the usual amount) or `debug`.
- `stasis log` shows the last 500 log lines, oldest first. Stasis keeps them in memory only.
- `run-on` runs a command at startup and one for the power source when UPower first answers and whenever it changes.

### Changed

- Stasis is now under the MIT license instead of GPL-3.0-only.

### Fixed

- Stasis keeps following the power source if UPower restarts in the middle of a request.
