<p align="center">
  <img src="assets/stasis.png" alt="Stasis logo" width="180"/>
</p>

<h1 align="center">Stasis</h1>

<p align="center">
  <strong>A Wayland idle manager that knows when to step back.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/status-beta-yellow?style=for-the-badge" alt="Status: beta"/>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blueviolet?style=for-the-badge" alt="License: MIT"/></a>
  <img src="https://img.shields.io/badge/display-Wayland-blue?style=for-the-badge&logo=wayland&logoColor=white" alt="Display: Wayland"/>
  <img src="https://img.shields.io/badge/Rust-1.89+-orange?style=for-the-badge&logo=rust&logoColor=white" alt="Rust 1.89 or newer"/>
  <a href="https://ko-fi.com/dustinpilgrim"><img src="https://img.shields.io/badge/Ko--fi-support-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support Stasis on Ko-fi"/></a>
</p>

<p align="center">
  <a href="#install">Install</a> •
  <a href="#config">Config</a> •
  <a href="#commands">Commands</a> •
  <a href="#compositors">Compositors</a> •
  <a href="#support-stasis">Support</a>
</p>

Stasis dims, locks, turns off the screen and suspends when you walk away, and
undoes it when you come back. It leaves you alone during a game, a film or a call.

> [!WARNING]
> **This is a beta of Stasis 2, a rewrite with a new config.** Most testing so far
> was on Halley. Check that your screen locks before you rely on it.
> If you use 1.7, read [Moving from 1.7](docs/moving-from-1.7.md) first.

## Features

- **Your own steps.** Run any command at any time, undo it on return, and warn before it.
- **Games and controllers.** Finds running games from Steam, Lutris, Heroic, Itch, Prism,
  ATLauncher and umu. Using a controller counts as input.
- **Media and calls.** Music, films and calls keep the computer awake, or only hold off suspend.
- **Apps.** Listens when they ask to stay awake. You can also list your own, or ignore some.
- **Safe locking.** Locks before sleep, whoever started it. With a mistake in the config,
  Stasis goes back to the last one that worked.
- **Laptops.** Other times on battery, and commands for the lid.
- **Profiles.** Switch to other settings with one command.
- **Bars.** Works with [Waybar and Quickshell](docs/bars.md).
- **Quiet.** Waits for events instead of checking again and again.

## Install

On Arch, `stasis-git` in the AUR is the beta. The `stasis` package is still 1.7.

Elsewhere, build the beta with Rust 1.89 or newer:

```sh
git clone --branch v2.0.0-beta.1 https://github.com/saltnpepper97/stasis
cd stasis
cargo build --release --locked
install -Dm755 target/release/stasis "$HOME/.local/bin/stasis"
install -Dm644 assets/stasis.png "$HOME/.local/share/icons/hicolor/256x256/apps/stasis.png"
install -Dm644 docs/man/stasis.1 "$HOME/.local/share/man/man1/stasis.1"
install -Dm644 docs/man/stasis.5 "$HOME/.local/share/man/man5/stasis.5"
```

Put `~/.local/bin` on your `PATH`. These are optional, and Stasis works without them:

| For | Needs |
| --- | --- |
| Sleep, `loginctl lock-session` | logind |
| Battery and lid | UPower |
| Media and calls | `pw-dump` with PipeWire, or `pactl` with PulseAudio |
| Controllers | Permission to read them in `/dev/input` |
| Games from Itch | `gzip` |

<details>
<summary><strong>Nix, NixOS and Home Manager</strong></summary>

`nix build` builds the package. For the service, add
`github:saltnpepper97/stasis/v2.0.0-beta.1` to the `inputs` of your flake as
`stasis`, and import `stasis.nixosModules.default` or
`stasis.homeModules.default`:

```nix
services.stasis = {
  enable = true;
  # The programs your config runs. Stasis can't find them otherwise, and the
  # screen wouldn't lock.
  extraPathPackages = with pkgs; [ swaylock brightnessctl ];
};
```

With Home Manager, `extraConfig` can hold the text of your `stasis.kugi`. Run
`stasis reload` after changing it. The NixOS module leaves the config to you.

On NixOS, swaylock never accepts your password without this:

```nix
security.pam.services.swaylock = {};
```

</details>

### Start at login

Turn off other idle managers first, including the idle steps in Noctalia or
DMS. Then choose one:

- **Your compositor:** add `stasis` to its startup commands, such as `exec stasis` in sway.
- **systemd:** the [service](packaging/stasis.service) restarts Stasis after a crash.
  Your session has to start `graphical-session.target` and pass `WAYLAND_DISPLAY`
  to systemd. Without that, Stasis can't start and nothing locks.

  ```sh
  install -Dm644 packaging/stasis.service "$HOME/.config/systemd/user/stasis.service"
  systemctl --user daemon-reload
  systemctl --user enable --now stasis.service
  ```

## Config

On the first start, Stasis writes `~/.config/stasis/stasis.kugi`. It locks the
screen after five minutes with hyprlock, swaylock or gtklock. If you have none
of them, it tells you that the screen won't lock.

The config is written in [Kugi](https://github.com/saltnpepper97/kugi). Times
count from your last input:

```kugi
:: version 1

step "dim" {
  at 4m
  run "brightnessctl -s set 20%"
  resume "brightnessctl -r"
}

lock {
  at 5m
  run "swaylock"
  warn { before 10s, message "Locking in 10 seconds" }
}

screen-off { at 6m }
suspend { at 30m }

// The screen can still lock during music.
no-suspend { media ["spotify"] }

on-battery {
  suspend { at 10m }
}
```

Run `stasis check` to look for mistakes, then `stasis reload` to use it.

- [The full example](examples/stasis.kugi) explains every setting, as does `man 5 stasis`.
- [Lock screens](docs/lockers.md) shows how to set up your locker, also with Quickshell.

## Commands

| Command | What it does |
| --- | --- |
| `stasis` | Start. `--config <file>` uses another config |
| `stasis info` | Show the state and the next step |
| `stasis blame` | Show what keeps the computer awake |
| `stasis pause` | Pause. Add `for 30m` or `until 5:30pm` to end it by itself |
| `stasis resume`, `stasis toggle` | End a pause, or switch it on and off |
| `stasis run <step>` | Run a step now, such as `lock`, `suspend` or `dim`. `all` runs every step, unless you have a step with that name |
| `stasis profile [name]` | Show the profiles or switch to one. `none` switches back |
| `stasis check [file]` | Look for mistakes without using the config |
| `stasis reload` | Use the changed config |
| `stasis watch` | Print a line of JSON on every change |
| `stasis log` | Show the recent log |
| `stasis stop` | Stop |

`man stasis` has the details. `toggle-inhibit`, `trigger` and `dump` from 1.7 still work.

## Compositors

Stasis uses shared Wayland protocols, so it needs no code for each compositor.
It needs `ext-idle-notify`. The rest decides which features work:

| Compositor | Idle | Games and app lists | `screen-off` without commands |
| --- | --- | --- | --- |
| Halley | Yes | Yes | [Needs permission](https://github.com/saltnpepper97/halley/blob/main/docs/output-power.md) |
| Hyprland | Yes | Yes | Yes |
| labwc | Yes | Yes | Yes |
| niri | Yes | Yes | No |
| river | Yes | Yes | Yes |
| sway | Yes | Yes | Yes |

Only Halley is in daily use with Stasis 2 so far. The others come from reading
their source code, so please report what you find.

Where `screen-off` needs commands, give it both. On niri:

```kugi
screen-off {
  at 6m
  run "niri msg action power-off-monitors"
  resume "niri msg action power-on-monitors"
}
```

## Contributing

Please open an issue before you start on a change. Fixes for packaging and
compositors can come as a pull request right away.

## Support Stasis

If Stasis is useful to you, you can support it on
[Ko-fi](https://ko-fi.com/dustinpilgrim) or
[GitHub Sponsors](https://github.com/sponsors/saltnpepper97).

## License

Stasis 2 is under the [MIT license](LICENSE). Versions up to 1.7 are under
GPL-3.0-only. `protocols/hyprland-lock-notify-v1.xml` comes from Hyprland and
has its own BSD-3-Clause license at the top.
