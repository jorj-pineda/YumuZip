//! Installs a newer YumuZip from inside the app: downloads the release's
//! file for this platform, checks it against the release's `SHA256SUMS.txt`,
//! unpacks it next to the installed app, and on "Restart to update" puts it
//! in place of the running copy and starts it.
//!
//! - macOS: the new `YumuZip.app` and the installed one trade places in one
//!   step (`renamex_np` with `RENAME_SWAP`), so there is never a moment with
//!   no app at its path. The running app keeps its files open, so this is
//!   safe while it runs.
//! - Windows: a running `yumuzip.exe` cannot be replaced, but it can be
//!   renamed. It becomes `.yumuzip.exe.old`, the new one takes its name, and
//!   the next start deletes the old file.
//! - Linux: the old program is kept as a hard link, then the new one is
//!   renamed over it in one step.
//!
//! If starting the new app fails, the old one is put back. Every folder and
//! file an update makes is named after the installed app (`.YumuZip.app.
//! update`), so another copy beside it is never touched, and one lock in the
//! data folder keeps two running copies from updating or tidying at once.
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

/// Held by the app that is restarting until it exits; the new one waits for
/// it (see [`wait_for_previous`]).
const RESTART_LOCK: &str = "restart.lock";

/// Held from the start of a download until the app quits or the update
/// fails, so no other running copy tidies or updates meanwhile.
const UPDATE_LOCK: &str = "update.lock";

/// Set when a failed macOS update could not move the previous bundle out of
/// staging. This process then keeps [`UPDATE_LOCK`] until it quits and
/// refuses another download, so nothing deletes the only working copy; a
/// later start of the installed version may tidy it, having started.
static PREVIOUS_IN_STAGING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// This process's hold on [`UPDATE_LOCK`], once it has it.
static UPDATE_LOCK_HELD: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

/// The installed app this process runs from, and how to replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// macOS: the `.app` bundle.
    Bundle(PathBuf),
    /// Windows and Linux: the program file.
    Program(PathBuf),
}

impl Target {
    fn path(&self) -> &Path {
        match self {
            Self::Bundle(path) | Self::Program(path) => path,
        }
    }

    /// A hidden path beside the installed app, named after it, so the swap
    /// is a rename on the same disk and never meets another copy's files.
    fn beside(&self, suffix: &str) -> Option<PathBuf> {
        let path = self.path();
        let mut name = std::ffi::OsString::from(".");
        name.push(path.file_name()?);
        name.push(suffix);
        Some(path.parent()?.join(name))
    }

    /// Where the update is downloaded and unpacked.
    fn staging(&self) -> Option<PathBuf> {
        self.beside(".update")
    }

    /// Where the replaced program waits on Windows and Linux, and where a
    /// macOS bundle that could not be put back is kept.
    fn backup(&self) -> Option<PathBuf> {
        self.beside(".old")
    }
}

/// Where the lock files live: the data folder, or the build's own folder
/// in tests, so tests never touch the user's files.
fn lock_dir() -> PathBuf {
    if cfg!(test) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/self-update-tests");
        let _ = std::fs::create_dir_all(&dir);
        dir
    } else {
        crate::paths::state_dir()
    }
}

/// Takes [`UPDATE_LOCK`] for this process, or says another copy has it.
fn take_update_lock() -> Result<(), String> {
    let mut held = UPDATE_LOCK_HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some() {
        return Ok(());
    }
    let busy = || "Another YumuZip window is updating. Try again once it is done.".to_string();
    let file = open_update_lock().map_err(|_| busy())?;
    file.try_lock().map_err(|_| busy())?;
    *held = Some(file);
    Ok(())
}

fn open_update_lock() -> std::io::Result<std::fs::File> {
    std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_dir().join(UPDATE_LOCK))
}

fn release_update_lock() {
    let mut held = UPDATE_LOCK_HELD.lock().unwrap_or_else(|e| e.into_inner());
    *held = None;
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
    let staging = target
        .staging()
        .ok_or("YumuZip could not tell which folder it is in.")?;
    if PREVIOUS_IN_STAGING.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(format!(
            "The previous version of YumuZip is still in {}. Move it somewhere safe and \
             restart YumuZip before updating again.",
            staging.display()
        ));
    }
    take_update_lock()?;
    // A window started before another one updated the app runs the old
    // copy, which may be the one in staging: it must not clear it.
    if !runs_installed_copy() {
        release_update_lock();
        return Err("YumuZip was updated in another window. Restart YumuZip to use it.".into());
    }
    let _ = std::fs::remove_dir_all(&staging);
    if std::fs::create_dir_all(&staging).is_err() {
        release_update_lock();
        return Err(cannot_write(staging.parent().unwrap_or(&staging)));
    }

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
        release_update_lock();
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
/// On failure the installed app is left as it was, or the error says where
/// its old copy is.
pub fn apply(staged: &Staged) -> Result<(), String> {
    let result = apply_and_relaunch(staged);
    if result.is_err() && !PREVIOUS_IN_STAGING.load(std::sync::atomic::Ordering::SeqCst) {
        release_update_lock();
    }
    result
}

fn apply_and_relaunch(staged: &Staged) -> Result<(), String> {
    take_update_lock()?;
    let target = &staged.target;
    let failed = |e: std::io::Error| format!("Could not put the update in place: {e}");
    match target {
        Target::Bundle(bundle) => {
            // The two bundles trade places: the old one is now in staging.
            exchange(&staged.new, bundle).map_err(failed)?;
            let restart = hold_restart_lock();
            if let Err(why) = relaunch(target) {
                drop(restart);
                if exchange(&staged.new, bundle).is_ok() {
                    return Err(why);
                }
                // Out of staging, which a retry or a later start clears, to
                // a path no earlier failure has used.
                let kept = (1..100)
                    .filter_map(|n| unused_backup(target, n))
                    .find(|path| std::fs::rename(&staged.new, path).is_ok())
                    .unwrap_or_else(|| {
                        PREVIOUS_IN_STAGING.store(true, std::sync::atomic::Ordering::SeqCst);
                        staged.new.clone()
                    });
                return Err(format!(
                    "{why} The previous version is at {}.",
                    kept.display()
                ));
            }
            std::mem::forget(restart);
        }
        Target::Program(program) => {
            let backup = target.backup().ok_or("No folder for the app.")?;
            let _ = std::fs::remove_file(&backup);
            if cfg!(windows) {
                // A running program can be renamed, not replaced.
                std::fs::rename(program, &backup).map_err(failed)?;
            } else {
                // The running copy keeps its file, so it is linked, not moved.
                std::fs::hard_link(program, &backup).map_err(failed)?;
            }
            if let Err(e) = std::fs::rename(&staged.new, program) {
                return Err(put_back(&backup, program, failed(e)));
            }
            let restart = hold_restart_lock();
            if let Err(why) = relaunch(target) {
                drop(restart);
                // Renamed straight over the new one, so the path is never
                // empty (the new program is not running, even on Windows).
                return Err(put_back(&backup, program, why));
            }
            std::mem::forget(restart);
        }
    }
    // The old copy (in staging on macOS, the backup elsewhere) stays until
    // the new app has started and tidies it away, so a version that cannot
    // start still has its predecessor beside it.
    Ok(())
}

/// The `n`th place for a macOS bundle that could not be put back, if
/// nothing is there yet: `.YumuZip.app.old`, then `.YumuZip.app.old-2`, ...
fn unused_backup(target: &Target, n: u32) -> Option<PathBuf> {
    let path = if n == 1 {
        target.backup()?
    } else {
        target.beside(&format!(".old-{n}"))?
    };
    (!path.exists()).then_some(path)
}

/// Moves the old program back after a failed update; if even that fails,
/// says where it is so it can be moved by hand.
fn put_back(backup: &Path, program: &Path, why: String) -> String {
    match std::fs::rename(backup, program) {
        Ok(()) => why,
        Err(_) => format!(
            "{why} The previous version is at {}; rename it to {}.",
            backup.display(),
            program.display()
        ),
    }
}

/// Swaps two paths in one step, so neither is ever missing.
#[cfg(target_os = "macos")]
fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    const RENAME_SWAP: std::ffi::c_uint = 0x2;
    unsafe extern "C" {
        fn renamex_np(
            from: *const std::ffi::c_char,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
    }
    let path = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (a, b) = (path(a)?, path(b)?);
    // SAFETY: both are valid NUL-terminated paths that outlive the call.
    if unsafe { renamex_np(a.as_ptr(), b.as_ptr(), RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Bundles are macOS only.
#[cfg(not(target_os = "macos"))]
fn exchange(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// Starts the new app. `open` is waited for, so a bundle macOS refuses to
/// open counts as a failure; a program counts as started once it spawns.
fn relaunch(target: &Target) -> Result<(), String> {
    let failed = |e: String| format!("YumuZip could not start the new version: {e}");
    match target {
        Target::Bundle(bundle) => {
            let status = std::process::Command::new("open")
                .arg("-n")
                .arg(bundle)
                .arg("--args")
                .arg(AFTER_UPDATE_ARG)
                .status()
                .map_err(|e| failed(e.to_string()))?;
            if status.success() {
                Ok(())
            } else {
                Err(failed(format!("macOS answered {status}.")))
            }
        }
        Target::Program(program) => {
            let mut command = std::process::Command::new(program);
            command.arg(AFTER_UPDATE_ARG);
            crate::tools::without_console(&mut command)
                .spawn()
                .map(drop)
                .map_err(|e| failed(e.to_string()))
        }
    }
}

/// Locks a file that the new app waits on. The caller keeps it locked until
/// this process exits (the system then lets go), or drops it if the new app
/// did not start.
fn hold_restart_lock() -> Option<std::fs::File> {
    let file = std::fs::File::create(lock_dir().join(RESTART_LOCK)).ok()?;
    file.lock().ok()?;
    Some(file)
}

/// In a relaunched app, waits up to ten seconds for the app it replaced to
/// quit, so the two never run at once.
pub fn wait_for_previous() {
    let path = lock_dir().join(RESTART_LOCK);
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

/// The file this process was started from, as (device, inode), so tidying
/// can tell whether it is still the one installed.
#[cfg(unix)]
static STARTED_FROM: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();

/// Notes which file this process runs, as early as possible.
pub fn note_start() {
    #[cfg(unix)]
    if let Some(id) = std::env::current_exe().ok().and_then(|exe| file_id(&exe)) {
        let _ = STARTED_FROM.set(id);
    }
}

#[cfg(unix)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Whether the installed program is the one this process runs: false for a
/// copy started before an update replaced it, whose leftovers it must not
/// tidy. Windows cannot delete a running program, so there it always is.
fn runs_installed_copy() -> bool {
    #[cfg(unix)]
    {
        let now = std::env::current_exe().ok().and_then(|exe| file_id(&exe));
        STARTED_FROM.get().is_some() && STARTED_FROM.get().copied() == now
    }
    #[cfg(not(unix))]
    true
}

/// Removes what an update of this app left behind, once this new version
/// has started: an unfinished download, the old bundle (macOS, in staging)
/// or the old program (Windows and Linux). A macOS bundle that could not be
/// put back stays at its backup path for the user. Called only once the
/// installed version has drawn a frame, and only by that version, so the
/// copy it removes is no longer needed. Skipped while any update is under
/// way, or kept from cleanup, in this process or another.
pub fn tidy() {
    if let Some(target) = target()
        && runs_installed_copy()
    {
        tidy_target(&target);
    }
}

fn tidy_target(target: &Target) {
    // The guard is held throughout, so a download in this process cannot
    // start between the check and the clean-up; it waits until tidying ends.
    let mut held = UPDATE_LOCK_HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some() {
        return;
    }
    let Ok(lock) = open_update_lock() else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    if let Some(staging) = target.staging() {
        let _ = std::fs::remove_dir_all(staging);
    }
    if let (Target::Program(_), Some(backup)) = (target, target.backup()) {
        let _ = std::fs::remove_file(backup);
    }
    drop(lock);
    *held = None;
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

    #[test]
    fn update_files_are_named_after_the_installed_app() {
        let bundle = Target::Bundle("/Applications/YumuZip.app".into());
        assert_eq!(
            bundle.staging(),
            Some("/Applications/.YumuZip.app.update".into())
        );
        let program = Target::Program("/opt/yumuzip/yumuzip".into());
        assert_eq!(
            program.staging(),
            Some("/opt/yumuzip/.yumuzip.update".into())
        );
        assert_eq!(program.backup(), Some("/opt/yumuzip/.yumuzip.old".into()));
        // A second copy under another name never shares them.
        let other = Target::Bundle("/Applications/YumuZip 2.app".into());
        assert_ne!(other.staging(), bundle.staging());
    }

    /// A folder under the build's own target folder, never /tmp.
    #[cfg(unix)]
    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/self-update-tests")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundles_trade_places_in_one_step_and_trade_back() {
        let dir = scratch("exchange");
        let bundle = dir.join("YumuZip.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/yumuzip"), "old").unwrap();
        let new = dir.join(".YumuZip.app.update/unpacked/YumuZip.app");
        std::fs::create_dir_all(new.join("Contents/MacOS")).unwrap();
        std::fs::write(new.join("Contents/MacOS/yumuzip"), "new").unwrap();
        let read = |p: &Path| std::fs::read_to_string(p.join("Contents/MacOS/yumuzip")).unwrap();

        exchange(&new, &bundle).unwrap();
        assert_eq!(read(&bundle), "new");
        assert_eq!(read(&new), "old", "the old app waits in staging");
        exchange(&new, &bundle).unwrap();
        assert_eq!(read(&bundle), "old", "and comes back if the new one fails");
        assert!(exchange(&dir.join("missing.app"), &bundle).is_err());
        assert_eq!(read(&bundle), "old");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_update_puts_the_old_program_back() {
        let dir = scratch("put-back");
        let program = dir.join("yumuzip");
        let backup = dir.join(".yumuzip.old");
        std::fs::write(&backup, "old").unwrap();
        // The new program is still in place: the old one goes straight over it.
        std::fs::write(&program, "new").unwrap();
        let why = put_back(&backup, &program, "It failed.".into());
        assert_eq!(why, "It failed.");
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "old");
        // With nothing to put back, the message says where to look.
        let why = put_back(&backup, &program, "It failed.".into());
        assert!(why.contains(".yumuzip.old"), "{why}");
    }

    #[test]
    #[cfg(unix)]
    fn a_bundle_that_cannot_be_put_back_never_replaces_an_earlier_one() {
        let dir = scratch("unused-backup");
        let target = Target::Bundle(dir.join("YumuZip.app"));
        assert_eq!(unused_backup(&target, 1), target.backup());
        std::fs::create_dir_all(target.backup().unwrap().join("Contents")).unwrap();
        assert_eq!(unused_backup(&target, 1), None);
        assert_eq!(
            unused_backup(&target, 2),
            Some(dir.join(".YumuZip.app.old-2"))
        );
    }

    #[test]
    #[cfg(unix)]
    fn only_the_installed_copy_tidies() {
        note_start();
        assert!(runs_installed_copy(), "the test binary is still in place");
    }

    #[test]
    #[cfg(unix)]
    fn tidying_never_touches_an_update_under_way_and_clears_it_after() {
        let dir = scratch("tidy");
        let target = Target::Program(dir.join("yumuzip"));
        let staging = target.staging().unwrap();
        let backup = target.backup().unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(&backup, "old").unwrap();

        // A download in this process holds the lock (taking it twice is
        // fine): tidying at the same time leaves everything alone.
        take_update_lock().unwrap();
        take_update_lock().unwrap();
        tidy_target(&target);
        assert!(staging.exists() && backup.exists());

        // Once no update is under way, the new version clears them.
        release_update_lock();
        tidy_target(&target);
        assert!(!staging.exists() && !backup.exists());
        assert!(
            UPDATE_LOCK_HELD.lock().unwrap().is_none(),
            "tidying lets go of the lock"
        );
    }
}
