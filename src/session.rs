//! The queue, song and position YumuZip was closed with, to open with again.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::backend::{PlayTrack, write_file_atomic};

/// Songs saved, and how many of them may come before the current one. A
/// playlist can hold thousands; the file is written on every song change.
const MAX_SONGS: usize = 500;
const MAX_PLAYED: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub queue: Vec<PlayTrack>,
    /// The current song's place in `queue`.
    pub index: usize,
    /// How far into it playback was.
    #[serde(default)]
    pub position_secs: u64,
}

impl Session {
    /// The songs around `index`, at most [`MAX_SONGS`] of them.
    pub fn new<'a>(
        queue: impl ExactSizeIterator<Item = &'a PlayTrack>,
        index: usize,
        position_secs: u64,
    ) -> Self {
        let skipped = index.saturating_sub(MAX_PLAYED);
        Self {
            queue: queue.skip(skipped).take(MAX_SONGS).cloned().collect(),
            index: index - skipped,
            position_secs,
        }
    }

    /// The saved session, or an empty one when the file is missing or
    /// makes no sense.
    pub fn load_from(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .filter(|session| session.index < session.queue.len())
            .unwrap_or_default()
    }

    /// Writes the session atomically to `path`.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut json = serde_json::to_string(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        json.push('\n');
        write_file_atomic(path, &json, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(count: usize) -> Vec<PlayTrack> {
        (0..count)
            .map(|i| PlayTrack {
                id: i.to_string(),
                title: format!("Song {i}"),
                subtitle: "Artist".to_string(),
                artists: Vec::new(),
                album: None,
                duration_secs: Some(200),
                artwork: None,
            })
            .collect()
    }

    #[test]
    fn a_long_queue_keeps_the_songs_around_the_current_one() {
        let queue = songs(3000);
        let session = Session::new(queue.iter(), 1000, 42);
        assert_eq!(session.queue.len(), MAX_SONGS);
        assert_eq!(session.queue[session.index].id, "1000");
        assert_eq!(session.queue[0].id, "950");

        let start = Session::new(queue.iter(), 3, 0);
        assert_eq!(start.queue[start.index].id, "3");
        assert_eq!(start.queue[0].id, "0");
    }

    #[test]
    fn round_trips_and_ignores_a_damaged_file() {
        let dir = std::env::temp_dir().join(format!("yumu-session-test-{}", std::process::id()));
        let path = dir.join("session.json");
        let session = Session::new(songs(3).iter(), 1, 42);
        session.save_to(&path).unwrap();
        assert_eq!(Session::load_from(&path), session);
        for damaged in ["{not json", r#"{"queue": [], "index": 4}"#] {
            fs::write(&path, damaged).unwrap();
            assert_eq!(Session::load_from(&path), Session::default());
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
