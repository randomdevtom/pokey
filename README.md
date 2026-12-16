<img src="assets/pokey-256.png" alt="" width="96" align="right">

# Pokey

**Friends in a row, one shared desktop.**

Pokey links your computer with your friends' over the internet so each machine acts as an extra screen for the others, even across different operating systems. Move your mouse off the edge of your screen and it lands on theirs. Send a window across and it opens on their side. It's a fun way to collaborate (and to annoy each other).

You live on a **street**: as many friends as you like, on your left and your right, in the order you choose. Your cursor walks down your street one screen at a time, or jumps straight to any door you click. Everyone arranges their own street.

> **Status:** early development, but it works: pairing, visits, the bubble, flicks, the gun and lending windows (from Hyprland, Windows and macOS) are all in. See [docs/DESIGN.md](docs/DESIGN.md) for the full design.

**Platforms:** Linux (Wayland: Hyprland, and Sway), Windows and macOS (new, still untested on a real Mac: tell us how it goes).

## Install

**Linux** (x86_64 or ARM64) and **macOS** (Apple Silicon or Intel):

```sh
curl -fsSL https://raw.githubusercontent.com/randomdevtom/pokey/main/install.sh | sh
```

**Windows** (PowerShell):

```powershell
irm https://raw.githubusercontent.com/randomdevtom/pokey/main/install.ps1 | iex
```

They download the latest release, check its SHA-256 checksum and install for your user only, with no admin rights. Pokey goes into your app launcher, Start menu or `~/Applications`, and onto your `PATH`. Run the same command again to update: a running Pokey is stopped (bringing lent windows home) and started again on the new version.

To uninstall:
- Linux: `rm ~/.local/bin/pokey ~/.local/share/applications/pokey.desktop`
- Windows: `Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\Pokey", "$([Environment]::GetFolderPath('Programs'))\Pokey.lnk"`
- macOS: `rm -r ~/Applications/Pokey.app ~/.local/bin/pokey`

Your settings stay in `~/.config/pokey`, `%APPDATA%\pokey` or `~/Library/Application Support/pokey`, next to `pokey.log`.

**On Linux**, Pokey works best on Hyprland and Sway. On KDE Plasma, GNOME and other Wayland desktops your cursor can cross and Pokey can move the pointer for visitors (the desktop may ask once for permission), but nothing tells Pokey where your pointer is, so it isn't remembered around a visitor's click. On KDE there's no screen preview yet; on GNOME Pokey can't draw on the screen, so visitors don't see their cursor. X11 isn't supported yet.

**On macOS**, Pokey needs your OK for three things, under System Settings, Privacy & Security: **Accessibility** (so visitors can click and type), **Input Monitoring** (so your cursor can cross) and **Screen Recording** (for the bubble). macOS asks the first time; the Pokey window lists what's still missing, with a button to each page. The keys are `Ctrl+Option` instead of `Ctrl+Alt`. The installer signs Pokey with a certificate it makes on your Mac, so these stick across updates; the first install asks for your password once, to let macOS trust that certificate. (Skip that, and macOS may ask for the permissions again after an update.) Lending a window from a Mac moves it just past the right end of your displays while it's away; Pokey needs Accessibility and Screen Recording for that. Pokey sits in the menu bar.

After that, Pokey **updates itself**: it checks for a new release when it starts and every 5 minutes, checks the download against the release's checksum, and restarts into it when nothing is going on (no visit, no lent windows, no file on its way). Everyone in a row needs the same version, so leave this on: when a neighbor turns out to be newer, Pokey checks for it within minutes; it can be turned off under **You**. `pokey update` installs the latest release right away. (Pokey 0.2.0 and older can't update themselves: run the install command once more.)

## Try it

Pokey is in early development. Today you can pair, open your doors, move your cursor onto your friend's screen (with a bubble showing what's there), click and type there, flick a visitor out with `Ctrl+Alt+Q`, pull a gun with `Ctrl+Alt+G`, and lend a window with `Ctrl+Alt+S`.

Lending a window works from Hyprland and Windows (there the window waits off-screen while it's away). Windows can only be lent while both doors are open.

Cursor sharing works on Hyprland, Sway, Windows and macOS. On Sway, Pokey can't tell where your pointer is, so a crossing starts from the middle of the edge and the gun at home isn't there. On KDE, GNOME and other Wayland desktops, see the note under Install. On X11 Pokey pairs and connects, but nothing crosses yet.

Run `pokey` (or open it from your launcher) and the Pokey window opens on your street: your front door in the middle, your friends' doors on either side, and a **+** at each end to add a door (drag the street sideways when it doesn't fit). One of you clicks **Get a code** and reads it out; the other types it in and clicks **Join**. After that, open your door whenever you want visits: it lights up, and the path to a neighbor whose door is open lights up too. Closing the window keeps Pokey running in the tray (Linux); click the tray icon to bring it back.

No friend around? `pokey --fake-friend` runs against a simulated one: it visits your screen every 15 seconds while your door is open, you can visit its made-up screen, and it lends you a made-up window 10 seconds after your door opens (again 45 seconds after you close it).

Other ways to run it:

- `pokey --hidden` starts in the tray, without the window. **Start Pokey when you log in** (under You) sets that up for you on Windows and on desktops that run `~/.config/autostart` (GNOME, KDE, uwsm sessions); on plain Hyprland, run `pokey --hidden` from your config instead.
- `pokey --headless` has no window or tray: type `open`, `close`, `keep`, `forget` or `quit` in the terminal.
- `pokey pair`, `pokey join <code>`, `pokey status` and `pokey forget` do the same from the command line.
- `pokey flick` flicks your visitor out and `pokey lend` lends the window you're using. On Hyprland and Sway, Pokey binds `Ctrl+Alt+Q`, `Ctrl+Alt+S` and `Ctrl+Alt+G` while it runs.
- `pokey bring-back` brings your lent windows home; `pokey door open` and `pokey door close` work the door.
- On Linux, copy `packaging/linux/pokey.desktop` to `~/.local/share/applications/` to get Pokey in your app launcher.

Set `RUST_LOG=pokey=debug` for more logs.

## How it works

1. Both of you open Pokey.
2. On your street, click the **+** at the end where they should go, then **Pair someone new**. One of you clicks **Get a code** and reads out a short code (like `7-guitar-ocean`); the other types it in. You only do this once per friend.
3. When you want visits, open the **door** in the Pokey window or from the tray icon. Each computer then works as an extra screen for the other, positioned to the side like a normal dual-monitor setup.

The connection is peer-to-peer and end-to-end encrypted.

## Features

### Cross the border with your cursor

- Move your mouse past the edge of your screen and it becomes a **visitor** on your friend's computer.
- While you visit, a preview **bubble** on your own screen shows your friend's whole screen, shrunk, with your cursor on it.
- Keep going past their far edge and you walk on to the next friend on **your** street (if that door is open too), whatever their own street looks like. You come in on the side that faces you. The bubble follows you.
- Or **click any door** on your street, however far along: Pokey takes your pointer straight onto that screen. `pokey go left` goes to the friend next door.
- Press `Ctrl+Alt+Q`, or `Esc` three times quickly, to snap your cursor back to your own computer. If your friend's computer stops answering, your cursor comes home by itself after a few seconds.
- Turn on **Whole screen** and their screen fills yours instead of the bubble: H.264 video at 540p (960×540), smooth rather than sharp: up to 60 fps if the owner's computer keeps up.

### Act on the other computer

- Click, drag, scroll and type on your friend's machine.
- Your visitor shows up there in your own color, separate from their cursor, so it's always clear whose pointer is whose.

### Pull a gun

- While you visit, press `Ctrl+Alt+G` and a little pointer holding a pistol steps out beside yours, and your pointer becomes a crosshair. Move the mouse to aim (the gun always points at the crosshair) and walk the gunman around with `W`, `A`, `S` and `D` (those keys don't type while the gun is out). Rounds land on the crosshair, a few pixels off each time. Clicks shoot instead of clicking: the gun kicks, a muzzle flash and shockwave, sparks, debris, smoke and a spent casing fly, the whole screen shakes, a cracked-glass hole stays in your friend's screen, and both computers go bang. Holes fade after 10 seconds.
- Press `Ctrl+Alt+G` again for an AK-47: it fires ten rounds a second while you hold the button, climbing and spreading as it goes (30 to a magazine: let go and pull again).
- Again for a pump shotgun (six pellets, spread wide), again for a sniper rifle (one heavy round, then a second to work the bolt), then once more to put the gun away.
- The **Gun shop** in Settings picks which guns `Ctrl+Alt+G` goes through.
- The owner can turn **Allow effects** off in the Pokey window; then shots do nothing on their screen.

### Battle mode

- Turn on **Battle mode** in Settings. It counts with a neighbor who has it on too.
- Pointers have 100 health. A pistol round takes 20, an AK round 10; a shot hits a pointer within 30 px.
- Visiting, you shoot at the owner's real pointer: your view marks it with a red ring, and both health bars show at the top.
- At zero, a visitor's pointer goes home and can't come back for 5 seconds; the owner's drops to the bottom of the screen and can't shoot for 5 seconds. A skull marks the spot.
- No flicking in battle: `Ctrl+Alt+Q` only brings you home.

### Your own gun

- At home, press `Ctrl+Alt+G` to pull your own gun (pistol, AK, away): a little gunman follows your pointer and aims at it, and your left button fires it instead of clicking, on your own screen, battle mode or not. Rounds land where your pointer is. Hyprland, Windows and macOS. It goes away by itself after two minutes without a shot.

### Friends and parties

- Your street holds any number of friends. **Drag a door** along it to move it; **right-click** a door for their card, with **Take off the street**. The **+** at each end adds a friend who isn't on it yet, or pairs someone new.
- The **Friends** tab lists everyone you've paired with: put each one on your left, your right or off the street, keep them out, or forget them.
- **Start a party** and share its code (or `pokey party start`, then `pokey status`). Anyone with the code joins (`pokey party join <code>`), friends of friends too; friends see a **Join their party** button.
- A party is a shared street in a circle, in the host's order: half the circle sits on your right, half on your left, and walking keeps going round. The host can reorder or remove people; the host's battle switch counts for everyone. Up to 8.

### Flick out intruders

- The owner of a computer can press `Ctrl+Alt+Q` to **flick** the visitor out at any time.
- The flick plays an animation of a finger flicking the cursor back home, and the visitor has to wait 10 seconds before coming back.

### Lend windows

- Press `Ctrl+Alt+S`, or drag the window off your screen past a neighbor's open door (Hyprland), and it appears on their computer as a real window there.
- Visiting, press `Ctrl+Alt+S` to take the window under your pointer home with you (the owner can turn **Visitors can take windows** off).
- It keeps running on your computer; your friend sees a live stream and can click and type into it freely.
- Every lent window always has a highlight border in its owner's color, so you can tell it apart from your own windows.
- If your friend resizes it, your window resizes to match.
- Closing it sends it back. It never closes the app. It also comes home when you click **Bring back**, when either door closes, or when you disconnect.
- **Pass it on:** a borrowed window has a bar with **Pass to …** and **Give back** buttons. Press `Ctrl+Alt+S` on it to hand it on down the row (or back, at the end of the row). Closing a passed window hands it back one step.

### Share files

- Drop a file on the Pokey window: with one friend online it goes straight to them, otherwise pick who gets it. Or click **Send a file…**, or run `pokey send <file>` (`--edge left` or `--edge right` when you have two neighbors).
- They take it right away, into the temporary folder (`/tmp/pokey` on Linux, `%TEMP%\pokey` on Windows, emptied when the computer restarts), exactly the size that was offered.
- With **Take files right away** off (under Settings), they see "Sam sent you photo.png (2 MB)" with **Accept** and **Decline** instead; nothing moves until they accept, and accepted files go to `Downloads/Pokey`. They can also **Pass it on** to the next neighbor down the row; if they decline, it comes back to you to decide again.

## Consent and control

Pokey gives another person access to your computer, so control stays with the owner:

- Nothing connects without a pairing code both of you agree on.
- The door is closed every time Pokey starts, so no visits until you open it. If you'd rather stay always connected, turn on **Keep door open** and the door stays as you left it.
- The owner can flick a visitor out at any moment with one key.
- Lent windows are always highlighted, so they can't pass for your own.

## Roadmap

- [x] Public GitHub repository
- [x] Pairing, connection and door
- [x] Cursor crossing, remote clicks and typing, preview bubble
- [x] Flick hotkey and finger animation
- [x] Lending windows from Hyprland, with highlight border (`Ctrl+Alt+S`)
- [x] Gun cursor, bullet holes and Allow effects (`Ctrl+Alt+G`)
- [x] Row mode: a neighbor on each side, cursors walk down the row, windows passed hand to hand
- [x] A street of any length, in your own order: walk it or click any door
- [x] File sharing, passed down the row
- [x] Start at login, desktop notifications for file offers
- [x] macOS build, installer and app (needs testing on a real Mac)
- [x] Lending windows from Windows
- [x] Lending windows from macOS
- [x] Tray icon on Windows, menu bar icon on macOS
- [x] Drag a window off the screen to lend it (Hyprland)
- [x] Friends list and parties
- [x] Battle mode
- [x] Windows `.exe` build
- [x] Easy one-step install script
- [x] Logo

## Building from source

```sh
cargo build --release
./target/release/pokey
```

Releases are built by CI when a `v*` tag is pushed (`.github/workflows/release.yml`).

## Contributing

The project is just getting started. Ideas, issues and pull requests are welcome. Read [docs/DESIGN.md](docs/DESIGN.md) first.

## License

[GPL-3.0-or-later](LICENSE).
