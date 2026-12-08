#!/usr/bin/env bash
# Package a macOS KazeTerm binary into KazeTerm.app and a compressed UDZO DMG,
# with optional Developer ID signing & Apple notarization when CI secrets exist.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "Usage: $0 <binary-path> <release-tag> <output-dmg-path>" >&2
  exit 2
fi

binary_path="$1"
release_tag="$2"
output_dmg="$3"

if [ ! -f "$binary_path" ]; then
  echo "::error::macOS release binary not found: $binary_path" >&2
  exit 1
fi

version="${release_tag#v}"
version="${version%%-*}"
if [ -z "$version" ]; then
  version="0.1.0"
fi

work_dir="$(mktemp -d "${TMPDIR:-/tmp}/kazeterm-dmg.XXXXXX")"
keychain_path=""
cleanup() {
  if [ -n "$keychain_path" ] && [ -f "$keychain_path" ]; then
    security delete-keychain "$keychain_path" >/dev/null 2>&1 || true
  fi
  rm -rf "$work_dir"
}
trap cleanup EXIT

app="${work_dir}/KazeTerm.app"
dmg_root="${work_dir}/dmg-root"
mkdir -p "${app}/Contents/MacOS" "${app}/Contents/Resources" "${dmg_root}"

cp "$binary_path" "${app}/Contents/MacOS/kazeterm"
chmod +x "${app}/Contents/MacOS/kazeterm"

cat > "${app}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>com.kazeterm.desktop</string>
  <key>CFBundleName</key>
  <string>KazeTerm</string>
  <key>CFBundleDisplayName</key>
  <string>KazeTerm</string>
  <key>CFBundleExecutable</key>
  <string>kazeterm</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
PLIST

printf 'APPL????' > "${app}/Contents/PkgInfo"

signed_developer_id=false
if [ -n "${APPLE_CERTIFICATE_P12:-}" ] && [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  echo "Developer ID signing secrets detected; signing with hardened runtime..."
  p12_file="${work_dir}/cert.p12"
  printf '%s' "${APPLE_CERTIFICATE_P12}" | base64 --decode > "${p12_file}"

  keychain_path="${work_dir}/signing.keychain-db"
  keychain_pw="kazeterm-ci-$(date +%s)"
  security create-keychain -p "${keychain_pw}" "${keychain_path}"
  security set-keychain-settings -lut 21600 "${keychain_path}"
  security unlock-keychain -p "${keychain_pw}" "${keychain_path}"
  security import "${p12_file}" -k "${keychain_path}" -P "${APPLE_CERTIFICATE_PASSWORD:-}" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "${keychain_pw}" "${keychain_path}"
  security list-keychains -d user -s "${keychain_path}"

  codesign --force --deep --options runtime --timestamp \
    --sign "${APPLE_SIGNING_IDENTITY}" \
    "${app}"
  codesign --verify --deep --strict --verbose=2 "${app}"
  signed_developer_id=true
else
  echo "No Developer ID certificate secrets set; using ad-hoc signing."
  codesign --force --deep --sign - "${app}"
fi

cp -R "${app}" "${dmg_root}/KazeTerm.app"
ln -s /Applications "${dmg_root}/Applications"

mkdir -p "$(dirname "${output_dmg}")"
rm -f "${output_dmg}"
hdiutil create \
  -volname "KazeTerm ${release_tag}" \
  -srcfolder "${dmg_root}" \
  -ov -format UDZO \
  "${output_dmg}"

if [ "${signed_developer_id}" = true ]; then
  codesign --force --timestamp --sign "${APPLE_SIGNING_IDENTITY}" "${output_dmg}"
  if [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ] && [ -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ]; then
    echo "Submitting DMG for Apple notarization..."
    xcrun notarytool submit "${output_dmg}" \
      --apple-id "${APPLE_ID}" \
      --team-id "${APPLE_TEAM_ID}" \
      --password "${APPLE_APP_SPECIFIC_PASSWORD}" \
      --wait
    xcrun stapler staple "${output_dmg}"
    xcrun stapler validate "${output_dmg}"
  else
    echo "Signing completed; skipping notarization because APPLE_ID/APPLE_TEAM_ID/APPLE_APP_SPECIFIC_PASSWORD are unset."
  fi
fi

ls -lh "${output_dmg}"
