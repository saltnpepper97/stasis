# Design

Each section is **open** or **settled**. Only the owner settles one, but the agent writes it down.

There are two ways to fill this in, and you can mix them:

- **Up front:** the owner writes what they know, an agent proposes the rest marked **(proposed)**, and the owner settles it.
- **As you build:** the agent shows something, the owner reacts, and the agent records the choice here right away with a short why.

If a section is blank, ask. Don't invent a look. Delete sections that don't apply, such as colours in a command-line tool.

<!-- A settled section looks like this:

## Spacing and shape (settled)

- **Spacing steps:** 4, 8, 12, 16, 24
- **Why:** 10 felt cramped in the sidebar
-->

## Ending a pause in the terminal (settled)

- **Wording:** "Stasis is no longer paused", after `stasis resume` or `stasis toggle`
- **Why:** "Not paused" sounded funny

## When nothing holds the computer awake (settled)

- **Wording:** `stasis blame` says "Nothing is keeping the computer awake"
- **Why:** the owner found "Nothing that Stasis knows of keeps the computer awake" clumsy

## Reloading with a profile on (settled)

- **Wording:** "Reloaded, using profile tv. Steps: …". Without a profile, "Reloaded. Steps: …"
- **Why:** otherwise it's easy to miss that the times belong to a profile

## Still open

- **Waybar** (proposed). Help says "Print a line of JSON on every change". The tooltip shows "Profile", "State", "Manual Pause" and, when known, "Next" with the step name. When offline it says "Stasis not running".
- **Quickshell** (proposed). Show the state and, when known, the next step as "counting · lock in 30s". Show "Stasis not running" while disconnected.

<!-- Questions, things being tried, and anything an agent picked that the owner hasn't decided. Remove a line once it's settled below. -->

- **Titles of notifications**, picked by an agent: "The pause is over", "Not reloaded, so nothing changed", "Your config can't be used, so Stasis uses the last one that worked", "That config can't be used, so Stasis uses your usual one", "… so Stasis only locks the screen", "Your config can't be used and there is no locker, so the screen won't lock", "The screen won't lock, as there is no locker".
- **Moving from 1.7**, picked by an agent: "Stasis no longer reads stasis.rune" with "Your old file is untouched. Your new config is at …" until closed. A missing locker gets its own warning.
- **How long they show**, picked by an agent: a config mistake until you close it or a reload works, the end of a pause for 5 seconds.
- **What `stasis blame` says**, picked by an agent: "Staying awake because of:" and a line such as "Blender (Rendering), for 5m, suspend only".
- **Help for `stasis log`**, picked by an agent: "Show the last 500 log lines, oldest first". An empty log prints nothing.
- **Command names in the log**, picked by an agent: "run-on start", "run-on ac" and "run-on battery".
- **Lid wording** (proposed). `info` says "Kept awake by the closed lid". A mistake says 'when-closed must be "pause" or "run"'. Commands appear as "lid on-close" and "lid on-open" in the log. Power errors mention both the power source and the lid.
- **What Stasis says about screen power**, picked by an agent: "screen-off needs run and resume on this compositor" when the compositor can't do it.
- **When logind is gone**, picked by an agent: "logind: not available, so Stasis can't lock before sleep". The compositor may still report locks.
- **Clock times**, picked by an agent: "Paused until 7:05", keeping the time as typed. Mistakes show "Write it like 7:05 or 17:00". If `date` fails, say so.
- **Gamepad messages**, picked by an agent: "gamepad: no permission to read some controllers in /dev/input" and "gamepad: couldn't listen for controllers: …".
- **Games**, picked by an agent: "Extra games" for games you added, "umu" when only the runner is known and the app id until a Steam game has a name. Without a window list, "games and the apps in your config don't keep the computer awake".

## Feel (open)

- **Who uses it, and where:**
- **Three words for how it should feel:**
- **Looks like:** <!-- apps, sites or screenshots, and what exactly to take from each -->
- **Must not look like:**

## Layout (open)

- **Main screens:** <!-- one line each: what it's for, and the one thing people do there -->
- **Navigation:**
- **Smallest and largest window or screen:**
- **Density:** <!-- roomy, normal or compact -->

## Colours (open)

| Role | Light | Dark |
| --- | --- | --- |
| Background | | |
| Raised surface | | |
| Text | | |
| Quiet text | | |
| Accent | | |
| Success | | |
| Warning | | |
| Error | | |

The accent marks the main action. It isn't decoration.

## Type (open)

- **Font for the interface:**
- **Font for code or numbers:**
- **Sizes:** <!-- three to five, and what each is for -->

## Spacing and shape (open)

- **Spacing steps:** <!-- for example 4, 8, 12, 16, 24, 32 -->
- **Corner radius:**
- **Borders and shadows:**

## Parts (open)

<!-- Buttons, fields, lists, dialogs and so on. One line each on how it looks and when to use it. Reuse a part before making a new one. -->

| Part | Looks like | Used for |
| --- | --- | --- |
| | | |

## States (open)

Every screen needs all of these, not only the full one:

- **Empty:**
- **Loading:**
- **Error:** <!-- says what happened and what to do next -->
- **Offline or no permission:**

## Motion (open)

- **Where and how fast:**
- Respect the system's reduced-motion setting.

## Words (open)

- **Tone:**
- Buttons say what they do: "Delete file", not "OK".

## Before showing a screen to the owner

- [ ] Follows every settled section, and new choices are listed under "Still open"
- [ ] Empty, loading and error states work
- [ ] Works with the keyboard alone, and focus is visible
- [ ] Text contrast is at least 4.5:1
- [ ] Long text, missing data and the smallest window don't break it
- [ ] Light and dark both checked, if both exist
- [ ] Screenshot attached
