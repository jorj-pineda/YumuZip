---
name: verify-yumuzip
description: Launch the real YumuZip desktop app on macOS with a disposable data folder, drive its window as a user would, and save screenshots and saved state as proof. Use to check a user-facing change to the window (search, browsing, settings, the mini player, playback controls), to reproduce a UI bug, or to capture evidence for a pull request.
---

# Verify YumuZip

YumuZip's primary surface is one egui window. `scripts/yumuzip-verify` builds
this checkout, opens it signed out on an empty data folder, and drives it. From
the repository root:

```sh
V=.agents/skills/verify-yumuzip/scripts/yumuzip-verify
$V launch
$V doctor
$V click Settings
$V wait Appearance
$V shot settings-open
$V cleanup
```

It needs macOS, the Xcode Command Line Tools, the README's build tools, and
Screen Recording and Accessibility permission for the app running the shell.
There is no harness for Windows or Linux: report those as not driven.

`yumuzip artist song`, the terminal prototype, is a second surface. It needs a
Premium sign-in, so this skill does not cover it.

## Launch

`$V launch` builds with `cargo build --release --locked` into this worktree's
own `target/`, starts the app, and returns once the sidebar's **Sign in** button
is on screen. A first build takes several minutes, so run it in the background;
after that, launch takes seconds. Home's shelves arrive from the network later:
`wait` for what you need.

Each run lives in `target/verify-yumuzip/<run>/`. For two at once, give each its
own name with `VERIFY_RUN=<name>`. Launch refuses a run that is already open.

The app finds its data folder through `HOME`, so launch gives it a new one. It
clones only yt-dlp and Deno from the user's data folder; without them there, the
app downloads about 100 MB. Never copy `auth.json` in. A check that needs an
account needs the user's permission each time, and is outside this skill.

## Doctor

`$V doctor` changes nothing. It checks that the process is the one this run
started, that it runs this checkout's build, that the source has not changed
since, that it is signed out, and that its window can be captured and read. Run
it first when anything looks off.

## Drive

| Command | What it does |
| --- | --- |
| `text` | print the text on screen with each line's place |
| `click <text>`, `double-click <text>` | click the one line that reads exactly `<text>` |
| `key <combo>` | press keys: `cmd+2`, `cmd+shift+m`, `enter`, `escape`, `tab` |
| `type <text>` | type into the focused field |
| `wait <text> [seconds]` | wait for a line containing `<text>` (15 s by default) |

Settings lists every shortcut; `SHORTCUTS` in `src/ui/keys.rs` is the source.

- Input goes to this process alone. It does not move the user's pointer or take
  focus, and it works while the screen is locked.
- `click` fails and prints the screen when the text is there twice or not at
  all. Pick other text or a shortcut; do not add coordinates.
- Matching ignores case. Text is read from a picture, so a letter can come out wrong ("datt punk") and
  icons come out as stray characters. Run `text` before choosing what to click,
  and `wait` for a short, distinctive part of a line.
- Icon-only controls have no text. Use their shortcut.
- There is no scrolling. `key cmd+-` zooms out to fit more of a page and
  `key cmd+0` puts it back; both are saved in `settings.json`.
- Confirm each step by its result before the next one.

Never click **Sign in**, an update button or an About link: they start a
sign-in, change the app or open the user's browser.

## Evidence

`shot <name>` saves the window as `<name>.png` and its text as `<name>.txt`. Each
name works once per launch.
`data settings.json` (or `history.json`, `session.json`) saves a copy of what the
app wrote. Both go to `target/verify-yumuzip/<run>/evidence/<launch time>/`,
beside `actions.log`, `build.txt` (commit and binary hash) and `app.log`.

A proof has:

- a shot before the action, the action, and a shot of the result;
- the saved file as well as the screen, when the feature saves something;
- the real user path: clicks and keys, never an edited settings file;
- a look at each PNG. The text alone misses color, layout and icons.

Name the feature file, sub-feature and entry point each artifact proves. Upload
evidence to the pull request; never commit it. `cargo clean` deletes it.

## Cleanup

`$V cleanup` quits the process this run started and deletes its data folder. It
keeps the evidence and prints where it is. Run it after a failed run too. Never
quit YumuZip by name: the user's own copy may be open.

## Feature map

[features/README.md](features/README.md) says what each feature does, every way
to reach it, and what proves it works.
