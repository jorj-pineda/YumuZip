# Release signing

The Release workflow builds a portable Windows zip, universal macOS DMG and
Linux tarball. A manual run on a branch builds the artifacts without creating
a release. A matching version tag also creates a draft release.

Signing is optional. Set these repository secrets under **Settings → Secrets
and variables → Actions**. Encode each certificate file, including its private
key, as a single line of Base64.

| Step | Required secrets |
| --- | --- |
| macOS signing | `APPLE_CERTIFICATE_P12` (Developer ID Application .p12), `APPLE_CERTIFICATE_PASSWORD` (export password), `APPLE_SIGNING_IDENTITY` (full Developer ID Application identity) |
| macOS notarization | All macOS signing secrets plus `APPLE_ID` (account email), `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD` (app-specific password) |
| Windows signing | `WINDOWS_CERT_PFX` (Authenticode .pfx) and `WINDOWS_CERT_PASSWORD` (export password) |

An incomplete signing set leaves macOS ad-hoc signed or Windows unsigned.
With signing alone, macOS signs the app and DMG. With notarization configured,
the workflow waits for Apple's acceptance and staples the ticket before upload.
Windows signs and timestamps the staged executable before creating the zip.
Failures in configured steps stop the release.
