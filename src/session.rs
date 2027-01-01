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
    /// makes no sense. An unreadable song or position falls back alone,
    /// keeping the rest of the queue.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut root) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&raw)
        else {
            return Self::default();
        };
        let Some(serde_json::Value::Array(items)) = root.remove("queue") else {
            return Self::default();
        };
        let Some(saved_index) = root
            .remove("index")
            .and_then(|value| serde_json::from_value::<usize>(value).ok())
            .filter(|&index| index < items.len())
        else {
            return Self::default();
        };
        let mut position_secs = root
            .remove("position_secs")
            .and_then(|value| serde_json::from_value::<u32>(value).ok())
            .map(u64::from)
            .unwrap_or(0);

        let mut queue = Vec::new();
        let mut index = 0usize;
        let mut current_kept = false;
        for (i, item) in items.into_iter().enumerate() {
            let Some(track) = serde_json::from_value::<PlayTrack>(item)
                .ok()
                .filter(|t| !t.id.is_empty())
            else {
                continue;
            };
            if i == saved_index {
                index = queue.len();
                current_kept = true;
            } else if i < saved_index {
                index = queue.len() + 1;
            }
            queue.push(track);
        }
        if queue.is_empty() {
            return Self::default();
        }
        if !current_kept {
            index = index.min(queue.len() - 1);
            position_secs = 0;
        }
        let skipped = index.saturating_sub(MAX_PLAYED);
        queue.drain(..skipped);
        queue.truncate(MAX_SONGS);
        Self {
            queue,
            index: index - skipped,
            position_secs,
        }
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

    #[test]
    fn unreadable_position_or_entry_keeps_the_rest_of_the_queue() {
        let dir = std::env::temp_dir().join(format!("yumu-session-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let list = songs(3);

        // An unreadable position falls back to 0 without losing the queue.
        for bad_pos in [
            serde_json::Value::Null,
            serde_json::json!(-5),
            serde_json::json!(u64::MAX),
            serde_json::json!("42"),
        ] {
            let file = serde_json::json!({
                "queue": list,
                "index": 1,
                "position_secs": bad_pos,
            });
            fs::write(&path, file.to_string()).unwrap();
            assert_eq!(
                Session::load_from(&path),
                Session {
                    queue: list.clone(),
                    index: 1,
                    position_secs: 0,
                },
                "position_secs={bad_pos}"
            );
        }

        // Unreadable or empty-id entries before and after the current song are
        // skipped while keeping index pointed at the same current song.
        let file = serde_json::json!({
            "queue": [
                null,
                list[0],
                {"id": "", "title": "Blank"},
                list[1],
                {"id": "bad", "title": "Bad", "duration_secs": "long"},
                list[2],
            ],
            "index": 3,
            "position_secs": 42,
            "future_field": true,
        });
        fs::write(&path, file.to_string()).unwrap();
        assert_eq!(
            Session::load_from(&path),
            Session {
                queue: list.clone(),
                index: 1,
                position_secs: 42,
            }
        );

        // When the current song itself cannot be read, position resets to 0
        // and index moves to the next surviving song (or the last one).
        let middle_bad = serde_json::json!({
            "queue": [list[0], null, list[2]],
            "index": 1,
            "position_secs": 42,
        });
        fs::write(&path, middle_bad.to_string()).unwrap();
        assert_eq!(
            Session::load_from(&path),
            Session {
                queue: vec![list[0].clone(), list[2].clone()],
                index: 1,
                position_secs: 0,
            }
        );

        let end_bad = serde_json::json!({
            "queue": [list[0], list[1], null],
            "index": 2,
            "position_secs": 42,
        });
        fs::write(&path, end_bad.to_string()).unwrap();
        assert_eq!(
            Session::load_from(&path),
            Session {
                queue: vec![list[0].clone(), list[1].clone()],
                index: 1,
                position_secs: 0,
            }
        );

        // A root that isn't an object, a bad index, or a queue with no readable
        // songs returns the default empty session.
        for malformed in [
            "[]",
            "null",
            r#"{"queue": null, "index": 0}"#,
            r#"{"queue": [null], "index": 0}"#,
            r#"{"queue": [{"id": "0", "title": "Song 0"}], "index": "0"}"#,
            r#"{"queue": [{"id": "0", "title": "Song 0"}], "index": 1}"#,
        ] {
            fs::write(&path, malformed).unwrap();
            assert_eq!(Session::load_from(&path), Session::default(), "{malformed}");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
