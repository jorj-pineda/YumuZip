# Release signing

The Release workflow builds a portable Windows zip, universal macOS DMG and
Linux tarball, plus the same macOS app as a zip
(`YumuZip-<version>-macos-universal.app.zip`) for the in-app updater. A manual run on a branch builds unsigned artifacts in the
`dry-run` environment without creating a release. A matching `v*` version tag
runs in the `release` environment and creates a draft release.

Signing is optional. Store signing secrets in a protected GitHub environment
named `release` under **Settings → Environments** with a deployment rule
restricted to `v*` tags (never as repository-wide secrets, so unreviewed branch
dry runs cannot access them). Encode certificate files as a single line of
Base64.

| Step | Required secrets (`release` environment) |
| --- | --- |
| macOS signing | `APPLE_CERTIFICATE_P12` (Developer ID Application .p12), `APPLE_CERTIFICATE_PASSWORD` (export password), `APPLE_SIGNING_IDENTITY` (full Developer ID Application identity) |
| macOS notarization | All macOS signing secrets plus `APPLE_ID` (account email), `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD` (app-specific password) |
| Windows test signing | `WINDOWS_CERT_PFX` (test Authenticode .pfx) and `WINDOWS_CERT_PASSWORD` (export password) |

**Windows public signing note:** CA/Browser Forum rules require newly issued
publicly trusted Windows code-signing keys to live on approved hardware or a
cloud HSM (such as Azure Trusted Signing), not in an exportable `.pfx` file.
The `.pfx` hook above is only for exercising signing with a private test
certificate; publicly trusted Windows releases should stay unsigned until a
hardware-backed or cloud signer is wired into this workflow.

An incomplete signing set leaves macOS ad-hoc signed or Windows unsigned.
With signing alone, macOS signs the app and DMG (Gatekeeper still requires
**Open Anyway** without notarization). With notarization configured, the
workflow waits for Apple's acceptance and staples the ticket before upload.
Windows signs and timestamps the staged executable before creating the zip.
Failures in configured steps stop the release.
