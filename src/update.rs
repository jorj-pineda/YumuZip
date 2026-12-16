//! Checks GitHub Releases for a newer version of YumuZip: the latest stable
//! release on the Stable channel, or the newest release of any kind, Nightly
//! prereleases (v0.1.X) included, on the Nightly channel.
//!
//! Runs off the UI thread on startup (quietly) and whenever the user asks from
//! Settings. Installing what it finds is [`crate::self_update`]'s job; a copy
//! that cannot update itself (see [`crate::self_update::target`]) offers the
//! release page in the browser instead.

use std::time::Duration;

use crate::settings::UpdateChannel;

/// The running app's version, from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Full git commit SHA embedded at build time (when built from git or CI).
pub const BUILD_COMMIT: Option<&str> = option_env!("YUMUZIP_GIT_SHA");

/// Abbreviates a commit SHA to 7 hex characters for display.
pub fn short_commit(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// GitHub API endpoint returning the latest published, non-draft,
/// non-prerelease release of YumuZip.
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/jorj-pineda/YumuZip/releases/latest";

/// GitHub API endpoint listing the most recent releases, prereleases
/// included, newest first. Releases are tagged in rising version order
/// (v0.1.2, v0.1.3, ..., v0.2.0, v0.2.1), so the highest version is always
/// among the newest few and one short page is enough.
const RECENT_RELEASES_API: &str =
    "https://api.github.com/repos/jorj-pineda/YumuZip/releases?per_page=10";

/// Canonical fallback URL when the API omits or alters `html_url`.
pub const LATEST_RELEASE_PAGE: &str = "https://github.com/jorj-pineda/YumuZip/releases/latest";

/// Allowed prefix for release tag URLs opened from the UI.
const RELEASE_TAG_PREFIX: &str = "https://github.com/jorj-pineda/YumuZip/releases/tag/";

/// Maximum API response body size read into memory: 512 KiB for one
/// release, 2 MiB for the list, whose ten entries each carry their notes and
/// file list.
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;

/// A newer release found on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Canonical `MAJOR.MINOR.PATCH` version without a leading `v`.
    pub version: String,
    /// Validated GitHub release page URL.
    pub url: String,
    /// Whether this copy of YumuZip can download and install it itself
    /// (see [`crate::self_update::target`]); otherwise the button opens
    /// `url` in the browser.
    pub installable: bool,
}

impl Release {
    /// Label used on the "Update to …" buttons.
    pub fn button_label(&self) -> String {
        format!("Update to v{}", self.version)
    }
}

/// Result of comparing GitHub's latest stable release with [`CURRENT_VERSION`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    /// Stable's latest release is older than the running version (a Nightly
    /// build): nothing to install until Stable passes it. Holds that version.
    AheadOfStable(String),
    Available(Release),
}

/// UI state for app update checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    /// No update known (not yet checked, or a quiet startup check failed).
    #[default]
    Idle,
    /// A check is in flight. Only `manual: true` is shown as busy in Settings.
    Checking { manual: bool },
    /// The running version is already up to date with the latest stable release.
    UpToDate,
    /// On Stable, running a newer version than Stable's latest (shown).
    AheadOfStable(String),
    /// A newer stable release is available to download.
    Available(Release),
    /// A manual check failed with a user-facing message.
    Failed(String),
    /// The update is downloading, with how far it has come.
    Downloading {
        release: Release,
        progress: Option<crate::tools::Progress>,
    },
    /// The update is downloaded, checked and unpacked; restarting installs it.
    Ready {
        release: Release,
        staged: crate::self_update::Staged,
    },
    /// The update is being put in place; the app quits and starts again.
    Restarting(Release),
    /// Installing failed; the release page still offers it.
    InstallFailed { release: Release, why: String },
}

impl UpdateStatus {
    /// Downloading or installing an update, which a check must not interrupt.
    pub fn installing(&self) -> bool {
        matches!(
            self,
            Self::Downloading { .. } | Self::Ready { .. } | Self::Restarting(_)
        )
    }
}

/// Parses a strict stable `MAJOR.MINOR.PATCH` version (with an optional leading
/// `v`/`V`). Prereleases (`-beta.1`), build metadata (`+...`), and malformed
/// tags return `None` so only stable releases are ever offered.
pub fn parse_stable_version(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let mut parts = stripped.split('.');
    let major = parse_component(parts.next()?)?;
    let minor = parse_component(parts.next()?)?;
    let patch = parse_component(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_component(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn safe_release_url(raw: Option<&str>, tag: &str) -> String {
    let expected = format!("{RELEASE_TAG_PREFIX}{}", tag.trim());
    match raw.map(str::trim) {
        Some(url) if url == expected => expected,
        _ => LATEST_RELEASE_PAGE.to_string(),
    }
}

/// Evaluates a GitHub `/releases/latest` JSON payload against `current_version`.
pub fn evaluate_release_json(body: &[u8], current_version: &str) -> Result<CheckOutcome, String> {
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "Unexpected response from GitHub.".to_string())?;
    if json["draft"].as_bool() == Some(true) || json["prerelease"].as_bool() == Some(true) {
        return Ok(CheckOutcome::UpToDate);
    }
    let Some(tag) = json["tag_name"].as_str() else {
        return Err("Unexpected response from GitHub.".to_string());
    };
    let Some(latest) = parse_stable_version(tag) else {
        return Ok(CheckOutcome::UpToDate);
    };
    let Some(current) = parse_stable_version(current_version) else {
        return Ok(CheckOutcome::UpToDate);
    };
    if latest > current {
        let (major, minor, patch) = latest;
        Ok(CheckOutcome::Available(Release {
            version: format!("{major}.{minor}.{patch}"),
            url: safe_release_url(json["html_url"].as_str(), tag),
            installable: false,
        }))
    } else if latest < current {
        let (major, minor, patch) = latest;
        Ok(CheckOutcome::AheadOfStable(format!(
            "{major}.{minor}.{patch}"
        )))
    } else {
        Ok(CheckOutcome::UpToDate)
    }
}

/// Evaluates a GitHub `/releases` list for the Nightly channel: the newest
/// published release, prerelease or not, whose version is above
/// `current_version`. Drafts and tags that are not exactly
/// `vMAJOR.MINOR.PATCH` (such as the old rolling `nightly` tag, or `V1.0.0`)
/// are skipped.
pub fn evaluate_releases_json(body: &[u8], current_version: &str) -> Result<CheckOutcome, String> {
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "Unexpected response from GitHub.".to_string())?;
    let Some(releases) = json.as_array() else {
        return Err("Unexpected response from GitHub.".to_string());
    };
    // A prerelease build (0.2.1-beta.1) comes before its plain version, so
    // 0.2.1 itself is newer for it. Build metadata (0.2.1+local) changes
    // nothing.
    let without_build = current_version
        .split_once('+')
        .map_or(current_version, |(version, _)| version);
    let (core, suffixed) = match without_build.split_once('-') {
        Some((core, _)) => (core, true),
        None => (without_build, false),
    };
    let Some(current) = parse_stable_version(core) else {
        return Ok(CheckOutcome::UpToDate);
    };
    let newer = |version: &(u64, u64, u64)| *version > current || (suffixed && *version == current);
    let newest = releases
        .iter()
        .filter(|release| release["draft"].as_bool() != Some(true))
        .filter_map(|release| {
            let tag = release["tag_name"].as_str()?;
            let version @ (major, minor, patch) = parse_stable_version(tag)?;
            (tag == format!("v{major}.{minor}.{patch}")).then_some(version)
        })
        .filter(newer)
        .max();
    Ok(match newest {
        // The page is built from the checked tag, never taken from the
        // response, so the button opens the release it names.
        Some((major, minor, patch)) => CheckOutcome::Available(Release {
            version: format!("{major}.{minor}.{patch}"),
            url: format!("{RELEASE_TAG_PREFIX}v{major}.{minor}.{patch}"),
            installable: false,
        }),
        None => CheckOutcome::UpToDate,
    })
}

/// Queries GitHub Releases for a newer version of YumuZip on `channel`.
pub async fn check_latest(
    client: &reqwest::Client,
    channel: UpdateChannel,
    installable: bool,
) -> Result<CheckOutcome, String> {
    let endpoint = match channel {
        UpdateChannel::Stable => LATEST_RELEASE_API,
        UpdateChannel::Nightly => RECENT_RELEASES_API,
    };
    let mut response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| "Could not reach GitHub to check for updates.".to_string())?;

    let status = response.status();
    // No stable release yet answers 404 on Stable. The list never does (it
    // is empty instead), so a 404 there means GitHub could not find the
    // project at all.
    if status == reqwest::StatusCode::NOT_FOUND && channel == UpdateChannel::Stable {
        return Ok(CheckOutcome::UpToDate);
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err("GitHub rate limit reached. Try again later.".to_string());
    }
    if !status.is_success() {
        return Err("Could not check for updates right now.".to_string());
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read update information from GitHub.".to_string())?
    {
        let cap = match channel {
            UpdateChannel::Stable => MAX_RESPONSE_BYTES,
            UpdateChannel::Nightly => MAX_LIST_BYTES,
        };
        if body.len().saturating_add(chunk.len()) > cap {
            return Err("Unexpected response from GitHub.".to_string());
        }
        body.extend_from_slice(&chunk);
    }

    let outcome = match channel {
        UpdateChannel::Stable => evaluate_release_json(&body, CURRENT_VERSION),
        UpdateChannel::Nightly => evaluate_releases_json(&body, CURRENT_VERSION),
    };
    outcome.map(|outcome| match outcome {
        CheckOutcome::Available(release) => CheckOutcome::Available(Release {
            installable,
            ..release
        }),
        up_to_date => up_to_date,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stable_versions_and_rejects_prereleases() {
        assert_eq!(parse_stable_version("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_stable_version("v0.2.10"), Some((0, 2, 10)));
        assert_eq!(parse_stable_version(" V1.0.3 "), Some((1, 0, 3)));
        assert_eq!(parse_stable_version("v0.2.0-beta.1"), None);
        assert_eq!(parse_stable_version("v0.2.0-rc.1"), None);
        assert_eq!(parse_stable_version("0.2.0+build.1"), None);
        assert_eq!(parse_stable_version("0.2"), None);
        assert_eq!(parse_stable_version("0.2.0.1"), None);
        assert_eq!(parse_stable_version("+0.2.0"), None);
        assert_eq!(parse_stable_version(""), None);
    }

    #[test]
    fn detects_newer_stable_release() {
        let json = br#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json(json, "0.1.0"),
            Ok(CheckOutcome::Available(Release {
                version: "0.2.0".into(),
                url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0".into(),
                installable: false,
            }))
        );
    }

    #[test]
    fn compares_numeric_components_not_lexicographically() {
        let json = br#"{
            "tag_name": "v0.10.0",
            "html_url": "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.10.0",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json(json, "0.2.0"),
            Ok(CheckOutcome::Available(Release {
                version: "0.10.0".into(),
                url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.10.0".into(),
                installable: false,
            }))
        );
    }

    #[test]
    fn same_or_older_stable_release_offers_nothing() {
        let json = br#"{
            "tag_name": "v0.1.0",
            "html_url": "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.1.0",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json(json, "0.1.0"),
            Ok(CheckOutcome::UpToDate)
        );
        // A Nightly build past Stable's latest says so, to explain why
        // switching to Stable does not go back.
        assert_eq!(
            evaluate_release_json(json, "0.2.0"),
            Ok(CheckOutcome::AheadOfStable("0.1.0".into()))
        );
    }

    #[test]
    fn ignores_drafts_and_prereleases() {
        let prerelease = br#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": true
        }"#;
        assert_eq!(
            evaluate_release_json(prerelease, "0.1.0"),
            Ok(CheckOutcome::UpToDate)
        );

        let draft = br#"{
            "tag_name": "v0.2.0",
            "draft": true,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json(draft, "0.1.0"),
            Ok(CheckOutcome::UpToDate)
        );

        let rc_tag = br#"{
            "tag_name": "v0.2.0-rc.1",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            evaluate_release_json(rc_tag, "0.1.0"),
            Ok(CheckOutcome::UpToDate)
        );
    }

    #[test]
    fn falls_back_to_canonical_url_if_html_url_is_untrusted_or_mismatched() {
        for bad_url in [
            "https://evil.example/download",
            "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.1.0",
            "https://github.com/jorj-pineda/YumuZip/releases/tag/.",
            "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0?x=1",
        ] {
            let json = format!(
                r#"{{
                    "tag_name": "v0.2.0",
                    "html_url": "{bad_url}",
                    "draft": false,
                    "prerelease": false
                }}"#
            );
            assert_eq!(
                evaluate_release_json(json.as_bytes(), "0.1.0"),
                Ok(CheckOutcome::Available(Release {
                    version: "0.2.0".into(),
                    url: LATEST_RELEASE_PAGE.into(),
                    installable: false,
                })),
                "url {bad_url:?} must fall back to LATEST_RELEASE_PAGE"
            );
        }
    }

    #[test]
    fn current_cargo_version_parses_as_stable() {
        assert!(parse_stable_version(CURRENT_VERSION).is_some());
    }

    #[test]
    fn nightly_channel_offers_the_newest_release_above_the_running_one() {
        let page = |tag: &str| format!("https://github.com/jorj-pineda/YumuZip/releases/tag/{tag}");
        let release = |tag: &str, draft: bool, prerelease: bool| {
            format!(
                r#"{{"tag_name": "{tag}", "html_url": "{}", "draft": {draft}, "prerelease": {prerelease}}}"#,
                page(tag)
            )
        };
        let list = format!(
            "[{}, {}, {}, {}, {}, {}, {}]",
            release("v0.1.4", true, true),
            release("nightly", false, true),
            release("V0.1.9", false, true),
            release("0.1.8", false, true),
            release("v0.1.3", false, true),
            release("v0.1.2", false, true),
            release("v0.1.1", false, false),
        );
        assert_eq!(
            evaluate_releases_json(list.as_bytes(), "0.1.1"),
            Ok(CheckOutcome::Available(Release {
                version: "0.1.3".into(),
                url: page("v0.1.3"),
                installable: false,
            })),
            "prereleases count, drafts and the rolling tag do not"
        );
        assert_eq!(
            evaluate_releases_json(list.as_bytes(), "0.1.3"),
            Ok(CheckOutcome::UpToDate)
        );
        // A stable release counts too, and order in the list does not matter.
        let stable_last = format!(
            "[{}, {}]",
            release("v0.1.9", false, true),
            release("v0.2.0", false, false)
        );
        assert_eq!(
            evaluate_releases_json(stable_last.as_bytes(), "0.1.3"),
            Ok(CheckOutcome::Available(Release {
                version: "0.2.0".into(),
                url: page("v0.2.0"),
                installable: false,
            }))
        );
        assert!(evaluate_releases_json(b"{}", "0.1.3").is_err());

        // Build metadata does not make a build older.
        assert_eq!(
            evaluate_releases_json(list.as_bytes(), "0.1.3+local"),
            Ok(CheckOutcome::UpToDate)
        );
        // A prerelease build is older than its plain version.
        assert_eq!(
            evaluate_releases_json(list.as_bytes(), "0.1.3-beta.1"),
            Ok(CheckOutcome::Available(Release {
                version: "0.1.3".into(),
                url: page("v0.1.3"),
                installable: false,
            }))
        );

        // The page comes from the tag, whatever html_url says.
        let odd_url =
            r#"[{"tag_name": "v0.1.5", "html_url": "https://example.com/", "draft": false}]"#;
        assert_eq!(
            evaluate_releases_json(odd_url.as_bytes(), "0.1.3"),
            Ok(CheckOutcome::Available(Release {
                version: "0.1.5".into(),
                url: page("v0.1.5"),
                installable: false,
            }))
        );
    }

    /// Reads the published releases on GitHub, so a change in how releases
    /// are tagged or marked cannot strand older copies without anyone
    /// noticing. Run by `.github/workflows/releases.yml`, daily and when a
    /// release is published: `cargo test --locked live_releases -- --ignored`.
    #[test]
    #[ignore = "reads the live GitHub releases"]
    fn live_releases_leave_every_version_an_update_path() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = reqwest::Client::builder()
            .user_agent(concat!("yumuzip-release-check/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap();
        let get = |url: &str| -> Vec<u8> {
            let mut request = client
                .get(url)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json");
            // CI passes its token so the shared runner IP is not rate limited.
            if let Ok(token) = std::env::var("GITHUB_TOKEN") {
                request = request.bearer_auth(token);
            }
            runtime.block_on(async {
                let response = request.send().await.unwrap();
                assert!(
                    response.status().is_success(),
                    "{url}: {}",
                    response.status()
                );
                response.bytes().await.unwrap().to_vec()
            })
        };
        let has_file = |release: &serde_json::Value, name: &str| {
            release["assets"].as_array().unwrap().iter().any(|asset| {
                asset["name"].as_str() == Some(name) && asset["state"].as_str() == Some("uploaded")
            })
        };
        // What the in-app update downloads on each platform (src/self_update.rs
        // asset_name), checked against the release's SHA256SUMS.txt.
        let has_files = |release: &serde_json::Value, version: &str, suffixes: &[&str]| {
            for suffix in suffixes {
                let name = format!("YumuZip-{version}-{suffix}");
                assert!(has_file(release, &name), "v{version} has no {name}");
            }
            assert!(
                has_file(release, "SHA256SUMS.txt"),
                "v{version} has no SHA256SUMS.txt"
            );
        };
        let self_update = [
            "windows-x86_64.zip",
            "macos-universal.app.zip",
            "linux-x86_64.tar.gz",
        ];

        // Stable, which the website and new installs use: a stable release
        // with the website's macOS disk image and every in-app update file.
        let latest = get(LATEST_RELEASE_API);
        let latest: serde_json::Value = serde_json::from_slice(&latest).unwrap();
        let tag = latest["tag_name"].as_str().unwrap();
        let (major, minor, patch) = parse_stable_version(tag).expect("latest is vX.Y.Z");
        assert_eq!(latest["prerelease"].as_bool(), Some(false));
        let stable = format!("{major}.{minor}.{patch}");
        has_files(&latest, &stable, &["macos-universal.dmg"]);
        has_files(&latest, &stable, &self_update);

        // Nightly: an old copy finds the newest release, and that release
        // has the file each platform's in-app update installs.
        let list = get(RECENT_RELEASES_API);
        let Ok(CheckOutcome::Available(newest)) = evaluate_releases_json(&list, "0.1.1") else {
            panic!("the Nightly channel offers no release to 0.1.1");
        };
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
        let newest_release = list
            .as_array()
            .unwrap()
            .iter()
            .find(|release| release["tag_name"].as_str() == Some(&format!("v{}", newest.version)))
            .unwrap();
        has_files(newest_release, &newest.version, &self_update);

        // 0.1.1 and 0.1.2 look for one release tagged `nightly` on their
        // Nightly channel, call a missing one "up to date", and open its page
        // for an update. It stays published and sends them to the releases
        // list, whose newest entry is checked above.
        let legacy = get("https://api.github.com/repos/jorj-pineda/YumuZip/releases/tags/nightly");
        let legacy: serde_json::Value = serde_json::from_slice(&legacy).unwrap();
        assert_eq!(legacy["draft"].as_bool(), Some(false));
        assert_eq!(legacy["prerelease"].as_bool(), Some(true));
        assert!(
            legacy["body"]
                .as_str()
                .unwrap_or_default()
                .contains("(https://github.com/jorj-pineda/YumuZip/releases)"),
            "the nightly release page does not link the releases list"
        );
    }
}
