#!/usr/bin/env bash
# Cross-compile Miladycraft Launcher and Smoothstone Pack release binaries
# using native Rust + cargo-zigbuild (Linux glibc 2.28, zero Qt/GTK/OpenSSL).
#
# Usage:
#   ./scripts/build-release.sh [out-dir] [--targets "windows-x86_64 linux-x86_64 ..."]
#
# Environment overrides:
#   CARGO_TOOLCHAIN   Explicit rustup toolchain (e.g. "+stable"); auto-detected per target if unset.
#   SDKROOT           Path to extracted MacOSX.sdk when cross-compiling macOS from Windows/Linux.
set -Eeuo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKSPACE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
MANIFEST="${WORKSPACE_DIR}/Cargo.toml"
TARGET_DIR="${WORKSPACE_DIR}/target"

OUT_DIR="${WORKSPACE_DIR}/dist/releases"
TARGETS_STR="windows-x86_64 linux-x86_64 linux-arm64 macos-x86_64 macos-arm64"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --targets)
      TARGETS_STR="$2"
      shift 2
      ;;
    -h|--help)
      sed -n '2,10p' "$0"
      exit 0
      ;;
    *)
      OUT_DIR="$1"
      shift
      ;;
  esac
done

mkdir -p "${OUT_DIR}"

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    echo "error: neither sha256sum nor shasum found" >&2
    exit 66
  fi
}

select_toolchain() {
  local base_triple="$1"
  if [[ -n "${CARGO_TOOLCHAIN:-}" ]]; then
    printf '%s' "${CARGO_TOOLCHAIN}"
    return 0
  fi
  if rustup target list --installed 2>/dev/null | tr -d '\r' | grep -qx "${base_triple}"; then
    printf ''
    return 0
  fi
  if rustup target list --toolchain stable --installed 2>/dev/null | tr -d '\r' | grep -qx "${base_triple}"; then
    printf '+stable'
    return 0
  fi
  echo "error: rust target '${base_triple}' is not installed (run: rustup target add ${base_triple})" >&2
  exit 67
}

run_cargo() {
  local tc="$1" use_zig="$2" rustflags="$3"
  shift 3
  local -a cmd=(cargo)
  if [[ -n "${tc}" ]]; then
    cmd+=("${tc}")
  fi
  if [[ "${use_zig}" == "1" ]]; then
    cmd+=(zigbuild)
  else
    cmd+=(build)
  fi
  cmd+=(--manifest-path "${MANIFEST}" --release "$@")
  if [[ -n "${rustflags}" ]]; then
    RUSTFLAGS="${rustflags}" "${cmd[@]}"
  else
    env -u RUSTFLAGS "${cmd[@]}"
  fi
}

audit_linux_elf_deps() {
  local bin_path="$1"
  local needed=""
  if command -v readelf >/dev/null 2>&1; then
    needed="$(readelf -d "${bin_path}" 2>/dev/null | grep 'NEEDED' || true)"
  elif command -v llvm-readobj >/dev/null 2>&1; then
    needed="$(llvm-readobj --needed-libs "${bin_path}" 2>/dev/null || true)"
  else
    return 0
  fi
  if [[ -n "${needed}" ]]; then
    echo "  ELF NEEDED libs for $(basename "${bin_path}"):"
    printf '%s\n' "${needed}" | sed 's/^/    /'
    if printf '%s\n' "${needed}" | grep -iE 'libQt|libgtk|libgdk|libwebkit|libssl|libcrypto|libfreetype' >/dev/null 2>&1; then
      echo "error: forbidden dynamic dependency found in ${bin_path}!" >&2
      exit 70
    fi
  fi
}

stage_binary() {
  local platform="$1" src="$2" name="$3"
  local dest_dir="${OUT_DIR}/${platform}"
  mkdir -p "${dest_dir}"
  cp -f "${src}" "${dest_dir}/${name}"
  local hash bytes
  hash="$(sha256_file "${dest_dir}/${name}")"
  bytes="$(wc -c < "${dest_dir}/${name}" | tr -d '[:space:]')"
  printf '%s  %s/%s\n' "${hash}" "${platform}" "${name}" >> "${OUT_DIR}/SHA256SUMS.txt.tmp"
  echo "  Staged ${platform}/${name} (${bytes} bytes, sha256=${hash})"
  if [[ "${name}" == "smoothstone-pack" || "${name}" == "smoothstone-pack.exe" ]]; then
    local ext=""
    [[ "${name}" == *.exe ]] && ext=".exe"
    local flat_name="smoothstone-pack-${platform}${ext}"
    cp -f "${src}" "${OUT_DIR}/${flat_name}"
    printf '%s  %s\n' "${hash}" "${flat_name}" >> "${OUT_DIR}/SHA256SUMS.txt.tmp"
    echo "  Staged ${flat_name} (flat GitHub Release alias)"
  fi
}

stage_bootstrap_jar() {
  local build_script="${WORKSPACE_DIR}/tools/smoothstone-bootstrap/build.sh"
  if [[ ! -f "${build_script}" ]]; then
    return 0
  fi
  local java_bin=""
  if command -v javac >/dev/null 2>&1 && command -v jar >/dev/null 2>&1; then
    java_bin="PATH"
  elif [[ -n "${JAVA_HOME:-}" && -x "${JAVA_HOME}/bin/javac" ]]; then
    java_bin="${JAVA_HOME}"
  else
    for cand in "/c/Program Files/Eclipse Adoptium"/jdk-21* "/usr/lib/jvm"/java-21* "/Library/Java/JavaVirtualMachines"/temurin-21*/Contents/Home; do
      if [[ -x "${cand}/bin/javac" ]]; then
        export JAVA_HOME="${cand}"
        java_bin="${cand}"
        break
      fi
    done
  fi
  if [[ -z "${java_bin}" ]]; then
    echo "Skipping smoothstone-bootstrap.jar (no JDK 21+ javac/jar found)"
    return 0
  fi
  echo "==> Building smoothstone-bootstrap.jar"
  bash "${build_script}" "${OUT_DIR}/smoothstone-bootstrap.jar"
  local hash bytes
  hash="$(sha256_file "${OUT_DIR}/smoothstone-bootstrap.jar")"
  bytes="$(wc -c < "${OUT_DIR}/smoothstone-bootstrap.jar" | tr -d '[:space:]')"
  printf '%s  smoothstone-bootstrap.jar\n' "${hash}" >> "${OUT_DIR}/SHA256SUMS.txt.tmp"
  echo "  Staged smoothstone-bootstrap.jar (${bytes} bytes, sha256=${hash})"
}

rm -f "${OUT_DIR}/SHA256SUMS.txt.tmp"
HOST_OS="$(uname -s 2>/dev/null || echo unknown)"

for platform in ${TARGETS_STR}; do
  case "${platform}" in
    windows-x86_64)
      triple="x86_64-pc-windows-msvc"
      art_dir="x86_64-pc-windows-msvc"
      use_zig="0"
      if [[ "${HOST_OS}" != MINGW* && "${HOST_OS}" != MSYS* && "${HOST_OS}" != CYGWIN* ]]; then
        echo "Skipping ${platform} on non-Windows host (use Windows runner or cargo-xwin)"
        continue
      fi
      tc="$(select_toolchain "${art_dir}")"
      echo "==> Building ${platform} (${triple}) [smoothstone-pack + miladycraft-launcher + miladycraft-cli]"
      run_cargo "${tc}" "${use_zig}" "-C target-cpu=x86-64-v2 -C target-feature=+crt-static" \
        -p smoothstone-pack -p miladycraft-launcher --target "${triple}"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/smoothstone-pack.exe" "smoothstone-pack.exe"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher.exe" "miladycraft-launcher.exe"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli.exe" "miladycraft-cli.exe"
      ;;
    linux-x86_64)
      triple="x86_64-unknown-linux-gnu.2.28"
      art_dir="x86_64-unknown-linux-gnu"
      pack_triple="x86_64-unknown-linux-musl"
      tc="$(select_toolchain "${art_dir}")"
      pack_tc="$(select_toolchain "${pack_triple}")"
      echo "==> Building ${platform} (${triple} + static ${pack_triple}) [miladycraft-launcher + miladycraft-cli + smoothstone-pack]"
      run_cargo "${tc}" "1" "-C target-cpu=x86-64-v2" \
        -p miladycraft-launcher --target "${triple}"
      run_cargo "${pack_tc}" "1" "-C target-feature=+crt-static" \
        -p smoothstone-pack --target "${pack_triple}"
      audit_linux_elf_deps "${TARGET_DIR}/${pack_triple}/release/smoothstone-pack"
      audit_linux_elf_deps "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher"
      audit_linux_elf_deps "${TARGET_DIR}/${art_dir}/release/miladycraft-cli"
      stage_binary "${platform}" "${TARGET_DIR}/${pack_triple}/release/smoothstone-pack" "smoothstone-pack"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher" "miladycraft-launcher"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli" "miladycraft-cli"
      ;;
    linux-arm64)
      triple="aarch64-unknown-linux-gnu.2.28"
      art_dir="aarch64-unknown-linux-gnu"
      pack_triple="aarch64-unknown-linux-musl"
      tc="$(select_toolchain "${art_dir}")"
      pack_tc="$(select_toolchain "${pack_triple}")"
      echo "==> Building ${platform} (${triple} + static ${pack_triple}) [miladycraft-launcher + miladycraft-cli + smoothstone-pack]"
      run_cargo "${tc}" "1" "" \
        -p miladycraft-launcher --target "${triple}"
      run_cargo "${pack_tc}" "1" "-C target-feature=+crt-static" \
        -p smoothstone-pack --target "${pack_triple}"
      audit_linux_elf_deps "${TARGET_DIR}/${pack_triple}/release/smoothstone-pack"
      audit_linux_elf_deps "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher"
      audit_linux_elf_deps "${TARGET_DIR}/${art_dir}/release/miladycraft-cli"
      stage_binary "${platform}" "${TARGET_DIR}/${pack_triple}/release/smoothstone-pack" "smoothstone-pack"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher" "miladycraft-launcher"
      stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli" "miladycraft-cli"
      ;;
    macos-x86_64)
      triple="x86_64-apple-darwin"
      art_dir="x86_64-apple-darwin"
      tc="$(select_toolchain "${art_dir}")"
      if [[ "${HOST_OS}" == "Darwin" ]]; then
        echo "==> Building ${platform} (${triple}) natively [smoothstone-pack + miladycraft-launcher + miladycraft-cli]"
        run_cargo "${tc}" "0" "-C target-cpu=x86-64-v2" \
          -p smoothstone-pack -p miladycraft-launcher --target "${triple}"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/smoothstone-pack" "smoothstone-pack"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher" "miladycraft-launcher"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli" "miladycraft-cli"
      elif [[ -n "${SDKROOT:-}" && -d "${SDKROOT}" ]]; then
        echo "==> Cross-compiling ${platform} (${triple}) using SDKROOT=${SDKROOT}"
        run_cargo "${tc}" "1" "-C target-cpu=x86-64-v2" \
          -p smoothstone-pack -p miladycraft-launcher --target "${triple}"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/smoothstone-pack" "smoothstone-pack"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher" "miladycraft-launcher"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli" "miladycraft-cli"
      else
        echo "Skipping ${platform} on non-Darwin host without SDKROOT (set SDKROOT to MacOSX.sdk or build on macOS runner)"
        continue
      fi
      ;;
    macos-arm64)
      triple="aarch64-apple-darwin"
      art_dir="aarch64-apple-darwin"
      tc="$(select_toolchain "${art_dir}")"
      if [[ "${HOST_OS}" == "Darwin" ]]; then
        echo "==> Building ${platform} (${triple}) natively [smoothstone-pack + miladycraft-launcher + miladycraft-cli]"
        run_cargo "${tc}" "0" "" \
          -p smoothstone-pack -p miladycraft-launcher --target "${triple}"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/smoothstone-pack" "smoothstone-pack"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher" "miladycraft-launcher"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli" "miladycraft-cli"
      elif [[ -n "${SDKROOT:-}" && -d "${SDKROOT}" ]]; then
        echo "==> Cross-compiling ${platform} (${triple}) using SDKROOT=${SDKROOT}"
        run_cargo "${tc}" "1" "" \
          -p smoothstone-pack -p miladycraft-launcher --target "${triple}"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/smoothstone-pack" "smoothstone-pack"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-launcher" "miladycraft-launcher"
        stage_binary "${platform}" "${TARGET_DIR}/${art_dir}/release/miladycraft-cli" "miladycraft-cli"
      else
        echo "Skipping ${platform} on non-Darwin host without SDKROOT (set SDKROOT to MacOSX.sdk or build on macOS runner)"
        continue
      fi
      ;;
    *)
      echo "error: unknown target platform '${platform}'" >&2
      exit 64
      ;;
  esac
done

stage_bootstrap_jar

if [[ -f "${OUT_DIR}/SHA256SUMS.txt.tmp" ]]; then
  LC_ALL=C sort "${OUT_DIR}/SHA256SUMS.txt.tmp" > "${OUT_DIR}/SHA256SUMS.txt"
  rm -f "${OUT_DIR}/SHA256SUMS.txt.tmp"
  echo "==> Wrote ${OUT_DIR}/SHA256SUMS.txt"
fi
