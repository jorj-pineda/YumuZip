//! Where Yumu keeps its files: one folder per user, the same one wherever
//! Yumu is started from.
//!
//! - Windows: `%LOCALAPPDATA%\Yumu`
//! - macOS: `~/Library/Application Support/Yumu`
//! - Linux and others: `$XDG_DATA_HOME/yumu`, else `~/.local/share/yumu`
//!
//! Sign-in, settings and rustypipe's cache sit at its top; downloaded
//! programs go in `tools/`. Before this folder existed, those files lived in
//! `cache/` under the folder Yumu was started from: [`adopt_old_cache`]
//! copies them over once.

use std::fs;
use std::path::{Path, PathBuf};

/// The folder Yumu used before, relative to where it was started.
const OLD_CACHE_DIR: &str = "cache";

/// The files [`adopt_old_cache`] brings over. Lock and temporary files stay.
const STATE_FILES: [&str; 3] = ["auth.json", "settings.json", "metadata.json"];

/// Yumu's folder for this user, or `None` when the system does not say where
/// the user's data goes.
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/Yumu"))
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(local).join("Yumu"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        Some(data.join("yumu"))
    }
}

/// The folder for sign-in, settings and rustypipe's cache. Without a user
/// data folder, falls back to `cache/` where Yumu was started, as before.
pub fn state_dir() -> PathBuf {
    data_dir().unwrap_or_else(|| PathBuf::from(OLD_CACHE_DIR))
}

/// The saved sign-in.
pub fn auth_file() -> PathBuf {
    state_dir().join("auth.json")
}

/// The saved settings.
pub fn settings_file() -> PathBuf {
    state_dir().join("settings.json")
}

/// rustypipe's cache for searching and browsing, kept apart from sign-in.
pub fn metadata_file() -> PathBuf {
    state_dir().join("metadata.json")
}

/// Copies sign-in, settings and the metadata cache from the old `cache/`
/// folder into the data folder, each only when the data folder lacks it, so
/// updating Yumu keeps you signed in. The old files are left where they are.
/// Errors are ignored: the worst case is signing in again.
pub fn adopt_old_cache() {
    if let Some(dir) = data_dir() {
        adopt_from(Path::new(OLD_CACHE_DIR), &dir);
    }
}

fn adopt_from(old: &Path, new: &Path) {
    if old == new || !old.is_dir() {
        return;
    }
    for name in STATE_FILES {
        let from = old.join(name);
        let to = new.join(name);
        if !from.is_file() || to.exists() {
            continue;
        }
        if fs::create_dir_all(new).is_err() {
            return;
        }
        // Copied to a temporary name and renamed, so a crash never leaves
        // half a file that would then block the copy for good. `fs::copy`
        // keeps the file's permissions, so a private sign-in stays private.
        let temp = new.join(format!(".{name}.adopt.{}", std::process::id()));
        if fs::copy(&from, &temp).is_ok() && fs::rename(&temp, &to).is_ok() {
            continue;
        }
        let _ = fs::remove_file(&temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "yumu-paths-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn old_files_are_copied_once_and_never_overwrite_new_ones() {
        let root = TempDir::new("adopt");
        let old = root.0.join("cache");
        let new = root.0.join("Yumu");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("auth.json"), "old auth").unwrap();
        fs::write(old.join("settings.json"), "old settings").unwrap();
        fs::write(old.join(".auth.json.lock"), "").unwrap();

        adopt_from(&old, &new);
        assert_eq!(
            fs::read_to_string(new.join("auth.json")).unwrap(),
            "old auth"
        );
        assert_eq!(
            fs::read_to_string(new.join("settings.json")).unwrap(),
            "old settings"
        );
        assert!(!new.join("metadata.json").exists());
        assert!(!new.join(".auth.json.lock").exists());
        assert!(old.join("auth.json").exists(), "old files stay");

        fs::write(new.join("auth.json"), "new auth").unwrap();
        fs::write(old.join("metadata.json"), "old metadata").unwrap();
        adopt_from(&old, &new);
        assert_eq!(
            fs::read_to_string(new.join("auth.json")).unwrap(),
            "new auth"
        );
        assert_eq!(
            fs::read_to_string(new.join("metadata.json")).unwrap(),
            "old metadata"
        );
        let leftovers: Vec<_> = fs::read_dir(&new)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".adopt."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn without_an_old_folder_nothing_is_created() {
        let root = TempDir::new("none");
        let new = root.0.join("Yumu");
        adopt_from(&root.0.join("cache"), &new);
        assert!(!new.exists());
    }
}
