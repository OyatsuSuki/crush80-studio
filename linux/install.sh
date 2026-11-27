#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

# Locate compiled binary (either next to install.sh in release tarball or built in target/release)
BIN_SRC=""
for candidate in \
    "$SCRIPT_DIR/crush80-studio" \
    "$ROOT_DIR/crush80-studio" \
    "$ROOT_DIR/crush80-studio-rs/target/release/crush80-studio"; do
    if [[ -f "$candidate" ]]; then
        BIN_SRC="$candidate"
        break
    fi
done

if [[ -z "$BIN_SRC" ]]; then
    echo "ERROR: crush80-studio binary not found." >&2
    echo "Build it first with: (cd crush80-studio-rs && cargo build --locked --release)" >&2
    exit 1
fi

ICON_SRC=""
for candidate in "$SCRIPT_DIR/crush80_icon.png" "$ROOT_DIR/crush80_icon.png"; do
    if [[ -f "$candidate" ]]; then
        ICON_SRC="$candidate"
        break
    fi
done

RULES_SRC="$SCRIPT_DIR/70-crush80.rules"

BIN_DST="$HOME/.local/bin/crush80-studio"
ICON_DST="$HOME/.local/share/icons/hicolor/256x256/apps/crush80-studio.png"
DESKTOP_DST="$HOME/.local/share/applications/crush80-studio.desktop"

mkdir -p "$(dirname "$BIN_DST")" "$(dirname "$ICON_DST")" "$(dirname "$DESKTOP_DST")"

install -m 755 "$BIN_SRC" "$BIN_DST"
echo "Installed binary -> $BIN_DST"

if [[ -n "$ICON_SRC" ]]; then
    install -m 644 "$ICON_SRC" "$ICON_DST"
    echo "Installed icon   -> $ICON_DST"
fi

cat > "$DESKTOP_DST" <<EOF
[Desktop Entry]
Type=Application
Name=Crush 80 Studio
Comment=WOBKEY Crush 80 Mechanical Keyboard Driver & Configurator
Exec="$BIN_DST"
Icon=crush80-studio
Terminal=false
Categories=Utility;HardwareSettings;Settings;
StartupWMClass=Crush 80 Studio
EOF
chmod 644 "$DESKTOP_DST"
echo "Installed menu   -> $DESKTOP_DST"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi

if [[ -f "$RULES_SRC" ]]; then
    echo ""
    echo "Installing udev rule to /etc/udev/rules.d/70-crush80.rules (requires sudo)..."
    sudo rm -f /etc/udev/rules.d/99-crush80.rules
    sudo install -m 644 "$RULES_SRC" /etc/udev/rules.d/70-crush80.rules
    sudo udevadm control --reload-rules
    sudo udevadm trigger --action=add --subsystem-match=hidraw
    sudo udevadm settle
    echo "udev rule installed and activated! Ready to use without unplugging USB."
fi

echo ""
echo "Done! Launch 'Crush 80 Studio' from your application menu or run: $BIN_DST"
