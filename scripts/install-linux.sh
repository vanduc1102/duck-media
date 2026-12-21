#!/usr/bin/env bash
set -euo pipefail

REPO="vanduc1102/duck-media"
BIN_NAME="duck-media"
GITHUB_BASE="${DUCK_MEDIA_GITHUB_BASE:-https://github.com/${REPO}}"
INSTALL_DIR="${INSTALL_DIR:-/usr/local/bin}"
VERSION="${DUCK_MEDIA_VERSION:-}"

usage() {
  cat <<'EOF'
Usage: install-linux.sh [options]

Download and install a prebuilt duck-media binary from GitHub Releases.

Options:
  --version <tag>   Release tag to install, e.g. v1.0.3 (default: latest release)
  --dir <path>      Install directory (default: /usr/local/bin or $INSTALL_DIR)
  -h, --help        Show this help

Environment:
  INSTALL_DIR          Default install directory
  DUCK_MEDIA_VERSION   Default release tag
  DUCK_MEDIA_GITHUB_BASE
                       Override the release host (default https://github.com/vanduc1102/duck-media)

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
    "${GITHUB_BASE}/releases/latest" || true)"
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
URL="${GITHUB_BASE}/releases/download/${VERSION}/${ARCHIVE}"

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

# Verify the archive against the release's published SHA-256 when present.
CHECKSUM_URL="${URL}.sha256"
CHECKSUM_DOWNLOADED=0
if command -v curl >/dev/null 2>&1; then
  curl -fsL --retry 2 -o "${TMP_DIR}/${ARCHIVE}.sha256" "$CHECKSUM_URL" 2>/dev/null && CHECKSUM_DOWNLOADED=1
else
  wget -q -O "${TMP_DIR}/${ARCHIVE}.sha256" "$CHECKSUM_URL" 2>/dev/null && CHECKSUM_DOWNLOADED=1
fi
if [[ "$CHECKSUM_DOWNLOADED" == "1" ]]; then
  if command -v sha256sum >/dev/null 2>&1; then
    ( cd "$TMP_DIR" && sha256sum -c "${ARCHIVE}.sha256" ) \
      || die "checksum verification failed for ${ARCHIVE}"
    echo "Checksum verified."
  else
    echo "warning: sha256sum not found; skipping checksum verification" >&2
  fi
else
  echo "warning: no checksum published for ${VERSION}; skipping verification" >&2
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"
[[ -f "${TMP_DIR}/${BIN_NAME}" ]] || die "archive did not contain a ${BIN_NAME} binary"

if [[ -x "${INSTALL_DIR}/${BIN_NAME}" ]]; then
  CURRENT_VERSION="$("${INSTALL_DIR}/${BIN_NAME}" --version 2>/dev/null || echo "unknown version")"
  echo "Upgrading ${CURRENT_VERSION} -> ${VERSION}"
else
  echo "Installing ${VERSION}"
fi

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
echo "Upgrade later by re-running this script, with 'duck-media --upgrade', or from the web UI (About -> Upgrade)."
