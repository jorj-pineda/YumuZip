//! YumuZip, a native client for YouTube Music.
//!
//! `yumuzip` opens the app window. `yumuzip artist song` is the command-line
//! prototype: it searches and plays the top results in the terminal.

// On Windows YumuZip is a window program, so opening it from Explorer, Start or
// a shortcut shows no console window beside it. The terminal player attaches
// to the terminal it was started from instead; see `attach_terminal`.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod art_color;
mod backend;
mod equalizer;
mod fonts;
mod history;
mod loudness;
mod media_keys;
mod opus;
mod output;
mod paths;
mod player;
mod self_update;
mod session;
mod settings;
mod theme;
mod tools;
mod ui;
mod update;

use std::{
    error::Error,
    io::{self, BufRead},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use backend::{Backend, Event, NO_CONNECTION, metadata_client, search_failure};

fn main() {
    quiet_rustypipe_panics();
    self_update::note_start();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Started by an update: wait for the app it replaces to quit first.
    if args.first().map(String::as_str) == Some(self_update::AFTER_UPDATE_ARG) {
        args.remove(0);
        self_update::wait_for_previous();
    }
    let query = args.join(" ");
    if !args.is_empty() {
        attach_terminal();
    }
    let result = if args.is_empty() {
        // The window must run on the main thread (macOS requires it).
        app::run().map_err(|e| e.to_string().into())
    } else if query.trim().is_empty() {
        // Asked for the terminal player, but with nothing to search.
        eprintln!("usage: yumuzip [search terms]");
        std::process::exit(2);
    } else {
        check_premium(&Backend::new(Default::default()), PREMIUM_CHECK_TIMEOUT)
            .map_err(Into::into)
            .and_then(|()| tokio::runtime::Runtime::new().map_err(Into::into))
            .and_then(|runtime| runtime.block_on(run_cli(query)))
    };
    // Print errors as plain sentences, not Rust's debug format.
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

/// Gives the terminal player the terminal it was started from. A Windows
/// window program gets no console, so started straight from cmd or
/// PowerShell its output would go nowhere. When it already has an output
/// handle (through `cargo run`, or with output redirected), it attaches
/// nothing.
#[cfg(windows)]
fn attach_terminal() {
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn AttachConsole(process: u32) -> i32;
    }
    // SAFETY: both are plain Win32 calls with no pointers passed in.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out as isize == -1 {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_terminal() {}

/// How long each step of the terminal player's Premium check may take.
const PREMIUM_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Playing needs YouTube Music Premium in the terminal as in the window: the
/// same saved sign-in, asked the same question.
fn check_premium(backend: &Backend, timeout: Duration) -> Result<(), String> {
    const NO_ANSWER: &str = "Could not check your YouTube Music Premium status. Try again.";
    let (attempt, request) = (1, 1);
    backend.check_auth(attempt);
    loop {
        match backend.wait(timeout).ok_or(NO_ANSWER)? {
            Event::AuthChecked { result, .. } => {
                if !result? {
                    return Err(
                        "Playing needs YouTube Music Premium. Open YumuZip and sign in \
                         with a Premium account first."
                            .into(),
                    );
                }
                backend.check_premium(attempt, request);
            }
            Event::PremiumChecked { result, .. } => {
                return if result? {
                    Ok(())
                } else {
                    Err("Playback in YumuZip requires YouTube Music Premium.".into())
                };
            }
            _ => {}
        }
    }
}

async fn run_cli(query: String) -> Result<(), Box<dyn Error>> {
    // Search only, with its own metadata cache separate from GUI sign-in.
    let rp = metadata_client()?;

    let t = Instant::now();
    // In its own task, so a rustypipe panic (see quiet_rustypipe_panics) is
    // an error here instead of a crash.
    let search = tokio::spawn(async move { rp.query().music_search_tracks(&query).await });
    let results = match search.await {
        Ok(Ok(results)) => results,
        Ok(Err(e)) => return Err(search_failure(&e).into()),
        Err(_) => return Err(NO_CONNECTION.into()),
    };
    println!("search: {} ms", t.elapsed().as_millis());
    for (i, track) in results.items.items.iter().take(5).enumerate() {
        let artists: Vec<_> = track.artists.iter().map(|a| a.name.as_str()).collect();
        println!("  {}. {} - {}", i + 1, artists.join(", "), track.name);
    }
    let queue: Vec<Track> = results
        .items
        .items
        .iter()
        .take(5)
        .map(|t| Track {
            name: t.name.clone(),
            id: t.id.clone(),
        })
        .collect();
    if queue.is_empty() {
        return Err("no results".into());
    }

    // Playback blocks until the queue ends; keep it off the async runtime.
    tokio::task::spawn_blocking(move || play_queue(&queue)).await??;
    Ok(())
}

/// rustypipe 0.11.4 unwraps a network error when it fetches its visitor ID
/// (src/util/visitor_data.rs:113), so it panics when offline. Search runs in
/// its own task, which turns that panic into an error with a plain message;
/// this keeps the panic's own text out of the terminal. Panics anywhere else
/// still print as usual.
fn quiet_rustypipe_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Matches the crate's folder name with either path separator, as on
        // Windows.
        let in_rustypipe = info
            .location()
            .is_some_and(|at| at.file().contains("rustypipe-"));
        if !in_rustypipe {
            default(info);
        }
    }));
}

struct Track {
    name: String,
    id: String,
}

/// Play the queue in order, taking controls typed on stdin. While a track
/// plays, the next one is fetched once the current download is done, so it
/// starts without waiting for yt-dlp.
fn play_queue(queue: &[Track]) -> Result<(), player::PlayError> {
    println!(
        "controls: p pause/resume, s 90 | s +10 | s -10 seek, v 50 volume, n next, b back, q quit"
    );

    // Read lines on their own thread so the loop below can also notice the
    // end of a track.
    let (lines_tx, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut index = 0;
    let mut volume = 1.0;
    // The next track's audio, fetched ahead, with its place in the queue.
    let mut prefetched: Option<(usize, player::Audio)> = None;
    while let Some(track) = queue.get(index) {
        let started = Instant::now();
        let audio = match prefetched.take() {
            Some((i, audio)) if i == index => audio,
            _ => player::fetch(&track.id)?,
        };
        let playback = match player::Playback::start(audio, volume) {
            Ok(playback) => playback,
            // No sound device: no other track will play either.
            Err(e @ player::PlayError::Output(_)) => return Err(e),
            Err(e) => {
                eprintln!("Skipping {}: {e}", track.name);
                index += 1;
                continue;
            }
        };
        println!(
            "playing {}/{}: {} (first sound after {} ms)",
            index + 1,
            queue.len(),
            track.name,
            started.elapsed().as_millis()
        );

        // Where to go when this track stops: the next one unless a control
        // says otherwise.
        let mut go_to = index + 1;
        let mut prefetch_tried = false;
        while !playback.is_finished() {
            if !prefetch_tried && playback.audio().is_done() {
                prefetch_tried = true;
                if let Some(next) = queue.get(index + 1) {
                    // On failure, the normal fetch tries again when it is up.
                    match player::fetch(&next.id) {
                        Ok(audio) => prefetched = Some((index + 1, audio)),
                        Err(e) => eprintln!("could not fetch {} ahead: {e}", next.name),
                    }
                }
            }
            let line = match lines.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => continue,
                // No more input, for example stdin is not a terminal: just play.
                Err(RecvTimeoutError::Disconnected) => {
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }
            };
            match Control::parse(&line) {
                Some(Control::TogglePause) if playback.is_paused() => {
                    if let Err(e) = playback.resume() {
                        eprintln!("{e}");
                    }
                }
                Some(Control::TogglePause) => playback.pause(),
                Some(Control::Seek(to)) => {
                    let to = to.resolve(playback.position());
                    if let Err(e) = playback.seek(to) {
                        eprintln!("{e}");
                    }
                }
                Some(Control::Volume(percent)) => {
                    volume = percent / 100.0;
                    playback.set_volume(volume);
                }
                Some(Control::Next) => break,
                Some(Control::Back) => {
                    go_to = index.saturating_sub(1);
                    break;
                }
                Some(Control::Quit) => return Ok(()),
                None => {
                    eprintln!("unknown control: {line:?}");
                    continue;
                }
            }
            println!(
                "{} {}, volume {:.0}%",
                if playback.is_paused() {
                    "paused at"
                } else {
                    "playing at"
                },
                clock(playback.position()),
                playback.volume() * 100.0
            );
        }
        // Ended on its own but short: say why instead of moving on quietly.
        if playback.is_finished()
            && let Some(why) = playback.audio().failure()
        {
            eprintln!("{} stopped early: {why}", track.name);
        }
        if playback.is_finished() && go_to == queue.len() {
            thread::sleep(player::TAIL);
        }
        index = go_to;
    }
    Ok(())
}

/// A control typed while a track plays.
#[derive(Debug, PartialEq)]
enum Control {
    TogglePause,
    Seek(SeekTo),
    /// Volume in percent, 0 to 100.
    Volume(f32),
    Next,
    Back,
    Quit,
}

#[derive(Debug, PartialEq)]
enum SeekTo {
    /// Seconds from the start of the track.
    Start(u64),
    /// Seconds forward (positive) or back (negative) from where it is.
    Offset(i64),
}

impl SeekTo {
    fn resolve(&self, now: Duration) -> Duration {
        match *self {
            Self::Start(secs) => Duration::from_secs(secs),
            Self::Offset(secs) if secs < 0 => {
                now.saturating_sub(Duration::from_secs(secs.unsigned_abs()))
            }
            Self::Offset(secs) => now + Duration::from_secs(secs.unsigned_abs()),
        }
    }
}

impl Control {
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let control = match (words.next()?, words.next()) {
            ("p", None) => Self::TogglePause,
            ("q", None) => Self::Quit,
            ("n", None) => Self::Next,
            ("b", None) => Self::Back,
            ("s", Some(arg)) if arg.starts_with(['+', '-']) => {
                Self::Seek(SeekTo::Offset(arg.parse().ok()?))
            }
            ("s", Some(arg)) => Self::Seek(SeekTo::Start(arg.parse().ok()?)),
            ("v", Some(arg)) => {
                let percent: f32 = arg.parse().ok()?;
                if !(0.0..=100.0).contains(&percent) {
                    return None;
                }
                Self::Volume(percent)
            }
            _ => return None,
        };
        words.next().is_none().then_some(control)
    }
}

/// A position as minutes and seconds, like 3:07.
fn clock(at: Duration) -> String {
    let secs = at.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_player_needs_a_sign_in() {
        let backend = Backend::offline("offline");
        let refused = check_premium(&backend, Duration::from_secs(5)).unwrap_err();
        assert!(refused.contains("sign in"), "{refused}");
    }

    #[test]
    fn parses_controls() {
        assert_eq!(Control::parse("p"), Some(Control::TogglePause));
        assert_eq!(Control::parse(" q "), Some(Control::Quit));
        assert_eq!(Control::parse("n"), Some(Control::Next));
        assert_eq!(Control::parse("b"), Some(Control::Back));
        assert_eq!(
            Control::parse("s 90"),
            Some(Control::Seek(SeekTo::Start(90)))
        );
        assert_eq!(
            Control::parse("s +10"),
            Some(Control::Seek(SeekTo::Offset(10)))
        );
        assert_eq!(
            Control::parse("s -10"),
            Some(Control::Seek(SeekTo::Offset(-10)))
        );
        assert_eq!(Control::parse("v 50"), Some(Control::Volume(50.0)));
    }

    #[test]
    fn rejects_bad_controls() {
        for line in [
            "", "x", "s", "s abc", "v", "v 150", "v -1", "p now", "s 1 2",
        ] {
            assert_eq!(Control::parse(line), None, "{line:?}");
        }
    }

    #[test]
    fn seeking_back_stops_at_the_start() {
        let now = Duration::from_secs(5);
        assert_eq!(SeekTo::Offset(-10).resolve(now), Duration::ZERO);
        assert_eq!(SeekTo::Offset(10).resolve(now), Duration::from_secs(15));
        assert_eq!(SeekTo::Start(30).resolve(now), Duration::from_secs(30));
    }

    #[test]
    fn clock_shows_minutes_and_seconds() {
        assert_eq!(clock(Duration::from_secs(187)), "3:07");
        assert_eq!(clock(Duration::ZERO), "0:00");
    }
}
