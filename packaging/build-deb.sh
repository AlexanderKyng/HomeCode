#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if [[ -z "${HOMECODE_VERSION:-}" ]]; then
    if git -C "$ROOT_DIR" rev-parse --git-dir >/dev/null 2>&1; then
        VERSION="0.1.0+git$(git -C "$ROOT_DIR" rev-list --count HEAD)"
    else
        VERSION="0.1.0"
    fi
else
    VERSION="$HOMECODE_VERSION"
fi
ARCH="${HOMECODE_ARCH:-$(dpkg --print-architecture)}"
OUT_DIR="${HOMECODE_OUT_DIR:-$ROOT_DIR/target/packages}"
OUT_FILE="$OUT_DIR/homecode_${VERSION}_${ARCH}.deb"

echo "Building release binary (GUI + TUI + CLI)..."
cargo build --release -p homecode-cli --features gui

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

install -d "$STAGE/DEBIAN"
install -d "$STAGE/usr/bin"
install -d "$STAGE/usr/share/applications"
install -d "$STAGE/usr/share/icons/hicolor/512x512/apps"
install -d "$STAGE/usr/share/icons/hicolor/scalable/apps"
install -d "$STAGE/usr/share/doc/homecode"

install -m 0755 "$ROOT_DIR/target/release/homecode" "$STAGE/usr/bin/homecode"
install -m 0755 "$ROOT_DIR/target/release/homecode-sandbox-helper" "$STAGE/usr/bin/homecode-sandbox-helper"
install -m 0644 "$ROOT_DIR/packaging/linux/homecode.desktop" "$STAGE/usr/share/applications/homecode.desktop"
install -m 0644 "$ROOT_DIR/assets/homecode-512.png" "$STAGE/usr/share/icons/hicolor/512x512/apps/homecode.png"
install -m 0644 "$ROOT_DIR/assets/homecode.svg" "$STAGE/usr/share/icons/hicolor/scalable/apps/homecode.svg"
install -m 0644 "$ROOT_DIR/assets/Montserrat-OFL.txt" "$STAGE/usr/share/doc/homecode/Montserrat-OFL.txt"
install -m 0644 "$ROOT_DIR/assets/GoogleSansFlex-OFL.txt" "$STAGE/usr/share/doc/homecode/GoogleSansFlex-OFL.txt"

SIZE="$(du -sk "$STAGE/usr" | cut -f1)"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: homecode
Version: $VERSION
Section: devel
Priority: optional
Architecture: $ARCH
Maintainer: HomeCode Contributors <dev@homecode.ai>
Installed-Size: $SIZE
Depends: libc6, libgcc-s1, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libxcursor1, libxrandr2, libxi6, libwayland-client0, libvulkan1, libegl1, libgl1, libfontconfig1, libfreetype6, xdg-utils
Recommends: libnotify4
Conflicts: homecode-dev
Replaces: homecode-dev
Breaks: homecode-dev
Provides: homecode-dev
Homepage: https://github.com/AlexanderKyng/homecode
Description: Local-first AI coding agent with native Rust GUI, TUI and CLI
 HomeCode is a local-first AI coding agent with a native Rust/Iced desktop
 GUI, lightweight TUI, headless CLI and HTTP/SSE server.
EOF

cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
EOF

cat > "$STAGE/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
EOF

chmod 0755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"
mkdir -p "$OUT_DIR"
dpkg-deb --build --root-owner-group "$STAGE" "$OUT_FILE"
echo "Built: $OUT_FILE"
