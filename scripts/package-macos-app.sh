#!/usr/bin/env bash
# Native pure-Rust macOS `mgo.app` bundle builder (zero Electron, zero WebView,
# zero third-party dependencies).
#
# Packages compiled `mgo` and `mgo-desktop` binaries together with a minimal
# daemon-aware `mgo-launcher`, Info.plist, clean-room obsidian bezel `mgo.icns`,
# and optional ad-hoc code signing (`codesign --sign -` on macOS).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

BIN_DIR="$REPO_ROOT/target/release"
OUT_DIR="$REPO_ROOT/dist"
VERSION=""
AD_HOC_SIGN="auto"
TMP_DIR=""

cleanup() {
  if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
mgo Native macOS .app Bundle Builder (Pure Rust + GPU, zero Electron)

Usage:
  scripts/package-macos-app.sh [OPTIONS]

Options:
  --bin-dir <DIR>    Directory containing `mgo` and `mgo-desktop` binaries
                     (default: target/release)
  --out <DIR>        Output directory where `mgo.app` will be created
                     (default: dist)
  --version <VER>    Bundle version string (default: read from Cargo.toml)
  --ad-hoc-sign      Ad-hoc sign `mgo.app` using macOS `codesign`
                     (enabled by default on macOS)
  --no-sign          Skip ad-hoc code signing
  -h, --help         Show this help message and exit

Examples:
  # Build release binaries and package dist/mgo.app:
  cargo build --release -p mgo-cli -p mgo-desktop
  ./scripts/package-macos-app.sh

  # Package into a temporary directory with explicit version:
  ./scripts/package-macos-app.sh --bin-dir target/release --out /tmp/mgo-out --version 2.0.0-alpha.1
EOF
}

log() {
  printf '[mgo-package] %s\n' "$*"
}

warn() {
  printf '[mgo-package] WARN: %s\n' "$*" >&2
}

die() {
  printf '[mgo-package] ERROR: %s\n' "$*" >&2
  exit 1
}

read_workspace_version() {
  local cargo_toml="$REPO_ROOT/Cargo.toml"
  if [[ -f "$cargo_toml" ]]; then
    local parsed
    parsed="$(awk '
      /^\[workspace\.package\]/ { in_sec = 1; next }
      /^\[/ { in_sec = 0 }
      in_sec && /^[[:space:]]*version[[:space:]]*=/ {
        gsub(/.*=[[:space:]]*"/, "")
        gsub(/".*/, "")
        print
        exit
      }
    ' "$cargo_toml")"
    if [[ -n "$parsed" ]]; then
      printf '%s\n' "$parsed"
      return 0
    fi
  fi
  printf '2.0.0-alpha.1\n'
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -h|--help)
        usage
        exit 0
        ;;
      --bin-dir)
        [[ $# -ge 2 ]] || die "--bin-dir requires a directory path"
        BIN_DIR="$2"
        shift 2
        ;;
      --out)
        [[ $# -ge 2 ]] || die "--out requires a directory path"
        OUT_DIR="$2"
        shift 2
        ;;
      --version)
        [[ $# -ge 2 ]] || die "--version requires a version string"
        VERSION="$2"
        shift 2
        ;;
      --ad-hoc-sign)
        AD_HOC_SIGN="yes"
        shift
        ;;
      --no-sign)
        AD_HOC_SIGN="no"
        shift
        ;;
      *)
        die "Unknown argument: $1 (run with --help for usage)"
        ;;
    esac
  done
}

resolve_path() {
  local p="$1"
  if [[ "$p" = /* ]]; then
    printf '%s\n' "$p"
  else
    printf '%s/%s\n' "$(pwd)" "$p"
  fi
}

generate_icon_png() {
  local out_png="$1"
  local size="${2:-512}"

  command -v python3 >/dev/null 2>&1 || die "python3 is required to generate clean-room mgo.icns"

  python3 - "$out_png" "$size" <<'PY'
import math
import struct
import sys
import zlib

out_path = sys.argv[1]
size = int(sys.argv[2])

def clamp(v, lo=0.0, hi=1.0):
    return lo if v < lo else (hi if v > hi else v)

def smoothstep(edge0, edge1, x):
    t = clamp((x - edge0) / (edge1 - edge0))
    return t * t * (3.0 - 2.0 * t)

def sd_rounded_rect(px, py, hw, hh, r):
    qx = abs(px) - (hw - r)
    qy = abs(py) - (hh - r)
    ox = qx if qx > 0.0 else 0.0
    oy = qy if qy > 0.0 else 0.0
    return math.hypot(ox, oy) + min(max(qx, qy), 0.0) - r

rows = bytearray()
inv = 1.0 / size
half = 0.5
aa = 1.5 * inv

# Minimalist dark-obsidian rounded bezel with concentric dual-device frame
# (host display + floating mobile silhouette + subtle sky-cyan status pulse).
for y in range(size):
    rows.append(0)  # PNG filter type 0 (None)
    ny = (y + 0.5) * inv - half
    grad = clamp((ny + 0.44) / 0.88)
    # Dark obsidian vertical surface gradient (#161C27 top -> #090C11 bottom)
    bg_r = 22.0 + (9.0 - 22.0) * grad
    bg_g = 28.0 + (12.0 - 28.0) * grad
    bg_b = 39.0 + (17.0 - 39.0) * grad

    row = bytearray(size * 4)
    for x in range(size):
        nx = (x + 0.5) * inv - half

        # Outer macOS rounded-bezel squircle silhouette
        d_outer = sd_rounded_rect(nx, ny, 0.435, 0.435, 0.112)
        if d_outer > aa:
            continue

        outer_alpha = 1.0 - smoothstep(-aa, aa, d_outer)
        r, g, b = bg_r, bg_g, bg_b

        # Subtle brushed-titanium outer rim highlight
        rim = 1.0 - smoothstep(0.0, 0.014, abs(d_outer + 0.008))
        if rim > 0.0:
            rim_boost = rim * (0.48 if ny < 0.0 else 0.24)
            r += (94.0 - r) * rim_boost
            g += (112.0 - g) * rim_boost
            b += (142.0 - b) * rim_boost

        # Inner minimalist monitor / mirror frame (top-left biased)
        d_desk = sd_rounded_rect(nx + 0.055, ny + 0.035, 0.215, 0.155, 0.034)
        desk_stroke = 1.0 - smoothstep(0.0, 0.012, abs(d_desk))
        if d_desk < 0.0:
            # Slightly lighter slate interior for the mirror viewport
            r += (26.0 - r) * 0.45
            g += (34.0 - g) * 0.45
            b += (48.0 - b) * 0.45
        if desk_stroke > 0.0:
            r += (184.0 - r) * desk_stroke * 0.78
            g += (198.0 - g) * desk_stroke * 0.78
            b += (220.0 - b) * desk_stroke * 0.78

        # Overlapping mobile-device obsidian card (bottom-right)
        d_phone_outer = sd_rounded_rect(nx - 0.135, ny - 0.065, 0.108, 0.178, 0.036)
        if d_phone_outer < aa:
            phone_mask = 1.0 - smoothstep(-aa, aa, d_phone_outer)
            pr = 12.0 + 7.0 * (1.0 - grad)
            pg = 16.0 + 9.0 * (1.0 - grad)
            pb = 24.0 + 13.0 * (1.0 - grad)
            r += (pr - r) * phone_mask
            g += (pg - g) * phone_mask
            b += (pb - b) * phone_mask

            phone_rim = 1.0 - smoothstep(0.0, 0.011, abs(d_phone_outer + 0.006))
            if phone_rim > 0.0:
                r += (226.0 - r) * phone_rim * 0.85
                g += (234.0 - g) * phone_rim * 0.85
                b += (245.0 - b) * phone_rim * 0.85

        # Crisp cyan live-sync indicator dot inside mobile card
        d_dot = math.hypot(nx - 0.135, ny - 0.175) - 0.022
        if d_dot < 0.045:
            glow = clamp(1.0 - max(d_dot, 0.0) / 0.045) ** 2
            core = 1.0 - smoothstep(-aa, aa, d_dot)
            r += (56.0 - r) * max(core, glow * 0.35)
            g += (189.0 - g) * max(core, glow * 0.35)
            b += (248.0 - b) * max(core, glow * 0.35)

        idx = x * 4
        row[idx] = int(clamp(r, 0.0, 255.0))
        row[idx + 1] = int(clamp(g, 0.0, 255.0))
        row[idx + 2] = int(clamp(b, 0.0, 255.0))
        row[idx + 3] = int(clamp(outer_alpha * 255.0, 0.0, 255.0))
    rows.extend(row)

def png_chunk(chunk_type, data):
    return (
        struct.pack(">I", len(data))
        + chunk_type
        + data
        + struct.pack(">I", zlib.crc32(chunk_type + data) & 0xFFFFFFFF)
    )

ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
idat = zlib.compress(bytes(rows), level=6)
png_bytes = (
    b"\x89PNG\r\n\x1a\n"
    + png_chunk(b"IHDR", ihdr)
    + png_chunk(b"IDAT", idat)
    + png_chunk(b"IEND", b"")
)
with open(out_path, "wb") as f:
    f.write(png_bytes)
PY
}

generate_icns() {
  local out_icns="$1"
  local master_png="$TMP_DIR/mgo-512.png"
  generate_icon_png "$master_png" 512

  if command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
    local iconset_dir="$TMP_DIR/mgo.iconset"
    mkdir -p "$iconset_dir"
    local specs=(
      "16:icon_16x16.png"
      "32:icon_16x16@2x.png"
      "32:icon_32x32.png"
      "64:icon_32x32@2x.png"
      "128:icon_128x128.png"
      "256:icon_128x128@2x.png"
      "256:icon_256x256.png"
      "512:icon_256x256@2x.png"
      "512:icon_512x512.png"
      "1024:icon_512x512@2x.png"
    )
    local spec sz fname
    for spec in "${specs[@]}"; do
      sz="${spec%%:*}"
      fname="${spec#*:}"
      sips -z "$sz" "$sz" "$master_png" --out "$iconset_dir/$fname" >/dev/null 2>&1
    done
    iconutil -c icns "$iconset_dir" -o "$out_icns"
  else
    warn "macOS sips/iconutil not found; writing standards-compliant ICNS fallback (ic09 512x512 PNG)"
    python3 - "$master_png" "$out_icns" <<'PY'
import struct
import sys

png_path, icns_path = sys.argv[1], sys.argv[2]
with open(png_path, "rb") as f:
    png_data = f.read()

icon_chunk = b"ic09" + struct.pack(">I", 8 + len(png_data)) + png_data
icns_blob = b"icns" + struct.pack(">I", 8 + len(icon_chunk)) + icon_chunk
with open(icns_path, "wb") as f:
    f.write(icns_blob)
PY
  fi
}

write_launcher() {
  local launcher_path="$1"
  cat >"$launcher_path" <<'EOF'
#!/usr/bin/env bash
# Native pure-Rust `mgo.app` launcher (zero Electron, zero WebView).
# Reuses an existing loopback `mgo` daemon on 127.0.0.1:17320 when present,
# otherwise launches the bundled `mgo daemon`, opens `mgo-desktop`, and
# gracefully sends SIGTERM to the spawned daemon when the window closes.

set -euo pipefail

# Finder, Spotlight, and Dock launches inherit a minimal LaunchServices PATH
# (/usr/bin:/bin:/usr/sbin:/sbin). Append common Homebrew and Android SDK tool
# directories if present so the bundled daemon can find ffmpeg, scrcpy, and adb
# while preserving any user-configured PATH entries first.
append_path_dir() {
  local dir="$1"
  [[ -n "$dir" && -d "$dir" ]] || return 0
  dir="${dir%/}"
  if [[ -z "$dir" ]]; then
    dir="/"
  fi
  case ":${PATH:-}:" in
    *":${dir}:"*|*":${dir}/:"*) ;;
    *) PATH="${PATH:+${PATH}:}${dir}" ;;
  esac
}

append_path_dir "/opt/homebrew/bin"
append_path_dir "/opt/homebrew/sbin"
append_path_dir "/usr/local/bin"
if [[ -n "${ANDROID_HOME:-}" ]]; then
  append_path_dir "${ANDROID_HOME%/}/platform-tools"
fi
if [[ -n "${ANDROID_SDK_ROOT:-}" ]]; then
  append_path_dir "${ANDROID_SDK_ROOT%/}/platform-tools"
fi
if [[ -n "${HOME:-}" ]]; then
  append_path_dir "${HOME%/}/Library/Android/sdk/platform-tools"
fi
export PATH

MACOS_DIR="$(cd "$(dirname "$0")" && pwd)"
MGO_BIN="$MACOS_DIR/mgo"
DESKTOP_BIN="$MACOS_DIR/mgo-desktop"

DAEMON_BIND="${MGO_DAEMON_BIND:-127.0.0.1:17320}"
DAEMON_URL="${MGO_DAEMON_URL:-http://${DAEMON_BIND}}"
HEALTH_URL="${DAEMON_URL%/}/api/v2/health"

STARTED_DAEMON_PID=""

daemon_healthy() {
  curl -fsS --noproxy '*' --max-time 1 "$HEALTH_URL" >/dev/null 2>&1
}

cleanup() {
  if [[ -n "$STARTED_DAEMON_PID" ]] && kill -0 "$STARTED_DAEMON_PID" 2>/dev/null; then
    kill -TERM "$STARTED_DAEMON_PID" 2>/dev/null || true
    local i=0
    while (( i < 30 )); do
      if ! kill -0 "$STARTED_DAEMON_PID" 2>/dev/null; then
        break
      fi
      sleep 0.1
      i=$((i + 1))
    done
    if kill -0 "$STARTED_DAEMON_PID" 2>/dev/null; then
      kill -KILL "$STARTED_DAEMON_PID" 2>/dev/null || true
    fi
    wait "$STARTED_DAEMON_PID" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

if ! daemon_healthy; then
  LOG_DIR="${HOME}/Library/Logs/mgo"
  DATA_DIR="${HOME}/Library/Application Support/mgo"
  mkdir -p "$LOG_DIR" "$DATA_DIR"

  "$MGO_BIN" daemon \
    --bind "$DAEMON_BIND" \
    --audit-path "${DATA_DIR}/audit.jsonl" \
    >>"${LOG_DIR}/daemon.log" 2>&1 &
  STARTED_DAEMON_PID=$!

  ready=0
  for _ in $(seq 1 50); do
    if daemon_healthy; then
      ready=1
      break
    fi
    if ! kill -0 "$STARTED_DAEMON_PID" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done

  if [[ "$ready" -ne 1 ]]; then
    printf '[mgo-launcher] daemon failed to become healthy at %s (see %s/daemon.log)\n' \
      "$HEALTH_URL" "$LOG_DIR" >&2
    exit 1
  fi
fi

"$DESKTOP_BIN" --daemon-url "$DAEMON_URL" "$@"
EOF
  chmod 0755 "$launcher_path"
}

validate_version() {
  local label="$1"
  local value="$2"
  local pattern='^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$'
  if [[ "$value" == *$'\n'* || "$value" == *$'\r'* || ! "$value" =~ $pattern ]]; then
    die "Invalid ${label}: must match ^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$ (no XML/control characters or whitespace)"
  fi
}

write_info_plist() {
  local plist_path="$1"
  local short_ver="$2"
  local bundle_ver="$3"
  validate_version "CFBundleShortVersionString" "$short_ver"
  validate_version "CFBundleVersion" "$bundle_ver"
  cat >"$plist_path" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>mgo</string>
	<key>CFBundleExecutable</key>
	<string>mgo-launcher</string>
	<key>CFBundleIconFile</key>
	<string>mgo.icns</string>
	<key>CFBundleIdentifier</key>
	<string>dev.mgo.desktop</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>mgo</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>${short_ver}</string>
	<key>CFBundleVersion</key>
	<string>${bundle_ver}</string>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
	<key>NSCameraUsageDescription</key>
	<string>mgo uses macOS CoreMediaIO video capture to mirror USB-connected iPhone and iPad screens locally.</string>
	<key>NSMicrophoneUsageDescription</key>
	<string>mgo forwards USB-captured iOS device audio to your Mac speakers during mirroring.</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSHumanReadableCopyright</key>
	<string>mgo contributors (Apache-2.0)</string>
	<key>NSSupportsAutomaticGraphicsSwitching</key>
	<true/>
</dict>
</plist>
EOF
}

sign_bundle() {
  local app_dir="$1"
  command -v codesign >/dev/null 2>&1 || die "--ad-hoc-sign requested but macOS 'codesign' was not found"

  log "Ad-hoc signing Mach-O binaries and mgo.app bundle..."
  codesign --force --sign - "$app_dir/Contents/MacOS/mgo"
  codesign --force --sign - "$app_dir/Contents/MacOS/mgo-desktop"
  if [[ -f "$app_dir/Contents/MacOS/mgo-ios-capture" ]]; then
    codesign --force --sign - "$app_dir/Contents/MacOS/mgo-ios-capture"
  fi
  codesign --force --sign - --identifier "dev.mgo.desktop" "$app_dir"
  codesign --verify --deep --strict "$app_dir"
}

main() {
  parse_args "$@"

  BIN_DIR="$(resolve_path "$BIN_DIR")"
  OUT_DIR="$(resolve_path "$OUT_DIR")"

  if [[ -z "$VERSION" ]]; then
    VERSION="$(read_workspace_version)"
  fi
  validate_version "--version" "$VERSION"
  local short_version="${VERSION#v}"
  validate_version "version (after stripping leading v)" "$short_version"
  local bundle_version
  bundle_version="$(printf '%s' "$short_version" | sed -E 's/^([0-9]+(\.[0-9]+){0,2}).*$/\1/')"
  if [[ ! "$bundle_version" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
    bundle_version="2.0.0"
  fi

  local mgo_bin="$BIN_DIR/mgo"
  local desktop_bin="$BIN_DIR/mgo-desktop"
  [[ -f "$mgo_bin" ]] || die "Missing binary: $mgo_bin (build with: cargo build --release -p mgo-cli -p mgo-desktop)"
  [[ -f "$desktop_bin" ]] || die "Missing binary: $desktop_bin (build with: cargo build --release -p mgo-cli -p mgo-desktop)"

  TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mgo-macos-app.XXXXXX")"
  mkdir -p "$OUT_DIR"

  local app_dir="$OUT_DIR/mgo.app"
  local stage_app="$TMP_DIR/mgo.app"
  mkdir -p "$stage_app/Contents/MacOS" "$stage_app/Contents/Resources"

  log "Staging mgo.app (version=${short_version}, bundle_version=${bundle_version})..."
  cp -f "$mgo_bin" "$stage_app/Contents/MacOS/mgo"
  cp -f "$desktop_bin" "$stage_app/Contents/MacOS/mgo-desktop"
  chmod 0755 "$stage_app/Contents/MacOS/mgo" "$stage_app/Contents/MacOS/mgo-desktop"

  local ios_capture_src="$REPO_ROOT/crates/mgo-backends/ios_capture/mgo_ios_capture.swift"
  if [[ "$(uname -s)" == "Darwin" && -f "$ios_capture_src" ]] && command -v swiftc >/dev/null 2>&1; then
    log "Compiling bundled mgo-ios-capture helper into Contents/MacOS/mgo-ios-capture..."
    swiftc -O "$ios_capture_src" -o "$stage_app/Contents/MacOS/mgo-ios-capture"
    chmod 0755 "$stage_app/Contents/MacOS/mgo-ios-capture"
  fi

  write_launcher "$stage_app/Contents/MacOS/mgo-launcher"
  write_info_plist "$stage_app/Contents/Info.plist" "$short_version" "$bundle_version"
  generate_icns "$stage_app/Contents/Resources/mgo.icns"

  if command -v plutil >/dev/null 2>&1; then
    plutil -lint "$stage_app/Contents/Info.plist" >/dev/null
  fi

  local should_sign=0
  if [[ "$AD_HOC_SIGN" == "yes" ]]; then
    should_sign=1
  elif [[ "$AD_HOC_SIGN" == "auto" && "$(uname -s)" == "Darwin" ]]; then
    should_sign=1
  fi

  if [[ "$should_sign" -eq 1 ]]; then
    sign_bundle "$stage_app"
  else
    log "Skipping ad-hoc signing (--no-sign or non-macOS host)"
  fi

  rm -rf "$app_dir"
  mv "$stage_app" "$app_dir"

  local size_kb size_mib
  size_kb="$(du -sk "$app_dir" | awk '{print $1}')"
  size_mib="$(awk -v kb="$size_kb" 'BEGIN { printf "%.2f", kb / 1024.0 }')"
  log "Created $app_dir (${size_mib} MiB)"
}

main "$@"
