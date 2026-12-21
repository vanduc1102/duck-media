#!/usr/bin/env bash
set -euo pipefail

REPO="vanduc1102/duck-media"
BIN_NAME="duck-media"
INSTALL_DIR="${INSTALL_DIR:-/usr/local/bin}"
VERSION="${DUCK_MEDIA_VERSION:-}"

usage() {
  cat <<'EOF'
Usage: install-linux.sh [options]

Download and install a prebuilt duck-media binary from GitHub Releases.

Options:
  --version <tag>   Release tag to install, e.g. v1.0.2 (default: latest release)
  --dir <path>      Install directory (default: /usr/local/bin or $INSTALL_DIR)
  -h, --help        Show this help

Environment:
  INSTALL_DIR       Default install directory
  DUCK_MEDIA_VERSION   Default release tag

If no GitHub release is available yet, build from source instead:
  cargo install --git https://github.com/vanduc1102/duck-media --locked --force
EOF
}

die() {
  echo "error: $*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#*=}"
      shift
      ;;
    --dir)
      [[ $# -ge 2 ]] || die "--dir requires a value"
      INSTALL_DIR="$2"
      shift 2
      ;;
    --dir=*)
      INSTALL_DIR="${1#*=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1 (use --help)"
      ;;
  esac
done

[[ "$(uname -s)" == "Linux" ]] || die "this installer only supports Linux; use cargo install on other systems"

ARCH="$(uname -m)"
case "$ARCH" in
  aarch64|arm64)
    TARGET="aarch64-unknown-linux-musl"
    ;;
  armv7l|armv7*)
    TARGET="armv7-unknown-linux-musleabihf"
    ;;
  armv6l|armv6*)
    TARGET="arm-unknown-linux-musleabihf"
    ;;
  x86_64|amd64)
    TARGET="x86_64-unknown-linux-musl"
    ;;
  *)
    die "unsupported architecture: $ARCH"
    ;;
esac

if [[ -z "$VERSION" ]]; then
  LATEST_URL="$(curl -fsSLI -o /dev/null -w '%{url_effective}' \
    "https://github.com/${REPO}/releases/latest" || true)"
  if [[ "$LATEST_URL" == */releases/tag/* ]]; then
    VERSION="${LATEST_URL##*/}"
  else
    VERSION=""
  fi
  if [[ -z "$VERSION" ]]; then
    die "no published GitHub release found for ${REPO}. Build from source instead: cargo install --git https://github.com/${REPO} --locked --force"
  fi
fi
[[ "$VERSION" == v* ]] || VERSION="v${VERSION}"

ARCHIVE="${BIN_NAME}-${VERSION}-${TARGET}.tar.gz"
URL="https://github.com/${REPO}/releases/download/${VERSION}/${ARCHIVE}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Architecture: ${ARCH} (${TARGET})"
echo "Version: ${VERSION}"
echo "Downloading: ${URL}"

if command -v curl >/dev/null 2>&1; then
  if ! curl -fL --retry 3 -o "${TMP_DIR}/${ARCHIVE}" "$URL"; then
    die "failed to download ${URL}. Check that release ${VERSION} has a ${TARGET} binary, or install from source: cargo install --git https://github.com/${REPO} --locked --force"
  fi
elif command -v wget >/dev/null 2>&1; then
  if ! wget -O "${TMP_DIR}/${ARCHIVE}" "$URL"; then
    die "failed to download ${URL}. Check that release ${VERSION} has a ${TARGET} binary, or install from source: cargo install --git https://github.com/${REPO} --locked --force"
  fi
else
  die "curl or wget is required to download the release binary"
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"
[[ -f "${TMP_DIR}/${BIN_NAME}" ]] || die "archive did not contain a ${BIN_NAME} binary"

if mkdir -p "$INSTALL_DIR" 2>/dev/null && [[ -w "$INSTALL_DIR" ]]; then
  install -m 0755 "${TMP_DIR}/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"
else
  command -v sudo >/dev/null 2>&1 || die "cannot write to ${INSTALL_DIR} and sudo is not available; pass --dir <path>"
  echo "Administrator permissions are required to install into ${INSTALL_DIR}"
  sudo mkdir -p "$INSTALL_DIR"
  sudo install -m 0755 "${TMP_DIR}/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"
fi

echo "Installed ${INSTALL_DIR}/${BIN_NAME}"
"${INSTALL_DIR}/${BIN_NAME}" --version
