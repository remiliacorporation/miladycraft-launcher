#!/usr/bin/env bash
# Builds a distro-universal Linux AppImage (`x86_64` or `aarch64`) using pinned,
# SHA-256-verified `appimagetool` (1.9.1) and `type2-runtime` (20251108).
#
# Usage:
#   ./scripts/package-linux-appimage.sh <bin-dir> <x86_64|aarch64> <out-appimage>
set -Eeuo pipefail

if [[ $# -lt 3 ]]; then
  echo "Usage: $0 <bin-dir> <x86_64|aarch64> <out-appimage>" >&2
  exit 64
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
BIN_DIR="$1"
ARCH="$2"
OUT_APPIMAGE="$3"

APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"
APPIMAGETOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"

case "${ARCH}" in
  x86_64)
    RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
    RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
    EXPECTED_ELF="x86-64"
    ;;
  aarch64)
    RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-aarch64"
    RUNTIME_SHA256="00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444"
    EXPECTED_ELF="ARM aarch64"
    ;;
  *)
    echo "error: unsupported AppImage architecture '${ARCH}' (expected x86_64 or aarch64)" >&2
    exit 64
    ;;
esac

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

fetch_verified() {
  local url="$1"
  local expected_sha="$2"
  local dest="$3"
  curl -fsSL --retry 3 -o "${dest}" "${url}"
  local actual_sha
  actual_sha="$(sha256sum "${dest}" | awk '{print tolower($1)}')"
  if [[ "${actual_sha}" != "${expected_sha}" ]]; then
    echo "error: SHA-256 mismatch for ${url} (expected ${expected_sha}, got ${actual_sha})" >&2
    exit 69
  fi
}

APPIMAGETOOL="${APPIMAGETOOL:-${TMP_DIR}/appimagetool-x86_64.AppImage}"
if [[ ! -x "${APPIMAGETOOL}" ]]; then
  echo "==> Fetching pinned appimagetool 1.9.1"
  fetch_verified "${APPIMAGETOOL_URL}" "${APPIMAGETOOL_SHA256}" "${APPIMAGETOOL}"
  chmod 0755 "${APPIMAGETOOL}"
fi

RUNTIME_FILE="${APPIMAGE_RUNTIME_FILE:-${TMP_DIR}/runtime-${ARCH}}"
if [[ ! -f "${RUNTIME_FILE}" ]]; then
  echo "==> Fetching pinned type2-runtime 20251108 (${ARCH})"
  fetch_verified "${RUNTIME_URL}" "${RUNTIME_SHA256}" "${RUNTIME_FILE}"
fi

APPDIR="${TMP_DIR}/MiladycraftLauncher.AppDir"
mkdir -p \
  "${APPDIR}/usr/bin" \
  "${APPDIR}/usr/share/icons/hicolor/256x256/apps" \
  "${APPDIR}/usr/share/licenses/miladycraft-launcher"

for bin in miladycraft-launcher miladycraft-cli smoothstone-pack; do
  if [[ ! -f "${BIN_DIR}/${bin}" ]]; then
    echo "error: missing Linux binary ${BIN_DIR}/${bin}" >&2
    exit 65
  fi
  cp "${BIN_DIR}/${bin}" "${APPDIR}/usr/bin/${bin}"
  chmod 0755 "${APPDIR}/usr/bin/${bin}"
done

cp "${REPO_DIR}/packaging/linux/miladycraft-launcher.desktop" \
  "${APPDIR}/miladycraft-launcher.desktop"
cp "${REPO_DIR}/assets/miladycraft-icon.png" \
  "${APPDIR}/miladycraft-launcher.png"
cp "${REPO_DIR}/assets/miladycraft-icon.png" \
  "${APPDIR}/usr/share/icons/hicolor/256x256/apps/miladycraft-launcher.png"
ln -sf "miladycraft-launcher.png" "${APPDIR}/.DirIcon"

for lic in LICENSE LICENSE-SSL LICENSE-VPL README.md; do
  if [[ -f "${REPO_DIR}/${lic}" ]]; then
    cp "${REPO_DIR}/${lic}" "${APPDIR}/usr/share/licenses/miladycraft-launcher/${lic}"
  fi
done

cat > "${APPDIR}/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
INVOKED="$(basename "${ARGV0:-$0}")"
case "${INVOKED}" in
  miladycraft-cli|smoothstone-pack)
    exec "${HERE}/usr/bin/${INVOKED}" "$@"
    ;;
  *)
    exec "${HERE}/usr/bin/miladycraft-launcher" "$@"
    ;;
esac
EOF
chmod 0755 "${APPDIR}/AppRun"

mkdir -p "$(dirname "${OUT_APPIMAGE}")"
rm -f "${OUT_APPIMAGE}"

echo "==> Packaging ${OUT_APPIMAGE} (ARCH=${ARCH})"
APPIMAGE_EXTRACT_AND_RUN=1 ARCH="${ARCH}" "${APPIMAGETOOL}" \
  --no-appstream \
  --runtime-file "${RUNTIME_FILE}" \
  "${APPDIR}" \
  "${OUT_APPIMAGE}"
chmod 0755 "${OUT_APPIMAGE}"

elf_info="$(file "${OUT_APPIMAGE}")"
echo "    file: ${elf_info}"
if [[ "${elf_info}" != *"${EXPECTED_ELF}"* ]]; then
  echo "error: AppImage ELF architecture mismatch (expected '${EXPECTED_ELF}', got '${elf_info}')" >&2
  exit 70
fi

if [[ "$(uname -m)" == "${ARCH}" ]]; then
  echo "==> Smoke-testing ${OUT_APPIMAGE} --version"
  APPIMAGE_EXTRACT_AND_RUN=1 "${OUT_APPIMAGE}" --version
fi

echo "Packaged and verified ${OUT_APPIMAGE}"
