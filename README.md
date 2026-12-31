<p align="center">
  <img src="assets/app-icon.svg" width="128" height="128" alt="YumuZip logo">
</p>

<h1 align="center">YumuZip</h1>

<p align="center">
  <strong>Less RAM. More jam.</strong>
</p>

<p align="center">
  Experience YouTube Music at native speed with a lightweight desktop client built in Rust.
</p>

<p align="center">
  <a href="https://yumuzip.app"><strong>Download at yumuzip.app</strong></a>
</p>

YumuZip runs on Windows, macOS and Linux. It draws its own interface with
[egui](https://github.com/emilk/egui) and preloads the next song when
possible to shorten the wait when you skip ahead. There's no embedded
browser, Electron or telemetry.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/home-dark.png">
  <img src="assets/home-light.png" alt="YumuZip Home showing new releases, top artists and playback controls" width="1100">
</picture>

[Dark theme](assets/home-dark.png) · [Light theme](assets/home-light.png)

## What you can do

- Get suggestions as you type and search songs, artists, albums and playlists.
- Open the queue beside the page you're browsing, start a radio station
  from a song or let autoplay pick what comes next.
- Right-click an album or playlist on Home, in Search or in your library to
  play it, queue it or copy its link.
- Like a track, save it to a playlist and revisit your library.
- Find songs you played again under History, kept on your computer.
- Read lyrics when available or switch to the Mini player with
  `Ctrl+Shift+M` (`Cmd+Shift+M` on macOS).
- Control playback from the keyboard: Space, the arrow keys, `S` for
  shuffle, `R` for repeat and `=` to like a song. In the queue, Tab to a
  song and press `Alt+↑` or `Alt+↓` to move it. Settings lists every
  shortcut.

You can search and browse without signing in. **Playback in the app requires
YouTube Music Premium.**

## Install

Download YumuZip for Windows, macOS or Linux from
[yumuzip.app](https://yumuzip.app). The site also shows the first-launch steps
on macOS and Windows. Every build is listed with its SHA-256 checksum on
[GitHub Releases](https://github.com/jorj-pineda/YumuZip/releases).
The app checks for new versions and links to the download when one is out.

On macOS you can also install it with Homebrew:

```sh
brew tap jorj-pineda/tap
brew trust jorj-pineda/tap   # Homebrew 7 asks before loading a third-party tap
brew install --cask jorj-pineda/tap/yumuzip
```

For Nightly builds, install `jorj-pineda/tap/yumuzip@nightly` instead. The
two casks conflict, so pick one.

Releases are not signed yet, so macOS and Windows ask you to confirm on
the first launch. See the [code signing policy](https://yumuzip.app/code-signing/)
for the current status.

## Run from source

YumuZip is in early development. The executable is `yumuzip`. Existing users keep
their sign-in, settings and playback tools in the original `Yumu` data folder
(`yumu` on Linux).

Install [Rust](https://rustup.rs/) 1.95 or newer, Git and
[CMake](https://cmake.org/) (it builds the Opus decoder). On Windows, install
the Visual Studio C++ build tools with the Windows SDK, and CMake with
`winget install Kitware.CMake`. The build tools include their own CMake but
do not put it on `PATH`; to use that copy instead, set `CMAKE` to its
`cmake.exe`, for example
`C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe`.
On macOS, install the Xcode Command Line Tools
and `brew install cmake`. On Ubuntu, install the build dependencies with
`sudo apt install build-essential cmake pkg-config libasound2-dev`.

```sh
git clone https://github.com/jorj-pineda/YumuZip.git
cd YumuZip
cargo run --release --locked
```

On first launch, the app downloads and verifies yt-dlp and Deno for playback.
Choose **Sign in** in the sidebar and follow the device-code instructions.
Then double-click a song to play it and queue the results that follow.

The command-line prototype skips tool setup. Let the desktop app finish
setup first, or install yt-dlp and Deno on your PATH. Then run `cargo run --release --locked -- "artist song"`
to search and play the top results in the terminal. It uses the desktop app's
sign-in, so sign in there first with your Premium account.

## Performance

These numbers come from YumuZip sitting idle on Home with playback stopped.

| What we measured | macOS 26 (M1 Pro) | Windows 11 (Ryzen 7 5700) |
| --- | ---: | ---: |
| Memory | 110–123 MB footprint | 54–56 MiB private working set |
| CPU at idle | 0.0% | 0.0% |
| Release executable, excluding yt-dlp and Deno | 16.0 MiB (Apple silicon) | 19.7 MiB |

macOS and Windows measure memory in different ways, so compare each column
with other apps on the same system, not with the other column. On a Mac, the
footprint (the Memory column in Activity Monitor) includes the window's Retina
drawing buffers. Those buffers took about 47 MB of the total and grow with the
window size.

<details>
<summary>How we measured on macOS</summary>

On December 14, 2026, we ran the [release build](https://github.com/jorj-pineda/YumuZip/commit/94a0b5f)
on a MacBook Pro with an M1 Pro chip and its built-in Retina display, running
macOS 26.7. We ran it twice in each theme (dark and light). The app ran signed
out with a 1100 × 700 Home view and playback tools already installed. We
waited 18 seconds after launch, then read the physical footprint with
`footprint` every five seconds, six times per run. That gave 24 samples
between 110 and 123 MB, and the value never changed within a run. We read
CPU time with `ps` before and after each run, about 25 seconds apart. It
went up by 10 ms at most, and `top` showed 0.0% every time.

</details>

<details>
<summary>How we measured on Windows 11</summary>

On December 13, 2026, we ran the [release build](https://github.com/jorj-pineda/YumuZip/commit/e7026fa)
on an AMD Ryzen 7 5700, twice per theme (dark and light). The app ran signed out
with a 1100 × 700 Home view and playback tools already installed. We waited 18
seconds after launch, then sampled the Windows private working set every five
seconds for six samples per run (24 samples total: 54.2–55.8 MiB). We divided
the change in process CPU time by elapsed time to get single-core usage.

These figures cover the idle app process only. Artwork, fonts and playback
can change memory use, especially when playing long tracks.

</details>

## Contributing

Found a bug? [Search existing issues](https://github.com/jorj-pineda/YumuZip/issues)
or share the steps to reproduce it. The [contributor guide](CONTRIBUTING.md)
covers setup, testing and how to propose a change.

## Credits and license

YumuZip builds on [Spotifast](https://github.com/crmne/spotifast) and takes
inspiration from [Kaset](https://github.com/sozercan/kaset).
See the [MIT license](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES.md).

YumuZip is an independent project. It is not affiliated with, endorsed by
or sponsored by Google or YouTube.
