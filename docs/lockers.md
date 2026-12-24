# Locking the screen

Let one program decide when to lock. If Stasis runs your locker, turn off
the idle steps in Noctalia or DankMaterialShell (DMS). You can still use
the shell's lock screen. Don't start a second locker in a sleep hook.

## How Stasis knows

| Setup | What Stasis can follow |
| --- | --- |
| hyprlock, swaylock or gtklock | Run it in the foreground. Leave out `&` and any option that makes it fork. |
| niri or Umbriel | The compositor reports the lock to logind through `LockedHint`. |
| Noctalia or DMS | The shell can set `LockedHint` when it locks and clears it on unlock. |
| Custom Quickshell lock on labwc or river | Have the shell set `LockedHint` as below. |
| Custom Quickshell lock on Hyprland | Use the hint here too. This build doesn't yet read Hyprland's lock signal. |

An external lock needs a signal Stasis can see. A command started by
Stasis counts as locked while it runs. Once logind says the session is
locked, Stasis waits for logind to report the unlock while it's available.

Without a hint, a command that runs for more than two seconds counts as
the locker. Its exit means you unlocked. A quick failure counts as a
failed lock. A quick success might mean that the command asked a shell
to lock, as with `qs ipc call`. Stasis waits up to five more seconds for
confirmation. If none comes, it counts the screen as unlocked and logs
the problem. Check `stasis log` if the screen comes back on too soon.

## Custom Quickshell locks

This snippet is **untested**. Put it inside `WlSessionLock`. It tells
logind when the compositor has secured the session and when it releases it.

```qml
onSecureChanged: Quickshell.execDetached([
    "busctl", "call", "org.freedesktop.login1",
    "/org/freedesktop/login1/session/auto",
    "org.freedesktop.login1.Session", "SetLockedHint",
    "b", secure ? "true" : "false"
])
```

Check both transitions with `stasis watch` before relying on it. The
state should become `locked` and stay that way until you unlock.
