# Bars and shells

## Waybar

Add `custom/stasis` to one of your module lists. Put this entry in the same
object as that list.

```json
"custom/stasis": {
    "exec": "stasis watch --waybar",
    "return-type": "json",
    "restart-interval": 5,
    "escape": true,
    "on-click": "stasis toggle",
    "exec-on-event": false
}
```

Leave out `interval`. The command prints the current state and stays open.
Clicking pauses or resumes Stasis. The same command hears about the change.

If Stasis isn't running or stops, the command prints an empty label and exits.
Waybar runs it again after five seconds. This also works if Waybar starts first.
While connected, neither side needs to ask for updates.

Each line has `text`, `alt`, `class` and `tooltip`. The tooltip gives the
profile, state, manual pause and next step, if any.

| Stasis 2 | text | alt and class |
| --- | --- | --- |
| awake or counting | active | idle_active |
| held, including a lid pause | inhibited | idle_inhibited |
| paused by you | manual | manually_inhibited |
| locked, even during a pause | locked | locked |
| offline | empty | not_running |

A hold on suspend alone leaves the other steps running. In 1.7, `waiting`
and `idle_waiting` meant the debounce delay. That delay is gone.

If your bar already runs `stasis info --json`, it can keep doing so. It gets
the same four fields plus `profile` and, while running, the full state.
The main profile is `"default"` here and reads as `none` in the tooltip.
Offline, `profile` is null. The tooltip is shorter than in 1.7.

## Quickshell

Copy [Stasis.qml](../examples/quickshell/Stasis.qml) next to your bar's QML
file. Put `Stasis {}` in the row with your other labels. It inherits the
properties of Text, so you can set its colour and font there.

The widget connects to `$XDG_RUNTIME_DIR/stasis/stasis.sock`. It sends this
line, including a newline, and keeps both ends of the connection open.

```json
{"cmd":"subscribe"}
```

The first reply is `{"ok":true}`. Then comes the current state, followed by
one JSON line per change. You can see these lines with `stasis watch`.
Here the main profile is null. Ignore fields you don't know in version 1.

When there's a next step, `next.at_ms` is its time in milliseconds since
1970. Subtract `Date.now()` and round up to whole seconds. The widget does
this locally until the step is due. It retries a lost connection after five
seconds. It never asks Stasis for the time left.

If you use Noctalia or DMS, turn off its idle steps.
[Only one program should decide when to lock](lockers.md).
