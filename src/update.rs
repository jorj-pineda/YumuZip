//! Checks GitHub Releases for a newer stable version of YumuZip.
//!
//! Runs off the UI thread on startup (quietly) and whenever the user asks from
//! Settings. Never downloads or replaces the app binary itself: when a newer
//! stable release exists, the UI offers a button that opens its GitHub Release
//! page in the browser.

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

/// GitHub API endpoint returning the rolling Nightly prerelease.
const NIGHTLY_RELEASE_API: &str =
    "https://api.github.com/repos/jorj-pineda/YumuZip/releases/tags/nightly";

/// Canonical fallback URL when the API omits or alters `html_url`.
pub const LATEST_RELEASE_PAGE: &str = "https://github.com/jorj-pineda/YumuZip/releases/latest";

/// Canonical URL for the rolling Nightly prerelease page.
pub const NIGHTLY_RELEASE_PAGE: &str =
    "https://github.com/jorj-pineda/YumuZip/releases/tag/nightly";

/// Allowed prefix for release tag URLs opened from the UI.
const RELEASE_TAG_PREFIX: &str = "https://github.com/jorj-pineda/YumuZip/releases/tag/";

/// Maximum API response body size read into memory (512 KiB).
const MAX_RESPONSE_BYTES: usize = 512 * 1024;

/// A newer release found on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Canonical `MAJOR.MINOR.PATCH` version without a leading `v`, or a
    /// nightly label such as `nightly (abc1234)`.
    pub version: String,
    /// Validated GitHub release page URL.
    pub url: String,
}

impl Release {
    /// Label used on the "Update to …" buttons.
    pub fn button_label(&self) -> String {
        if self.version.starts_with("nightly") {
            format!("Update to {}", self.version)
        } else {
            format!("Update to v{}", self.version)
        }
    }
}

/// Result of comparing GitHub's latest stable release with [`CURRENT_VERSION`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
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
    /// A newer stable release is available to download.
    Available(Release),
    /// A manual check failed with a user-facing message.
    Failed(String),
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
        }))
    } else {
        Ok(CheckOutcome::UpToDate)
    }
}

/// Evaluates a GitHub `/releases/tags/nightly` JSON payload against the
/// running build's commit SHA (`current_commit`).
pub fn evaluate_nightly_json(
    body: &[u8],
    current_commit: Option<&str>,
) -> Result<CheckOutcome, String> {
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "Unexpected response from GitHub.".to_string())?;
    if json["draft"].as_bool() == Some(true) {
        return Ok(CheckOutcome::UpToDate);
    }
    let nightly_sha = json["target_commitish"]
        .as_str()
        .map(str::trim)
        .filter(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);

    if let (Some(cur), Some(latest)) = (current_commit, nightly_sha.as_deref()) {
        let cur = cur.trim();
        if cur.len() == latest.len() && cur.eq_ignore_ascii_case(latest) {
            return Ok(CheckOutcome::UpToDate);
        }
    }

    let version = match nightly_sha {
        Some(sha) => format!("nightly ({})", short_commit(&sha)),
        None => "nightly".to_string(),
    };
    Ok(CheckOutcome::Available(Release {
        version,
        url: NIGHTLY_RELEASE_PAGE.to_string(),
    }))
}

/// Queries GitHub Releases for a newer version of YumuZip on `channel`.
pub async fn check_latest(
    client: &reqwest::Client,
    channel: UpdateChannel,
) -> Result<CheckOutcome, String> {
    let endpoint = match channel {
        UpdateChannel::Stable => LATEST_RELEASE_API,
        UpdateChannel::Nightly => NIGHTLY_RELEASE_API,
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
    if status == reqwest::StatusCode::NOT_FOUND {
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
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err("Unexpected response from GitHub.".to_string());
        }
        body.extend_from_slice(&chunk);
    }

    match channel {
        UpdateChannel::Stable => evaluate_release_json(&body, CURRENT_VERSION),
        UpdateChannel::Nightly => evaluate_nightly_json(&body, BUILD_COMMIT),
    }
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
            }))
        );
    }

    #[test]
    fn same_or_older_version_is_up_to_date() {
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
        assert_eq!(
            evaluate_release_json(json, "0.2.0"),
            Ok(CheckOutcome::UpToDate)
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
    fn nightly_channel_compares_commit_sha_and_ignores_drafts() {
        let full_latest = "abcdef1234567890abcdef1234567890abcdef12";
        let full_other = "1111111234567890abcdef1234567890abcdef12";
        let json = format!(
            r#"{{
            "tag_name": "nightly",
            "target_commitish": "{full_latest}",
            "html_url": "https://github.com/jorj-pineda/YumuZip/releases/tag/nightly",
            "draft": false,
            "prerelease": true
        }}"#
        );
        assert_eq!(
            evaluate_nightly_json(json.as_bytes(), Some(full_other)),
            Ok(CheckOutcome::Available(Release {
                version: "nightly (abcdef1)".into(),
                url: NIGHTLY_RELEASE_PAGE.into(),
            }))
        );
        assert_eq!(
            evaluate_nightly_json(json.as_bytes(), Some(full_latest)),
            Ok(CheckOutcome::UpToDate)
        );
        // A prefix-only match with different full commit IDs is not considered up to date.
        let same_prefix_diff_full = "abcdef1999999999abcdef1234567890abcdef12";
        assert_eq!(
            evaluate_nightly_json(json.as_bytes(), Some(same_prefix_diff_full)),
            Ok(CheckOutcome::Available(Release {
                version: "nightly (abcdef1)".into(),
                url: NIGHTLY_RELEASE_PAGE.into(),
            }))
        );
        let draft = format!(
            r#"{{"tag_name": "nightly", "target_commitish": "{full_latest}", "draft": true}}"#
        );
        assert_eq!(
            evaluate_nightly_json(draft.as_bytes(), Some(full_other)),
            Ok(CheckOutcome::UpToDate)
        );
    }
}
