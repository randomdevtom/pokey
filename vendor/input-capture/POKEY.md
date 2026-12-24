# input-capture (vendored)

Copy of [input-capture 0.4.0](https://crates.io/crates/input-capture) from
[lan-mouse](https://github.com/feschber/lan-mouse), GPL-3.0-or-later.

Changed by Pokey (2026-12-11): `src/layer_shell.rs` reads the Wayland socket
once per wake-up and polls it for more data, instead of reading until a read
fails with `WouldBlock`. With the libwayland backend (enabled by iced/winit in
the same program) that never happens, and the capture thread spun forever.

Also: `CaptureEvent::Released`, sent by the layer-shell backend when the
compositor ends a grab on its own (the pointer leaves the capture surface),
so the app knows the capture is over. Upstream only logged it.

Also (2026-12-18): no `unwrap()` on the focused window in the pointer
handlers and `grab`. A click or scroll that arrives just after the pointer
left the capture surface (common when clicking fast while crossing, as with
the gun) found no focused window and panicked the capture thread; it is now
dropped.

Also (2026-12-24), after mice that stayed stuck at the edge:

- `layer_shell.rs`: removing a client ends the grab through its window, and
  ending a grab always drops the pointer lock (upstream kept it when no window
  had focus). Releasing also drops crossings still queued.
- `layer_shell.rs`: the edge windows are remade only when an output really
  changed, never during a grab, also when an output goes away, and a pointer
  already resting on the edge doesn't count as crossing it. A closed layer
  surface ends its grab. Late news of a removed output no longer panics.
- `layer_shell.rs`: one pointer and one keyboard per seat, kept when a device
  is plugged in.
- `windows.rs`, `windows/event_thread.rs`: the mouse hook never waits (waiting
  there stops the mouse everywhere); a crossing nobody can hear of doesn't take
  the mouse; room for 4096 events instead of 10, as a dropped release left a
  button or key held on the other side.
- `libei.rs`: a capture dropped without `terminate` (it hung or broke) closes its
  session, which frees the mouse, instead of panicking.
- `macos.rs`: the desktop's bounds shrink again when a display goes away.
- `lib.rs`: an event for a position without clients is skipped instead of
  returning `Pending` without a wake-up.
