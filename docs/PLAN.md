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

## Shipping

Test versions only (`pokey update --test`; auto-update ignores them). Nothing becomes a
normal release until it has been tried between two real computers.
