//! The songs played in YumuZip, newest first, kept on this computer.
//!
//! YumuZip streams through yt-dlp, so its plays never reach the account's
//! YouTube Music history. This list is its own: it works signed out, stays
//! in the data folder, and Clear on the History page empties it.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::backend::{PlayTrack, write_file_atomic};

/// Songs kept. Older ones fall off the end.
pub const MAX_HISTORY: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    /// Newest first, each song once.
    #[serde(default)]
    pub tracks: Vec<PlayTrack>,
}

impl History {
    /// The saved history, or an empty one when the file is missing,
    /// unreadable or malformed.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut history: Self = serde_json::from_str(&raw).unwrap_or_default();
        history.tracks.retain(|t| !t.id.is_empty());
        history.tracks.truncate(MAX_HISTORY);
        history
    }

    /// Writes the history atomically to `path`.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut json = serde_json::to_string(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        json.push('\n');
        write_file_atomic(path, &json, false)
    }

    /// Puts `track` at the top, moving it up if it was already there.
    /// Returns whether anything changed.
    pub fn record(&mut self, track: &PlayTrack) -> bool {
        if track.id.is_empty() {
            return false;
        }
        if self.tracks.first() == Some(track) {
            return false;
        }
        self.tracks.retain(|t| t.id != track.id);
        self.tracks.insert(0, track.clone());
        self.tracks.truncate(MAX_HISTORY);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ArtistRef;

    fn track(id: &str) -> PlayTrack {
        PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: vec![ArtistRef {
                id: Some("UC1".to_string()),
                name: "Artist".to_string(),
            }],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        }
    }

    #[test]
    fn a_replayed_song_moves_to_the_top_once() {
        let mut history = History::default();
        assert!(history.record(&track("a")));
        assert!(history.record(&track("b")));
        assert!(!history.record(&track("b")), "already on top");
        assert!(history.record(&track("a")));
        let ids: Vec<_> = history.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert!(
            !history.record(&track("")),
            "songs without an id are skipped"
        );
    }

    #[test]
    fn keeps_the_newest_songs_up_to_the_limit() {
        let mut history = History::default();
        for i in 0..MAX_HISTORY + 5 {
            history.record(&track(&i.to_string()));
        }
        assert_eq!(history.tracks.len(), MAX_HISTORY);
        assert_eq!(history.tracks[0].id, (MAX_HISTORY + 4).to_string());
    }

    #[test]
    fn round_trips_and_ignores_a_damaged_file() {
        let dir = std::env::temp_dir().join(format!("yumu-history-test-{}", std::process::id()));
        let path = dir.join("history.json");
        let mut history = History::default();
        history.record(&track("a"));
        history.save_to(&path).unwrap();
        assert_eq!(History::load_from(&path), history);
        fs::write(&path, "{not json").unwrap();
        assert_eq!(History::load_from(&path), History::default());
        assert_eq!(
            History::load_from(&dir.join("missing.json")),
            History::default()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
