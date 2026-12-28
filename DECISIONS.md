# Decisions

Choices that are hard to reverse, or that someone will ask about later. Newest first, a few lines each. Don't log small stuff.

When a decision changes, add a new entry and mark the old one "Replaced by" with the date. Don't rewrite history.

<!-- Copy this:

## YYYY-MM-DD: What was decided

- **Why:**
- **Instead of:** the main alternative, and why not
- **Cost:** what this makes harder
- **Decided by:** owner, or agent with the owner's yes

-->

## 2026-12-27: Put the beta on `main`

- **Why:** `stasis-git` in the AUR is the rolling package, so its users should get the latest Stasis. This replaces the part of "Join the history of 1.7 and test on `dev` first" that keeps `main` on 1.7
- **Instead of:** waiting for the full release, or a separate AUR package for the beta
- **Cost:** people on `stasis-git` or the Nix command for `main` have to rewrite their config now. The PKGBUILD of `stasis-git` has to change too
- **Decided by:** owner

## 2026-12-27: Join the history of 1.7 and test on `dev` first

- **Why:** Stasis 2 keeps the GitHub repo, its issues and its stars, and `dev` can move there without a force push. `stasis-git` in the AUR and the 1.7 Nix command build from `main`, so that stays on 1.7 until the full release
- **Instead of:** a repo of its own, as decided on 2026-12-22, or a `v2` branch
- **Cost:** the log holds two projects. The merge keeps only the files of Stasis 2
- **Decided by:** owner

## 2026-12-26: Stasis 2 is under the MIT license

- **Why:** the game library that brought in the AGPL is gone, all crates have permissive licences, and Kugi is MIT too. By git blame, the lines taken over from 1.7 are the owner's own
- **Instead of:** GPL-3.0-only, as 1.7 was and stays, or Apache-2.0
- **Cost:** anyone can use Stasis in closed programs. Binaries have to come with the notices of the crates and of Hyprland's lock protocol
- **Decided by:** owner

## 2026-12-26: No TOML for now

- **Why:** a second format means more docs, tests and support questions. Adding it later breaks nobody, but removing it would
- **Instead of:** "The config can be Kugi or TOML", which was never built
- **Cost:** everyone has to learn Kugi
- **Decided by:** owner

## 2026-12-25: Kugi comes from crates.io

- **Why:** it is published now, so Stasis builds without a folder next to it. This replaces that part of "The config can be Kugi or TOML"
- **Cost:** a change in Kugi has to be released before Stasis can use it
- **Decided by:** owner

## 2026-12-24: Follow the compositor until logind says locked

- **Why:** an initial false hint says nothing about a locker that never tells logind. After a true hint, a false one ends that lock even if the compositor is late
- **If a source goes away:** fall back to the others. Losing a signal is no proof of an unlock
- **Cost:** generate the BSD-3-Clause protocol with the same MIT crates as our other Wayland protocols. No extra crates to build or keep up to date, and no hand-written wire code
- **Decided by:** agent with the owner's yes

## 2026-12-24: App lists need a compositor that shares its windows

- **Why:** the spec checks running programs every 30 seconds elsewhere, as on KDE. That is a timer that polls, which this project doesn't do
- **Instead of:** that check. Stasis logs that the lists don't work there
- **Cost:** no app lists on KDE and GNOME. Apps that ask by themselves still count
- **Also:** `ext-foreign-toplevel-list` comes first and the wlr protocol second, the other way around than in the spec, as it wakes Stasis less. Upper and lower case don't matter in a pattern. An app in both lists holds off everything (agent)
- **Decided by:** owner

## 2026-12-24: Sound comes from pw-dump and pactl

- **Why:** the spec says so, and the PipeWire library would bring in C code and build tools. Both programs stay open and only write when something changes
- **Filters:** those of 1.7, but a word has to start where they expect it, so "Campbell" isn't a bell. Short sounds with the role "event" don't count either, as they would restart the countdown (agent)
- **When the sound server is gone:** nothing plays. Stasis tries again for about two minutes, waiting longer each time, and then says so in the log. `stasis reload` starts over (agent)
- **`no-suspend { media }` wins over `keep-awake { media true }`,** the other way around than for apps, as it could never do anything otherwise (agent)
- **Cost:** needs `pw-dump`, or `pactl` with PulseAudio itself. Apps built on a browser that don't give a name of their own count as one

## 2026-12-24: The first config only locks the screen

- **Why:** the spec wants a generated config but doesn't say what's in it. A computer that nobody set up should lock, but suspending it could interrupt someone's work
- **Instead of:** also turning off the screen and suspending, or refusing to start
- **Cost:** with none of the three lockers in `PATH`, Stasis runs without locking. The written file says so, and the log of that first start
- **Order:** `hyprlock`, `swaylock`, `gtklock`. Newer versions of `hyprlock` refuse to lock without a config of their own, so without one it comes last (agent)
- **Decided by:** owner

## 2026-12-24: The saved copy of the config is the finished result, not the files

- **Why:** a config can include other files, and any of them can be the broken one. The result needs none of them
- **Instead of:** copying `stasis.kugi` and everything it includes
- **Cost:** a version of Stasis that stores settings differently can't use an older copy, and then acts as if there is none. The copy has a version number, which has to go up when that happens
- **Decided by:** agent with the owner's yes

## 2026-12-24: Stasis always starts with the main settings, not the last profile

- **Why:** a forgotten "presenting" profile could keep the screen from locking for weeks
- **Instead of:** remembering the profile across restarts. The spec doesn't say
- **Cost:** someone who always wants a profile has to switch to it after each start
- **Decided by:** owner

## 2026-12-24: `enabled false` only stops a step from running by itself

- **Why:** the spec's "presenting" profile turns `lock` off. Closing the laptop afterwards shouldn't let it sleep unlocked. Before sleep, on `loginctl lock-session` and with `stasis run`, the step still runs
- **Instead of:** treating the step as if it weren't there, as the spec's "turns the step off" could be read
- **Cost:** someone who never wants a lock before sleep has to set `lock-first false`
- **Decided by:** owner

## 2026-12-24: The names of the built-in steps are reserved

- **Why:** `step "lock"` wouldn't count as the real lock, and `stasis run lock` could run the wrong one
- **But:** only exactly `lock`, `screen-off` and `suspend`. Names such as `lock-a` are the user's choice
- **Decided by:** owner

## 2026-12-24: A custom step that already ran is skipped until you are back

- **Why:** `stasis run dim` followed by the countdown would dim twice. `brightnessctl -s` would then save the dimmed brightness as the usual one. The spec says the same: steps that already ran don't run again until you come back
- **Except:** `screen-off` and `suspend` run again at their time after `stasis run`. They are safe to repeat, and the compositor may have turned the screen back on by itself
- **Also:** `stasis run lock` is a real lock. After `stasis run`, Stasis looks for input after 1 second instead of 5, so a screen turned off by hand comes back
- **Cost:** `stasis run screen-off` while you keep moving the mouse without a 1-second break leaves the screen off until there is one
- **Decided by:** agent, except that `stasis run lock` is a real lock, which the owner agreed to

## 2026-12-24: A pause stops the countdown and nothing else

- **Why:** a forgotten pause shouldn't leave a sleeping laptop unlocked. Going to sleep and `loginctl lock-session` still lock the screen
- **Also:** pausing counts as being back, so a dimmed screen recovers, and the end of a pause starts a full countdown. Paused and locked at once shows as `locked`, with the pause in `holds`
- **Cost:** a pause can't be used to stop the lock before sleep. `lock-first false` does that
- **Decided by:** owner

## 2026-12-24: The socket adds `info` and a list of steps to the spec

- **Why:** a command that only wants the state once shouldn't have to subscribe, and `stasis info` shows the order the steps run in
- **Also:** unknown fields in a request are errors, so a typo can't turn a short pause into an endless one. `profile` and `power` stay out until Stasis knows them
- **Decided by:** agent with the owner's yes

## 2026-12-23: Before sleep, a locker counts as covering the screen after 1 second

- **Why:** the compositor tells only the locker when the screen is covered, and `hyprlock` or `swaylock` keep running until you unlock. If logind says locked, there is no wait at all. Otherwise a locker still running after a second is taken as good
- **Instead of:** always waiting the full 4 seconds, which slows down every sleep on setups that don't report to logind
- **Cost:** with a locker that starts very slowly, the desktop may show for a moment after waking
- **Decided by:** owner

## 2026-12-23: Before sleep, `lock` waits 2 seconds at most for `before`

- **Why:** logind gives Stasis about 5 seconds. A slow `before` could use them all, and the computer would sleep unlocked
- **Instead of:** the spec, which runs `before` and then `lock` without a limit
- **Cost:** a `before` that has to finish before locking has to be quick
- **Decided by:** owner

## 2026-12-23: A step at the same time as `lock` waits its full time again on the lock screen

- **Why:** it has no gap to `lock`, so it would run seconds after every touch. With `suspend` at the same time, that means suspending while you reach for the keyboard
- **Instead of:** the spec's "same gaps" taken literally
- **Cost:** moving such a step one second later changes its wait on the lock screen from its full time to one second
- **Decided by:** agent with the owner's yes

## 2026-12-23: `loginctl lock-session` runs the `lock` command

- **Why:** 1.7 users asked for it (#85), and it lets shortcuts and other programs lock through logind. It does nothing while the screen is already locked, so a `lock` command that is itself `loginctl lock-session` can't go round in circles (#69)
- **Instead of:** the spec, which doesn't mention it
- **Cost:** someone whose shell already answers that request gets two lockers, unless `lock` only asks the shell
- **Decided by:** owner

## 2026-12-23: Talk to D-Bus with `zbus`, and build releases for size

- **Why:** logind, UPower, app requests and notifications all use D-Bus. Only the `tokio` feature is on. `futures-core` is named too, for the trait that reads signals, but `zbus` brings it in anyway
- **Instead of:** writing a D-Bus client or running `busctl`
- **Cost:** 15 more crates and about 0.8 MB. Release builds use size settings to stay under the spec's 3 MB, so they take longer to build
- **Decided by:** owner

## 2026-12-23: `screen-off` runs again on the lock screen, even if it comes before `lock`

- **Why:** some people turn the screen off before locking (1.7 issues #16 and #74). The spec restarts only the steps after `lock`, so one touch would leave their lock screen lit for good
- **Instead of:** the spec's rule for every step. Other steps before `lock` still don't run again
- **Cost:** one more special case. A screen turned off by a named step doesn't get it
- **Decided by:** owner

## 2026-12-23: One manager decides, sources report and the runner waits

- **Why:** 1.7 stored conclusions next to facts and let services decide things, so the two drifted apart: wrong lock state, countdowns that never restarted, holds that never ended. Now `manager` gets events and the time, and returns actions. It keeps facts and works out the rest
- **Instead of:** rules spread over async tasks, which can't be tested without waiting
- **Cost:** every new source has to describe what it sees as an event, even when acting on it directly would be shorter
- **Decided by:** owner

## 2026-12-23: A step's time must be more than zero

- **Why:** in 1.7, `timeout 0` meant "run once when the plan starts". The spec's `run-on` says that more clearly, and a zero idle time would run the command on every input
- **Instead of:** keeping zero as a special case
- **Cost:** `run-on` isn't built yet, so for now nothing replaces it
- **Decided by:** owner

## 2026-12-23: A command holds up the next one for 5 seconds at most

- **Why:** 1.7 waited for every command, so order was right but one stuck command froze everything. One ordered queue with a limit, counted from each command's start, keeps the order without the freeze
- **Instead of:** the spec's 2 seconds, which would undo a slow fade before it finished
- **Cost:** a stuck command can delay the next by up to 5 seconds, and a fade longer than that can still finish late
- **Decided by:** owner

## 2026-12-22: The config can be Kugi or TOML

Replaced by "No TOML for now" (2026-12-26).

- **Why:** the owner wants both. They share the same settings, and if both files exist, `stasis.kugi` wins and a warning says `stasis.toml` is ignored
- **Instead of:** Kugi only, as the spec says. This replaces the spec there
- **Cost:** one more crate, `toml`. Kugi comes from `~/Projects/kugi` until it's published, so Stasis only builds where that folder exists
- **Decided by:** owner

## 2026-12-22: Step times count from the last input

- **Why:** `lock { at 5m }` means what it says, and an override can't shift every later step
- **Instead of:** counting from the previous step, as 1.7 does
- **Cost:** people moving from 1.7 have to convert their times
- **Decided by:** owner

## 2026-12-22: Names match with wildcards only

- **Why:** `*` and `?` cover the usual cases, and dropping `regex` saves space
- **Instead of:** regular expressions, as in 1.7
- **Cost:** complex 1.7 patterns have to be rewritten
- **Decided by:** owner

## 2026-12-22: No tray icon in 2.0

- **Why:** it added about 1.2 MB, and bars can show the status instead
- **Instead of:** a basic icon without a menu, which can come back if people ask
- **Cost:** people without a bar get no icon
- **Decided by:** owner

## 2026-12-22: A list in a profile replaces the main list

- **Why:** Kugi's `+` works between files, not between a file and its own profiles
- **Instead of:** adding to the main list
- **Cost:** entries worth keeping have to be repeated in the profile
- **Decided by:** owner

## 2026-12-22: Start Stasis 2 in a fresh repo

Replaced by 2026-12-27: Join the history of 1.7 and test on `dev` first.

- **Why:** it's a rewrite, and the owner wants a clean start
- **Instead of:** a branch of the 1.7 repo, which would have kept its history
- **Cost:** 1.7's history and issues stay in the old repo
- **Decided by:** owner
