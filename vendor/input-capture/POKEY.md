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
