#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: bump-version.sh <version> [--date YYYY-MM-DD]

Update the project version everywhere before creating a release tag.

Examples:
  scripts/bump-version.sh 1.0.3
  scripts/bump-version.sh v1.0.3 --date 2026-12-19

Files updated:
  - Cargo.toml
  - Cargo.lock
  - CHANGELOG.md (adds a release heading if missing)
  - README.md
  - docs/linux-install.md
  - scripts/install-linux.sh
  - docs/releasing.md
  - .github/workflows/release.yaml (description example)
EOF
}

die() {
  echo "error: $*" >&2
  exit 1
}

VERSION=""
RELEASE_DATE="$(date +%Y-%m-%d)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --date)
      [[ $# -ge 2 ]] || die "--date requires a value (YYYY-MM-DD)"
      RELEASE_DATE="$2"
      shift 2
      ;;
    --date=*)
      RELEASE_DATE="${1#*=}"
      shift
      ;;
    -*)
      die "unknown option: $1 (use --help)"
      ;;
    *)
      [[ -z "$VERSION" ]] || die "only one version argument is allowed"
      VERSION="$1"
      shift
      ;;
  esac
done

[[ -n "$VERSION" ]] || {
  usage >&2
  exit 1
}

VERSION="${VERSION#v}"
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  die "invalid version '$VERSION' (expected X.Y.Z or X.Y.Z-suffix)"
fi
if [[ ! "$RELEASE_DATE" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
  die "invalid date '$RELEASE_DATE' (expected YYYY-MM-DD)"
fi
TAG="v${VERSION}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

for file in Cargo.toml Cargo.lock CHANGELOG.md README.md docs/linux-install.md docs/releasing.md scripts/install-linux.sh .github/workflows/release.yaml; do
  [[ -f "$file" ]] || die "missing expected file: $file"
done

OLD_VERSION="$(awk '
  /^\[package\]/ { in_pkg=1; next }
  /^\[/ { in_pkg=0 }
  in_pkg && /^version[[:space:]]*=/ {
    line=$0
    sub(/^version[[:space:]]*=[[:space:]]*"/, "", line)
    sub(/".*$/, "", line)
    print line
    exit
  }
' Cargo.toml)"
[[ -n "$OLD_VERSION" ]] || die "could not read current version from Cargo.toml"
[[ "$OLD_VERSION" != "$VERSION" ]] || die "Cargo.toml is already at version $VERSION"

TMP_FILE="$(mktemp "${TMPDIR:-/tmp}/duck-media-bump.XXXXXX")"
cleanup() {
  rm -f "$TMP_FILE"
}
trap cleanup EXIT

# Cargo.toml (only the [package] version)
awk -v new="$VERSION" '
  /^\[package\]/ { in_pkg=1; print; next }
  /^\[/ { in_pkg=0 }
  in_pkg && !done && /^version[[:space:]]*=/ {
    sub(/"[^"]*"/, "\"" new "\"")
    done=1
  }
  { print }
' Cargo.toml > "$TMP_FILE"
grep -q "^version = \"${VERSION}\"$" "$TMP_FILE" || die "failed to update Cargo.toml"
cat "$TMP_FILE" > Cargo.toml
echo "Updated Cargo.toml (${OLD_VERSION} -> ${VERSION})"

# Cargo.lock (the local duck-media package entry)
awk -v new="$VERSION" '
  /^\[\[package\]\]$/ { in_pkg=0; saw_self=0; done=0 }
  /^name = "duck-media"$/ { saw_self=1 }
  saw_self && !done && /^version = "/ {
    sub(/"[^"]*"/, "\"" new "\"")
    done=1
  }
  { print }
' Cargo.lock > "$TMP_FILE"
grep -A3 '^name = "duck-media"$' "$TMP_FILE" | grep -q "^version = \"${VERSION}\"$" || die "failed to update Cargo.lock"
cat "$TMP_FILE" > Cargo.lock
echo "Updated Cargo.lock"

# CHANGELOG.md (add a new release heading if the version is not present yet)
if ! grep -q "^## \[${VERSION}\]" CHANGELOG.md; then
  awk -v ver="$VERSION" -v date="$RELEASE_DATE" '
    !inserted && /^## \[/ {
      print "## [" ver "] - " date
      print ""
      print "### Changes"
      print ""
      print "- Release " ver "."
      print ""
      inserted=1
    }
    { print }
  ' CHANGELOG.md > "$TMP_FILE"
  cat "$TMP_FILE" > CHANGELOG.md
  echo "Added CHANGELOG.md entry for ${VERSION}"
fi

# Keep user-facing version examples in sync with the new release tag.
for file in README.md docs/linux-install.md docs/releasing.md scripts/install-linux.sh .github/workflows/release.yaml; do
  awk -v new="$TAG" '{ gsub(/v[0-9]+\.[0-9]+\.[0-9]+/, new); print }' "$file" > "$TMP_FILE"
  if ! cmp -s "$file" "$TMP_FILE"; then
    cat "$TMP_FILE" > "$file"
    echo "Updated version examples in ${file}"
  fi
done

echo
echo "Version updated to ${VERSION} (tag ${TAG})."
echo "Review the changes, update CHANGELOG.md notes if needed, then create the release:"
echo
echo "  git add Cargo.toml Cargo.lock CHANGELOG.md README.md docs scripts .github"
echo "  git commit -m \"chore: release ${TAG}\""
echo "  git tag ${TAG}"
echo "  git push origin main"
echo "  git push origin ${TAG}"
