//! Installs a newer YumuZip from inside the app: downloads the release's
//! file for this platform, checks it against the release's `SHA256SUMS.txt`,
//! unpacks it next to the installed app, and on "Restart to update" puts it
//! in place of the running copy and starts it.
//!
//! - macOS: the whole `YumuZip.app` bundle is swapped for the new one. The
//!   running app keeps its files open, so moving the old bundle aside is safe.
//! - Windows: a running `yumuzip.exe` cannot be replaced, but it can be
//!   renamed. It becomes `yumuzip.exe.old`, the new one takes its name, and
//!   the next start deletes the old file.
//! - Linux: the new program is renamed over the old one in one step.
//!
//! Everything here touches the network or the disk, so it runs on the
//! backend, never the UI thread. Nothing runs until the user clicks.

use std::path::{Path, PathBuf};

use crate::tools::Progress;

/// Release files are downloaded from here, by tag. Built from the version
/// the update check found, never from text in a response.
const DOWNLOAD_PREFIX: &str = "https://github.com/jorj-pineda/YumuZip/releases/download/";

/// The argument a relaunched app is started with: it waits for the old one
/// to quit before opening its window.
pub const AFTER_UPDATE_ARG: &str = "--after-update";

/// Next to the installed app, so the swap is a rename on the same disk.
const STAGING_DIR: &str = ".yumuzip-update";

/// Where the old macOS bundle waits until it is deleted.
const OLD_BUNDLE: &str = ".yumuzip-old.app";

/// Held by the app that is restarting until it exits; the new one waits for
/// it (see [`wait_for_previous`]).
const RESTART_LOCK: &str = "restart.lock";

/// The installed app this process runs from, and how to replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// macOS: the `.app` bundle.
    Bundle(PathBuf),
    /// Windows and Linux: the program file.
    Program(PathBuf),
}

impl Target {
    /// The folder the app sits in, where the update is unpacked.
    fn folder(&self) -> Option<&Path> {
        match self {
            Self::Bundle(path) | Self::Program(path) => path.parent(),
        }
    }
}

/// A downloaded, checked and unpacked update, ready to be swapped in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub version: String,
    target: Target,
    /// The new bundle or program inside the staging folder.
    new: PathBuf,
}

impl Staged {
    /// A staged update for app tests, pointing nowhere.
    #[cfg(test)]
    pub fn for_tests(version: &str) -> Self {
        Self {
            version: version.into(),
            target: Target::Program("yumuzip".into()),
            new: "yumuzip-new".into(),
        }
    }
}

/// The installed app this process can update, or `None` when it cannot:
/// a development build, an unsupported platform, or a macOS app run from
/// where it was downloaded (macOS runs it from a hidden read-only copy).
pub fn target() -> Option<Target> {
    if cfg!(debug_assertions) || asset_name("0.0.0").is_none() {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    target_for(&exe)
}

fn target_for(exe: &Path) -> Option<Target> {
    if cfg!(target_os = "macos") {
        let macos = exe.parent()?;
        let contents = macos.parent()?;
        let bundle = contents.parent()?;
        let in_bundle = macos.file_name()? == "MacOS"
            && contents.file_name()? == "Contents"
            && bundle.extension()? == "app";
        let translocated = bundle
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation");
        (in_bundle && !translocated).then(|| Target::Bundle(bundle.to_path_buf()))
    } else {
        Some(Target::Program(exe.to_path_buf()))
    }
}

/// The release file for this platform, as the release workflow names it.
pub fn asset_name(version: &str) -> Option<String> {
    if cfg!(target_os = "macos") {
        Some(format!("YumuZip-{version}-macos-universal.app.zip"))
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(format!("YumuZip-{version}-windows-x86_64.zip"))
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(format!("YumuZip-{version}-linux-x86_64.tar.gz"))
    } else {
        None
    }
}

fn download_url(version: &str, file: &str) -> String {
    format!("{DOWNLOAD_PREFIX}v{version}/{file}")
}

/// Downloads `version` for `target`, checks it and unpacks it beside the
/// installed app. The running app is not touched.
pub async fn prepare(
    client: &reqwest::Client,
    version: &str,
    target: Target,
    progress: impl Fn(Progress),
) -> Result<Staged, String> {
    let asset = asset_name(version).ok_or("This platform has no update package.")?;
    let folder = target
        .folder()
        .ok_or("YumuZip could not tell which folder it is in.")?;
    let staging = folder.join(STAGING_DIR);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|_| cannot_write(folder))?;

    let result = async {
        let sums = crate::tools::get(client, &download_url(version, "SHA256SUMS.txt"))
            .await?
            .text()
            .await
            .map_err(|_| "Could not read the release's checksums.".to_string())?;
        let expected = crate::tools::expected_sha256(&sums, &asset)
            .ok_or("The release does not list a checksum for this platform's file.")?;
        let archive = staging.join(&asset);
        crate::tools::download_checked(
            client,
            &download_url(version, &asset),
            &archive,
            expected,
            &progress,
        )
        .await?;
        let unpacked = staging.join("unpacked");
        unpack(&archive, &unpacked)?;
        let _ = std::fs::remove_file(&archive);
        let new = find_new(&target, &unpacked, version)?;
        verify(&new)?;
        Ok(Staged {
            version: version.to_string(),
            target,
            new,
        })
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

fn cannot_write(folder: &Path) -> String {
    format!(
        "YumuZip cannot write to {}, so it cannot update itself there.",
        folder.display()
    )
}

/// Zips on macOS and Windows; the Linux tarball with the system's `tar`.
fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let name = archive.to_string_lossy();
    if name.ends_with(".tar.gz") {
        std::fs::create_dir_all(into).map_err(|e| format!("Could not unpack: {e}"))?;
        let status = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(into)
            .status()
            .map_err(|_| "Could not run tar to unpack the update.".to_string())?;
        return if status.success() {
            Ok(())
        } else {
            Err("The update could not be unpacked.".into())
        };
    }
    let file = std::fs::File::open(archive).map_err(|e| format!("Could not unpack: {e}"))?;
    crate::tools::unpack(std::io::BufReader::new(file), into)
}

/// The new bundle or program inside the unpacked release.
fn find_new(target: &Target, unpacked: &Path, version: &str) -> Result<PathBuf, String> {
    let new = match target {
        Target::Bundle(_) => unpacked.join("YumuZip.app"),
        Target::Program(_) if cfg!(windows) => unpacked.join("yumuzip.exe"),
        Target::Program(_) => unpacked
            .join(format!("YumuZip-{version}-linux-x86_64"))
            .join("yumuzip"),
    };
    let program = match target {
        Target::Bundle(_) => new.join("Contents/MacOS/yumuzip"),
        Target::Program(_) => new.clone(),
    };
    if program.is_file() {
        Ok(new)
    } else {
        Err("The update is missing the YumuZip program.".into())
    }
}

/// On macOS, the bundle's signature must hold: every file is as it was
/// signed. Elsewhere the checksum already covered the download.
fn verify(new: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let status = std::process::Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(new)
        .status()
        .map_err(|_| "Could not check the update's signature.".to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("The update's signature does not check out, so it was not installed.".into())
    }
}

/// Puts the staged update in place of the installed app and starts it. The
/// caller then quits; the new app waits for that before opening its window.
/// On failure the installed app is left as it was.
pub fn apply(staged: &Staged) -> Result<(), String> {
    swap(&staged.target, &staged.new)?;
    if let Some(folder) = staged.target.folder() {
        let _ = std::fs::remove_dir_all(folder.join(STAGING_DIR));
    }
    hold_restart_lock();
    relaunch(&staged.target)
}

fn swap(target: &Target, new: &Path) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Could not put the update in place: {e}");
    match target {
        Target::Bundle(bundle) => {
            let folder = bundle.parent().ok_or("No folder for the app.")?;
            let old = folder.join(OLD_BUNDLE);
            let _ = std::fs::remove_dir_all(&old);
            std::fs::rename(bundle, &old).map_err(failed)?;
            if let Err(e) = std::fs::rename(new, bundle) {
                let _ = std::fs::rename(&old, bundle);
                return Err(failed(e));
            }
            let _ = std::fs::remove_dir_all(&old);
            Ok(())
        }
        Target::Program(program) if cfg!(windows) => {
            let old = old_program(program);
            let _ = std::fs::remove_file(&old);
            std::fs::rename(program, &old).map_err(failed)?;
            if let Err(e) = std::fs::rename(new, program) {
                let _ = std::fs::rename(&old, program);
                return Err(failed(e));
            }
            Ok(())
        }
        // Renaming over a running program is allowed on Linux: the running
        // copy keeps the old file until it quits.
        Target::Program(program) => std::fs::rename(new, program).map_err(failed),
    }
}

fn old_program(program: &Path) -> PathBuf {
    let mut name = program.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

fn relaunch(target: &Target) -> Result<(), String> {
    let mut command = match target {
        Target::Bundle(bundle) => {
            let mut open = std::process::Command::new("open");
            open.arg("-n").arg(bundle).arg("--args");
            open
        }
        Target::Program(program) => std::process::Command::new(program),
    };
    command.arg(AFTER_UPDATE_ARG);
    crate::tools::without_console(&mut command)
        .spawn()
        .map(drop)
        .map_err(|e| format!("The update is installed, but YumuZip could not restart: {e}"))
}

/// Locks a file that the new app waits on, and keeps it locked until this
/// process exits, when the system lets go of it.
fn hold_restart_lock() {
    let Ok(file) = std::fs::File::create(crate::paths::state_dir().join(RESTART_LOCK)) else {
        return;
    };
    if file.lock().is_ok() {
        std::mem::forget(file);
    }
}

/// In a relaunched app, waits up to ten seconds for the app it replaced to
/// quit, so the two never run at once.
pub fn wait_for_previous() {
    let path = crate::paths::state_dir().join(RESTART_LOCK);
    let Ok(file) = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
    else {
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if file.try_lock().is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Removes what an update left behind: an unfinished download, the old
/// macOS bundle, or the old Windows program (which could not be deleted
/// while it ran).
pub fn tidy() {
    let Some(target) = target() else { return };
    let Some(folder) = target.folder() else {
        return;
    };
    let _ = std::fs::remove_dir_all(folder.join(STAGING_DIR));
    match &target {
        Target::Bundle(_) => {
            let _ = std::fs::remove_dir_all(folder.join(OLD_BUNDLE));
        }
        Target::Program(program) => {
            let _ = std::fs::remove_file(old_program(program));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_download_comes_from_the_tag_of_the_version_found() {
        assert_eq!(
            download_url("0.1.3", "SHA256SUMS.txt"),
            "https://github.com/jorj-pineda/YumuZip/releases/download/v0.1.3/SHA256SUMS.txt"
        );
        let asset = asset_name("0.1.3").expect("this platform has a package");
        assert!(asset.starts_with("YumuZip-0.1.3-"), "{asset}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_app_updates_its_bundle_unless_run_from_its_download() {
        let exe = Path::new("/Applications/YumuZip.app/Contents/MacOS/yumuzip");
        assert_eq!(
            target_for(exe),
            Some(Target::Bundle("/Applications/YumuZip.app".into()))
        );
        assert_eq!(
            target_for(Path::new("/Users/me/yumu/target/release/yumuzip")),
            None
        );
        let translocated = Path::new(
            "/private/var/folders/x/AppTranslocation/1234/d/YumuZip.app/Contents/MacOS/yumuzip",
        );
        assert_eq!(target_for(translocated), None);
    }

    /// A folder under the build's own target folder, never /tmp.
    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/self-update-tests")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn a_swap_puts_the_new_app_in_place_and_leaves_no_old_copy() {
        let dir = scratch("swap");
        let bundle = dir.join("YumuZip.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/yumuzip"), "old").unwrap();
        let new = dir.join(STAGING_DIR).join("unpacked/YumuZip.app");
        std::fs::create_dir_all(new.join("Contents/MacOS")).unwrap();
        std::fs::write(new.join("Contents/MacOS/yumuzip"), "new").unwrap();

        swap(&Target::Bundle(bundle.clone()), &new).unwrap();
        let now = std::fs::read_to_string(bundle.join("Contents/MacOS/yumuzip")).unwrap();
        assert_eq!(now, "new");
        assert!(!dir.join(OLD_BUNDLE).exists());

        let program = dir.join("yumuzip");
        std::fs::write(&program, "old").unwrap();
        let staged = dir.join("yumuzip-new");
        std::fs::write(&staged, "new").unwrap();
        swap(&Target::Program(program.clone()), &staged).unwrap();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_swap_leaves_the_installed_app_as_it_was() {
        let dir = scratch("failed-swap");
        let bundle = dir.join("YumuZip.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/yumuzip"), "old").unwrap();
        let missing = dir.join("nothing-here.app");
        assert!(swap(&Target::Bundle(bundle.clone()), &missing).is_err());
        let still = std::fs::read_to_string(bundle.join("Contents/MacOS/yumuzip")).unwrap();
        assert_eq!(still, "old");
    }

    #[test]
    fn a_windows_program_moves_aside_to_an_old_file() {
        assert_eq!(
            old_program(Path::new("C:/YumuZip/yumuzip.exe")),
            PathBuf::from("C:/YumuZip/yumuzip.exe.old")
        );
    }
}
