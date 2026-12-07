#!/usr/bin/env bash
# Builds the tiny zero-dependency smoothstone-bootstrap.jar (reproducible Java 17+ bytecode).
set -Eeuo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT_JAR="${1:-${SCRIPT_DIR}/dist/smoothstone-bootstrap.jar}"

if [[ -n "${JAVA_HOME:-}" && -x "${JAVA_HOME}/bin/javac" && -x "${JAVA_HOME}/bin/jar" ]]; then
  JAVAC="${JAVA_HOME}/bin/javac"
  JAR="${JAVA_HOME}/bin/jar"
else
  JAVAC="$(command -v javac || true)"
  JAR="$(command -v jar || true)"
fi

if [[ -z "${JAVAC}" || -z "${JAR}" ]]; then
  echo "error: javac and jar (JDK 19+) are required to build smoothstone-bootstrap.jar" >&2
  exit 1
fi

mkdir -p "$(dirname "${OUT_JAR}")"
OUT_ABS="$(cd "$(dirname "${OUT_JAR}")" && pwd)/$(basename "${OUT_JAR}")"

BUILD_TMP="$(mktemp -d)"
trap 'rm -rf "${BUILD_TMP}"' EXIT

if command -v cygpath >/dev/null 2>&1; then
  CLASSES_DIR="$(cygpath -m "${BUILD_TMP}/classes")"
  OUT_ARG="$(cygpath -m "${OUT_ABS}")"
  SOURCES_ARG="$(cygpath -m "${BUILD_TMP}/sources.txt")"
else
  CLASSES_DIR="${BUILD_TMP}/classes"
  OUT_ARG="${OUT_ABS}"
  SOURCES_ARG="${BUILD_TMP}/sources.txt"
fi

(
  cd "${SCRIPT_DIR}"
  find src -name '*.java' | LC_ALL=C sort > "${BUILD_TMP}/sources.txt"
  "${JAVAC}" --release 17 -encoding UTF-8 -d "${CLASSES_DIR}" @"${SOURCES_ARG}"
)

# Use fixed timestamp (`--date`, JDK 19+) for bit-for-bit reproducible JAR output.
if "${JAR}" --help 2>&1 | grep -q -- '--date'; then
  "${JAR}" --create --file "${OUT_ARG}" \
    --date=2026-01-01T00:00:00Z \
    --main-class dev.virtualonno.smoothstone.bootstrap.Main \
    -C "${CLASSES_DIR}" .
else
  "${JAR}" --create --file "${OUT_ARG}" \
    --main-class dev.virtualonno.smoothstone.bootstrap.Main \
    -C "${CLASSES_DIR}" .
fi

echo "Built ${OUT_ABS} ($(wc -c < "${OUT_ABS}" | tr -d ' ') bytes)"
