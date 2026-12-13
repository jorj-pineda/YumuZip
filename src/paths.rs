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

/// Written to the data folder once the old `cache/` has been copied, so it
/// is copied only once: after signing out, the old sign-in stays behind.
const ADOPTED_MARKER: &str = "adopted-old-cache";

/// Copies sign-in, settings and the metadata cache from the old `cache/`
/// folder into the data folder, once, each only when the data folder lacks
/// it, so updating Yumu keeps you signed in. The old files are left where
/// they are. Errors are ignored: the worst case is signing in again.
pub fn adopt_old_cache() {
    if let Some(dir) = data_dir() {
        adopt_from(Path::new(OLD_CACHE_DIR), &dir);
    }
}

fn adopt_from(old: &Path, new: &Path) {
    if old == new || !old.is_dir() || new.join(ADOPTED_MARKER).exists() {
        return;
    }
    if fs::create_dir_all(new).is_err() {
        return;
    }
    for name in STATE_FILES {
        let from = old.join(name);
        if from.is_file() {
            let _ = adopt_file(&from, new, name);
        }
    }
    let _ = fs::write(new.join(ADOPTED_MARKER), "");
}

/// Copies `from` into `dir` as `name` unless a file of that name is already
/// there, even one another Yumu window saved a moment ago: the copy is
/// published with a hard link, which fails rather than replace a file.
fn adopt_file(from: &Path, dir: &Path, name: &str) -> std::io::Result<()> {
    let bytes = fs::read(from)?;
    let temp = dir.join(format!(".{name}.adopt.{}", std::process::id()));
    let _ = fs::remove_file(&temp);
    let result = write_private(&temp, &bytes).and_then(|()| fs::hard_link(&temp, dir.join(name)));
    let _ = fs::remove_file(&temp);
    result
}

/// Writes a new file only its owner can read (on Unix; Windows keeps the
/// user folder's own permissions), private before any bytes go in.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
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
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("auth.json"), "old auth").unwrap();
        fs::write(old.join("settings.json"), "old settings").unwrap();
        fs::write(old.join(".auth.json.lock"), "").unwrap();
        // Saved by another window before this one got to copy it.
        fs::write(new.join("settings.json"), "new settings").unwrap();

        adopt_from(&old, &new);
        let read = |name: &str| fs::read_to_string(new.join(name)).unwrap();
        assert_eq!(read("auth.json"), "old auth");
        assert_eq!(read("settings.json"), "new settings");
        assert!(!new.join("metadata.json").exists());
        assert!(!new.join(".auth.json.lock").exists());
        assert!(old.join("auth.json").exists(), "old files stay");
        let leftovers = fs::read_dir(&new)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".adopt."))
            .count();
        assert_eq!(leftovers, 0);

        // Signing out removes the sign-in; the old copy must not return.
        fs::remove_file(new.join("auth.json")).unwrap();
        fs::write(old.join("metadata.json"), "old metadata").unwrap();
        adopt_from(&old, &new);
        assert!(!new.join("auth.json").exists());
        assert!(!new.join("metadata.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_copied_sign_in_is_private_even_when_the_old_one_was_not() {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new("mode");
        let old = root.0.join("cache");
        let new = root.0.join("Yumu");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("auth.json"), "old auth").unwrap();
        fs::set_permissions(old.join("auth.json"), fs::Permissions::from_mode(0o644)).unwrap();

        adopt_from(&old, &new);
        let mode = fs::metadata(new.join("auth.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn without_an_old_folder_nothing_is_created() {
        let root = TempDir::new("none");
        let new = root.0.join("Yumu");
        adopt_from(&root.0.join("cache"), &new);
        assert!(!new.exists());
    }
}
