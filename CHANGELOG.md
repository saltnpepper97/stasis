# Changelog

What changed for people who use this project. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org).

<!-- Group lines under Added, Changed, Deprecated, Removed, Fixed or Security. Leave out groups with nothing in them.
Good: "The screen now locks before the computer sleeps."
Bad:  "Refactored SleepManager::prepare()." -->

## [Unreleased]

### Added

- Runs your commands from `stasis.kugi` after you stop using the computer, and their `resume` commands when you come back.
- Knows the screen is locked while your `lock` command runs. Typing on the lock screen restarts only the steps after `lock`, and the other `resume` commands wait until you unlock.
