# Playback controls

The player bar controls the playing song, and the queue shows what comes next. Playing needs a Premium sign-in; without one the app says so and offers the way to Library.

## Sub-features

- `playback-gate` explains the Premium sign-in when a signed-out user plays a song.
- `playback-shuffle` turns shuffle on or off.
- `playback-repeat` cycles repeat: off, all, one.
- `playback-mute` mutes and unmutes.
- `playback-queue` opens and closes the queue beside the page.
- `playback-song` plays, pauses, seeks and skips. Needs an account.

## How to get to it (user POV)

- Double-click a song in Search, an album or a playlist.
- Use the icons in the player bar.
- Press `S`, `R`, `M`, `Space`, the arrows or `Cmd+4`, outside a text field.
- Shuffle is also in Settings.

## Driving it with yumuzip-verify

Preconditions: the baseline, on Home (`$V key cmd+1`). The gate also needs internet access.

- **Shuffle.** `$V key s`. The icon turns to the accent color and `$V data settings.json` has `"shuffle": true`.
- **Repeat.** `$V key r`. `$V data settings.json` has `"repeat": "all"`; again gives `"one"`, then `"off"`.
- **Mute.** `$V key m`, then `$V wait "0%"`. `$V data settings.json` has `"muted": true`. `$V key m` brings back `100%`.
- **Queue.** `$V key cmd+4`, then `$V wait "Your queue is empty"`. `$V key cmd+4` closes it.
- **Gate.** Open the album Discovery as in [Browse](browse.md), then `$V double-click Aerodynamic`. `$V wait "Sign in with a YouTube Music"` finds the message, with an `Open Library` button under it. No sound plays.
- **Proof.** A shot of the player bar after each step, and `settings.json` for the first three.

## Gotchas

- With the search field focused, `S`, `R` and `M` type letters. Go to Home first.
- Song results repeat titles, so `double-click` often refuses there. An album page lists each once.
- `wait "0%"` also matches `100%`. Check `muted` in `settings.json`.
- `playback-song` cannot be proven signed out. Report it as not verified, with the missing sign-in as the reason.
- The icons have no text, so the script drives their shortcuts only.
