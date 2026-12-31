# Settings

Settings changes how YumuZip looks and plays. Each choice applies at once and is saved without a Save button.

## Sub-features

- `settings-open` shows the Settings page.
- `settings-theme` recolors the whole window and saves the theme.
- `settings-playback` turns Shuffle, Autoplay and Normalize volume on or off.
- `settings-zoom` resizes the interface.

## How to get to it (user POV)

- Click **Settings** at the bottom of the sidebar.
- Zoom also works from any page with `Cmd+Minus`, `Cmd+Plus` and `Cmd+0`.

## Driving it with yumuzip-verify

Preconditions: the baseline.

- **Open.** `$V click Settings`, then `$V wait Appearance`. The Theme menu reads `Dark theme`. Take `$V shot settings-before`.
- **Theme.** `$V click "Dark theme"`, `$V wait "Light theme"`, `$V click "Light theme"`. The window turns light and the menu reads `Light theme`. `$V data settings.json` has `"theme": "light"`. Take `$V shot settings-light`.
- **Playback.** `$V click Autoplay`. Its check mark goes. `$V data settings.json` has `"autoplay": false`.
- **Zoom.** `$V key cmd+-`, then `$V wait "90%"`. `$V data settings.json` has `"zoom": 0.9`. `$V key cmd+0` brings back `100%`.
- **Proof.** Both shots, and the copy of `settings.json` after each change.

## Gotchas

- `settings.json` does not exist until the first change. `data settings.json` failing before that is correct.
- Check marks are read as stray characters. Judge them from the PNG and `settings.json`.
- `100%` is also the volume in the player bar. Judge the return to 100% zoom from `settings.json`.
- Sections below Playback start off screen. Zoom out to reach them, which also changes `zoom`.
