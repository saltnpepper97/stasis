# Stasis

An idle manager for Wayland. It dims, locks, turns off the screen and suspends when you walk away, and stays out of the way when you're still busy.

**Stasis 2 is a rewrite in progress and isn't usable yet.**

```
lock {
  at 5m
  run "hyprlock"
}

// 25 minutes after locking
suspend { at 25m }
```

- **Readable config.** Steps run in order, and each one counts from the one before it.
- **Event-driven.** It sleeps until something happens.
- **Any compositor.** It uses shared Wayland protocols.

The full design is in [docs/spec.pdf](docs/spec.pdf).
