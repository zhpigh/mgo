#!/usr/bin/env bash
# Native pure-Rust Linux XDG desktop bundle builder (zero Electron, zero WebView,
# zero third-party dependencies).
#
# Packages compiled `mgo` and `mgo-desktop` binaries together with a clean-room
# minimalist SVG icon (`mgo.svg`), a standards-compliant XDG desktop entry
# (`mgo.desktop`), and a user-space installer (`install-desktop.sh`) into a
# versioned tarball (or staged directory with `--dir-only`).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

BIN_DIR="$REPO_ROOT/target/release"
OUT_DIR="$REPO_ROOT/dist"
VERSION=""
VERSION_SET=0
ARCH=""
ARCH_SET=0
DIR_ONLY=0
TMP_DIR=""

cleanup() {
  if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
mgo Native Linux XDG Desktop Bundle Builder (Pure Rust + GPU, zero Electron)

Usage:
  scripts/package-linux-desktop.sh [OPTIONS]

Options:
  --bin-dir <DIR>    Directory containing mgo and mgo-desktop binaries
                     (default: target/release)
  --out <DIR>        Output directory for the versioned tarball or staged bundle
                     (default: dist)
  --version <VER>    Package version string (default: read from Cargo.toml)
  --arch <ARCH>      Architecture label for output name (default: host arch,
                     e.g. x86_64 or aarch64)
  --dir-only         Write staged directory instead of .tar.gz archive
  -h, --help         Show this help message and exit

Output:
  Default:     <out>/mgo-<version>-linux-<arch>-desktop.tar.gz
  --dir-only:  <out>/mgo-<version>-linux-<arch>-desktop/

Examples:
  # Build release binaries and package Linux XDG desktop tarball:
  cargo build --release -p mgo-cli -p mgo-desktop
  ./scripts/package-linux-desktop.sh

  # Package into a custom output directory with explicit version and arch:
  ./scripts/package-linux-desktop.sh \
    --bin-dir target/x86_64-unknown-linux-gnu/release \
    --out dist \
    --version v2.0.0-alpha.1 \
    --arch x86_64
EOF
}

log() {
  printf '[mgo-linux-package] %s\n' "$*"
}

die() {
  printf '[mgo-linux-package] ERROR: %s\n' "$*" >&2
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

detect_default_arch() {
  local raw
  raw="$(uname -m 2>/dev/null || printf 'x86_64')"
  case "$raw" in
    x86_64|amd64) printf 'x86_64\n' ;;
    aarch64|arm64) printf 'aarch64\n' ;;
    *) printf '%s\n' "$raw" ;;
  esac
}

validate_version() {
  local label="$1"
  local value="$2"
  local pattern='^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$'
  if [[ "$value" == *$'\n'* || "$value" == *$'\r'* || ! "$value" =~ $pattern ]]; then
    die "Invalid ${label}: must match ^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$ (no control characters or whitespace)"
  fi
}

validate_arch() {
  local value="$1"
  local pattern='^[0-9A-Za-z][0-9A-Za-z._-]{0,31}$'
  if [[ "$value" == *$'\n'* || "$value" == *$'\r'* || ! "$value" =~ $pattern ]]; then
    die "Invalid --arch: must match ^[0-9A-Za-z][0-9A-Za-z._-]{0,31}$"
  fi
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
        VERSION_SET=1
        shift 2
        ;;
      --arch)
        [[ $# -ge 2 ]] || die "--arch requires an architecture label"
        ARCH="$2"
        ARCH_SET=1
        shift 2
        ;;
      --dir-only)
        DIR_ONLY=1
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

write_svg_icon() {
  local svg_path="$1"
  cat >"$svg_path" <<'EOF'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512" role="img" aria-label="mgo">
  <defs>
    <linearGradient id="mgoBg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#161C27"/>
      <stop offset="100%" stop-color="#090C11"/>
    </linearGradient>
    <linearGradient id="mgoRim" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#5E708E" stop-opacity="0.72"/>
      <stop offset="100%" stop-color="#3B475C" stop-opacity="0.38"/>
    </linearGradient>
    <linearGradient id="mgoPhone" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#131925"/>
      <stop offset="100%" stop-color="#0C1018"/>
    </linearGradient>
  </defs>
  <rect x="33" y="33" width="446" height="446" rx="108" ry="108" fill="url(#mgoBg)" stroke="url(#mgoRim)" stroke-width="6"/>
  <rect x="118" y="159" width="220" height="158" rx="22" ry="22" fill="#1A2230" stroke="#B8C6DC" stroke-opacity="0.82" stroke-width="8"/>
  <rect x="270" y="198" width="110" height="182" rx="24" ry="24" fill="url(#mgoPhone)" stroke="#E2EAF5" stroke-opacity="0.88" stroke-width="7"/>
  <circle cx="325" cy="346" r="18" fill="#38BDF8" fill-opacity="0.24"/>
  <circle cx="325" cy="346" r="11" fill="#38BDF8"/>
</svg>
EOF
  chmod 0644 "$svg_path"
}

write_desktop_entry() {
  local desktop_path="$1"
  cat >"$desktop_path" <<'EOF'
[Desktop Entry]
Version=1.0
Type=Application
Name=mgo
GenericName=Native Device Mirror and Control
Comment=Open-source pure-native local and cross-device control platform for humans and AI harnesses
Exec=mgo ui
Icon=mgo
Terminal=false
StartupNotify=true
StartupWMClass=mgo
Categories=Utility;Development;
Keywords=mgo;mirror;device;control;remote;mcp;
EOF
  chmod 0644 "$desktop_path"
}

write_install_helper() {
  local helper_path="$1"
  cat >"$helper_path" <<'EOF'
#!/usr/bin/env bash
# User-space XDG desktop installer for the mgo Linux desktop bundle.

set -euo pipefail

BUNDLE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${MGO_PREFIX:-$HOME/.local}"
XDG_DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
UNINSTALL=0

usage() {
  cat <<'USAGE'
mgo Linux XDG Desktop Installer

Usage:
  ./install-desktop.sh [OPTIONS]

Options:
  --prefix <DIR>         Install binaries under <DIR>/bin (default: ~/.local)
  --xdg-data-home <DIR>  Install desktop entry and icon under <DIR>
                         (default: $XDG_DATA_HOME or ~/.local/share)
  --uninstall            Remove installed mgo binaries, icon, and .desktop entry
  -h, --help             Show this help message and exit
USAGE
}

log() {
  printf '[mgo-desktop-install] %s\n' "$*"
}

die() {
  printf '[mgo-desktop-install] ERROR: %s\n' "$*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --prefix)
      [[ $# -ge 2 ]] || die "--prefix requires a directory path"
      PREFIX="$2"
      shift 2
      ;;
    --xdg-data-home)
      [[ $# -ge 2 ]] || die "--xdg-data-home requires a directory path"
      XDG_DATA_HOME="$2"
      shift 2
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    *)
      die "Unknown argument: $1 (run with --help for usage)"
      ;;
  esac
done

BIN_DIR="${PREFIX%/}/bin"
APP_DIR="${XDG_DATA_HOME%/}/applications"
ICON_DIR="${XDG_DATA_HOME%/}/icons/hicolor/scalable/apps"

refresh_caches() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "${XDG_DATA_HOME%/}/icons/hicolor" >/dev/null 2>&1 || true
  fi
}

if [[ "$UNINSTALL" -eq 1 ]]; then
  rm -f "$BIN_DIR/mgo" "$BIN_DIR/mgo-desktop" \
    "$APP_DIR/mgo.desktop" "$ICON_DIR/mgo.svg"
  refresh_caches
  log "Removed mgo binaries and XDG desktop files."
  exit 0
fi

[[ -f "$BUNDLE_DIR/bin/mgo" ]] || die "Missing bundled binary: $BUNDLE_DIR/bin/mgo"
[[ -f "$BUNDLE_DIR/bin/mgo-desktop" ]] || die "Missing bundled binary: $BUNDLE_DIR/bin/mgo-desktop"
[[ -f "$BUNDLE_DIR/share/applications/mgo.desktop" ]] || die "Missing bundled desktop entry"
[[ -f "$BUNDLE_DIR/share/icons/hicolor/scalable/apps/mgo.svg" ]] || die "Missing bundled icon"

mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
cp -f "$BUNDLE_DIR/bin/mgo" "$BIN_DIR/mgo"
cp -f "$BUNDLE_DIR/bin/mgo-desktop" "$BIN_DIR/mgo-desktop"
chmod 0755 "$BIN_DIR/mgo" "$BIN_DIR/mgo-desktop"
cp -f "$BUNDLE_DIR/share/icons/hicolor/scalable/apps/mgo.svg" "$ICON_DIR/mgo.svg"
cp -f "$BUNDLE_DIR/share/applications/mgo.desktop" "$APP_DIR/mgo.desktop"
chmod 0644 "$ICON_DIR/mgo.svg" "$APP_DIR/mgo.desktop"

refresh_caches

log "Installed binaries into $BIN_DIR"
log "Installed XDG icon into $ICON_DIR/mgo.svg"
log "Installed XDG desktop entry into $APP_DIR/mgo.desktop"

case ":${PATH:-}:" in
  *":$BIN_DIR:"*) ;;
  *)
    log "Note: add $BIN_DIR to your PATH so the desktop launcher resolves 'mgo ui'."
    ;;
esac
EOF
  chmod 0755 "$helper_path"
}

main() {
  parse_args "$@"

  BIN_DIR="$(resolve_path "$BIN_DIR")"
  OUT_DIR="$(resolve_path "$OUT_DIR")"

  if [[ "$VERSION_SET" -eq 0 ]]; then
    VERSION="$(read_workspace_version)"
  fi
  validate_version "--version" "$VERSION"

  if [[ "$ARCH_SET" -eq 0 ]]; then
    ARCH="$(detect_default_arch)"
  fi
  validate_arch "$ARCH"

  local mgo_bin="$BIN_DIR/mgo"
  local desktop_bin="$BIN_DIR/mgo-desktop"
  [[ -f "$mgo_bin" ]] || die "Missing binary: $mgo_bin (build with: cargo build --release -p mgo-cli -p mgo-desktop)"
  [[ -f "$desktop_bin" ]] || die "Missing binary: $desktop_bin (build with: cargo build --release -p mgo-cli -p mgo-desktop)"

  TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mgo-linux-desktop.XXXXXX")"
  mkdir -p "$OUT_DIR"

  local bundle_name="mgo-${VERSION}-linux-${ARCH}-desktop"
  local stage_dir="$TMP_DIR/$bundle_name"
  mkdir -p \
    "$stage_dir/bin" \
    "$stage_dir/share/applications" \
    "$stage_dir/share/icons/hicolor/scalable/apps"

  log "Staging $bundle_name..."
  cp -f "$mgo_bin" "$stage_dir/bin/mgo"
  cp -f "$desktop_bin" "$stage_dir/bin/mgo-desktop"
  chmod 0755 "$stage_dir/bin/mgo" "$stage_dir/bin/mgo-desktop"

  write_svg_icon "$stage_dir/share/icons/hicolor/scalable/apps/mgo.svg"
  write_desktop_entry "$stage_dir/share/applications/mgo.desktop"
  write_install_helper "$stage_dir/install-desktop.sh"
  printf '%s\n' "$VERSION" >"$stage_dir/VERSION"
  chmod 0644 "$stage_dir/VERSION"

  if [[ "$DIR_ONLY" -eq 1 ]]; then
    local dest_dir="$OUT_DIR/$bundle_name"
    rm -rf "$dest_dir"
    mv "$stage_dir" "$dest_dir"
    log "Created directory $dest_dir"
  else
    local archive_name="${bundle_name}.tar.gz"
    local tmp_archive="$TMP_DIR/$archive_name"
    local dest_archive="$OUT_DIR/$archive_name"
    COPYFILE_DISABLE=1 tar -czf "$tmp_archive" -C "$TMP_DIR" "$bundle_name"
    mv -f "$tmp_archive" "$dest_archive"
    local size_kb size_kib
    size_kb="$(du -sk "$dest_archive" | awk '{print $1}')"
    size_kib="$(awk -v kb="$size_kb" 'BEGIN { printf "%.1f", kb + 0.0 }')"
    log "Created $dest_archive (${size_kib} KiB)"
  fi
}

main "$@"
