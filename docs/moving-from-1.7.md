# Moving from 1.7

Stop 1.7 before starting Stasis 2. They use the same socket.
Keep `stasis.rune` for reference. Stasis 2 leaves it alone and reads
`~/.config/stasis/stasis.kugi` (under `$XDG_CONFIG_HOME` if set).
If that file is missing, the first start writes a five-minute lock step.
It leaves the step off if it can't find a locker. A notification then tells
you where the new file is. Nothing converts the old one, so use the table below.

## What to change

| 1.7 | Stasis 2 |
| --- | --- |
| `default:` … `end` | Start with `:: version 1`. Put the main settings at the top level. |
| `lock_screen`, `dpms`, `suspend` | `lock`, `screen-off`, `suspend` |
| `brightness` and custom steps | `step "dim"` or another name of your choice |
| `timeout` in seconds since the last step | `at` with a unit, counted from your last input |
| `command`, `resume_command` | `run`, `resume` |
| `notification`, `notify_seconds_before`, `notification_icon` | In `warn`, set `message` and `before`. An `icon` is optional. |
| `notify_on_unpause`, default `notification_icon` | `resume` and `icon` in `notifications` |
| `startup` and steps with timeout 0 | Put commands in `run-on` under `start`, `ac` or `battery`. |
| Separate `ac` and `battery` plans | Use the main plan for AC. Put only differences in `on-battery`. |
| `mode "overlay"` | A `profile "name"` changes only what it mentions. It wins over `on-battery`. |
| `mode "fresh"` | Put `inherit false` inside the profile to start from scratch on both power sources. |
| `inhibit_apps`, `monitor_media` | `apps` (a list) and `media` (true or false) in `keep-awake` |
| `suspend_inhibit_apps`, `suspend_inhibit_media` | Lists named `apps` and `media` in `no-suspend` |
| `media_blacklist`, `ignore_remote_media` | `media` and `remote-media` in `ignore` |
| `monitor_games`, `extra_games`, `monitor_gamepad` | `games`, `extra-games` and `gamepad` in `keep-awake` |
| `game_blacklist` | `games` in `ignore` |
| `enable_dbus_inhibit` | `inhibitors` in `keep-awake` |
| `enable_loginctl_integration` | Stasis follows logind whenever available. |
| `pre_suspend_command`, `prepare_sleep_command` | One `before` command in `sleep`, also for sleep started elsewhere. Use `after` on wake. |
| `lid_close_action`, `lid_open_action` | `on-close`, `on-open` in `lid` |
| `pause_on_lid_close` | In `lid`, use `when-closed "pause"` (default) or `when-closed "run"` for a fresh countdown. |

## One desktop plan

These examples use `echo` so you can try the timing safely. **They don't
dim, lock or suspend anything.** In 1.7 the three waits were 300, 300 and
60 seconds.

```rune
default:
  debounce_seconds 0
  brightness:
    timeout 300
    command "echo dim"
    resume_command "echo restore"
  end
  lock_screen:
    timeout 300
    command "echo lock"
  end
  suspend:
    timeout 60
    command "echo suspend"
  end
end
```

Add the waits as you go. The same deadlines are 5, 10 and 11 minutes.

```kugi
:: version 1

step "dim" {
  at 5m
  run "echo dim"
  resume "echo restore"
}
lock {
  at 10m
  run "echo lock"
}
suspend {
  at 11m
  run "echo suspend"
}
```

Run `stasis check` to see the times. Replace the echo commands before
using this plan. Use a [foreground locker](lockers.md) for `lock`. A quick
echo can't confirm a lock. Remove the whole `run` line in `suspend` to
ask logind to suspend. See [the full example](../examples/stasis.kugi)
for screen power, warnings and profiles.

## What behaves differently

- When an app stops keeping you awake, the countdown starts over.
  An idle inhibitor from logind holds off suspend alone.
- A warning counts back from the step. It used to push the step later.
  Make `before` shorter than `at`.
- Stasis tries to lock before sleep by default, even during a pause.
  This needs a lock step. Set `lock-first false` in `sleep` to turn it off.
- Write `stasis pause for 30m` or `stasis pause until 17:00`. The old names `toggle-inhibit` and
  `trigger` still work, also as `trigger all`.
- Use `stasis info` instead of `list actions`, and `stasis profile` without a name instead of
  `list profiles`. `stasis check` shows both.
- [Waybar](bars.md) can keep using `info --json`. Plain `watch` sends
  the new socket state, including the next deadline.

## What's gone

`notify_before_action` is gone, as a step only shows a notification if it has `warn`.
GPU low-power mode, `stasis report`, the tray, automatic detection of
Bottles games and `debounce_seconds` are gone. Replace regular expressions
with wildcards. `*` matches any text and `?` matches one character. Names
match in full, ignoring case. Use shell variables such as `$USER` in
commands in place of RUNE's `$env.USER`.
