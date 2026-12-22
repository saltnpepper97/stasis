# Stasis

An idle manager for Wayland. It dims, locks, turns off the screen and suspends when you walk away, and stays out of the way when you're still busy.

**Stasis 2 is a rewrite in progress and isn't ready for daily use.**

```
lock {
  at 5m
  run "hyprlock"
}

suspend {
  at 30m
  run "systemctl suspend"
}
```

- **Readable config.** Times count from the moment you stop using the computer.
- **Event-driven.** It sleeps until something happens.
- **Any compositor.** It uses shared Wayland protocols.

## Trying it

Kugi has to be in `../kugi`, next to this folder. The compositor has to support `ext-idle-notify`.

```
mkdir -p ~/.config/stasis
cp examples/stasis.kugi ~/.config/stasis/
cargo run
```

The full design is in [docs/spec.pdf](docs/spec.pdf).
