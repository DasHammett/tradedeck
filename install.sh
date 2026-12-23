#!/bin/sh
# Per-user install: binary to ~/.cargo/bin, menu entry to ~/.local/share/applications.
set -e
cd "$(dirname "$0")"
cargo install --path . --locked 2>/dev/null || cargo install --path .
mkdir -p "$HOME/.local/share/applications"
cat > "$HOME/.local/share/applications/tradedeck.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=Tradedeck
Comment=Day-trading cockpit for Interactive Brokers
Exec=$HOME/.cargo/bin/tradedeck
Terminal=false
Categories=Office;Finance;
DESK
echo "Installed: $HOME/.cargo/bin/tradedeck"
echo "Menu entry: $HOME/.local/share/applications/tradedeck.desktop"
