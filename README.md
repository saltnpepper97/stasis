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
}
```

- **Readable config.** Times count from the moment you stop using the computer.
- **Event-driven.** It sleeps until something happens.
- **Any compositor.** It uses shared Wayland protocols.

## Trying it

Kugi has to be in `../kugi`, next to this folder. The compositor has to support `ext-idle-notify`.

```
cargo run
```

The first start writes `~/.config/stasis/stasis.kugi`, which only locks the screen. [examples/stasis.kugi](examples/stasis.kugi) shows more. After a change, run `cargo run -- reload`.

The full design is in [docs/spec.pdf](docs/spec.pdf).
