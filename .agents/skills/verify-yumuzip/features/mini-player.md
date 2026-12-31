# Mini player

The mini player shrinks the window to the playing song and its controls and keeps it above other windows.

## Sub-features

- `mini-open` shrinks the window.
- `mini-close` brings back the full window, at its old size and on the same page.

## How to get to it (user POV)

- Press `Cmd+Shift+M` in either window.
- Click the mini player icon at the bottom right, or the same icon in the mini player.

## Driving it with yumuzip-verify

Preconditions: the baseline.

- **Open.** `$V click History`, `$V shot mini-before`, `$V key cmd+shift+m`, `$V shot mini-open`. The window is 420 points wide, shows `Nothing playing`, and has no sidebar.
- **Close.** `$V key cmd+shift+m`, then `$V wait "Songs you played"`. The full window is back on History. Take `$V shot mini-closed`.
- **Proof.** The three shots. The first and last have the same size and page.

## Gotchas

- The icon has no text, so the script cannot click it. Report that entry point as not driven.
- "Above other windows" does not show in a capture of one window. Report it as not checked.
