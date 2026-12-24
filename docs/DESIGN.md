# Pokey design

This document records the decisions made before development started (December 2026). It describes what Pokey v1 will do and why. When a decision changes, update this file in the same change.

## Glossary

| Term | Meaning |
| --- | --- |
| **Owner** | The person whose computer it is. |
| **Friend** | The one paired peer. v1 supports a single friend. |
| **Door** | Whether the owner currently allows visits and lent windows. Closed on every launch unless **Keep door open** is on. |
| **Visitor** | The friend's cursor while it is on the owner's computer. Drawn as a colored overlay. |
| **Bubble** | The live preview, shown on your own screen, of the area around your visitor on the friend's computer. |
| **Eject key** | `Ctrl+Alt+Q`. Brings your visitor home, or flicks a visitor off your computer. |
| **Flick** | Kicking a visitor out, with the finger animation. |
| **Lend** | Sending one of your windows to the friend's computer. |
| **Lent window** | A window running on its owner's computer, shown on the friend's computer as a proxy window. |
| **Proxy window** | The native window on the friend's side that displays a lent window's stream. |

## Scope

- **Platforms:** Linux (Wayland, Hyprland first) and Windows; macOS added later by request (see macOS below).
- **Language:** Rust, a single binary, no web UI.
- **License:** GPL-3.0-or-later. This is required because Pokey uses lan-mouse's `input-capture` crate, which is GPL-3.0.
- **Peers:** exactly one paired friend in v1. Store friends as a list so more can be added later without migrating data.
- **Ambition:** a fun open-source project. End-to-end encryption, explicit pairing and the door. No code signing.
- **Auto-update** (added later, by request): Pokey checks `github.com/<repo>/releases/latest` at start (after 30 s) and every 6 h, downloads its platform's asset with `curl` (Linux desktops and Windows 10+ ship it), verifies it against the release's `.sha256`, and swaps it in (Linux: rename over the running binary; Windows: move the running `.exe` aside to `pokey.exe.old`, removed on the next start). It restarts into the new version once idle (no visit, no visitor, no lent, borrowed or passed-through windows, no visitor passing through, no file on its way, no pairing), starting hidden in the tray if there is one. Development builds and binaries under a `target/` folder never update. The checksum guards against broken downloads, not a compromised release: the trust is the same as the install one-liner's. Turn it off with **Update automatically** in the You card. The protocol version is checked at hello; a mismatch is shown in the friend card ("runs an older/newer Pokey"), and the one that's behind checks for an update right away (at most every 5 minutes) instead of waiting for the next 6-hourly check.

## Networking

- The two computers are on **different networks over the internet**. A shared LAN is the easy special case.
- Transport is **iroh** (QUIC). It connects peer to peer, hole-punching through NAT. n0's public relays are used only for discovery, and as a fallback relay when a direct path is impossible. Traffic is end-to-end encrypted either way.
- v1 uses n0's free public relays. If they become unreliable, self-host `iroh-relay`.

### Pairing

- One side clicks **Pair** and gets a **magic-wormhole** code like `7-guitar-ocean`. The friend types it in.
- The wormhole runs SPAKE2 (mutual authentication from the short code) and exchanges iroh EndpointIds, then iroh connects directly.
- The mailbox is the public magic-wormhole server. The `magic-wormhole` crate is EUPL-1.2, which is compatible with GPL-3.0.
- Hidden fallback: copy and paste a full iroh ticket (about 120 characters) if the mailbox server is down.
- The pairing is **remembered**: the friend's EndpointId is stored. Both apps reconnect automatically whenever they are both running. **Forget friend** deletes the pairing.

### Door

- By default the door is **closed on every launch**. The owner opens it from the tray.
- **Keep door open** (setting, off by default): the door remembers its last state across launches, so a door left open stays open after a restart. Combined with the remembered pairing, both computers stay paired, connected and open to each other whenever Pokey runs. The settings window warns that the friend can then use the computer while the owner is away.
- While it is closed, no visitor can enter and no window can be lent to this computer.
- Closing the door ejects any visitor and sends every lent window home.

## Screen layout

- Whoever pairs picks the edge the friend sits on (default **right**). The friend gets the mirror image (you are on their left). Changing the edge on one side mirrors it on the other.
- With several monitors, the edge is the outer edge of the whole desktop's bounding box. The visitor lands on whichever of the friend's monitors touches the opposite edge.
- The landing position is **proportional** along the edge. Leaving at 30% of your height lands at 30% of theirs.

## Visitor (remote cursor)

The two peers are **symmetric**: each app is both host and guest, and both people can visit each other at the same time.

### Capture (your side, while you visit)

- Uses lan-mouse's `input-capture` crate:
  - On Hyprland, 1-pixel layer-shell surfaces on the edges, plus pointer constraints, relative pointer and keyboard-shortcuts-inhibit.
  - On Windows, `WH_MOUSE_LL` / `WH_KEYBOARD_LL` hooks.
- While you are visiting, all local input is captured and forwarded, so detecting the eject key there is trivial.
- **Safety:** a hung Pokey would keep the mouse, and its own ways home would hang with it. A watchdog thread (`src/watchdog.rs`) restarts Pokey when the capture stops moving for about 10 seconds while it holds the mouse, or the main loop for about 30: the system frees the mouse when the hung process ends. It counts its own looks, not the time, so a computer that slept isn't taken for a hang.

### Emulation (owner's side)

- The visitor is a **separate colored overlay cursor**. The owner keeps their own real pointer.
- **Clicks and scrolls:** warp the real pointer to the visitor's position, inject the click, then warp it back.
- **Drags:** while any visitor button is down, the real pointer follows the visitor. If the owner moves the mouse, the pointer snaps back to the visitor. The pointer is released when the button is released.
  - **Safety:** auto-release the button if the connection drops or the visitor sends nothing for more than about 2 seconds.
- **Keyboard:** keys go to whichever window has focus (focus is shared, and a visitor click sets it). Keys are sent as **physical scancodes** and interpreted with the owner's layout. Shortcuts work; different layouts produce wrong characters (for example `ç` arrives as `;`). A hybrid text-plus-scancode mode is on the roadmap.
- Pokey writes its own emulation, because lan-mouse's crate injects relative motion and Pokey needs absolute warps:
  - On Hyprland, `zwlr_virtual_pointer_v1` `motion_absolute` and `zwp_virtual_keyboard_v1`.
  - On Windows, `SendInput`.
- **Hover** effects do not trigger for the visitor. This is a known and accepted limitation.

### Colors

- Each person picks a color when pairing. Their visitor and the border of their lent windows use that color on the friend's screen.

### Bubble

- The owner's side captures a **480×300 crop at 1:1 scale** around the visitor at about **15 fps**, encodes each frame as JPEG and streams it to the visitor's side. It targets under 1 Mbps.
- It is shown on the visitor's own screen, anchored at the edge they crossed.
- Capture:
  - On Hyprland, `wlr-screencopy` directly (no portal dialog; the open door is the consent).
  - On Windows, Windows.Graphics.Capture.
- Roadmap: a whole-screen minimap next to the crop.

### Eject key and flick

- The single context-dependent key is **`Ctrl+Alt+Q`**, configurable:
  - Pressed while your visitor is on the friend's computer, it brings you home.
  - Pressed while a visitor is on your computer, it **flicks** them out.
  - Pressed again with no visitor present, it sends all lent windows on your computer home.
- Registering the key:
  - On Windows, `RegisterHotKey`.
  - On Hyprland, Pokey adds a bind at runtime through Hyprland's IPC (`hyprctl eval` with the Lua config, `keyword` with the older one) that runs `pokey flick`; that reaches the running Pokey through `$XDG_RUNTIME_DIR/pokey.sock`. The bind is replaced if a stale one exists and removed on exit. Nothing to add to the config.
  - While you are visiting, your keyboard is captured, so the visiting side sees the key itself.
- **Flick animation:** a cartoon finger slides in and flicks the visitor cursor, which flies off over the edge. It plays on the owner's screen.
- **Cooldown:** after a flick, the edge stays closed to that visitor for **10 seconds**; their window says they were flicked out. To block them for longer, close the door.
- A cursor already resting on the edge when the edge starts watching does not cross; you have to move into it.

## Lending windows

### Model

- The window keeps running on its owner's computer. Its pixels are streamed to the friend and the friend's input is sent back.
- On the friend's side it is a **real native proxy window**, managed by the friend's window manager: tiled on Hyprland, a normal top-level window on Windows. The highlight border is drawn **inside** the proxy, in the lender's color.
- The original **disappears** from the owner's screen. It is moved, not mirrored.
- **Size sync:** when the proxy is resized (for example by Hyprland tiling), the real window is resized to match. Windows that refuse to resize (fixed-size dialogs) fall back to scaling or letterboxing in the proxy.

### Lending

- **`Ctrl+Alt+S`** lends the focused window. It works on every platform.
- **Drag past the edge:** on Windows, detect it with `SetWinEventHook` (`EVENT_SYSTEM_MOVESIZESTART` / `END`) plus the cursor position. On Hyprland, only if the spike shows it can be detected.

### Coming home

- The friend closes the proxy (close button or `killactive`): the window **returns home**. The friend can never close the owner's app.
- The friend's eject key, pressed with no visitor present, sends all lent windows home.
- The owner chooses **Bring windows back** in the tray.
- Disconnecting, closing the door or quitting either app sends windows home. They return to their original position and size.

### Risk and spike

Injecting input into a window that is **hidden** on its owner's computer is unproven on both platforms:
- Hyprland: special workspace, `hyprland-toplevel-export`.
- Windows: off-screen window, `PostMessage` vs `SendInput`.

Before phase 4, build a throwaway spike on both platforms: capture and control a window that is not visible at home. Its result decides the hiding strategy, and also whether drag-to-lend works on Hyprland.

**Hyprland spike result (2026-12-11, Hyprland 0.57.2, Lua config): works.**
- Hiding: a **headless output** (`hyprctl output create headless`) placed far from the real monitors (x = 20000), so the owner's cursor can never wander onto it. A monitor rule must exist *before* the output is created (rules don't apply to an existing output), so Pokey adds `hl.monitor({ output = "HEADLESS-<next>", mode = ..., position = "20000x0" })` through `hyprctl eval`, then creates it. Users' configs may disable headless outputs (nwg-displays writes such a rule); the runtime rule overrides it.
- A window opened or moved there (`exec_cmd(..., { workspace = "<n> silent" })`, or a silent move) keeps rendering normally; the owner's focus doesn't move.
- Capture: screencopy of that output (or region) shows the window, readable.
- Keys: `hl.dsp.send_shortcut({ mods = "", key = "h", window = "address:0x..." })` types into the hidden window **without focusing it** (`send_key_state` exists for press/release). Needs a scancode → key-name mapping.
- Clicks: not tried yet; planned as the visitor's click-warp (warp onto the headless output, click, warp back), which moves focus briefly.
- Pokey's desktop bounds must leave the headless output out, or the edge math breaks.
- Caveat: Hyprland won't remove a *disabled* output (`output remove` says not found); only remove outputs Pokey enabled.

Windows: not spiked yet (no local Windows machine); try with the friend.

## The row (group mode)

Decided 2026-12-12; replaces "one friend" from the first interview.

- **Everyone sits in a row.** Each person has at most a left and a right neighbor and pairs only with them. A row can be as long as people like; nobody needs to know everyone.
- **One door for everyone**, plus a **block** switch per friend that keeps just them out.
- **Cursors walk the row:** crossing your neighbor's far edge takes you on to *their* neighbor. The neighbor relays (your input and the far screen's bubble frames go through them).
- **Windows travel the row:** `Ctrl+Alt+S` lends the focused window to the nearer open neighbor (`pokey lend --edge left|right` picks one). A borrowed window has a bar with **Pass to …** / **Give back**; `Ctrl+Alt+S` on it passes it on away from whoever lent it, or gives it back at the end of the row. Each hop relays frames and input (passed windows use ids with the top bit set). Closing it hands it back one step; an owner or holder leaving sends it home or back. (Built instead of the "Ctrl+Alt+S then ←/→" prompt: a bar is easier to discover, and needs no keyboard grab.)
- **Relaying a visitor:** the host passes input on and sends replies back; `Relayed` tells the next owner who the visitor really is, `Returning` says where they crossed back. One cursor per neighbor at a time: my own cursor can't cross to the neighbor I'm passing a visitor to, and nobody is passed on while I'm out visiting.
- **The window shows the row** as a street: everyone gets a door, in order, your neighbors next to you and whoever sits past them further along ("3 doors away"), drawn open or shut as their door is. When they don't all fit, the street pans (drag, scroll, or the arrow tabs at its ends, which say how many more doors lie that way); it starts with you in the middle. Each neighbor tells the other who sits past them, with their door state (`Beyond`), capped at 16 and cut where the row loops back; in a row that has become a circle, each person still shows once.
- Edges are left and right only from now on.

## Gun and effects

- **Gun cursor** (off by default): `Ctrl+Alt+G` cycles the visitor's cursor: pistol, AK-47, arrow again. While it's a gun, a click **shoots** instead of clicking. The pistol fires once a click; the AK fires every 100 ms while the button is held (the owner's side runs the trigger), climbing 5 px and spreading a little each round, at most 30 rounds a pull.
- **A shot** on the owner's screen: the gun kicks (turns up and back, then settles), a burst plays (muzzle flash, glow, shockwave ring, sparks, tossed debris, smoke, the spent casing), the screen around the hit jolts (a grabbed copy of that patch shown shaking for a moment, its edges faded into the real screen), and a cracked-glass hole stays 8 s, then fades over 2 s. The AK's are smaller: no ring, fewer sparks, a weak jolt every third round. All drawn in software (`src/visit/fx.rs`), shown through the overlay.
- On Hyprland, Pokey adds a layer rule (`no_anim` for namespaces `pokey-.*`) at start, or every overlay would slide in from the corner and trail behind when moved.
- **Allow effects** (owner's toggle, on by default): with it off, shots do nothing on that screen (no hole, no bang, no click either: the visitor's gun is shown as the arrow).
- The pistol is a picture (`assets/gun.png`, baked into `assets/gun.rgba`), the AK one drawn for Pokey (`assets/ak47.svg`, baked into `assets/ak47.rgba`), both outlined in the visitor's color. The muzzle is the hotspot; the hole lands there.
- Releases still go through while the gun is out, so a drag started before it came out ends properly. The gun stays out across visits until switched off.
- The bang plays on both computers, through the system's own sound player (`pw-play`/`paplay` on Linux, `PlaySound` on Windows); no audio library.

## Files

- **Send:** drop a file on the Pokey window and pick a neighbor, or `pokey send <file>` (`--edge left|right` with two neighbors). (iced reports a drop without a position, so the drop opens a "send it to whom?" prompt instead of targeting a seat.)
- **Receive:** "Sam sent you photo.png (2 MB)" with **Accept** / **Decline**; accepted files go to `Downloads/Pokey` (`POKEY_FILES_DIR` overrides). A new offer opens the Pokey window.
- Files can be handed on down the row like windows: **Pass to …** forwards the offer, then the chunks. A refusal further down brings the offer back to the one who passed it.
- Transport: 16 KB chunks on the existing message stream, at most 512 KB ahead of what the receiver has written, so input stays responsive. "Sent" means on the receiver's disk (written to a hidden part file, renamed at the end, never over an existing file).
- Names from neighbors are sanitized (no folders, hidden files or reserved Windows names).
- **Block switch:** each neighbor can be kept out individually: they see the door closed, are sent home, get their windows back, and their offers are declined automatically.

## Preview, take two

The bubble now shows the friend's **whole screen, shrunk** (about a third of my screen's width, their screen's shape), with my cursor marked on it. Readable text was traded for seeing everything.

## UI

- **Window** (iced, `src/ui.rs`), run as an iced daemon so closing the window does not quit:
  - **Door card**: a big open/close button, and **Keep door open** with a warning while it is on.
  - **Friend card** when paired: name, color, connected/offline, their door, the edge picker (mirrored on the friend's side), and forget (with confirmation).
  - **Pairing card** when not paired: choose the friend's edge and **Get a code** (shown large, with copy), or type the friend's code and **Join**.
  - **You card**: name and color (8 swatches).
- **Tray icon** (StatusNotifierItem on Linux, shown by waybar):
  - left click or **Open Pokey** shows the window
  - also: status, door, keep door open, forget friend, quit
  - without a tray (or on Windows for now), closing the window quits Pokey
- `--hidden` starts in the tray only. `--headless` has no window or tray, just terminal commands.
- Only one Pokey runs per config directory (a lock file); a second launch exits with a message.
- Everything else is overlays:
  - On Hyprland, layer-shell surfaces via `smithay-client-toolkit`, click-through using an empty input region.
  - On Windows, layered, transparent, topmost, no-activate windows.

## macOS

Added after the first releases. Built and tested in CI on `macos-latest`; nobody has run it on a real Mac yet.

- **Cursor and keys:** lan-mouse's `input-capture` (an event tap) and `input-emulation` (posted `CGEvent`s) both have macOS backends, picked when no backend is named. Desktop coordinates are CoreGraphics' global ones: points from the top-left of the main display. Monitors come from `CGGetActiveDisplayList`/`CGDisplayBounds`, the pointer from `CGEventGetLocation`, and the click jump uses `CGWarpMouseCursorPosition` (then reattaches the mouse, which warping holds still for a moment).
- **Bubble:** `CGWindowListCreateImage` at nominal resolution (a point a pixel). It's deprecated in favour of ScreenCaptureKit, which only delivers frames asynchronously; the old call still works and is one line.
- **Overlays:** one borderless, transparent, click-through `NSWindow` per picture at screen-saver level, on all Spaces and over full-screen apps. AppKit only allows that on the main thread, which iced owns, so overlay commands go through the main dispatch queue. Without the window (`--headless`) nothing drains that queue: no overlays, no hotkeys.
- **Keys:** `Ctrl+Option+Q/S/G`, registered with `global-hotkey` (Carbon hotkeys, no permission needed), also on the main thread.
- **Permissions:** Accessibility (posting events), Input Monitoring (the event tap) and Screen Recording. Pokey asks once at start (`CGRequest…Access`), and the window lists what's missing with a button to each System Settings page, rechecked when the window gets focus.
- **Install:** `install.sh` builds `~/Applications/Pokey.app` around the release binary (Info.plist, an icon made with `sips`/`iconutil`), signs it, links `~/.local/bin/pokey` to it and opens it. Signing uses a certificate made on that Mac at the first install (`openssl`, kept in Pokey's own keychain whose password sits in a file only the user can read), so every later version is the same app to macOS and keeps its permissions. `codesign` only uses a certificate macOS trusts for code signing, so the installer trusts it once (`security add-trusted-cert -p codeSign`, user domain: macOS asks for the password in a window). The updater signs again with it after swapping the binary. If any of this fails (no password given, no window to ask in), the app is signed ad hoc, whose signature changes with every build: then macOS may ask for the permissions again after an update.
- **Start at login:** a launch agent, `~/Library/LaunchAgents/io.github.randomdevtom.pokey.plist`.
- **Not yet:** lending windows from a Mac (borrowing works: the proxy is an iced window), a menu bar icon (closing the window minimizes it).

## Known limitations

- Windows: `SendInput` cannot reach elevated windows unless Pokey is elevated too (UIPI), and nothing can reach the secure desktop (UAC prompts, lock screen).
- Windows: a low-level hook is silently removed if its callback exceeds `LowLevelHooksTimeout`, so hook callbacks must never block.
- Hyprland: needs Hyprland 0.56 or later and xdg-desktop-portal-hyprland 1.4.1 or later for portal-based features.
- Keyboard layout mismatch (see Visitor > Keyboard).

## Build order

1. **Pairing and connection:** wormhole code, iroh connection, remembered friend, tray, door.
2. **Visitor:** edge crossing, overlay cursor, clicks, drags, typing, bubble, eject key.
3. **Flick:** animation and cooldown.
4. **Lending windows:** spike first, then proxy windows, size sync, coming home.
5. **Distribution:** Windows `.exe` release, one-step install script, logo.

## Status

Phase 4 (lending windows) is built for lending from Hyprland and receiving anywhere:
- Owner side (`src/lend.rs`): `Ctrl+Alt+S` parks the focused window on `POKEY-PARK`, a headless monitor at x = 20000 that Pokey creates when needed and removes when nothing is parked. Windows sit 160 px in from its edges, clear of bars. Frames are captured there (screencopy), keys go in with `send_shortcut` and `code:<evdev + 8>` without moving focus, clicks borrow the pointer, and the proxy's size is applied with an exact resize. Parked windows are listed in `parked.json` (config folder) with where they came from; if Pokey dies without bringing them home (killed, crashed), the next start puts them back and removes the hidden monitor. SIGTERM and SIGHUP quit properly, like Ctrl+C. Windows hidden inside the window they started (Hyprland swallowing) travel with it and are left alone.
- Friend side (`src/ui/proxy.rs`): one iced window per lent window, the picture inside a border in the owner's color; pointer positions travel as fractions of the picture, keys as evdev codes.
- Messages: `Lend`, `LendFrame`/`LendFrameAck`, `LendInput`, `LendResize`, `LendReturn` (friend → owner: give it back) and `LendEnded` (owner → friend: it's home). Lent-window ids are per owner, so the two directions never share an id space.
- Frames dropped on the way no longer stall a stream: unacknowledged frames are forgotten after 1 s (bubble too).
- Tested live: parking, resizing, typing into a parked window, returning it; the proxy against the fake friend (picture, border, resize sync, closing sends it home).
- Not yet: lending from Windows (it refuses with a log line), drag-to-lend, clicks on a parked window are not tested live.

Phases 2 and 3 (visitor, bubble, flick) are built:
- Capture: lan-mouse's `input-capture`, vendored in `vendor/input-capture` with a fix for the libwayland backend that iced/winit switch on (see `vendor/input-capture/POKEY.md`).
- Overlay: layer-shell surfaces on Hyprland, layered windows on Windows, drawing the visitor arrow, the bubble and the finger from the same sprites (`src/visit/overlay.rs`).
- Bubble: wlr-screencopy region capture (Hyprland) or GDI (Windows), JPEG, acknowledged frames (`src/visit/bubble.rs`, `src/visit/screen.rs`).
- Tested live on Hyprland against the fake friend: crossing, crossing back, the bubble both ways, the flick and its cooldown. Windows is only checked by CI so far.

Phase 1:
- Pairing from the window (or `pokey pair` / `pokey join <code>`). A running Pokey also notices pairing done on the command line within 2 seconds.
- The link: one QUIC connection kept alive with backoff, strangers rejected. Hello, door, profile (name and color) and edge messages (`src/protocol.rs`).
- Door with **Keep door open**.
- The window and the Linux tray icon.

Still missing:
- Windows tray icon (on Windows, closing the window quits Pokey).
- Logo: `assets/pokey.svg`, rendered to `pokey-256.png` (launcher, README), `pokey.ico` (embedded in the Windows .exe by `build.rs`) and `pokey-64.rgba` (window and tray icon; greyed while the door is closed).

## Development and testing

- **`pokey --fake-friend`:** a simulated peer running in-process on the developer's own machine, with a fake screen and fake input. It is the daily development loop.
- Windows is covered by CI (build, clippy, tests on `windows-latest`) and by real sessions with the friend. There is no local Windows VM.
- CI runs on every push for Linux and Windows: `fmt`, `clippy -D warnings`, `test` and a release build, with the binaries uploaded as artifacts.
