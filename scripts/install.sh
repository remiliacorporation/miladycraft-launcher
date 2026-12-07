#!/bin/sh
# Zero-prompt installer for Miladycraft Launcher on macOS (Apple Silicon & Intel),
# Linux (x86_64 & arm64), and WSL2.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/remiliacorporation/miladycraft-launcher/master/scripts/install.sh | sh
#
# Options (or env vars):
#   --base-url <url>   Override release base URL (default: GitHub latest release)
#   --prefix <dir>     Install CLI/Linux binaries into <dir> (default: ~/.local/bin)
#   --no-open          Do not launch Miladycraft Launcher after installing on macOS
set -eu

BASE_URL="${MILADYCRAFT_RELEASE_BASE_URL:-https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download}"
BIN_PREFIX="${MILADYCRAFT_BIN_PREFIX:-${HOME}/.local/bin}"
NO_OPEN="${MILADYCRAFT_NO_OPEN:-0}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --base-url)
      BASE_URL="$2"
      shift 2
      ;;
    --prefix)
      BIN_PREFIX="$2"
      shift 2
      ;;
    --no-open)
      NO_OPEN="1"
      shift
      ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 64
      ;;
  esac
done

case "${BASE_URL}" in
  https://*|http://127.0.0.1*|http://localhost*|http://\[::1\]*) ;;
  *)
    echo "error: refusing non-HTTPS --base-url '${BASE_URL}'" >&2
    exit 65
    ;;
esac

BASE_URL="${BASE_URL%/}"

fetch_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --proto '=https,http' --retry 3 -o "${dest}" "${url}"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "${dest}" "${url}"
  else
    echo "error: curl or wget is required" >&2
    exit 66
  fi
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    echo "error: sha256sum or shasum is required for integrity verification" >&2
    exit 66
  fi
}

lookup_sha256() {
  sums_file="$1"
  asset="$2"
  awk -v target="${asset}" '
    {
      name = $2
      sub(/^\*/, "", name)
      sub(/^\.\//, "", name)
      if (name == target) {
        print tolower($1)
        exit 0
      }
    }
  ' "${sums_file}"
}

OS_RAW="$(uname -s)"
ARCH_RAW="$(uname -m)"

case "${OS_RAW}" in
  Darwin)
    # Detect Rosetta 2 translation on Apple Silicon so users always get native arm64.
    if [ "${ARCH_RAW}" = "x86_64" ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
      ARCH_RAW="arm64"
    fi
    case "${ARCH_RAW}" in
      arm64|aarch64) PLATFORM="macos-arm64" ;;
      x86_64|amd64)  PLATFORM="macos-x86_64" ;;
      *)
        echo "error: unsupported macOS architecture '${ARCH_RAW}'" >&2
        exit 67
        ;;
    esac
    ;;
  Linux)
    case "${ARCH_RAW}" in
      x86_64|amd64)  PLATFORM="linux-x86_64" ;;
      aarch64|arm64) PLATFORM="linux-arm64" ;;
      *)
        echo "error: unsupported Linux architecture '${ARCH_RAW}'" >&2
        exit 67
        ;;
    esac
    ;;
  *)
    echo "error: unsupported OS '${OS_RAW}' (Windows users can download miladycraft-launcher-windows-x86_64.zip)" >&2
    exit 67
    ;;
esac

ARCHIVE="miladycraft-launcher-${PLATFORM}.tar.gz"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

echo "==> Fetching release checksums for ${PLATFORM}..."
fetch_file "${BASE_URL}/SHA256SUMS.txt" "${TMP_DIR}/SHA256SUMS.txt"
EXPECTED_SHA="$(lookup_sha256 "${TMP_DIR}/SHA256SUMS.txt" "${ARCHIVE}")"
if [ -z "${EXPECTED_SHA}" ]; then
  echo "error: ${ARCHIVE} not listed in ${BASE_URL}/SHA256SUMS.txt" >&2
  exit 68
fi

echo "==> Downloading ${ARCHIVE}..."
fetch_file "${BASE_URL}/${ARCHIVE}" "${TMP_DIR}/${ARCHIVE}"
OBSERVED_SHA="$(sha256_file "${TMP_DIR}/${ARCHIVE}")"
if [ "${OBSERVED_SHA}" != "${EXPECTED_SHA}" ]; then
  echo "error: SHA-256 mismatch for ${ARCHIVE} (expected ${EXPECTED_SHA}, got ${OBSERVED_SHA})" >&2
  exit 69
fi
echo "==> SHA-256 verified (${OBSERVED_SHA})"

mkdir -p "${TMP_DIR}/extract"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}/extract"

if [ "${OS_RAW}" = "Darwin" ]; then
  APP_SRC="$(find "${TMP_DIR}/extract" -maxdepth 3 -type d -name 'Miladycraft Launcher.app' | head -n 1)"
  if [ -n "${APP_SRC}" ]; then
    if [ -w "/Applications" ]; then
      APPS_DIR="/Applications"
    else
      APPS_DIR="${HOME}/Applications"
      mkdir -p "${APPS_DIR}"
    fi
    APP_DEST="${APPS_DIR}/Miladycraft Launcher.app"
    rm -rf "${APP_DEST}"
    if command -v ditto >/dev/null 2>&1; then
      ditto "${APP_SRC}" "${APP_DEST}"
    else
      cp -R "${APP_SRC}" "${APP_DEST}"
    fi
    # Belt-and-suspenders: strip any quarantine flag and verify/apply ad-hoc signature
    # so both Apple Silicon and Intel Macs open with zero Gatekeeper prompt.
    xattr -dr com.apple.quarantine "${APP_DEST}" 2>/dev/null || true
    if command -v codesign >/dev/null 2>&1; then
      if ! codesign --verify --deep --strict "${APP_DEST}" >/dev/null 2>&1; then
        codesign --force --deep --sign - "${APP_DEST}" >/dev/null 2>&1 || true
      fi
    fi
    mkdir -p "${BIN_PREFIX}"
    ln -sf "${APP_DEST}/Contents/MacOS/miladycraft-cli" "${BIN_PREFIX}/miladycraft-cli"
    ln -sf "${APP_DEST}/Contents/MacOS/smoothstone-pack" "${BIN_PREFIX}/smoothstone-pack"
    echo "==> Installed ${APP_DEST}"
    echo "==> Linked CLI tools in ${BIN_PREFIX}"
    if [ "${NO_OPEN}" != "1" ] && command -v open >/dev/null 2>&1; then
      open "${APP_DEST}" || true
    fi
  else
    # Fallback for flat tarball archives without a .app bundle.
    mkdir -p "${BIN_PREFIX}"
    STAGE_DIR="$(find "${TMP_DIR}/extract" -maxdepth 2 -type f -name 'miladycraft-launcher' -exec dirname {} \; | head -n 1)"
    for bin in miladycraft-launcher miladycraft-cli smoothstone-pack; do
      if [ -f "${STAGE_DIR}/${bin}" ]; then
        cp -f "${STAGE_DIR}/${bin}" "${BIN_PREFIX}/${bin}"
        chmod 0755 "${BIN_PREFIX}/${bin}"
        xattr -d com.apple.quarantine "${BIN_PREFIX}/${bin}" 2>/dev/null || true
        if command -v codesign >/dev/null 2>&1; then
          codesign --verify "${BIN_PREFIX}/${bin}" >/dev/null 2>&1 || codesign --force --sign - "${BIN_PREFIX}/${bin}" >/dev/null 2>&1 || true
        fi
      fi
    done
    echo "==> Installed binaries to ${BIN_PREFIX}"
  fi
else
  # Linux & WSL2
  mkdir -p "${BIN_PREFIX}"
  STAGE_DIR="$(find "${TMP_DIR}/extract" -maxdepth 2 -type f -name 'miladycraft-launcher' -exec dirname {} \; | head -n 1)"
  if [ -z "${STAGE_DIR}" ]; then
    echo "error: miladycraft-launcher binary not found in archive" >&2
    exit 70
  fi
  for bin in miladycraft-launcher miladycraft-cli smoothstone-pack; do
    if [ -f "${STAGE_DIR}/${bin}" ]; then
      cp -f "${STAGE_DIR}/${bin}" "${BIN_PREFIX}/${bin}"
      chmod 0755 "${BIN_PREFIX}/${bin}"
    fi
  done

  if [ -f "${STAGE_DIR}/miladycraft-icon.png" ]; then
    for sz in 128x128 256x256; do
      ICON_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor/${sz}/apps"
      mkdir -p "${ICON_DIR}"
      cp -f "${STAGE_DIR}/miladycraft-icon.png" "${ICON_DIR}/miladycraft-launcher.png"
    done
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
      gtk-update-icon-cache -f -t "${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor" >/dev/null 2>&1 || true
    fi
  fi
  APPS_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}/applications"
  mkdir -p "${APPS_DIR}"
  cat > "${APPS_DIR}/miladycraft-launcher.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Miladycraft Launcher
Comment=One-click Miladycraft Minecraft launcher
Exec=${BIN_PREFIX}/miladycraft-launcher
Icon=miladycraft-launcher
StartupWMClass=miladycraft-launcher
Terminal=false
Categories=Game;
EOF
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APPS_DIR}" >/dev/null 2>&1 || true
  fi
  echo "==> Installed Miladycraft Launcher to ${BIN_PREFIX}"
  case ":${PATH}:" in
    *":${BIN_PREFIX}:"*) ;;
    *) echo "Note: add ${BIN_PREFIX} to your PATH to run 'miladycraft-launcher' or 'miladycraft-cli' directly." ;;
  esac
fi
