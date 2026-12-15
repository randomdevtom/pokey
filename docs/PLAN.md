# Plan: make it work, then grow

Agreed 2026-12-14 after a round of "nothing works" reports.

## Pass 1: the basics, on Linux, Windows and macOS

No new features until these work.

1. Fixes
   - Visitor clicks and typing on Hyprland 0.57 (Lua dispatcher for cursor moves).
   - macOS can't cross at all (fresh install, all permissions granted: a bug in the macOS code).
   - Pulling out the gun crashes the app (on the computer being shot at).
2. Full-screen visit: while visiting, your whole screen shows your friend's screen.
   Half resolution, 10–15 fps, today's JPEG frames. Settings switch
   "Show their whole screen when I visit", on by default; off brings back the small box.
3. macOS signing: Pokey signs itself with a certificate made once at install,
   so macOS keeps its permissions across updates.
4. Problems shown in the window, in plain words with a button to fix them, on all systems.
5. Neighbors' logs: your Pokey can fetch a connected neighbor's log.
6. End-to-end tests on GitHub's Windows, macOS and Linux machines: two Pokeys cross,
   show the full-screen view, click, type, shoot. Report what is verified and what isn't.

## Pass 2

1. A circle of friends: pair with any number of friends, arrange their doors in your own
   order by dragging. The row is a circle (the ends join). Your cursor walks across screens
   to reach friends further along. Offline friends are skipped; a closed door blocks.
   Each friend arranges their own circle.
2. Drag a file past the edge onto a friend's screen: saved to their Downloads, shown as an
   icon where you let go. No "Accept?" (their door is open, or you couldn't be there).
3. Drag a window past the edge to lend it; `Ctrl+Alt+S` stays as the Hyprland backup if needed.
4. More Linux desktops: Sway and other wlroots desktops, KDE Plasma, GNOME, X11.

## Pass 3: play (asked 2026-12-14; design calls made by Claude when asked to stop the questions)

1. **Battle mode** (built 2026-12-15, on the `battle` branch until Pass 1 is tried). A switch in Settings; it counts with a neighbor only when both have it on
   (in a party, the host's switch sets everyone's).
   - Pointers have health, 100 each. The owner's Pokey keeps score for both during a visit.
     A pistol round does 20, an AK round 10. A shot hits a pointer within 30 px.
   - The visitor shoots at the owner's real pointer, which their view marks.
   - The owner pulls a gun at home with `Ctrl+Alt+G` (pistol, AK, put away). While it's out
     the owner's screen is a range: clicks shoot instead of reaching apps, the cursor is the
     gun. Linux and Windows first; macOS later. (Hyprland: Pokey binds the left button to
     `pokey trigger down|up` while the gun is out; Windows: a low-level mouse hook that lets
     injected clicks through. The gun goes away after 2 minutes without a shot, so the button
     is never lost.)
   - A pointer at zero: the visitor's goes home and can't come back for 5 s; the owner's
     drops to the bottom of the screen and can't shoot for 5 s. A skull marks the spot.
     Health comes back full after that.
   - No flicking in battle: `Ctrl+Alt+Q` only brings you home.
   - Both screens show both health bars while someone is visiting.
2. **Gun shop.** Coins for hits (5) and knock-outs (50) in battle. A Shop tab sells guns: the
   pistol is free; AK-47, shotgun, sniper and rocket launcher cost coins. `Ctrl+Alt+G` cycles
   through the guns you own. Coins and guns live in your own config (it's a game between
   friends; nobody checks).
3. **Steal a window.** While visiting, `Ctrl+Alt+S` takes the window under your cursor to your
   own screen: the owner's Pokey lends it to you (their door is open, or you couldn't be
   there). It goes home when you close it, or when they bring windows back.
4. **Friends list and parties.** Pair with anyone, any number: a plain list of friends with
   who's online; nobody has a fixed side. Start a party: it has a join code (anyone with the
   code can join) and your online friends see it with a Join button. Members sit in a
   circle in join order; the host can reorder and remove people. Your two circle neighbors
   are your left and right edges, so everything else (walking, passing windows and files)
   works as before. Leave the party and you're on your own screen. Your door still decides
   whether anyone in the party can visit you; a closed door blocks the walk.

## Shipping

Test versions only (`pokey update --test`; auto-update ignores them). Nothing becomes a
normal release until it has been tried between two real computers.
