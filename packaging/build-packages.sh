#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "Building release binary (CLI + TUI + GUI)..."
cargo build --release -p homecode-cli

if command -v dpkg-deb >/dev/null 2>&1; then
  echo "Packaging Debian .deb via packaging/build-deb.sh..."
  "$ROOT_DIR/packaging/build-deb.sh"
elif command -v cargo-packager >/dev/null 2>&1; then
  echo "Packaging installers via cargo-packager..."
  cargo packager --config packaging/packager.json --release
elif command -v cargo-deb >/dev/null 2>&1; then
  echo "Packaging Debian .deb via cargo-deb..."
  cargo deb -p homecode-cli
else
  echo "Release binary ready at: $ROOT_DIR/target/release/homecode"
  echo "Install cargo-packager (`cargo install cargo-packager --locked`) or cargo-deb (`cargo install cargo-deb --locked`) to generate .deb / .dmg / .exe installers."
fi
