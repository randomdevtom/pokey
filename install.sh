#!/bin/sh
# Installs or updates Pokey on Linux and macOS:
#
#   curl -fsSL https://raw.githubusercontent.com/randomdevtom/pokey/main/install.sh | sh
#
# Linux: puts the binary in ~/.local/bin (override with POKEY_INSTALL_DIR)
# and adds Pokey to the app launcher.
# macOS: puts Pokey.app in ~/Applications, and a `pokey` command in
# ~/.local/bin that runs it. Nothing needs root.
#
# POKEY_VERSION=v0.10.0-test.1 installs that release (a test version)
# instead of the latest; POKEY_FILE=/path/to/pokey installs a local build.
set -eu

REPO="randomdevtom/pokey"
BIN_DIR="${POKEY_INSTALL_DIR:-$HOME/.local/bin}"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"

fail() {
    echo "pokey install: $*" >&2
    exit 1
}

case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) fail "this installer is for Linux and macOS; on Windows use install.ps1" ;;
esac
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "no Pokey build for $(uname -m) yet" ;;
esac
command -v curl >/dev/null 2>&1 || fail "needs curl"
if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
    fail "needs sha256sum or shasum"
fi

asset="pokey-$os-$arch"
if [ -n "${POKEY_VERSION:-}" ]; then
    url="https://github.com/$REPO/releases/download/$POKEY_VERSION/$asset"
else
    url="https://github.com/$REPO/releases/latest/download/$asset"
fi
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

if [ -n "${POKEY_FILE:-}" ]; then
    cp "$POKEY_FILE" "$tmp/pokey" || fail "cannot read $POKEY_FILE"
else
    echo "Downloading $asset${POKEY_VERSION:+ ($POKEY_VERSION)}..."
    curl -fsSL "$url" -o "$tmp/pokey" ||
        fail "could not download $url (no internet, or no Pokey release published yet: see https://github.com/$REPO/releases)"
    curl -fsSL "$url.sha256" -o "$tmp/pokey.sha256" || fail "checksum download failed"
    expected="$(cut -d ' ' -f 1 "$tmp/pokey.sha256")"
    actual="$(sha256 "$tmp/pokey")"
    [ "$expected" = "$actual" ] || fail "checksum mismatch, not installing"
fi

# A running Pokey would carry on with the old version: stop it (it brings
# lent windows home first) and start the new one once installed.
was_running=
if command -v pgrep >/dev/null 2>&1 && pgrep -x -u "$(id -u)" pokey >/dev/null 2>&1; then
    was_running=1
    echo "Stopping the running Pokey to update it..."
    pkill -TERM -x -u "$(id -u)" pokey 2>/dev/null || true
    i=0
    while pgrep -x -u "$(id -u)" pokey >/dev/null 2>&1 && [ "$i" -lt 120 ]; do
        sleep 0.1
        i=$((i + 1))
    done
    # Still there after longer than it ever takes: it's frozen (0.14.1 and
    # older could), and the new one would wait for it in vain.
    if [ "$i" -ge 120 ]; then
        pkill -KILL -x -u "$(id -u)" pokey 2>/dev/null || true
    fi
fi

SIGN_NAME="Pokey Local Signing"
# Pokey's own keychain, holding only that certificate. Its password sits in
# a file only you can read, so signing (now and at every update) never
# stops to ask.
SIGN_KEYCHAIN="$HOME/Library/Keychains/pokey-signing.keychain-db"
SIGN_PASS="$HOME/Library/Application Support/pokey/signing-keychain-password"

# Makes a code-signing certificate for Pokey, once. It never leaves this
# Mac and only signs Pokey.
make_identity() {
    if [ -f "$SIGN_KEYCHAIN" ] && [ -s "$SIGN_PASS" ] &&
        security find-certificate -c "$SIGN_NAME" "$SIGN_KEYCHAIN" >/dev/null 2>&1; then
        return 0
    fi
    [ -x /usr/bin/openssl ] || return 1
    rm -f "$SIGN_KEYCHAIN"
    mkdir -p "$(dirname "$SIGN_PASS")"
    (umask 077 && /usr/bin/openssl rand -hex 24 >"$SIGN_PASS") || return 1
    pass="$(cat "$SIGN_PASS")"
    security create-keychain -p "$pass" "$SIGN_KEYCHAIN" >/dev/null 2>&1 || return 1
    security set-keychain-settings "$SIGN_KEYCHAIN" >/dev/null 2>&1 || true
    security unlock-keychain -p "$pass" "$SIGN_KEYCHAIN" >/dev/null 2>&1 || return 1
    d="$tmp/sign"
    mkdir -p "$d"
    cat >"$d/cert.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $SIGN_NAME
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$d/cert.cnf" \
        -keyout "$d/key.pem" -out "$d/cert.pem" >/dev/null 2>&1 || return 1
    /usr/bin/openssl pkcs12 -export -inkey "$d/key.pem" -in "$d/cert.pem" -name "$SIGN_NAME" \
        -passout "pass:$pass" -out "$d/id.p12" >/dev/null 2>&1 || return 1
    security import "$d/id.p12" -k "$SIGN_KEYCHAIN" -P "$pass" -T /usr/bin/codesign >/dev/null 2>&1 || return 1
    rm -f "$d/key.pem" "$d/id.p12"
    # Let codesign use the key without asking.
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pass" "$SIGN_KEYCHAIN" >/dev/null 2>&1 || return 1
    echo "Made a \"$SIGN_NAME\" certificate for Pokey on this Mac."
}

# codesign only signs with a certificate macOS trusts for code signing.
# Trusting Pokey's (yours only, for code signing) takes your password once:
# macOS asks in a window. Gives up after two minutes (POKEY_TRUST_WAIT
# seconds) rather than hang.
trust_identity() {
    trusted() {
        security find-identity -v -p codesigning "$SIGN_KEYCHAIN" 2>/dev/null |
            grep -qF "\"$SIGN_NAME\""
    }
    trusted && return 0
    security find-certificate -c "$SIGN_NAME" -p "$SIGN_KEYCHAIN" >"$tmp/sign-cert.pem" 2>/dev/null || return 1
    echo "macOS may ask for your password now: it's to trust the certificate that signs Pokey on this Mac."
    security add-trusted-cert -r trustRoot -p codeSign -k "$SIGN_KEYCHAIN" "$tmp/sign-cert.pem" >"$tmp/trust.log" 2>&1 &
    truster=$!
    (sleep "${POKEY_TRUST_WAIT:-120}" && kill "$truster" 2>/dev/null) &
    watchdog=$!
    status=0
    wait "$truster" || status=$?
    kill "$watchdog" 2>/dev/null || true
    wait "$watchdog" 2>/dev/null || true
    if [ "$status" -eq 0 ] && trusted; then
        return 0
    fi
    echo "macOS didn't trust the certificate: $(tail -n 1 "$tmp/trust.log" 2>/dev/null)" >&2
    return 1
}

# codesign finds an identity only in a keychain on the user's search list,
# even when told the keychain with --keychain ("no identity found"). Puts
# Pokey's keychain on it, after the ones already there.
search_keychain() {
    current="$(security list-keychains -d user 2>/dev/null | sed 's/^[[:space:]]*"//; s/"[[:space:]]*$//')"
    printf '%s\n' "$current" | grep -qxF "$SIGN_KEYCHAIN" && return 0
    set --
    while IFS= read -r k; do
        [ -n "$k" ] && set -- "$@" "$k"
    done <<EOF
$current
EOF
    security list-keychains -d user -s "$@" "$SIGN_KEYCHAIN" >/dev/null 2>&1
}

# Signs the app with that certificate, giving up after a minute rather than
# hanging the install. By name first, then by its SHA-1 hash.
sign_app() {
    security unlock-keychain -p "$(cat "$SIGN_PASS")" "$SIGN_KEYCHAIN" >/dev/null 2>&1 || return 1
    search_keychain || true
    hash="$(security find-identity -p codesigning "$SIGN_KEYCHAIN" 2>/dev/null |
        awk -v name="\"$SIGN_NAME\"" 'index($0, name) { print $2; exit }')"
    for identity in "$SIGN_NAME" $hash; do
        codesign --force --keychain "$SIGN_KEYCHAIN" --sign "$identity" "$1" >"$tmp/codesign.log" 2>&1 &
        signer=$!
        (sleep 60 && kill "$signer" 2>/dev/null) &
        watchdog=$!
        status=0
        wait "$signer" || status=$?
        kill "$watchdog" 2>/dev/null || true
        wait "$watchdog" 2>/dev/null || true
        if [ "$status" -eq 0 ] && codesign --verify "$1" >/dev/null 2>&1; then
            return 0
        fi
    done
    echo "Could not sign with \"$SIGN_NAME\": $(tail -n 1 "$tmp/codesign.log" 2>/dev/null)" >&2
    return 1
}

if [ "$os" = macos ]; then
    APP="${POKEY_APP_DIR:-$HOME/Applications}/Pokey.app"
    mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$BIN_DIR"
    cp "$tmp/pokey" "$APP/Contents/MacOS/.pokey.new"
    chmod 755 "$APP/Contents/MacOS/.pokey.new"
    mv -f "$APP/Contents/MacOS/.pokey.new" "$APP/Contents/MacOS/pokey"
    version="$("$APP/Contents/MacOS/pokey" --version 2>/dev/null | cut -d ' ' -f 2)"
    cat >"$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Pokey</string>
    <key>CFBundleDisplayName</key><string>Pokey</string>
    <key>CFBundleIdentifier</key><string>io.github.randomdevtom.pokey</string>
    <key>CFBundleExecutable</key><string>pokey</string>
    <key>CFBundleIconFile</key><string>pokey</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${version:-0}</string>
    <key>CFBundleVersion</key><string>${version:-0}</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
    # The icon, made from the release's picture with the tools macOS has.
    if curl -fsSL "https://github.com/$REPO/releases/latest/download/pokey.png" -o "$tmp/pokey.png" 2>/dev/null &&
        command -v iconutil >/dev/null 2>&1; then
        mkdir -p "$tmp/pokey.iconset"
        for size in 16 32 128; do
            sips -z "$size" "$size" "$tmp/pokey.png" --out "$tmp/pokey.iconset/icon_${size}x${size}.png" >/dev/null 2>&1 || true
            double=$((size * 2))
            sips -z "$double" "$double" "$tmp/pokey.png" --out "$tmp/pokey.iconset/icon_${size}x${size}@2x.png" >/dev/null 2>&1 || true
        done
        iconutil -c icns "$tmp/pokey.iconset" -o "$APP/Contents/Resources/pokey.icns" 2>/dev/null || true
    fi
    # Sign the app as a whole with a certificate made on this Mac, once, so
    # macOS knows every later version as the same Pokey and keeps what you
    # allowed it. Without one, sign "ad hoc" (permissions may need allowing
    # again after updates).
    if make_identity && trust_identity && sign_app "$APP"; then
        echo "Signed Pokey with this Mac's \"$SIGN_NAME\" certificate."
    else
        codesign --force --sign - "$APP" >/dev/null 2>&1 || true
    fi
    ln -sf "$APP/Contents/MacOS/pokey" "$BIN_DIR/pokey"
    echo "Installed Pokey to $APP"
    if [ -n "$was_running" ]; then
        open "$APP" --args --hidden --replace
        echo "Restarted Pokey with the new version."
    else
        open "$APP"
        echo "Pokey is open. macOS will ask to allow it a few things (Accessibility, Input Monitoring, Screen Recording); the Pokey window says which."
    fi
    exit 0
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
X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2
X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input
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
