#!/bin/sh
# Installs or updates Pokey on Linux:
#
#   curl -fsSL https://raw.githubusercontent.com/randomdevtom/pokey/main/install.sh | sh
#
# Puts the binary in ~/.local/bin (override with POKEY_INSTALL_DIR) and adds
# Pokey to the app launcher. Nothing needs root.
set -eu

REPO="randomdevtom/pokey"
BIN_DIR="${POKEY_INSTALL_DIR:-$HOME/.local/bin}"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"

fail() {
    echo "pokey install: $*" >&2
    exit 1
}

[ "$(uname -s)" = "Linux" ] || fail "this installer is for Linux; on Windows use install.ps1"
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "no Pokey build for $(uname -m) yet" ;;
esac
for tool in curl sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || fail "needs $tool"
done

asset="pokey-linux-$arch"
url="https://github.com/$REPO/releases/latest/download/$asset"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $asset..."
curl -fsSL "$url" -o "$tmp/pokey" ||
    fail "could not download $url (no internet, or no Pokey release published yet: see https://github.com/$REPO/releases)"
curl -fsSL "$url.sha256" -o "$tmp/pokey.sha256" || fail "checksum download failed"
expected="$(cut -d ' ' -f 1 "$tmp/pokey.sha256")"
actual="$(sha256sum "$tmp/pokey" | cut -d ' ' -f 1)"
[ "$expected" = "$actual" ] || fail "checksum mismatch, not installing"

# A running Pokey would carry on with the old version: stop it (it brings
# lent windows home first) and start the new one once installed.
was_running=
if command -v pgrep >/dev/null 2>&1 && pgrep -x -u "$(id -u)" pokey >/dev/null 2>&1; then
    was_running=1
    echo "Stopping the running Pokey to update it..."
    pkill -TERM -x -u "$(id -u)" pokey 2>/dev/null || true
    i=0
    while pgrep -x -u "$(id -u)" pokey >/dev/null 2>&1 && [ "$i" -lt 50 ]; do
        sleep 0.1
        i=$((i + 1))
    done
fi

mkdir -p "$BIN_DIR" "$APP_DIR"
# Copy next to the target, then rename: safe even while Pokey is running.
cp "$tmp/pokey" "$BIN_DIR/.pokey.new"
chmod 755 "$BIN_DIR/.pokey.new"
mv -f "$BIN_DIR/.pokey.new" "$BIN_DIR/pokey"

# The launcher icon (older releases have none: fall back to a stock one).
ICON_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps"
icon=preferences-desktop-remote-desktop
if curl -fsSL "https://github.com/$REPO/releases/latest/download/pokey.png" -o "$tmp/pokey.png" 2>/dev/null; then
    mkdir -p "$ICON_DIR"
    mv -f "$tmp/pokey.png" "$ICON_DIR/pokey.png"
    icon=pokey
fi

cat >"$APP_DIR/pokey.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Pokey
GenericName=Shared desktop
Comment=Two friends, two computers, one shared desktop
Exec=$BIN_DIR/pokey
Icon=$icon
Terminal=false
Categories=Network;RemoteAccess;
StartupWMClass=pokey
EOF
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi

echo "Installed Pokey to $BIN_DIR/pokey"
if [ -n "$was_running" ]; then
    if [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
        if command -v setsid >/dev/null 2>&1; then
            setsid -f "$BIN_DIR/pokey" --hidden --replace >/dev/null 2>&1 </dev/null
        else
            nohup "$BIN_DIR/pokey" --hidden --replace >/dev/null 2>&1 </dev/null &
        fi
        echo "Restarted Pokey with the new version."
        exit 0
    fi
    echo "Pokey was running: start it again to use the new version."
fi
case ":$PATH:" in
    *":$BIN_DIR:"*) echo "Start it from your app launcher, or run: pokey" ;;
    *) echo "Start it from your app launcher, or run: $BIN_DIR/pokey ($BIN_DIR is not in your PATH)" ;;
esac
