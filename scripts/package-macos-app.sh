#!/usr/bin/env bash
# Packages a proper macOS `Miladycraft Launcher.app` bundle for either arm64 or x86_64
# (ad-hoc signed by default for Apple Silicon compatibility, or Developer-ID signed &
# notarized automatically when APPLE_CODESIGN_IDENTITY is configured).
#
# Usage:
#   ./scripts/package-macos-app.sh <bin-dir> <out-app-dir> [version]
set -Eeuo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: $0 <bin-dir> <out-app-dir> [version]" >&2
  exit 64
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
BIN_DIR="$1"
APP_DIR="$2"
VERSION="${3:-0.1.0}"

rm -rf "${APP_DIR}"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

cp "${BIN_DIR}/miladycraft-launcher" "${APP_DIR}/Contents/MacOS/miladycraft-launcher"
cp "${BIN_DIR}/miladycraft-cli" "${APP_DIR}/Contents/MacOS/miladycraft-cli"
cp "${BIN_DIR}/smoothstone-pack" "${APP_DIR}/Contents/MacOS/smoothstone-pack"
chmod 0755 \
  "${APP_DIR}/Contents/MacOS/miladycraft-launcher" \
  "${APP_DIR}/Contents/MacOS/miladycraft-cli" \
  "${APP_DIR}/Contents/MacOS/smoothstone-pack"

cp "${REPO_DIR}/packaging/macos/Info.plist" "${APP_DIR}/Contents/Info.plist"
if [[ -x /usr/libexec/PlistBuddy ]]; then
  /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString ${VERSION}" "${APP_DIR}/Contents/Info.plist"
  /usr/libexec/PlistBuddy -c "Set :CFBundleVersion ${VERSION}" "${APP_DIR}/Contents/Info.plist"
else
  sed "s|<string>0\.1\.0</string>|<string>${VERSION}</string>|" \
    "${REPO_DIR}/packaging/macos/Info.plist" > "${APP_DIR}/Contents/Info.plist"
fi

ICON_ICNS="${REPO_DIR}/assets/miladycraft-icon.icns"
ICON_SRC="${REPO_DIR}/assets/miladycraft-icon.png"
if [[ -f "${ICON_SRC}" ]]; then
  cp "${ICON_SRC}" "${APP_DIR}/Contents/Resources/miladycraft.png"
fi
for lic in LICENSE LICENSE-SSL LICENSE-VPL; do
  if [[ -f "${REPO_DIR}/${lic}" ]]; then
    cp "${REPO_DIR}/${lic}" "${APP_DIR}/Contents/Resources/${lic}"
  fi
done
if [[ -f "${ICON_ICNS}" ]]; then
  cp "${ICON_ICNS}" "${APP_DIR}/Contents/Resources/miladycraft.icns"
elif [[ -f "${ICON_SRC}" ]] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICONSET_TMP="$(mktemp -d)"
  trap 'rm -rf "${ICONSET_TMP}"' EXIT
  ICONSET="${ICONSET_TMP}/miladycraft.iconset"
  mkdir -p "${ICONSET}"
  for sz in 16 32 128 256 512; do
    sips -z "${sz}" "${sz}" "${ICON_SRC}" --out "${ICONSET}/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "${sz2}" "${sz2}" "${ICON_SRC}" --out "${ICONSET}/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "${ICONSET}" -o "${APP_DIR}/Contents/Resources/miladycraft.icns"
fi

if command -v codesign >/dev/null 2>&1; then
  sign_target() {
    local target="$1"
    if [[ -n "${APPLE_CODESIGN_IDENTITY:-}" ]]; then
      codesign --force --options runtime --timestamp \
        --sign "${APPLE_CODESIGN_IDENTITY}" "${target}"
    else
      codesign --force --sign - "${target}"
    fi
  }

  if [[ -n "${APPLE_CODESIGN_IDENTITY:-}" ]]; then
    echo "==> Signing ${APP_DIR} inside-out with Developer ID: ${APPLE_CODESIGN_IDENTITY}"
  else
    echo "==> Ad-hoc signing ${APP_DIR} inside-out (Apple Silicon + Intel local execution)"
  fi

  # Sign nested executables first, then the outer .app bundle (Apple's recommended flow).
  sign_target "${APP_DIR}/Contents/MacOS/miladycraft-cli"
  sign_target "${APP_DIR}/Contents/MacOS/smoothstone-pack"
  sign_target "${APP_DIR}/Contents/MacOS/miladycraft-launcher"
  sign_target "${APP_DIR}"
  codesign --verify --deep --strict "${APP_DIR}"
fi

echo "Packaged ${APP_DIR}"
