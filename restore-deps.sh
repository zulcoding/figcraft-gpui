#!/usr/bin/env bash
# restore-deps.sh — re-install the Figcraft-GPUI system deps after a VM restart.
#
# Why this exists: the Rust toolchain lives in ~/.cargo (survives restarts),
# but apt packages do NOT survive a VM restart on this machine. On
# 2026-12-11 the app failed to start after a restart with:
#   libxkbcommon-x11.so.0: cannot open shared object file
# because libxkbcommon-x11-dev and mesa-vulkan-drivers had been wiped.
# Run this once after a restart, then `cargo run -p figcraft-app`.
#
# Usage: ./restore-deps.sh [--check-only]
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"

if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo not found even at ~/.cargo/bin — reinstall Rust via rustup first." >&2
  exit 1
fi
echo "cargo: $(cargo --version)"

if [[ "${1:-}" == "--check-only" ]]; then
  ldconfig -p | grep -q libxkbcommon-x11.so.0 && echo "libxkbcommon-x11: OK" || echo "libxkbcommon-x11: MISSING"
  ls /usr/share/vulkan/icd.d/ 2>/dev/null | grep -qi "lvp_icd" && echo "lavapipe Vulkan ICD (lvp_icd.json): OK" || echo "lavapipe Vulkan ICD: MISSING"
  exit 0
fi

sudo apt-get update
sudo apt-get install -y libxkbcommon-x11-dev mesa-vulkan-drivers

echo "Deps restored. Verify with: ./restore-deps.sh --check-only"
echo "Then run: cargo run -p figcraft-app"
