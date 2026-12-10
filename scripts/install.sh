#!/usr/bin/env bash
# mgo v2 cross-platform installer & auto-discovery helper (macOS & Linux).
# Installs `mgo` and `mgo-desktop` from a GitHub Release archive, a local
# tarball, or a local Cargo release build (`target/release`), optionally
# installs `skills/mgo-control/SKILL.md`, prints a ready-to-paste MCP JSON
# snippet, and immediately runs `mgo doctor --json`.

set -euo pipefail

DEFAULT_REPO="zhpigh/mgo"
DEFAULT_VERSION="latest"
DEFAULT_BIN_DIR="${MGO_INSTALL_DIR:-$HOME/.local/bin}"
DEFAULT_SKILL_DIR="${MGO_SKILL_DIR:-$HOME/.agents/skills/mgo-control}"
DEFAULT_DAEMON_URL="${MGO_DAEMON_URL:-http://127.0.0.1:17320}"

REPO="$DEFAULT_REPO"
VERSION="$DEFAULT_VERSION"
BIN_DIR="$DEFAULT_BIN_DIR"
SKILL_DIR="$DEFAULT_SKILL_DIR"
DAEMON_URL="$DEFAULT_DAEMON_URL"
FROM_LOCAL=""
TARBALL=""
EXPECTED_SHA256=""
ALLOW_UNVERIFIED=0
INSTALL_SKILL=0
RUN_DOCTOR=1
DRY_RUN=0

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TMP_DIR=""

cleanup() {
  if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT

usage() {
  cat <<EOF
mgo v2 Installer & Auto-Discover Script (macOS / Linux)

Usage:
  scripts/install.sh [OPTIONS]

Install Sources (choose one; defaults to GitHub Release download):
  --version <TAG>        Release tag to download from GitHub (default: ${DEFAULT_VERSION})
  --repo <OWNER/REPO>    GitHub repository slug (default: ${DEFAULT_REPO})
  --tarball <PATH>       Install from a pre-downloaded release .tar.gz archive
  --checksum <SHA256>    Verify archive against an explicit SHA-256 hex digest
  --allow-unverified     Explicit opt-in to skip SHA-256 verification if SHA256SUMS.txt is missing
  --from-local [DIR]     Install from a local Cargo build dir (default: ./target/release)

Destinations & Extras:
  --bin-dir <DIR>        Install directory for mgo & mgo-desktop (default: ${DEFAULT_BIN_DIR})
  --prefix <DIR>         Alias for --bin-dir <DIR>/bin
  --install-skill        Copy skills/mgo-control/SKILL.md into ${DEFAULT_SKILL_DIR}
  --skill-dir <DIR>      Custom AI harness skill directory (implies --install-skill)
  --daemon-url <URL>     Daemon URL for MCP snippet & doctor probe (default: ${DEFAULT_DAEMON_URL})
  --no-doctor            Skip running \`mgo doctor --json\` after installation
  --dry-run              Print planned actions without modifying files or downloading
  -h, --help             Show this help message and exit

Examples:
  # Install latest GitHub Release + AI skill and run auto-discovery:
  ./scripts/install.sh --install-skill

  # Install from a local \`cargo build --release\` checkout:
  ./scripts/install.sh --from-local target/release --install-skill

  # Install from a downloaded release tarball:
  ./scripts/install.sh --tarball ./mgo-v2.0.0-alpha.1-aarch64-apple-darwin.tar.gz --install-skill
EOF
}

log() {
  printf '[mgo-install] %s\n' "$*"
}

warn() {
  printf '[mgo-install] WARN: %s\n' "$*" >&2
}

die() {
  printf '[mgo-install] ERROR: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "Required command not found: $1"
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -h|--help)
        usage
        exit 0
        ;;
      --version)
        [[ $# -ge 2 ]] || die "--version requires a value"
        VERSION="$2"
        shift 2
        ;;
      --repo)
        [[ $# -ge 2 ]] || die "--repo requires a value"
        REPO="$2"
        shift 2
        ;;
      --tarball)
        [[ $# -ge 2 ]] || die "--tarball requires a path"
        TARBALL="$2"
        shift 2
        ;;
      --checksum)
        [[ $# -ge 2 ]] || die "--checksum requires a SHA-256 hex digest"
        EXPECTED_SHA256="$2"
        shift 2
        ;;
      --allow-unverified)
        ALLOW_UNVERIFIED=1
        shift
        ;;
      --from-local)
        if [[ $# -ge 2 && "$2" != -* ]]; then
          FROM_LOCAL="$2"
          shift 2
        else
          FROM_LOCAL="${REPO_ROOT}/target/release"
          shift
        fi
        ;;
      --bin-dir)
        [[ $# -ge 2 ]] || die "--bin-dir requires a directory"
        BIN_DIR="$2"
        shift 2
        ;;
      --prefix)
        [[ $# -ge 2 ]] || die "--prefix requires a directory"
        BIN_DIR="${2%/}/bin"
        shift 2
        ;;
      --install-skill)
        INSTALL_SKILL=1
        shift
        ;;
      --skill-dir)
        [[ $# -ge 2 ]] || die "--skill-dir requires a directory"
        SKILL_DIR="$2"
        INSTALL_SKILL=1
        shift 2
        ;;
      --daemon-url)
        [[ $# -ge 2 ]] || die "--daemon-url requires a URL"
        DAEMON_URL="$2"
        shift 2
        ;;
      --no-doctor)
        RUN_DOCTOR=0
        shift
        ;;
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      *)
        die "Unknown argument: $1 (run with --help for usage)"
        ;;
    esac
  done

  if [[ -n "$FROM_LOCAL" && -n "$TARBALL" ]]; then
    die "Specify only one of --from-local or --tarball"
  fi
}

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin)
      case "$arch" in
        arm64|aarch64)
          TARGET_TRIPLE="aarch64-apple-darwin"
          HOST_OS="macos"
          ;;
        x86_64)
          TARGET_TRIPLE="x86_64-apple-darwin"
          HOST_OS="macos"
          ;;
        *)
          die "Unsupported macOS architecture: $arch"
          ;;
      esac
      ;;
    Linux)
      case "$arch" in
        x86_64|amd64)
          TARGET_TRIPLE="x86_64-unknown-linux-gnu"
          HOST_OS="linux"
          ;;
        aarch64|arm64)
          TARGET_TRIPLE="aarch64-unknown-linux-gnu"
          HOST_OS="linux"
          ;;
        *)
          die "Unsupported Linux architecture: $arch"
          ;;
      esac
      ;;
    *)
      die "Unsupported OS: $os (use scripts/install.ps1 on Windows)"
      ;;
  esac
}

sha256_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  else
    die "Neither sha256sum nor shasum is available to verify archive integrity"
  fi
}

verify_checksum() {
  local archive="$1"
  local expected="$2"
  local actual
  actual="$(sha256_file "$archive")"
  if [[ "$actual" != "$expected" ]]; then
    die "SHA-256 mismatch for ${archive}: expected ${expected}, got ${actual}"
  fi
  log "Verified SHA-256: ${actual}"
}

resolve_latest_tag() {
  local api_url="https://api.github.com/repos/${REPO}/releases/latest"
  local tag=""
  if command -v curl >/dev/null 2>&1; then
    tag="$(curl -fsSL -H 'Accept: application/vnd.github+json' "$api_url" \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1 || true)"
  fi
  if [[ -z "$tag" ]]; then
    die "Unable to resolve latest release tag from ${api_url}. Pass --version <tag>, --tarball <path>, or --from-local target/release."
  fi
  printf '%s\n' "$tag"
}

prepare_from_release() {
  need_cmd curl
  need_cmd tar

  if [[ "$TARGET_TRIPLE" != "aarch64-apple-darwin" && "$TARGET_TRIPLE" != "x86_64-unknown-linux-gnu" ]]; then
    die "No prebuilt release archive for ${TARGET_TRIPLE}. Build locally with \`cargo build --release -p mgo-cli -p mgo-desktop\` and re-run with \`--from-local target/release\`."
  fi

  local tag="$VERSION"
  if [[ "$tag" == "latest" ]]; then
    if [[ "$DRY_RUN" -eq 1 ]]; then
      tag="<latest-release-tag>"
    else
      tag="$(resolve_latest_tag)"
    fi
  fi

  local archive_name="mgo-${tag}-${TARGET_TRIPLE}.tar.gz"
  local base_url="https://github.com/${REPO}/releases/download/${tag}"
  local archive_url="${base_url}/${archive_name}"
  local sums_url="${base_url}/SHA256SUMS.txt"

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would download ${archive_url}"
    log "[dry-run] Would download & verify ${sums_url}"
    return 0
  fi

  TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mgo-install.XXXXXX")"
  local archive_path="${TMP_DIR}/${archive_name}"
  local sums_path="${TMP_DIR}/SHA256SUMS.txt"

  log "Downloading ${archive_url}..."
  curl -fL --retry 3 --retry-delay 1 -o "$archive_path" "$archive_url"

  if [[ -n "$EXPECTED_SHA256" ]]; then
    verify_checksum "$archive_path" "$EXPECTED_SHA256"
  else
    local sums_downloaded=0
    if curl -fsSL -o "$sums_path" "$sums_url" 2>/dev/null; then
      sums_downloaded=1
    fi

    if [[ "$sums_downloaded" -eq 1 ]]; then
      local expected
      expected="$(awk -v name="$archive_name" '$2 == name || $2 == "*"name {print $1; exit}' "$sums_path")"
      if [[ -n "$expected" ]]; then
        verify_checksum "$archive_path" "$expected"
      elif [[ "$ALLOW_UNVERIFIED" -eq 1 ]]; then
        warn "SHA256SUMS.txt did not contain an entry for ${archive_name}; continuing due to --allow-unverified"
      else
        die "SHA256SUMS.txt did not contain an entry for ${archive_name}; refusing unverified archive (pass --checksum <sha256> or --allow-unverified to override)"
      fi
    elif [[ "$ALLOW_UNVERIFIED" -eq 1 ]]; then
      warn "SHA256SUMS.txt not found at ${sums_url}; continuing due to --allow-unverified"
    else
      die "SHA256SUMS.txt not found at ${sums_url}; refusing unverified download (pass --checksum <sha256> or --allow-unverified to override)"
    fi
  fi

  extract_tarball "$archive_path" 1
}

extract_tarball() {
  local archive_path="$1"
  local already_verified="${2:-0}"
  [[ -f "$archive_path" ]] || die "Tarball not found: ${archive_path}"

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would extract ${archive_path}"
    return 0
  fi

  if [[ -z "$TMP_DIR" ]]; then
    TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mgo-install.XXXXXX")"
  fi

  if [[ "$already_verified" -ne 1 ]]; then
    if [[ -n "$EXPECTED_SHA256" ]]; then
      verify_checksum "$archive_path" "$EXPECTED_SHA256"
    else
      local adj_sums archive_base expected=""
      adj_sums="$(dirname "$archive_path")/SHA256SUMS.txt"
      archive_base="$(basename "$archive_path")"
      if [[ -f "$adj_sums" ]]; then
        expected="$(awk -v name="$archive_base" '$2 == name || $2 == "*"name {print $1; exit}' "$adj_sums")"
      fi
      if [[ -n "$expected" ]]; then
        verify_checksum "$archive_path" "$expected"
      elif [[ "$ALLOW_UNVERIFIED" -eq 1 ]]; then
        warn "No --checksum or adjacent SHA256SUMS.txt entry for ${archive_base}; continuing due to --allow-unverified"
      else
        die "No --checksum or adjacent SHA256SUMS.txt entry for ${archive_base}; refusing unverified archive (pass --checksum <sha256> or --allow-unverified to override)"
      fi
    fi
  fi

  local extract_dir="${TMP_DIR}/extract"
  mkdir -p "$extract_dir"
  tar -xzf "$archive_path" -C "$extract_dir"

  SRC_MGO="$(find "$extract_dir" -maxdepth 3 -type f -name 'mgo' | head -n 1 || true)"
  SRC_DESKTOP="$(find "$extract_dir" -maxdepth 3 -type f -name 'mgo-desktop' | head -n 1 || true)"
  SRC_SKILL="$(find "$extract_dir" -maxdepth 4 -type f -path '*/mgo-control/SKILL.md' | head -n 1 || true)"
}

prepare_from_local() {
  local dir="$1"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would install mgo and mgo-desktop from ${dir}"
    return 0
  fi
  [[ -d "$dir" ]] || die "Local build directory not found: ${dir} (run \`cargo build --release -p mgo-cli -p mgo-desktop\` first)"
  SRC_MGO="${dir}/mgo"
  SRC_DESKTOP="${dir}/mgo-desktop"
  if [[ -f "${REPO_ROOT}/skills/mgo-control/SKILL.md" ]]; then
    SRC_SKILL="${REPO_ROOT}/skills/mgo-control/SKILL.md"
  fi
}

install_binaries() {
  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would install mgo and mgo-desktop into ${BIN_DIR}"
    return 0
  fi

  [[ -n "${SRC_MGO:-}" && -f "${SRC_MGO}" ]] || die "Binary 'mgo' not found in install source"
  mkdir -p "$BIN_DIR"
  install -m 0755 "$SRC_MGO" "${BIN_DIR}/mgo"
  log "Installed ${BIN_DIR}/mgo"

  if [[ -n "${SRC_DESKTOP:-}" && -f "${SRC_DESKTOP}" ]]; then
    install -m 0755 "$SRC_DESKTOP" "${BIN_DIR}/mgo-desktop"
    log "Installed ${BIN_DIR}/mgo-desktop"
  else
    warn "Binary 'mgo-desktop' was not present in source; installed 'mgo' only."
  fi
}

install_skill_file() {
  if [[ "$INSTALL_SKILL" -ne 1 ]]; then
    return 0
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would copy skills/mgo-control/SKILL.md to ${SKILL_DIR}/SKILL.md"
    return 0
  fi

  local skill_src="${SRC_SKILL:-}"
  if [[ -z "$skill_src" && -f "${REPO_ROOT}/skills/mgo-control/SKILL.md" ]]; then
    skill_src="${REPO_ROOT}/skills/mgo-control/SKILL.md"
  fi
  [[ -n "$skill_src" && -f "$skill_src" ]] || die "skills/mgo-control/SKILL.md not found in release bundle or local repo"

  mkdir -p "$SKILL_DIR"
  cp "$skill_src" "${SKILL_DIR}/SKILL.md"
  log "Installed AI Harness skill -> ${SKILL_DIR}/SKILL.md"
}

check_optional_tools() {
  log "Checking optional platform tools (read-only):"

  local adb_bin=""
  if [[ -n "${ADB_BIN:-}" && -x "${ADB_BIN}" ]]; then
    adb_bin="$ADB_BIN"
  elif command -v adb >/dev/null 2>&1; then
    adb_bin="$(command -v adb)"
  elif [[ -x "$HOME/Library/Android/sdk/platform-tools/adb" ]]; then
    adb_bin="$HOME/Library/Android/sdk/platform-tools/adb"
  fi
  if [[ -n "$adb_bin" ]]; then
    printf '  [ok]      adb           : %s\n' "$adb_bin"
  else
    printf '  [missing] adb           : optional (required for Android links B1/B5; install Android platform-tools)\n'
  fi

  local scrcpy_jar=""
  for candidate in \
    "${MGO_SCRCPY_SERVER:-}" \
    "/opt/homebrew/share/scrcpy/scrcpy-server" \
    "/usr/local/share/scrcpy/scrcpy-server" \
    "/usr/share/scrcpy/scrcpy-server"; do
    if [[ -n "$candidate" && -f "$candidate" ]]; then
      scrcpy_jar="$candidate"
      break
    fi
  done
  if [[ -n "$scrcpy_jar" ]]; then
    printf '  [ok]      scrcpy-server : %s\n' "$scrcpy_jar"
  else
    printf '  [missing] scrcpy-server : optional (required for Android live mirror; set MGO_SCRCPY_SERVER or install scrcpy)\n'
  fi

  if [[ "$HOST_OS" == "macos" ]]; then
    local xcdevice_bin=""
    if command -v xcrun >/dev/null 2>&1; then
      xcdevice_bin="$(xcrun --find xcdevice 2>/dev/null || true)"
    fi
    if [[ -n "$xcdevice_bin" ]]; then
      printf '  [ok]      xcdevice      : %s\n' "$xcdevice_bin"
    else
      printf '  [missing] xcdevice      : optional (required for macOS -> iOS link B2; install Xcode Command Line Tools)\n'
    fi
  else
    printf '  [n/a]     xcdevice      : macOS only (iOS USB capture/control fails closed on Linux)\n'
  fi

  local hdc_bin=""
  if [[ -n "${HDC_BIN:-}" && -x "${HDC_BIN}" ]]; then
    hdc_bin="$HDC_BIN"
  elif command -v hdc >/dev/null 2>&1; then
    hdc_bin="$(command -v hdc)"
  fi
  if [[ -n "$hdc_bin" ]]; then
    printf '  [ok]      hdc           : %s\n' "$hdc_bin"
  else
    printf '  [missing] hdc           : optional (required for HarmonyOS links B3/B9; set HDC_BIN or add hdc to PATH)\n'
  fi

  if command -v ffmpeg >/dev/null 2>&1; then
    printf '  [ok]      ffmpeg        : %s\n' "$(command -v ffmpeg)"
  else
    printf '  [missing] ffmpeg        : optional (used for H.264 RGBA snapshot fallback)\n'
  fi

  if [[ "$HOST_OS" == "linux" ]]; then
    if command -v xdotool >/dev/null 2>&1; then
      printf '  [ok]      xdotool       : %s\n' "$(command -v xdotool)"
    else
      printf '  [missing] xdotool       : optional (required for Linux X11 local desktop link A3)\n'
    fi
    if [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
      printf '  [info]    session       : Wayland detected (Linux desktop input injection fails closed on Wayland)\n'
    elif [[ -n "${DISPLAY:-}" ]]; then
      printf '  [ok]      session       : X11 DISPLAY=%s\n' "$DISPLAY"
    else
      printf '  [info]    session       : headless (DISPLAY unset; local desktop fails closed)\n'
    fi
  fi
}

print_path_hint() {
  case ":${PATH}:" in
    *":${BIN_DIR}:"*)
      ;;
    *)
      printf '\n'
      warn "${BIN_DIR} is not currently in your PATH. Add it to your shell profile:"
      printf '  export PATH="%s:$PATH"\n' "$BIN_DIR"
      ;;
  esac
}

print_mcp_snippet() {
  local mgo_path="${BIN_DIR}/mgo"
  cat <<EOF

Ready-to-paste MCP configuration (Claude Code / Claude Desktop / Antigravity / Codex / Cursor):
{
  "mcpServers": {
    "mgo": {
      "command": "${mgo_path}",
      "args": ["mcp", "--daemon-url", "${DAEMON_URL}"]
    }
  }
}
EOF
}

run_doctor_check() {
  if [[ "$RUN_DOCTOR" -ne 1 ]]; then
    log "Skipping auto-discovery doctor check (--no-doctor)."
    return 0
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Would execute: ${BIN_DIR}/mgo --daemon-url ${DAEMON_URL} doctor --json"
    return 0
  fi

  printf '\n'
  log "Running auto-discovery check: ${BIN_DIR}/mgo doctor --json"
  "${BIN_DIR}/mgo" --daemon-url "$DAEMON_URL" doctor --json
}

main() {
  parse_args "$@"
  detect_target

  log "Host detected: ${HOST_OS} (${TARGET_TRIPLE})"
  if [[ -n "$FROM_LOCAL" ]]; then
    prepare_from_local "$FROM_LOCAL"
  elif [[ -n "$TARBALL" ]]; then
    extract_tarball "$TARBALL"
  else
    prepare_from_release
  fi

  install_binaries
  install_skill_file
  check_optional_tools
  print_path_hint
  print_mcp_snippet
  run_doctor_check
}

main "$@"
