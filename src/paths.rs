//! Where Yumu keeps its files: one folder per user, the same one wherever
//! Yumu is started from.
//!
//! - Windows: `%LOCALAPPDATA%\Yumu`
//! - macOS: `~/Library/Application Support/Yumu`
//! - Linux and others: `$XDG_DATA_HOME/yumu`, else `~/.local/share/yumu`
//!
//! Sign-in, settings and rustypipe's cache sit at its top; downloaded
//! programs go in `tools/`. Before this folder held them, they lived in
//! `cache/` under the folder Yumu was started from. Nothing is copied from
//! there (Yumu had no release then, so the few who used it sign in again);
//! it is used only when the system names no data folder.

use std::path::PathBuf;

/// Yumu's folder for this user, or `None` when the system does not say where
/// the user's data goes.
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(env_dir("HOME")?.join("Library/Application Support/Yumu"))
    }
    #[cfg(target_os = "windows")]
    {
        Some(env_dir("LOCALAPPDATA")?.join("Yumu"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let data =
            env_dir("XDG_DATA_HOME").or_else(|| Some(env_dir("HOME")?.join(".local/share")))?;
        Some(data.join("yumu"))
    }
}

/// A folder named by an environment variable, only when it is an absolute
/// path: an empty or relative one would tie Yumu's files to wherever it was
/// started from again.
fn env_dir(name: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os(name)?)).filter(|dir| dir.is_absolute())
}

/// The folder for sign-in, settings and rustypipe's cache. Without a user
/// data folder, falls back to `cache/` where Yumu was started, as before.
pub fn state_dir() -> PathBuf {
    data_dir().unwrap_or_else(|| PathBuf::from("cache"))
}

/// The saved sign-in.
pub fn auth_file() -> PathBuf {
    state_dir().join("auth.json")
}

/// The saved settings.
pub fn settings_file() -> PathBuf {
    state_dir().join("settings.json")
}

/// The songs played in YumuZip, newest first.
pub fn history_file() -> PathBuf {
    state_dir().join("history.json")
}

/// The queue and position to open with again.
pub fn session_file() -> PathBuf {
    state_dir().join("session.json")
}

/// rustypipe's cache for searching and browsing, kept apart from sign-in.
pub fn metadata_file() -> PathBuf {
    state_dir().join("metadata.json")
}
