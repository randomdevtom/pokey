//! Click-through pictures drawn above everything: the visitor's cursor on
//! the owner's screen, and the bubble on the visitor's.
//!
//! On Hyprland each monitor gets one small layer-shell surface per picture,
//! on the overlay layer, placed with margins; they ignore input. Other
//! platforms only log for now.

use std::sync::Arc;

use crate::{config::Color, visit::screen::Image};

/// Handle to the overlay thread. Clones share it; the overlays close when
/// the last one is dropped.
#[derive(Clone)]
pub struct Overlay {
    #[cfg(target_os = "linux")]
    tx: smithay_client_toolkit::reexports::calloop::channel::Sender<Command>,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Command {
    /// Shows a picture with its top-left corner at `x`,`y` (desktop
    /// coordinates); `pixels` are premultiplied BGRA, `None` keeps the
    /// current ones.
    Show {
        sprite: SpriteKind,
        x: f64,
        y: f64,
        pixels: Option<Arc<Vec<u8>>>,
    },
    Hide {
        sprite: SpriteKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum SpriteKind {
    Cursor,
    Bubble,
}

impl SpriteKind {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    const ALL: [SpriteKind; 2] = [SpriteKind::Cursor, SpriteKind::Bubble];

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn size(self) -> (i32, i32) {
        match self {
            SpriteKind::Cursor => (SPRITE_W, SPRITE_H),
            SpriteKind::Bubble => (BUBBLE_W, BUBBLE_H),
        }
    }

    /// The point of the picture that decides which monitor shows it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn probe(self) -> (f64, f64) {
        match self {
            SpriteKind::Cursor => HOTSPOT,
            SpriteKind::Bubble => (BUBBLE_W as f64 / 2.0, BUBBLE_H as f64 / 2.0),
        }
    }
}

impl Overlay {
    /// Starts the overlay on its own thread.
    pub fn spawn() -> anyhow::Result<Overlay> {
        #[cfg(target_os = "linux")]
        {
            Ok(Overlay {
                tx: linux::spawn()?,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(Overlay {})
        }
    }

    /// Shows the visitor's arrow with its tip at `x`,`y`.
    pub fn show_cursor(&self, x: f64, y: f64, color: Color, _name: &str) {
        self.send(Command::Show {
            sprite: SpriteKind::Cursor,
            x: x - HOTSPOT.0,
            y: y - HOTSPOT.1,
            pixels: Some(Arc::new(cursor_sprite(color))),
        });
    }

    pub fn move_cursor(&self, x: f64, y: f64) {
        self.send(Command::Show {
            sprite: SpriteKind::Cursor,
            x: x - HOTSPOT.0,
            y: y - HOTSPOT.1,
            pixels: None,
        });
    }

    pub fn hide_cursor(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Cursor,
        });
    }

    /// Shows a bubble (from [`bubble_sprite`]) with its top-left corner at
    /// `x`,`y`.
    pub fn show_bubble(&self, x: f64, y: f64, pixels: Vec<u8>) {
        self.send(Command::Show {
            sprite: SpriteKind::Bubble,
            x,
            y,
            pixels: Some(Arc::new(pixels)),
        });
    }

    pub fn hide_bubble(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Bubble,
        });
    }

    fn send(&self, command: Command) {
        #[cfg(target_os = "linux")]
        {
            let _ = self.tx.send(command);
        }
        #[cfg(not(target_os = "linux"))]
        {
            tracing::trace!(?command, "overlay");
        }
    }
}

/// Cursor sprite size and hotspot.
const SPRITE_W: i32 = 24;
const SPRITE_H: i32 = 32;
const HOTSPOT: (f64, f64) = (1.0, 1.0);

/// Bubble size: the frame plus its border.
pub const BUBBLE_BORDER: i32 = 4;
pub const BUBBLE_W: i32 = 480 + 2 * BUBBLE_BORDER;
pub const BUBBLE_H: i32 = 300 + 2 * BUBBLE_BORDER;
const BUBBLE_RADIUS: f64 = 14.0;

/// The classic arrow, in sprite pixels.
const ARROW: [(f64, f64); 7] = [
    (1.5, 1.5),
    (1.5, 24.0),
    (7.0, 18.5),
    (11.0, 27.5),
    (15.0, 25.8),
    (11.0, 17.0),
    (18.5, 17.0),
];

/// Renders the cursor sprite as premultiplied ARGB8888, little-endian.
pub fn cursor_sprite(color: Color) -> Vec<u8> {
    const OUTLINE: f64 = 1.6;
    let mut pixels = Vec::with_capacity((SPRITE_W * SPRITE_H * 4) as usize);
    for py in 0..SPRITE_H {
        for px in 0..SPRITE_W {
            // 4×4 supersampling.
            let (mut fill, mut edge) = (0.0, 0.0);
            for sy in 0..4 {
                for sx in 0..4 {
                    let x = px as f64 + (sx as f64 + 0.5) / 4.0;
                    let y = py as f64 + (sy as f64 + 0.5) / 4.0;
                    let inside = point_in_polygon(&ARROW, x, y);
                    let distance = distance_to_outline(&ARROW, x, y);
                    if inside && distance > OUTLINE {
                        fill += 1.0 / 16.0;
                    } else if inside || distance < 0.9 {
                        edge += 1.0 / 16.0;
                    }
                }
            }
            let alpha = fill + edge;
            let blend = |c: u8, dark: f64| (c as f64 * fill + dark * edge).round().min(255.0) as u8;
            let (r, g, b) = (
                blend(color.r, 20.0),
                blend(color.g, 20.0),
                blend(color.b, 24.0),
            );
            let a = (alpha * 255.0).round() as u8;
            pixels.extend_from_slice(&[b, g, r, a]);
        }
    }
    pixels
}

/// Renders a bubble: `frame` inside a rounded border in `border` color, with
/// the visitor's arrow (`arrow` color) drawn at `cursor` (0..1 each way in
/// the frame). Premultiplied ARGB8888, little-endian, [`BUBBLE_W`]×[`BUBBLE_H`].
pub fn bubble_sprite(frame: &Image, cursor: (f32, f32), border: Color, arrow: Color) -> Vec<u8> {
    let (w, h) = (BUBBLE_W, BUBBLE_H);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    // Frames smaller than the inside (clamped at a screen edge) are centered.
    let inside = (w - 2 * BUBBLE_BORDER, h - 2 * BUBBLE_BORDER);
    let fw = (frame.width as i32).min(inside.0);
    let fh = (frame.height as i32).min(inside.1);
    let fx = BUBBLE_BORDER + (inside.0 - fw) / 2;
    let fy = BUBBLE_BORDER + (inside.1 - fh) / 2;
    let background = [24u8, 18, 20]; // BGR of the app's dark background

    for py in 0..h {
        for px in 0..w {
            let coverage = rounded_rect_coverage(px, py, w, h, BUBBLE_RADIUS);
            if coverage <= 0.0 {
                continue;
            }
            let inner = rounded_rect_coverage(
                px - BUBBLE_BORDER + 1,
                py - BUBBLE_BORDER + 1,
                w - 2 * BUBBLE_BORDER + 2,
                h - 2 * BUBBLE_BORDER + 2,
                BUBBLE_RADIUS - BUBBLE_BORDER as f64 + 1.0,
            );
            let content = if px >= fx && px < fx + fw && py >= fy && py < fy + fh {
                let i = (((py - fy) as u32 * frame.width + (px - fx) as u32) * 3) as usize;
                [frame.rgb[i + 2], frame.rgb[i + 1], frame.rgb[i]]
            } else {
                background
            };
            let ring = [border.b, border.g, border.r];
            let mut bgr = [0u8; 3];
            for c in 0..3 {
                bgr[c] = (content[c] as f64 * inner + ring[c] as f64 * (1.0 - inner)).round() as u8;
            }
            let i = ((py * w + px) * 4) as usize;
            let a = coverage;
            pixels[i] = (bgr[0] as f64 * a).round() as u8;
            pixels[i + 1] = (bgr[1] as f64 * a).round() as u8;
            pixels[i + 2] = (bgr[2] as f64 * a).round() as u8;
            pixels[i + 3] = (255.0 * a).round() as u8;
        }
    }

    // The visitor's arrow, composited on top.
    let sprite = cursor_sprite(arrow);
    let tip_x = fx as f64 + cursor.0 as f64 * fw as f64 - HOTSPOT.0;
    let tip_y = fy as f64 + cursor.1 as f64 * fh as f64 - HOTSPOT.1;
    for sy in 0..SPRITE_H {
        for sx in 0..SPRITE_W {
            let (px, py) = (tip_x.round() as i32 + sx, tip_y.round() as i32 + sy);
            if px < BUBBLE_BORDER
                || py < BUBBLE_BORDER
                || px >= w - BUBBLE_BORDER
                || py >= h - BUBBLE_BORDER
            {
                continue;
            }
            let s = ((sy * SPRITE_W + sx) * 4) as usize;
            let d = ((py * w + px) * 4) as usize;
            let alpha = sprite[s + 3] as u32;
            for c in 0..4 {
                pixels[d + c] =
                    (sprite[s + c] as u32 + pixels[d + c] as u32 * (255 - alpha) / 255) as u8;
            }
        }
    }
    pixels
}

/// How much of pixel `px`,`py` is inside a `w`×`h` rectangle with corners
/// rounded by `radius` (0..1).
fn rounded_rect_coverage(px: i32, py: i32, w: i32, h: i32, radius: f64) -> f64 {
    if px < 0 || py < 0 || px >= w || py >= h {
        return 0.0;
    }
    let (x, y) = (px as f64 + 0.5, py as f64 + 0.5);
    let cx = x.clamp(radius, w as f64 - radius);
    let cy = y.clamp(radius, h as f64 - radius);
    let distance = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    (radius - distance + 0.5).clamp(0.0, 1.0)
}

fn point_in_polygon(points: &[(f64, f64)], x: f64, y: f64) -> bool {
    let mut inside = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let (xi, yi) = points[i];
        let (xj, yj) = points[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn distance_to_outline(points: &[(f64, f64)], x: f64, y: f64) -> f64 {
    let mut best = f64::MAX;
    for i in 0..points.len() {
        let (ax, ay) = points[i];
        let (bx, by) = points[(i + 1) % points.len()];
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let (cx, cy) = (ax + t * dx, ay + t * dy);
        best = best.min(((x - cx).powi(2) + (y - cy).powi(2)).sqrt());
    }
    best
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Arc;

    use smithay_client_toolkit::{
        compositor::{CompositorHandler, CompositorState, Region},
        delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
        output::{OutputHandler, OutputState},
        reexports::{
            calloop::{EventLoop, channel},
            calloop_wayland_source::WaylandSource,
            client::{
                Connection, QueueHandle,
                globals::registry_queue_init,
                protocol::{wl_output, wl_shm, wl_surface},
            },
        },
        registry::{ProvidesRegistryState, RegistryState},
        registry_handlers,
        shell::{
            WaylandSurface,
            wlr_layer::{
                Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
                LayerSurfaceConfigure,
            },
        },
        shm::{Shm, ShmHandler, slot::SlotPool},
    };
    use tracing::{debug, warn};

    use super::{BUBBLE_H, BUBBLE_W, Command, SpriteKind};

    pub fn spawn() -> anyhow::Result<channel::Sender<Command>> {
        let conn = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let compositor = CompositorState::bind(&globals, &qh)?;
        let layer_shell = LayerShell::bind(&globals, &qh)?;
        let shm = Shm::bind(&globals, &qh)?;
        let pool = SlotPool::new((BUBBLE_W * BUBBLE_H * 4 * 3) as usize, &shm)?;
        let mut state = State {
            registry: RegistryState::new(&globals),
            outputs: OutputState::new(&globals, &qh),
            compositor,
            layer_shell,
            shm,
            pool,
            sprites: SpriteKind::ALL.map(|kind| Sprite {
                kind,
                at: None,
                pixels: None,
                version: 0,
                surfaces: Vec::new(),
            }),
        };

        let (tx, rx) = channel::channel::<Command>();
        std::thread::Builder::new()
            .name("pokey-overlay".into())
            .spawn(move || {
                let mut event_loop: EventLoop<State> = match EventLoop::try_new() {
                    Ok(event_loop) => event_loop,
                    Err(e) => return warn!("overlay stopped: {e}"),
                };
                let handle = event_loop.handle();
                if let Err(e) = WaylandSource::new(conn, queue).insert(handle.clone()) {
                    return warn!("overlay stopped: {e}");
                }
                let inserted = handle.insert_source(rx, |event, _, state: &mut State| {
                    if let channel::Event::Msg(command) = event {
                        state.apply(command);
                    }
                });
                if let Err(e) = inserted {
                    return warn!("overlay stopped: {e}");
                }
                loop {
                    if let Err(e) = event_loop.dispatch(None, &mut state) {
                        warn!("overlay stopped: {e}");
                        break;
                    }
                }
            })?;
        Ok(tx)
    }

    struct SpriteSurface {
        output: wl_output::WlOutput,
        layer: LayerSurface,
        configured: bool,
        /// The version of the pixels attached, `None` when transparent.
        shown: Option<u64>,
    }

    struct Sprite {
        kind: SpriteKind,
        /// Top-left corner in desktop coordinates, when shown.
        at: Option<(f64, f64)>,
        pixels: Option<Arc<Vec<u8>>>,
        version: u64,
        surfaces: Vec<SpriteSurface>,
    }

    struct State {
        registry: RegistryState,
        outputs: OutputState,
        compositor: CompositorState,
        layer_shell: LayerShell,
        shm: Shm,
        pool: SlotPool,
        sprites: [Sprite; 2],
    }

    impl State {
        fn sprite(&mut self, kind: SpriteKind) -> usize {
            SpriteKind::ALL
                .iter()
                .position(|k| *k == kind)
                .expect("known sprite")
        }

        fn apply(&mut self, command: Command) {
            match command {
                Command::Show {
                    sprite,
                    x,
                    y,
                    pixels,
                } => {
                    let index = self.sprite(sprite);
                    let sprite = &mut self.sprites[index];
                    if let Some(pixels) = pixels {
                        sprite.pixels = Some(pixels);
                        sprite.version += 1;
                    }
                    sprite.at = Some((x, y));
                    self.render(index);
                }
                Command::Hide { sprite } => {
                    let index = self.sprite(sprite);
                    self.sprites[index].at = None;
                    self.render(index);
                }
            }
        }

        fn render_all(&mut self) {
            for index in 0..self.sprites.len() {
                self.render(index);
            }
        }

        fn render(&mut self, index: usize) {
            let kind = self.sprites[index].kind;
            let probe = kind.probe();
            for i in 0..self.sprites[index].surfaces.len() {
                let surface = &self.sprites[index].surfaces[i];
                if !surface.configured {
                    continue;
                }
                let info = self.outputs.info(&surface.output);
                let origin = info
                    .as_ref()
                    .and_then(|i| i.logical_position)
                    .unwrap_or((0, 0));
                let size = info.as_ref().and_then(|i| i.logical_size).unwrap_or((0, 0));
                let sprite = &self.sprites[index];
                let here = sprite
                    .at
                    .filter(|_| sprite.pixels.is_some())
                    .and_then(|(x, y)| {
                        let (px, py) =
                            (x + probe.0 - origin.0 as f64, y + probe.1 - origin.1 as f64);
                        (px >= 0.0 && py >= 0.0 && px < size.0 as f64 && py < size.1 as f64)
                            .then_some((x - origin.0 as f64, y - origin.1 as f64))
                    });
                match here {
                    Some((left, top)) => {
                        let version = sprite.version;
                        let surface = &sprite.surfaces[i];
                        surface
                            .layer
                            .set_margin(top.round() as i32, 0, 0, left.round() as i32);
                        if surface.shown != Some(version) {
                            let pixels = sprite.pixels.clone();
                            self.attach(index, i, pixels.as_deref().map(Vec::as_slice));
                            self.sprites[index].surfaces[i].shown = Some(version);
                        }
                        self.sprites[index].surfaces[i].layer.commit();
                    }
                    None => {
                        if sprite.surfaces[i].shown.is_some() {
                            self.attach(index, i, None);
                            let surface = &mut self.sprites[index].surfaces[i];
                            surface.shown = None;
                            surface.layer.commit();
                        }
                    }
                }
            }
        }

        /// Attaches `pixels`, or a transparent buffer when `None`.
        fn attach(&mut self, index: usize, surface: usize, pixels: Option<&[u8]>) {
            let (w, h) = self.sprites[index].kind.size();
            let (buffer, canvas) =
                match self
                    .pool
                    .create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)
                {
                    Ok(created) => created,
                    Err(e) => return warn!("overlay buffer: {e}"),
                };
            match pixels {
                Some(pixels) if pixels.len() == canvas.len() => canvas.copy_from_slice(pixels),
                _ => canvas.fill(0),
            }
            let surface = self.sprites[index].surfaces[surface].layer.wl_surface();
            surface.damage_buffer(0, 0, w, h);
            if let Err(e) = buffer.attach_to(surface) {
                warn!("overlay attach: {e}");
            }
        }

        fn add_output(&mut self, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
            for sprite in &mut self.sprites {
                let surface = self.compositor.create_surface(qh);
                if let Ok(region) = Region::new(&self.compositor) {
                    surface.set_input_region(Some(region.wl_region()));
                }
                let name = match sprite.kind {
                    SpriteKind::Cursor => "pokey-cursor",
                    SpriteKind::Bubble => "pokey-bubble",
                };
                let layer = self.layer_shell.create_layer_surface(
                    qh,
                    surface,
                    Layer::Overlay,
                    Some(name),
                    Some(&output),
                );
                let (w, h) = sprite.kind.size();
                layer.set_anchor(Anchor::TOP | Anchor::LEFT);
                layer.set_size(w as u32, h as u32);
                layer.set_exclusive_zone(-1);
                layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                layer.commit();
                sprite.surfaces.push(SpriteSurface {
                    output: output.clone(),
                    layer,
                    configured: false,
                    shown: None,
                });
            }
        }
    }

    impl CompositorHandler for State {
        fn scale_factor_changed(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: &wl_surface::WlSurface,
            _: i32,
        ) {
        }
        fn transform_changed(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: &wl_surface::WlSurface,
            _: wl_output::Transform,
        ) {
        }
        fn frame(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: &wl_surface::WlSurface,
            _: u32,
        ) {
        }
        fn surface_enter(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: &wl_surface::WlSurface,
            _: &wl_output::WlOutput,
        ) {
        }
        fn surface_leave(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: &wl_surface::WlSurface,
            _: &wl_output::WlOutput,
        ) {
        }
    }

    impl OutputHandler for State {
        fn output_state(&mut self) -> &mut OutputState {
            &mut self.outputs
        }

        fn new_output(
            &mut self,
            _: &Connection,
            qh: &QueueHandle<Self>,
            output: wl_output::WlOutput,
        ) {
            debug!("overlay: new output");
            self.add_output(qh, output);
        }

        fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
            self.render_all();
        }

        fn output_destroyed(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            output: wl_output::WlOutput,
        ) {
            for sprite in &mut self.sprites {
                sprite.surfaces.retain(|s| s.output != output);
            }
        }
    }

    impl LayerShellHandler for State {
        fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
            for sprite in &mut self.sprites {
                sprite.surfaces.retain(|s| &s.layer != layer);
            }
        }

        fn configure(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            layer: &LayerSurface,
            _: LayerSurfaceConfigure,
            _: u32,
        ) {
            for index in 0..self.sprites.len() {
                let Some(i) = self.sprites[index]
                    .surfaces
                    .iter()
                    .position(|s| &s.layer == layer)
                else {
                    continue;
                };
                if !self.sprites[index].surfaces[i].configured {
                    self.sprites[index].surfaces[i].configured = true;
                    // A layer surface needs a buffer to map; start transparent.
                    self.attach(index, i, None);
                    self.sprites[index].surfaces[i].layer.commit();
                }
                self.render(index);
            }
        }
    }

    impl ShmHandler for State {
        fn shm_state(&mut self) -> &mut Shm {
            &mut self.shm
        }
    }

    impl ProvidesRegistryState for State {
        fn registry(&mut self) -> &mut RegistryState {
            &mut self.registry
        }
        registry_handlers![OutputState];
    }

    delegate_compositor!(State);
    delegate_output!(State);
    delegate_shm!(State);
    delegate_layer!(State);
    delegate_registry!(State);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(pixels: &[u8], width: i32, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    #[test]
    fn sprite_has_opaque_fill_and_transparent_corner() {
        let sprite = cursor_sprite(Color::DEFAULT);
        assert_eq!(pixel(&sprite, SPRITE_W, SPRITE_W - 1, 0)[3], 0, "corner");
        let inside = pixel(&sprite, SPRITE_W, 5, 12);
        assert_eq!(inside[3], 255, "inside the arrow is opaque");
        assert_eq!(inside[2], Color::DEFAULT.r, "and filled with the color");
    }

    #[test]
    fn bubble_has_round_corners_a_border_and_the_frame() {
        let frame = Image {
            width: 480,
            height: 300,
            rgb: [10u8, 200, 30].repeat(480 * 300),
        };
        let border = Color { r: 250, g: 0, b: 0 };
        let pixels = bubble_sprite(&frame, (0.9, 0.9), border, Color::DEFAULT);
        assert_eq!(pixel(&pixels, BUBBLE_W, 0, 0)[3], 0, "rounded corner");
        let edge = pixel(&pixels, BUBBLE_W, BUBBLE_W / 2, 1);
        assert_eq!(edge, [0, 0, 250, 255], "border in the friend's color");
        let middle = pixel(&pixels, BUBBLE_W, BUBBLE_W / 2, BUBBLE_H / 2);
        assert_eq!(middle, [30, 200, 10, 255], "the frame, as BGRA");
    }
}
