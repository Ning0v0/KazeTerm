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
  version="0.1.1"
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"
svg_icon="${repo_root}/packaging/assets/kazeterm.svg"
if [ ! -f "$svg_icon" ]; then
  echo "::error::App SVG icon not found: $svg_icon" >&2
  exit 1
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

master_png="${work_dir}/icon-1024.png"
if command -v rsvg-convert >/dev/null 2>&1; then
  rsvg-convert -w 1024 -h 1024 "$svg_icon" -o "$master_png"
elif command -v qlmanage >/dev/null 2>&1; then
  qlmanage -t -s 1024 -o "$work_dir" "$svg_icon" >/dev/null 2>&1 || true
  ql_out="${work_dir}/$(basename "$svg_icon").png"
  if [ -s "$ql_out" ]; then
    mv "$ql_out" "$master_png"
  fi
fi

if [ ! -s "$master_png" ]; then
  python3 - "$svg_icon" "$master_png" <<'PYSVG'
import math, struct, sys, zlib
import xml.etree.ElementTree as ET

svg_path, out_path = sys.argv[1], sys.argv[2]
root = ET.parse(svg_path).getroot()
vb = root.attrib.get("viewBox", "0 0 256 256").split()
vw, vh = float(vb[2]), float(vb[3])
W, H = 1024, 1024
sx, sy = W / vw, H / vh
scale = (sx + sy) * 0.5

def parse_color(val):
    if not val or val == "none":
        return None
    val = val.strip()
    if val.startswith("#") and len(val) == 7:
        return (int(val[1:3], 16), int(val[3:5], 16), int(val[5:7], 16), 255)
    return None

def blend(buf, idx, col, alpha):
    if alpha <= 0.0:
        return
    a = min(1.0, alpha) * (col[3] / 255.0)
    inv = 1.0 - a
    buf[idx] = min(255, int(buf[idx] * inv + col[0] * a + 0.5))
    buf[idx + 1] = min(255, int(buf[idx + 1] * inv + col[1] * a + 0.5))
    buf[idx + 2] = min(255, int(buf[idx + 2] * inv + col[2] * a + 0.5))
    buf[idx + 3] = min(255, int(buf[idx + 3] + (255 - buf[idx + 3]) * a + 0.5))

def sd_round_rect(px, py, cx, cy, hw, hh, r):
    dx = abs(px - cx) - (hw - r)
    dy = abs(py - cy) - (hh - r)
    ox = max(dx, 0.0)
    oy = max(dy, 0.0)
    return math.hypot(ox, oy) + min(max(dx, dy), 0.0) - r

def dist_seg(px, py, x1, y1, x2, y2):
    vx, vy = x2 - x1, y2 - y1
    l2 = vx * vx + vy * vy
    if l2 == 0.0:
        return math.hypot(px - x1, py - y1)
    t = max(0.0, min(1.0, ((px - x1) * vx + (py - y1) * vy) / l2))
    return math.hypot(px - (x1 + t * vx), py - (y1 + t * vy))

buf = bytearray(W * H * 4)

for elem in root:
    tag = elem.tag.split("}")[-1]
    if tag == "rect":
        x = float(elem.attrib.get("x", 0)) * sx
        y = float(elem.attrib.get("y", 0)) * sy
        w = float(elem.attrib.get("width", 0)) * sx
        h = float(elem.attrib.get("height", 0)) * sy
        rx = float(elem.attrib.get("rx", 0)) * scale
        fill = parse_color(elem.attrib.get("fill"))
        stroke = parse_color(elem.attrib.get("stroke"))
        sw = float(elem.attrib.get("stroke-width", 0)) * scale
        cx, cy = x + w * 0.5, y + h * 0.5
        hw, hh = w * 0.5, h * 0.5
        pad = int(math.ceil(sw * 0.5 + 2))
        y0, y1 = max(0, int(y) - pad), min(H, int(y + h) + pad + 1)
        x0, x1 = max(0, int(x) - pad), min(W, int(x + w) + pad + 1)
        for py in range(y0, y1):
            row = py * W * 4
            for px in range(x0, x1):
                d = sd_round_rect(px + 0.5, py + 0.5, cx, cy, hw, hh, rx)
                if fill is not None:
                    fa = max(0.0, min(1.0, 0.5 - d))
                    if fa > 0.0:
                        blend(buf, row + px * 4, fill, fa)
                if stroke is not None and sw > 0.0:
                    sa = max(0.0, min(1.0, sw * 0.5 + 0.5 - abs(d)))
                    if sa > 0.0:
                        blend(buf, row + px * 4, stroke, sa)
    elif tag in ("polyline", "line"):
        stroke = parse_color(elem.attrib.get("stroke"))
        sw = float(elem.attrib.get("stroke-width", 1)) * scale
        if stroke is None:
            continue
        if tag == "line":
            pts = [
                (float(elem.attrib["x1"]) * sx, float(elem.attrib["y1"]) * sy),
                (float(elem.attrib["x2"]) * sx, float(elem.attrib["y2"]) * sy),
            ]
        else:
            raw_pts = elem.attrib["points"].replace(",", " ").split()
            pts = [(float(raw_pts[i]) * sx, float(raw_pts[i + 1]) * sy) for i in range(0, len(raw_pts), 2)]
        segs = list(zip(pts, pts[1:]))
        r = sw * 0.5
        minx = max(0, int(min(p[0] for p in pts) - r - 2))
        maxx = min(W, int(max(p[0] for p in pts) + r + 3))
        miny = max(0, int(min(p[1] for p in pts) - r - 2))
        maxy = min(H, int(max(p[1] for p in pts) + r + 3))
        for py in range(miny, maxy):
            row = py * W * 4
            for px in range(minx, maxx):
                d = min(dist_seg(px + 0.5, py + 0.5, a[0], a[1], b[0], b[1]) for a, b in segs)
                sa = max(0.0, min(1.0, r + 0.5 - d))
                if sa > 0.0:
                    blend(buf, row + px * 4, stroke, sa)

def chunk(t, d):
    return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)

stride = W * 4
raw = b"".join(b"\x00" + bytes(buf[y * stride:(y + 1) * stride]) for y in range(H))
ihdr = struct.pack(">IIBBBBB", W, H, 8, 6, 0, 0, 0)
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")
with open(out_path, "wb") as f:
    f.write(png)
PYSVG
fi

if [ ! -s "$master_png" ]; then
  echo "::error::Failed to rasterize SVG icon into 1024x1024 PNG: $master_png" >&2
  exit 1
fi

iconset_dir="${work_dir}/KazeTerm.iconset"
mkdir -p "$iconset_dir"
sips -z 16 16     "$master_png" --out "${iconset_dir}/icon_16x16.png" >/dev/null
sips -z 32 32     "$master_png" --out "${iconset_dir}/icon_16x16@2x.png" >/dev/null
sips -z 32 32     "$master_png" --out "${iconset_dir}/icon_32x32.png" >/dev/null
sips -z 64 64     "$master_png" --out "${iconset_dir}/icon_32x32@2x.png" >/dev/null
sips -z 128 128   "$master_png" --out "${iconset_dir}/icon_128x128.png" >/dev/null
sips -z 256 256   "$master_png" --out "${iconset_dir}/icon_128x128@2x.png" >/dev/null
sips -z 256 256   "$master_png" --out "${iconset_dir}/icon_256x256.png" >/dev/null
sips -z 512 512   "$master_png" --out "${iconset_dir}/icon_256x256@2x.png" >/dev/null
sips -z 512 512   "$master_png" --out "${iconset_dir}/icon_512x512.png" >/dev/null
sips -z 1024 1024 "$master_png" --out "${iconset_dir}/icon_512x512@2x.png" >/dev/null

icns_out="${app}/Contents/Resources/KazeTerm.icns"
if ! iconutil -c icns "$iconset_dir" -o "$icns_out" >/dev/null 2>&1; then
  python3 - "$iconset_dir" "$icns_out" <<'PYICNS'
import os, struct, sys

iconset_dir, icns_out = sys.argv[1], sys.argv[2]
mapping = [
    (b"icp4", "icon_16x16.png"),
    (b"ic11", "icon_16x16@2x.png"),
    (b"icp5", "icon_32x32.png"),
    (b"ic12", "icon_32x32@2x.png"),
    (b"ic07", "icon_128x128.png"),
    (b"ic13", "icon_128x128@2x.png"),
    (b"ic08", "icon_256x256.png"),
    (b"ic14", "icon_256x256@2x.png"),
    (b"ic09", "icon_512x512.png"),
    (b"ic10", "icon_512x512@2x.png"),
]
chunks = bytearray()
for ostype, fname in mapping:
    with open(os.path.join(iconset_dir, fname), "rb") as f:
        data = f.read()
    chunks += ostype + struct.pack(">I", len(data) + 8) + data
total_len = 8 + len(chunks)
with open(icns_out, "wb") as f:
    f.write(b"icns" + struct.pack(">I", total_len) + chunks)
PYICNS
fi

if [ ! -s "$icns_out" ] || [ "$(head -c 4 "$icns_out")" != "icns" ]; then
  echo "::error::Failed to generate valid KazeTerm.icns at $icns_out" >&2
  exit 1
fi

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
  <key>CFBundleIconFile</key>
  <string>KazeTerm</string>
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
