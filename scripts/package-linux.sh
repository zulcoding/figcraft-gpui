#!/usr/bin/env bash
# Package the Linux alpha portable archive (PR #11).
# Usage: scripts/package-linux.sh [--wayland-only]
# Builds --locked --release, stages dist/<name>/, writes tar.gz + sha256.
# Does NOT publish anything; upload is a separate, approved step.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

VERSION="0.1.0-alpha.1"
FEATURES=()
SUFFIX=""
if [[ "${1:-}" == "--wayland-only" ]]; then
  FEATURES=(--no-default-features)
  SUFFIX="-wayland-only"
fi
NAME="figcraft-${VERSION}-linux-x86_64${SUFFIX}"
export FIGCRAFT_GIT_SHA="$(git rev-parse --short HEAD)"
if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
  FIGCRAFT_GIT_SHA="${FIGCRAFT_GIT_SHA}-dirty"
fi

cargo build --locked --release -p figcraft-app "${FEATURES[@]}"
BIN="target/release/figcraft-gpui"
"$BIN" --version

rm -rf "dist/${NAME}"
mkdir -p "dist/${NAME}/examples"
cp "$BIN" "dist/${NAME}/figcraft-gpui"
cp README.md RELEASE.md LICENSE-MIT LICENSE-APACHE "dist/${NAME}/"
cp examples/welcome.craft.json "dist/${NAME}/examples/"
printf 'figcraft-gpui %s (%s)\ncommit %s\n' "${VERSION}" "${FIGCRAFT_GIT_SHA}" "$(git rev-parse HEAD)" > "dist/${NAME}/VERSION"

tar --owner=0 --group=0 --numeric-owner -czf "dist/${NAME}.tar.gz" -C dist "${NAME}"
(cd dist && sha256sum "${NAME}.tar.gz" > "${NAME}.tar.gz.sha256")
ls -lh "dist/${NAME}.tar.gz" "dist/${NAME}/figcraft-gpui"
cat "dist/${NAME}.tar.gz.sha256"
