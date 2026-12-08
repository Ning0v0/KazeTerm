# KazeTerm Release Signing & Notarization Guide

[`.github/workflows/release.yml`](../.github/workflows/release.yml) and [`scripts/ci/package-macos-dmg.sh`](../scripts/ci/package-macos-dmg.sh) support **zero-edit Developer ID signing and Apple notarization** via optional GitHub Actions repository secrets.

When those secrets are not configured, macOS DMGs cleanly fall back to ad-hoc signing (`codesign --force --deep --sign -`).

---

## Optional GitHub Actions Secrets (macOS Signing & Notarization)

Add these secrets under **Repository Settings → Secrets and variables → Actions**:

| Secret | Required For | Description |
| :--- | :--- | :--- |
| `APPLE_CERTIFICATE_P12` | Code signing | Base64-encoded Developer ID Application `.p12` certificate archive (`base64 -i DevID.p12 \| tr -d '\n'`) |
| `APPLE_CERTIFICATE_PASSWORD` | Code signing | Password protecting the exported `.p12` file (empty string if none) |
| `APPLE_SIGNING_IDENTITY` | Code signing | Signing identity name, e.g. `Developer ID Application: Your Name (TEAMID1234)` |
| `APPLE_ID` | Notarization | Apple ID email used with `xcrun notarytool` |
| `APPLE_TEAM_ID` | Notarization | 10-character Apple Developer Team ID |
| `APPLE_APP_SPECIFIC_PASSWORD` | Notarization | App-specific password generated at [appleid.apple.com](https://appleid.apple.com) |

### How It Activates
- Both `build-release` (`macos-arm64`, `macos-x64`) and `build-macos-universal` (`macos-universal`) invoke `scripts/ci/package-macos-dmg.sh`.
- If `APPLE_CERTIFICATE_P12` and `APPLE_SIGNING_IDENTITY` are set:
  1. Imports the certificate into an ephemeral keychain (deleted automatically on job exit).
  2. Signs `KazeTerm.app` with `--options runtime --timestamp`, builds the compressed `UDZO` DMG, and signs the DMG.
  3. If `APPLE_ID`, `APPLE_TEAM_ID`, and `APPLE_APP_SPECIFIC_PASSWORD` are also set, submits the DMG via `xcrun notarytool submit --wait` and staples the notarization ticket with `xcrun stapler staple`.

---

## Packaging Overview

All 6 release targets produce native installers on GitHub Actions without committing binary artifacts to Git:

| Platform | Artifacts Produced | Tooling |
| :--- | :--- | :--- |
| **Windows x64** | `KazeTerm-<tag>-windows-x64.msi`, `KazeTerm-<tag>-windows-x64-portable.zip` | WiX v4 (`packaging/windows/kazeterm.wxs`), PowerShell `Compress-Archive` |
| **Windows ARM64** | `KazeTerm-<tag>-windows-arm64.msi`, `KazeTerm-<tag>-windows-arm64-portable.zip` | WiX v4 (`-arch arm64`), PowerShell `Compress-Archive` |
| **macOS Universal** | `KazeTerm-<tag>-macos-universal.dmg` | `lipo -create`, `codesign`, `hdiutil` |
| **macOS Split** | `KazeTerm-<tag>-macos-arm64.dmg`, `KazeTerm-<tag>-macos-x64.dmg` | `codesign`, `hdiutil` |
| **Linux x64** | `KazeTerm-<tag>-linux-x86_64.AppImage`, `KazeTerm-<tag>-linux-amd64.deb`, `KazeTerm-<tag>-linux-x86_64.rpm`, `KazeTerm-<tag>-linux-x64.tar.gz` | `appimagetool --appimage-extract-and-run`, `dpkg-deb`, `rpmbuild`, `tar` |
| **Linux ARM64** | `KazeTerm-<tag>-linux-aarch64.AppImage`, `KazeTerm-<tag>-linux-arm64.deb`, `KazeTerm-<tag>-linux-aarch64.rpm`, `KazeTerm-<tag>-linux-arm64.tar.gz` | `appimagetool --appimage-extract-and-run`, `dpkg-deb`, `rpmbuild`, `tar` |
