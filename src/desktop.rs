//! The local desktop: its bounds, and where the real pointer is.
//!
//! Hyprland and Sway are reached through their IPC sockets; Windows through Win32; macOS
//! through CoreGraphics (where desktop coordinates are points from the
//! top-left of the main display, the same as CoreGraphics'). The
//! fake desktop backs `--fake-friend`, so the simulated friend never touches
//! the real pointer.

use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};

use crate::config::Edge;

/// A rectangle in desktop (logical pixel) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    /// The smallest rectangle containing `self` and `other`.
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// How far along `edge` the point is, from 0 (top or left) to 1.
    pub fn along(&self, edge: Edge, x: f64, y: f64) -> f64 {
        let t = match edge {
            Edge::Left | Edge::Right => (y - self.y) / self.h,
            Edge::Top | Edge::Bottom => (x - self.x) / self.w,
        };
        t.clamp(0.0, 1.0)
    }

    /// The point just inside `edge` at fraction `along`.
    pub fn point_on(&self, edge: Edge, along: f64) -> (f64, f64) {
        let along = along.clamp(0.0, 1.0);
        match edge {
            Edge::Left => (self.x + 1.0, self.y + along * (self.h - 1.0)),
            Edge::Right => (self.right() - 2.0, self.y + along * (self.h - 1.0)),
            Edge::Top => (self.x + along * (self.w - 1.0), self.y + 1.0),
            Edge::Bottom => (self.x + along * (self.w - 1.0), self.bottom() - 2.0),
        }
    }

    /// Whether the point has gone past `edge` (out of the desktop on that side).
    pub fn is_past(&self, edge: Edge, x: f64, y: f64) -> bool {
        match edge {
            Edge::Left => x < self.x,
            Edge::Right => x >= self.right(),
            Edge::Top => y < self.y,
            Edge::Bottom => y >= self.bottom(),
        }
    }

    /// Clamps the point into the desktop.
    pub fn clamp(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x.clamp(self.x, self.right() - 1.0),
            y.clamp(self.y, self.bottom() - 1.0),
        )
    }
}

/// Access to the local desktop.
pub trait Desktop: Send + Sync {
    /// Bounding box of all monitors.
    fn bounds(&self) -> Result<Rect>;
    /// Each monitor (the whole desktop if that's all a system can tell).
    fn monitors(&self) -> Result<Vec<Rect>> {
        Ok(vec![self.bounds()?])
    }
    /// The real pointer position.
    fn cursor(&self) -> Result<(f64, f64)>;
    /// Moves the real pointer.
    fn warp(&self, x: f64, y: f64) -> Result<()>;
}

/// The desktop of this computer.
pub fn native() -> Result<Arc<dyn Desktop>> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(sway) = sway::Sway::connect() {
            return Ok(Arc::new(sway));
        }
        if let Ok(hyprland) = hyprland::Hyprland::connect() {
            return Ok(Arc::new(hyprland));
        }
        // KDE, GNOME and the rest: no way to ask where the pointer is, but
        // the screens are known and the pointer can be moved.
        Ok(Arc::new(wayland::Wayland::connect().map_err(|e| {
            anyhow::anyhow!("cursor sharing on Linux needs a Wayland desktop: {e:#}")
        })?))
    }
    #[cfg(windows)]
    {
        Ok(Arc::new(windows::Windows))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Arc::new(macos::Mac))
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        bail!("cursor sharing is not supported on this system yet")
    }
}

/// Where Pokey's hidden monitor for lent windows sits: far from any real
/// monitor, so the owner's cursor can never wander onto it.
pub const PARKING_X: f64 = 20000.0;

/// A desktop where cursor sharing is unavailable; visitors are sent home.
#[derive(Debug)]
pub struct Unsupported(pub String);

impl Desktop for Unsupported {
    fn bounds(&self) -> Result<Rect> {
        bail!("{}", self.0)
    }

    fn cursor(&self) -> Result<(f64, f64)> {
        bail!("{}", self.0)
    }

    fn warp(&self, _: f64, _: f64) -> Result<()> {
        bail!("{}", self.0)
    }
}

/// An imaginary 1920×1080 desktop, for the simulated friend.
#[derive(Debug)]
pub struct FakeDesktop {
    cursor: Mutex<(f64, f64)>,
}

impl FakeDesktop {
    pub const BOUNDS: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };
}

impl Default for FakeDesktop {
    fn default() -> Self {
        FakeDesktop {
            cursor: Mutex::new((960.0, 540.0)),
        }
    }
}

impl Desktop for FakeDesktop {
    fn bounds(&self) -> Result<Rect> {
        Ok(Self::BOUNDS)
    }

    fn cursor(&self) -> Result<(f64, f64)> {
        Ok(*self.cursor.lock().expect("fake cursor"))
    }

    fn warp(&self, x: f64, y: f64) -> Result<()> {
        *self.cursor.lock().expect("fake cursor") = (x, y);
        Ok(())
    }
}

/// Any Wayland desktop without its own way to talk to Pokey (KDE, GNOME
/// and others): the monitors come from the compositor's outputs, and the
/// pointer is moved with emulated input (pushed into the top-left corner,
/// then on by the distance). Where the pointer is can't be asked, except
/// on KDE, where KWin tells (and the pointer moves straight to a spot).
#[cfg(target_os = "linux")]
pub mod wayland {
    use std::sync::{Mutex, mpsc};

    use smithay_client_toolkit::{
        delegate_output, delegate_registry,
        output::{OutputHandler, OutputState},
        reexports::client::{
            Connection, EventQueue, QueueHandle,
            globals::{GlobalList, registry_queue_init},
            protocol::wl_output,
        },
        registry::{ProvidesRegistryState, RegistryState},
        registry_handlers,
    };

    use super::*;
    use crate::{protocol::Input, visit::Emulator};

    type Move = ((f64, f64), mpsc::Sender<Result<()>>);

    pub struct Wayland {
        outputs: Mutex<(EventQueue<State>, State)>,
        mover: mpsc::Sender<Move>,
        /// KDE: moves straight to a spot (and KWin tells where it is).
        kde: Option<Mutex<crate::kde::FakeInput>>,
    }

    struct State {
        registry: RegistryState,
        outputs: OutputState,
    }

    impl Wayland {
        pub fn connect() -> Result<Wayland> {
            let conn = Connection::connect_to_env()?;
            let (globals, mut queue): (GlobalList, EventQueue<State>) = registry_queue_init(&conn)?;
            let qh = queue.handle();
            let mut state = State {
                registry: RegistryState::new(&globals),
                outputs: OutputState::new(&globals, &qh),
            };
            queue.roundtrip(&mut state)?;
            queue.roundtrip(&mut state)?;
            let (mover, jobs) = mpsc::channel::<Move>();
            std::thread::Builder::new()
                .name("pokey-pointer".into())
                .spawn(move || {
                    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    let mut emulator = Emulator::native();
                    for ((dx, dy), reply) in jobs {
                        let moved = runtime.block_on(emulator.apply(Input::Motion { dx, dy }));
                        let _ = reply.send(moved);
                    }
                })?;
            let kde = match crate::kde::FakeInput::connect() {
                Ok(input) => Some(Mutex::new(input)),
                Err(e) => {
                    if crate::kde::running() {
                        tracing::warn!("KDE: {e:#}");
                    }
                    None
                }
            };
            let desktop = Wayland {
                outputs: Mutex::new((queue, state)),
                mover,
                kde,
            };
            desktop.bounds()?;
            Ok(desktop)
        }

        fn push(&self, dx: f64, dy: f64) -> Result<()> {
            let (reply, answer) = mpsc::channel();
            self.mover
                .send(((dx, dy), reply))
                .map_err(|_| anyhow::anyhow!("moving the pointer stopped"))?;
            answer
                .recv_timeout(std::time::Duration::from_secs(2))
                .map_err(|_| anyhow::anyhow!("moving the pointer took too long"))?
        }
    }

    impl Desktop for Wayland {
        fn bounds(&self) -> Result<Rect> {
            self.monitors()?
                .into_iter()
                .reduce(|a, b| a.union(&b))
                .ok_or_else(|| anyhow::anyhow!("the compositor lists no screens"))
        }

        fn monitors(&self) -> Result<Vec<Rect>> {
            let mut guard = self
                .outputs
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?;
            let (queue, state) = &mut *guard;
            // Reads the socket too: just dispatching what was read before
            // never saw a monitor come or go.
            queue.roundtrip(state)?;
            Ok(state
                .outputs
                .outputs()
                .filter_map(|output| {
                    let info = state.outputs.info(&output)?;
                    let (x, y) = info.logical_position?;
                    let (w, h) = info.logical_size?;
                    Some(Rect {
                        x: x as f64,
                        y: y as f64,
                        w: w as f64,
                        h: h as f64,
                    })
                })
                .collect())
        }

        fn cursor(&self) -> Result<(f64, f64)> {
            if crate::kde::running() {
                return crate::kde::cursor();
            }
            bail!("this desktop doesn't tell where the pointer is")
        }

        fn warp(&self, x: f64, y: f64) -> Result<()> {
            if let Some(kde) = &self.kde {
                return kde
                    .lock()
                    .map_err(|_| anyhow::anyhow!("poisoned"))?
                    .move_to(x, y);
            }
            let bounds = self.bounds()?;
            // Into the corner (the desktop stops it there), then out by
            // the distance.
            self.push(-(bounds.w + bounds.h) * 2.0, -(bounds.w + bounds.h) * 2.0)?;
            self.push(x - bounds.x, y - bounds.y)
        }
    }

    impl OutputHandler for State {
        fn output_state(&mut self) -> &mut OutputState {
            &mut self.outputs
        }
        fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
        fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        }
        fn output_destroyed(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: wl_output::WlOutput,
        ) {
        }
    }

    impl ProvidesRegistryState for State {
        fn registry(&mut self) -> &mut RegistryState {
            &mut self.registry
        }
        registry_handlers![OutputState];
    }

    delegate_output!(State);
    delegate_registry!(State);
}

#[cfg(target_os = "linux")]
pub mod hyprland {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        path::PathBuf,
    };

    use anyhow::Context;

    use super::*;

    /// Hyprland's IPC socket (`hyprctl` speaks the same protocol).
    pub struct Hyprland {
        socket: PathBuf,
    }

    /// How long Hyprland may take to answer: the thread that asks may be
    /// holding the mouse.
    const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

    impl Hyprland {
        pub fn connect() -> Result<Self> {
            let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
                .context("cursor sharing on Linux needs Hyprland for now")?;
            let runtime = std::env::var("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
            let socket = PathBuf::from(runtime)
                .join("hypr")
                .join(signature)
                .join(".socket.sock");
            let hyprland = Hyprland { socket };
            hyprland.request("j/version")?;
            Ok(hyprland)
        }

        pub(crate) fn request(&self, command: &str) -> Result<String> {
            let mut stream = UnixStream::connect(&self.socket)
                .with_context(|| format!("connecting to Hyprland at {}", self.socket.display()))?;
            stream.set_read_timeout(Some(ANSWER_WAIT))?;
            stream.set_write_timeout(Some(ANSWER_WAIT))?;
            stream.write_all(command.as_bytes())?;
            let mut reply = String::new();
            stream.read_to_string(&mut reply)?;
            Ok(reply)
        }

        /// Binds `keys` (like `CTRL ALT`, `Q`) to run `command`, replacing an
        /// earlier bind with the same `description`. Works with the Lua
        /// config (0.57+) and the older hyprlang one; lasts until Hyprland
        /// reloads its config.
        pub fn bind(&self, keys: (&str, &str), description: &str, command: &str) -> Result<()> {
            let binds = self.json("j/binds")?;
            let ours = binds
                .as_array()
                .is_some_and(|b| b.iter().any(|b| b["description"] == description));
            if ours {
                self.unbind(keys)?;
            }
            let (mods, key) = keys;
            let lua_keys = format!("{} + {key}", mods.replace(' ', " + "));
            let lua = format!(
                "hl.bind({}, hl.dsp.exec_cmd({}), {{ description = {} }})",
                lua_string(&lua_keys),
                lua_string(command),
                lua_string(description),
            );
            let reply = self.request(&format!("eval {lua}"))?;
            if reply.trim() == "ok" {
                return Ok(());
            }
            let reply = self.request(&format!(
                "keyword bindd {mods}, {key}, {description}, exec, {command}"
            ))?;
            if reply.trim() != "ok" {
                bail!("Hyprland refused the key binding: {reply}");
            }
            Ok(())
        }

        /// Turns Hyprland's open and move animations off for Pokey's overlay
        /// layers (namespaces `pokey-…`): a bullet hole or a burst that
        /// slides in from the corner looks broken. Lasts until Hyprland
        /// reloads its config.
        pub fn still_overlays(&self) -> Result<()> {
            let reply = self.request(
                "eval hl.layer_rule({ name = \"pokey-overlays\", match = { namespace = \"pokey-.*\" }, no_anim = true })",
            )?;
            if reply.trim() == "ok" {
                return Ok(());
            }
            // The hyprlang config, newer and older rule syntax.
            for rule in [
                "keyword layerrule no_anim on, match:namespace ^(pokey-.*)$",
                "keyword layerrule noanim, ^(pokey-.*)$",
            ] {
                if self.request(rule)?.trim() == "ok" {
                    return Ok(());
                }
            }
            bail!("Hyprland refused the no-animation layer rule: {reply}")
        }

        /// Removes the bind on `keys`.
        pub fn unbind(&self, (mods, key): (&str, &str)) -> Result<()> {
            let lua_keys = format!("{} + {key}", mods.replace(' ', " + "));
            let reply = self.request(&format!("eval hl.unbind({})", lua_string(&lua_keys)))?;
            if reply.trim() == "ok" {
                return Ok(());
            }
            let reply = self.request(&format!("keyword unbind {mods}, {key}"))?;
            if reply.trim() != "ok" {
                bail!("Hyprland refused to remove the key binding: {reply}");
            }
            Ok(())
        }

        pub(crate) fn json(&self, command: &str) -> Result<serde_json::Value> {
            let reply = self.request(command)?;
            serde_json::from_str(&reply)
                .with_context(|| format!("unexpected reply to {command}: {reply}"))
        }
    }

    pub(crate) fn lua_string(text: &str) -> String {
        format!("{:?}", text)
    }

    fn number(value: &serde_json::Value, key: &str) -> Result<f64> {
        value[key]
            .as_f64()
            .with_context(|| format!("missing {key} in Hyprland reply"))
    }

    impl Desktop for Hyprland {
        fn bounds(&self) -> Result<Rect> {
            self.monitors()?
                .into_iter()
                .reduce(|a, b| a.union(&b))
                .context("Hyprland reports no monitors")
        }

        fn monitors(&self) -> Result<Vec<Rect>> {
            let monitors = self.json("j/monitors")?;
            let mut rects = Vec::new();
            for monitor in monitors.as_array().context("monitors is not a list")? {
                // Pokey's hidden monitor for lent windows is not part of the desktop.
                if number(monitor, "x")? >= PARKING_X {
                    continue;
                }
                let scale = number(monitor, "scale")?.max(0.1);
                let (mut w, mut h) = (
                    number(monitor, "width")? / scale,
                    number(monitor, "height")? / scale,
                );
                if monitor["transform"].as_i64().unwrap_or(0) % 2 == 1 {
                    std::mem::swap(&mut w, &mut h);
                }
                let rect = Rect {
                    x: number(monitor, "x")?,
                    y: number(monitor, "y")?,
                    w,
                    h,
                };
                rects.push(rect);
            }
            Ok(rects)
        }

        fn cursor(&self) -> Result<(f64, f64)> {
            let pos = self.json("j/cursorpos")?;
            Ok((number(&pos, "x")?, number(&pos, "y")?))
        }

        /// Moves the cursor: the Lua dispatcher first (Hyprland 0.57+), then
        /// the older `movecursor`.
        fn warp(&self, x: f64, y: f64) -> Result<()> {
            let (x, y) = (x.round() as i64, y.round() as i64);
            let reply = self.request(&format!(
                "dispatch hl.dsp.cursor.move({{ x = {x}, y = {y} }})"
            ))?;
            if reply.trim() == "ok" {
                return Ok(());
            }
            let reply = self.request(&format!("dispatch movecursor {x} {y}"))?;
            if reply.trim() != "ok" {
                bail!("Hyprland refused to move the cursor: {reply}");
            }
            Ok(())
        }
    }
}

/// Sway (and other i3-compatible wlroots compositors) through its IPC
/// socket. Sway never says where the pointer is, so [`Desktop::cursor`]
/// fails there and Pokey uses the middle of an edge instead.
#[cfg(target_os = "linux")]
pub mod sway {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        path::PathBuf,
    };

    use anyhow::Context;

    use super::*;

    const MAGIC: &[u8] = b"i3-ipc";
    const RUN_COMMAND: u32 = 0;
    const GET_OUTPUTS: u32 = 3;
    const GET_VERSION: u32 = 7;
    /// How long Sway may take to answer: the thread that asks may be
    /// holding the mouse.
    const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

    pub struct Sway {
        socket: PathBuf,
    }

    impl Sway {
        pub fn connect() -> Result<Self> {
            let socket = std::env::var_os("SWAYSOCK")
                .map(PathBuf::from)
                .context("not running under Sway")?;
            let sway = Sway { socket };
            sway.request(GET_VERSION, "")?;
            Ok(sway)
        }

        fn request(&self, kind: u32, payload: &str) -> Result<serde_json::Value> {
            let mut stream = UnixStream::connect(&self.socket)
                .with_context(|| format!("connecting to Sway at {}", self.socket.display()))?;
            stream.set_read_timeout(Some(ANSWER_WAIT))?;
            stream.set_write_timeout(Some(ANSWER_WAIT))?;
            let mut message = MAGIC.to_vec();
            message.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
            message.extend_from_slice(&kind.to_ne_bytes());
            message.extend_from_slice(payload.as_bytes());
            stream.write_all(&message)?;
            let mut header = [0u8; 14];
            stream.read_exact(&mut header)?;
            if &header[..6] != MAGIC {
                bail!("Sway sent something that isn't i3-ipc");
            }
            let len = u32::from_ne_bytes(header[6..10].try_into().expect("4 bytes")) as usize;
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body)?;
            serde_json::from_slice(&body).context("Sway's reply isn't JSON")
        }

        /// Runs a Sway command; fails if Sway refuses it.
        pub fn command(&self, command: &str) -> Result<()> {
            let reply = self.request(RUN_COMMAND, command)?;
            let results = reply.as_array().context("Sway's reply isn't a list")?;
            for result in results {
                if result["success"].as_bool() != Some(true) {
                    bail!(
                        "Sway refused {command}: {}",
                        result["error"].as_str().unwrap_or("no reason given")
                    );
                }
            }
            Ok(())
        }

        /// Binds `keys` (like `CTRL ALT`, `Q`) to run `command`.
        pub fn bind(&self, (mods, key): (&str, &str), command: &str) -> Result<()> {
            let combo = sway_keys(mods, key);
            self.command(&format!("bindsym --no-repeat {combo} exec {command}"))
        }

        pub fn unbind(&self, (mods, key): (&str, &str)) -> Result<()> {
            self.command(&format!("unbindsym {}", sway_keys(mods, key)))
        }
    }

    /// `CTRL ALT`, `Q` → `Ctrl+Mod1+q`.
    fn sway_keys(mods: &str, key: &str) -> String {
        let mut parts: Vec<String> = mods
            .split_whitespace()
            .map(|m| match m {
                "CTRL" => "Ctrl".to_string(),
                "ALT" => "Mod1".to_string(),
                "SHIFT" => "Shift".to_string(),
                "SUPER" => "Mod4".to_string(),
                other => other.to_string(),
            })
            .collect();
        parts.push(key.to_lowercase());
        parts.join("+")
    }

    impl Desktop for Sway {
        fn bounds(&self) -> Result<Rect> {
            self.monitors()?
                .into_iter()
                .reduce(|a, b| a.union(&b))
                .context("Sway reports no outputs")
        }

        fn monitors(&self) -> Result<Vec<Rect>> {
            let outputs = self.request(GET_OUTPUTS, "")?;
            let mut rects = Vec::new();
            for output in outputs.as_array().context("outputs is not a list")? {
                if output["active"].as_bool() != Some(true) {
                    continue;
                }
                let rect = &output["rect"];
                let number = |key: &str| {
                    rect[key]
                        .as_f64()
                        .with_context(|| format!("missing {key} in Sway's output"))
                };
                rects.push(Rect {
                    x: number("x")?,
                    y: number("y")?,
                    w: number("width")?,
                    h: number("height")?,
                });
            }
            Ok(rects)
        }

        fn cursor(&self) -> Result<(f64, f64)> {
            bail!("Sway doesn't tell where the pointer is")
        }

        fn warp(&self, x: f64, y: f64) -> Result<()> {
            self.command(&format!(
                "seat * cursor set {} {}",
                x.round() as i64,
                y.round() as i64
            ))
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn keys_are_spelled_sways_way() {
            assert_eq!(super::sway_keys("CTRL ALT", "Q"), "Ctrl+Mod1+q");
        }
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::{
        Foundation::POINT,
        UI::WindowsAndMessaging::{
            GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos,
        },
    };

    use super::*;

    pub struct Windows;

    impl Desktop for Windows {
        fn bounds(&self) -> Result<Rect> {
            // SAFETY: plain Win32 queries without pointers.
            let (x, y, w, h) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            if w <= 0 || h <= 0 {
                bail!("could not read the screen size");
            }
            Ok(Rect {
                x: x as f64,
                y: y as f64,
                w: w as f64,
                h: h as f64,
            })
        }

        fn cursor(&self) -> Result<(f64, f64)> {
            let mut point = POINT { x: 0, y: 0 };
            // SAFETY: `point` is a valid out pointer for the call.
            if unsafe { GetCursorPos(&mut point) } == 0 {
                bail!("could not read the cursor position");
            }
            Ok((point.x as f64, point.y as f64))
        }

        fn warp(&self, x: f64, y: f64) -> Result<()> {
            // SAFETY: plain Win32 call without pointers.
            if unsafe { SetCursorPos(x.round() as i32, y.round() as i32) } == 0 {
                bail!("could not move the cursor");
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::Context;
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{
        CGAssociateMouseAndMouseCursorPosition, CGDirectDisplayID, CGDisplayBounds, CGError,
        CGEvent, CGGetActiveDisplayList, CGWarpMouseCursorPosition,
    };

    use super::*;

    pub struct Mac;

    /// Each active display, in CoreGraphics global coordinates.
    pub fn displays() -> Result<Vec<Rect>> {
        let mut ids: [CGDirectDisplayID; 16] = [0; 16];
        let mut count = 0u32;
        // SAFETY: both pointers are valid for the sizes given.
        let error =
            unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if error != CGError::Success || count == 0 {
            bail!("could not list the displays ({error:?})");
        }
        Ok(ids[..count as usize]
            .iter()
            .map(|&id| {
                let bounds = CGDisplayBounds(id);
                Rect {
                    x: bounds.origin.x,
                    y: bounds.origin.y,
                    w: bounds.size.width,
                    h: bounds.size.height,
                }
            })
            .collect())
    }

    impl Desktop for Mac {
        fn bounds(&self) -> Result<Rect> {
            let displays = displays()?;
            Ok(displays[1..]
                .iter()
                .fold(displays[0], |all, display| all.union(display)))
        }

        fn monitors(&self) -> Result<Vec<Rect>> {
            displays()
        }

        fn cursor(&self) -> Result<(f64, f64)> {
            let event = CGEvent::new(None).context("could not read the cursor position")?;
            let point = CGEvent::location(Some(&event));
            Ok((point.x, point.y))
        }

        fn warp(&self, x: f64, y: f64) -> Result<()> {
            let error = CGWarpMouseCursorPosition(CGPoint { x, y });
            // Warping holds the pointer still for a moment; let the mouse
            // move it again straight away.
            let _ = CGAssociateMouseAndMouseCursorPosition(true);
            if error != CGError::Success {
                bail!("could not move the cursor ({error:?})");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 500.0,
    };

    #[test]
    fn landing_is_proportional_along_the_edge() {
        assert_eq!(SCREEN.along(Edge::Right, 999.0, 250.0), 0.5);
        let (x, y) = FakeDesktop::BOUNDS.point_on(Edge::Left, 0.5);
        assert_eq!(x, 1.0);
        assert!((y - 539.5).abs() < 1e-9);
        assert!(FakeDesktop::BOUNDS.contains(x, y));
    }

    #[test]
    fn crossing_back_is_detected_only_on_that_edge() {
        assert!(SCREEN.is_past(Edge::Left, -1.0, 10.0));
        assert!(!SCREEN.is_past(Edge::Left, 1001.0, 10.0));
        assert!(SCREEN.is_past(Edge::Right, 1000.0, 10.0));
        assert!(SCREEN.is_past(Edge::Top, 10.0, -0.5));
        assert!(SCREEN.is_past(Edge::Bottom, 10.0, 500.0));
        assert_eq!(SCREEN.clamp(-5.0, 900.0), (0.0, 499.0));
    }

    #[test]
    fn union_covers_both_monitors() {
        let right = Rect {
            x: 1000.0,
            y: -100.0,
            w: 800.0,
            h: 600.0,
        };
        assert_eq!(
            SCREEN.union(&right),
            Rect {
                x: 0.0,
                y: -100.0,
                w: 1800.0,
                h: 600.0
            }
        );
    }
}
