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

## 2026-12-22: Step times count from the previous step

- **Why:** the owner wants it to work as it does in 1.7. Steps run in file order, and the first counts from the last input
- **Instead of:** counting every step from the last input, as the spec says. This replaces the spec there
- **Cost:** changing one step's time moves every step after it
- **Decided by:** owner

## 2026-12-22: Step times count from the last input

**Replaced by** the entry above on 2026-12-22. An agent recorded this one before the owner had answered.

- **Why:** `lock { at 5m }` means what it says, and an override can't shift every later step
- **Instead of:** counting from the previous step, as 1.7 does
- **Cost:** people moving from 1.7 have to convert their times
- **Decided by:** owner

## 2026-12-22: Names match with wildcards only

- **Why:** `*` and `?` cover the usual cases, and dropping `regex` saves space
- **Instead of:** regular expressions, as in 1.7
- **Cost:** complex 1.7 patterns have to be rewritten
- **Decided by:** not settled yet. Waiting for the owner to confirm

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

- **Why:** it's a rewrite, and the owner wants a clean start
- **Instead of:** a branch of the 1.7 repo, which would have kept its history
- **Cost:** 1.7's history and issues stay in the old repo
- **Decided by:** owner
