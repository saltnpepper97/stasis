# Stasis

Stasis is an idle manager for Wayland. It runs steps when you walk away
and can undo them when you come back. It waits for events between steps.

**Stasis 2 is a rewrite in progress and isn't ready for daily use.**

If you use 1.7, read [Moving from 1.7](docs/moving-from-1.7.md) first.
Stasis 2 reads `stasis.kugi` and leaves `stasis.rune` alone.

## What it does

- Dim the screen with your own command, run a [locker](docs/lockers.md),
  turn screens off and suspend. Warn before a step.
- Keep the computer awake for apps, calls, media and games. Game
  controllers count as input. Let some programs
  hold off suspend alone. Use `stasis blame` to see what's keeping it awake.
- Change settings on battery or switch profiles by hand. Run commands at
  startup, on power and lid changes, and around sleep.
- Pause for a while or until you resume. Follow changes in
  [Waybar or Quickshell](docs/bars.md).

## Build and install

Use Rust 1.89 or newer. Your compositor needs `ext-idle-notify`. From
this folder, build and install for your user.

```sh
cargo build --release
install -Dm755 target/release/stasis "$HOME/.local/bin/stasis"
install -Dm644 docs/man/stasis.1 "$HOME/.local/share/man/man1/stasis.1"
install -Dm644 docs/man/stasis.5 "$HOME/.local/share/man/man5/stasis.5"
```

Put `~/.local/bin` on your PATH. Start `stasis` in a terminal in your
Wayland session to try it. Run `stasis info` in another terminal.
Use `stasis stop` before setting up autostart.

Screen power and window matching need compositor support. You can supply
your own screen commands. Stasis uses logind for sleep and lock signals,
UPower for the battery and lid, and `pw-dump` or `pactl` for sound.

### Nix

The flake has a package, an overlay, and modules for NixOS and Home Manager.
To build it from this folder, run `nix build`.

Add this repo to the `inputs` of your own flake as `stasis`, then import one
module: `stasis.nixosModules.default` or `stasis.homeModules.default`. Both
run Stasis as a user service.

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

On NixOS, swaylock never accepts your password without this line in your
system configuration:

```nix
security.pam.services.swaylock = {};
```

## Config

On first start Stasis writes `~/.config/stasis/stasis.kugi` or
`$XDG_CONFIG_HOME/stasis/stasis.kugi` if set. It looks for hyprlock, swaylock or gtklock and sets up
a five-minute lock. If it finds none, locking is off. Check the command
and your locker's own settings before relying on it.

Here is a harmless way to try two steps. They only print messages in
the terminal where you started Stasis.

```kugi
:: version 1

step "dim" {
  at 10s
  run "echo dim"
  resume "echo restore"
}

step "away" {
  at 30s
  run "echo away"
}
```

Both times count from your last input. The second message comes 20 seconds
after the first. This example has no lock step. See
[examples/stasis.kugi](examples/stasis.kugi) for a plan with a locker.
By default Stasis also runs the lock step before sleep, even during a pause.

Run `stasis check` after editing, then `stasis reload`. A failed reload
leaves the old settings in use. At startup Stasis can fall back to the
last working config. Check `stasis info` to see what it used.

## Start at login

Choose one method. Turn off other idle managers, including the idle steps
in Noctalia or DMS.

### systemd user service

Use this if your session starts `graphical-session.target` and passes
`WAYLAND_DISPLAY` to the user manager. The [service](packaging/stasis.service)
uses the install path above.

```sh
install -Dm644 packaging/stasis.service "$HOME/.config/systemd/user/stasis.service"
systemctl --user daemon-reload
systemctl --user enable --now stasis.service
```

It restarts after a crash. A clean `stasis stop` leaves it stopped until
the next session or `systemctl --user start stasis.service`. Stopping the
service leaves the locker and any other running child commands alone.

### Compositor autostart

Otherwise, add `stasis` to your compositor's startup commands. For example,
in sway use `exec stasis`. Use the full path if the compositor can't find it.

## Commands

| Command | What it does |
| --- | --- |
| `stasis` | Start the daemon. |
| `stasis help` | List commands. |
| `stasis info [--json]` | Show the state, profile and steps. |
| `stasis blame [--json]` | Show what keeps the computer awake. |
| `stasis pause [for 30m]` | Pause indefinitely or for a duration such as `1h30m`. |
| `stasis pause until 17:00` | Pause until a time on the clock. |
| `stasis resume` | End a pause. |
| `stasis toggle` | Pause or resume. |
| `stasis run <step>` | Run a step now, even one with `enabled false`. |
| `stasis profile [name]` | List profiles, switch by name or use `none` to switch back. |
| `stasis check [file]` | Check a file and show the order of steps without running them. |
| `stasis reload` | Read the config again. |
| `stasis watch [--waybar]` | Print the current state and changes as JSON, one line each. |
| `stasis log` | Show the last 500 log lines, oldest first. |
| `stasis stop` | Stop the daemon. |

The old names `toggle-inhibit` and `trigger` still work for `toggle` and
`run`. See the [changelog](CHANGELOG.md) for changes and the
[spec](docs/spec.pdf) for the full plan.
