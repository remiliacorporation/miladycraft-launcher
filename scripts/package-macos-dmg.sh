#!/usr/bin/env bash
# Builds a Universal (Apple Silicon + Intel) macOS drag-to-Applications `.dmg`
# (`Miladycraft-Launcher-macOS.dmg`) from prebuilt arm64 and x86_64 binaries.
#
# Ad-hoc signed by default (works natively on Apple Silicon and Intel Macs via
# System Settings -> Privacy & Security -> Open Anyway with zero Terminal), and
# automatically Developer-ID signed, notarized, and stapled when Apple signing
# secrets are configured.
#
# Usage:
#   ./scripts/package-macos-dmg.sh <arm64-bin-dir> <x86_64-bin-dir> <out-dmg> [version]
set -Eeuo pipefail

if [[ $# -lt 3 ]]; then
  echo "Usage: $0 <arm64-bin-dir> <x86_64-bin-dir> <out-dmg> [version]" >&2
  exit 64
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ARM64_BIN="$1"
X86_64_BIN="$2"
OUT_DMG="$3"
VERSION="${4:-0.1.0}"

TMP_DIR="$(mktemp -d)"
MOUNT_DIR=""
cleanup() {
  if [[ -n "${MOUNT_DIR}" && -d "${MOUNT_DIR}" ]]; then
    hdiutil detach -force "${MOUNT_DIR}" >/dev/null 2>&1 || true
  fi
  rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

UNI_BIN="${TMP_DIR}/universal-bin"
DMG_ROOT="${TMP_DIR}/dmg-root"
mkdir -p "${UNI_BIN}" "${DMG_ROOT}"

echo "==> Merging arm64 + x86_64 Mach-O binaries with lipo"
for bin in miladycraft-launcher miladycraft-cli smoothstone-pack; do
  if [[ ! -f "${ARM64_BIN}/${bin}" ]]; then
    echo "error: missing arm64 binary ${ARM64_BIN}/${bin}" >&2
    exit 65
  fi
  if [[ ! -f "${X86_64_BIN}/${bin}" ]]; then
    echo "error: missing x86_64 binary ${X86_64_BIN}/${bin}" >&2
    exit 65
  fi
  lipo -create \
    "${ARM64_BIN}/${bin}" \
    "${X86_64_BIN}/${bin}" \
    -output "${UNI_BIN}/${bin}"
  chmod 0755 "${UNI_BIN}/${bin}"
  archs="$(lipo -archs "${UNI_BIN}/${bin}")"
  echo "    ${bin}: ${archs}"
  if [[ "${archs}" != *arm64* || "${archs}" != *x86_64* ]]; then
    echo "error: expected universal arm64+x86_64 binary for ${bin}, got '${archs}'" >&2
    exit 66
  fi
done

APP_PATH="${DMG_ROOT}/Miladycraft Launcher.app"
bash "${SCRIPT_DIR}/package-macos-app.sh" "${UNI_BIN}" "${APP_PATH}" "${VERSION}"

HAS_NOTARY=0
if [[ -n "${APPLE_CODESIGN_IDENTITY:-}" && -n "${APPLE_NOTARY_APPLE_ID:-}" && -n "${APPLE_NOTARY_TEAM_ID:-}" && -n "${APPLE_NOTARY_PASSWORD:-}" ]]; then
  HAS_NOTARY=1
fi

if [[ "${HAS_NOTARY}" -eq 1 ]]; then
  echo "==> Notarizing and stapling Universal Miladycraft Launcher.app"
  ditto -c -k --keepParent "${APP_PATH}" "${TMP_DIR}/app-notarize.zip"
  xcrun notarytool submit "${TMP_DIR}/app-notarize.zip" \
    --apple-id "${APPLE_NOTARY_APPLE_ID}" \
    --team-id "${APPLE_NOTARY_TEAM_ID}" \
    --password "${APPLE_NOTARY_PASSWORD}" \
    --wait
  xcrun stapler staple "${APP_PATH}"
fi

# Standard drag-to-Applications shortcut inside the mounted disk image.
ln -s /Applications "${DMG_ROOT}/Applications"

# Apply the app icon as the mounted DMG volume icon when available.
if [[ -f "${APP_PATH}/Contents/Resources/miladycraft.icns" ]]; then
  cp "${APP_PATH}/Contents/Resources/miladycraft.icns" "${DMG_ROOT}/.VolumeIcon.icns"
  if command -v SetFile >/dev/null 2>&1; then
    SetFile -c icnC "${DMG_ROOT}/.VolumeIcon.icns" || true
    SetFile -a C "${DMG_ROOT}" || true
  fi
fi

mkdir -p "$(dirname "${OUT_DMG}")"
rm -f "${OUT_DMG}"

echo "==> Creating compressed Universal DMG: ${OUT_DMG}"
hdiutil create \
  -volname "Miladycraft Launcher" \
  -srcfolder "${DMG_ROOT}" \
  -fs HFS+ \
  -ov \
  -format UDZO \
  -imagekey zlib-level=9 \
  "${OUT_DMG}"

if [[ -n "${APPLE_CODESIGN_IDENTITY:-}" ]] && command -v codesign >/dev/null 2>&1; then
  echo "==> Signing DMG with Developer ID: ${APPLE_CODESIGN_IDENTITY}"
  codesign --force --timestamp --sign "${APPLE_CODESIGN_IDENTITY}" "${OUT_DMG}"
  if [[ "${HAS_NOTARY}" -eq 1 ]]; then
    echo "==> Notarizing and stapling DMG"
    xcrun notarytool submit "${OUT_DMG}" \
      --apple-id "${APPLE_NOTARY_APPLE_ID}" \
      --team-id "${APPLE_NOTARY_TEAM_ID}" \
      --password "${APPLE_NOTARY_PASSWORD}" \
      --wait
    xcrun stapler staple "${OUT_DMG}"
    xcrun stapler validate "${OUT_DMG}"
    spctl -a -t open --context context:primary-signature -v "${OUT_DMG}"
  fi
fi

# Smoke-test the produced DMG by mounting it read-only and verifying structure & signatures.
echo "==> Verifying mounted DMG contents"
MOUNT_DIR="${TMP_DIR}/verify-mnt"
mkdir -p "${MOUNT_DIR}"
hdiutil attach -nobrowse -readonly -mountpoint "${MOUNT_DIR}" "${OUT_DMG}" >/dev/null
test -d "${MOUNT_DIR}/Miladycraft Launcher.app"
test -L "${MOUNT_DIR}/Applications"
test "$(readlink "${MOUNT_DIR}/Applications")" = "/Applications"
codesign --verify --deep --strict "${MOUNT_DIR}/Miladycraft Launcher.app"
lipo -archs "${MOUNT_DIR}/Miladycraft Launcher.app/Contents/MacOS/miladycraft-launcher"
hdiutil detach -force "${MOUNT_DIR}" >/dev/null
MOUNT_DIR=""

echo "Packaged and verified ${OUT_DMG}"
