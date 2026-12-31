# YumuZip verification map

The maintained recipes for checking what a user can do in YumuZip's window.
Read this, then the file for the feature you changed.

## Baseline preconditions

- `V=.agents/skills/verify-yumuzip/scripts/yumuzip-verify`, from the repository root.
- `$V launch` succeeded and `$V doctor` prints `ok`.
- The app is signed out, on a fresh data folder: Dark theme, 100% zoom, empty queue and history.
- Search and Home need the internet. Settings and the mini player do not.

## Driving conventions

- Start each recipe from the baseline. After a recipe that changes settings, run `cleanup` and `launch`.
- Quoted text is literal, but its case does not matter.
- Results come from YouTube Music and change. Check for the artist or the query, not for a song's place in a list.

## Proof and skip reporting

- Take a shot before and after the action, and look at both.
- Reach the feature by every entry point its file lists. Name any you skipped, with the reason.
- Report a step that fails as failed. Do not swap in an easier one.
- Say "macOS, signed out". This harness proves nothing about other systems or signed-in use.

## Feature entry contract

Each file has an H1, one paragraph on what the user sees, then four H2s in this
order: `Sub-features`, `How to get to it (user POV)`,
`Driving it with yumuzip-verify` and `Gotchas`. Keep code details out.

## Features

- [Settings](settings.md): theme, zoom and playback choices, saved at once.
- [Search](search.md): suggestions, results by kind, and no matches.
- [Browse](browse.md): Home, album pages, Library, History, and going back.
- [Mini player](mini-player.md): the window shrunk to the playing song.
- [Playback controls](playback.md): shuffle, repeat, mute, the queue, and the Premium gate.
