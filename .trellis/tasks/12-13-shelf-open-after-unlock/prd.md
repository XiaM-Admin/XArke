# Expand the shelf after unlocking

## Goal

After the user enters the right password, the shelf opens its items right away in that window,
instead of staying folded to its heading until another click.

## Background

- A startup-sealed (or otherwise folded) shelf shows only its heading; the way in is the row's
  gesture, the menu's "Unlock…", or the placeholder's Unlock button.
- The unlock dialog closes on success, but `Workspace::shelf_open` stays `false`, so the user must
  click the row again to see the items they just unlocked.
- The idle auto-lock's fold (`fold_shelf_after_auto_lock`) and "Lock now" behaviour must not change.

## Requirements

- A successful unlock (any entry: row gesture, menu, placeholder button) opens the shelf's group
  in the window that asked for the password.
- Already open: nothing changes (no double toggle, no lost state).
- Other windows: unlocking still unlocks the store everywhere, but only the asking window expands;
  windows the user left folded stay folded.
- A wrong password, Escape, or a check that lands after the dialog closed must not expand anything.
- "Set password" (which locks at once), "Change password", "Remove password", "Reset", "Lock now"
  and the idle auto-lock's fold keep their current open/closed behaviour.
- Opening this way uses the same path as a click: recheck the items' existence and run the usual
  drop-in cue.

## Acceptance Criteria

- [ ] With the shelf folded and sealed, unlocking via the password dialog shows the item rows
      without another click (`shelf-item-*` drawn, no `shelf-locked`).
- [ ] The same holds for the gesture (Double/Triple) and the menu entry.
- [ ] Escape / wrong password leaves the group as folded as it was.
- [ ] Existing shelf-lock and idle auto-lock tests pass, with the two fold tests updated to the new
      post-unlock state.

## Notes

- Lightweight task: PRD-only; one behaviour change plus tests and the shelf-lock spec wording.
