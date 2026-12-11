//! Click-through surfaces drawn above everything: the visitor's cursor.
//!
//! On Hyprland each monitor gets a small layer-shell surface on the overlay
//! layer, moved with margins; it ignores input. Other platforms log only for
//! now.

use crate::config::Color;

/// Handle to the overlay thread. Dropping it closes the overlays.
pub struct Overlay {
    #[cfg(target_os = "linux")]
    tx: smithay_client_toolkit::reexports::calloop::channel::Sender<Command>,
}

#[derive(Debug, Clone)]
enum Command {
    Show { x: f64, y: f64, color: Color },
    Move { x: f64, y: f64 },
    Hide,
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

    pub fn show_cursor(&self, x: f64, y: f64, color: Color, _name: &str) {
        self.send(Command::Show { x, y, color });
    }

    pub fn move_cursor(&self, x: f64, y: f64) {
        self.send(Command::Move { x, y });
    }

    pub fn hide_cursor(&self) {
        self.send(Command::Hide);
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

    use super::{Command, HOTSPOT, SPRITE_H, SPRITE_W, cursor_sprite};
    use crate::config::Color;

    pub fn spawn() -> anyhow::Result<channel::Sender<Command>> {
        let conn = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let compositor = CompositorState::bind(&globals, &qh)?;
        let layer_shell = LayerShell::bind(&globals, &qh)?;
        let shm = Shm::bind(&globals, &qh)?;
        let pool = SlotPool::new((SPRITE_W * SPRITE_H * 4 * 4) as usize, &shm)?;
        let mut state = State {
            registry: RegistryState::new(&globals),
            outputs: OutputState::new(&globals, &qh),
            compositor,
            layer_shell,
            shm,
            pool,
            surfaces: Vec::new(),
            cursor: None,
            sprite: Vec::new(),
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
        let _ = qh;
        Ok(tx)
    }

    struct CursorSurface {
        output: wl_output::WlOutput,
        layer: LayerSurface,
        configured: bool,
        /// Whether the sprite (rather than a transparent buffer) is attached.
        showing: bool,
    }

    struct Cursor {
        x: f64,
        y: f64,
        color: Color,
    }

    struct State {
        registry: RegistryState,
        outputs: OutputState,
        compositor: CompositorState,
        layer_shell: LayerShell,
        shm: Shm,
        pool: SlotPool,
        surfaces: Vec<CursorSurface>,
        cursor: Option<Cursor>,
        /// The sprite for the current color.
        sprite: Vec<u8>,
    }

    impl State {
        fn apply(&mut self, command: Command) {
            match command {
                Command::Show { x, y, color } => {
                    if self.cursor.as_ref().is_none_or(|c| c.color != color) {
                        self.sprite = cursor_sprite(color);
                        for surface in &mut self.surfaces {
                            surface.showing = false;
                        }
                    }
                    self.cursor = Some(Cursor { x, y, color });
                }
                Command::Move { x, y } => {
                    if let Some(cursor) = self.cursor.as_mut() {
                        cursor.x = x;
                        cursor.y = y;
                    }
                }
                Command::Hide => self.cursor = None,
            }
            self.render();
        }

        fn render(&mut self) {
            for i in 0..self.surfaces.len() {
                if !self.surfaces[i].configured {
                    continue;
                }
                let info = self.outputs.info(&self.surfaces[i].output);
                let origin = info
                    .as_ref()
                    .and_then(|i| i.logical_position)
                    .unwrap_or((0, 0));
                let size = info.as_ref().and_then(|i| i.logical_size).unwrap_or((0, 0));
                let here = self.cursor.as_ref().and_then(|c| {
                    let (lx, ly) = (c.x - origin.0 as f64, c.y - origin.1 as f64);
                    (lx >= 0.0 && ly >= 0.0 && lx < size.0 as f64 && ly < size.1 as f64)
                        .then_some((lx - HOTSPOT.0, ly - HOTSPOT.1))
                });
                match here {
                    Some((left, top)) => {
                        let surface = &self.surfaces[i];
                        surface
                            .layer
                            .set_margin(top.round() as i32, 0, 0, left.round() as i32);
                        if !surface.showing {
                            let sprite = self.sprite.clone();
                            self.attach(i, Some(&sprite));
                            self.surfaces[i].showing = true;
                        }
                        self.surfaces[i].layer.commit();
                    }
                    None => {
                        if self.surfaces[i].showing {
                            self.attach(i, None);
                            self.surfaces[i].showing = false;
                            self.surfaces[i].layer.commit();
                        }
                    }
                }
            }
        }

        /// Attaches the sprite, or a transparent buffer when `None`.
        fn attach(&mut self, index: usize, pixels: Option<&[u8]>) {
            let stride = SPRITE_W * 4;
            let (buffer, canvas) =
                match self
                    .pool
                    .create_buffer(SPRITE_W, SPRITE_H, stride, wl_shm::Format::Argb8888)
                {
                    Ok(created) => created,
                    Err(e) => return warn!("overlay buffer: {e}"),
                };
            match pixels {
                Some(pixels) => canvas.copy_from_slice(pixels),
                None => canvas.fill(0),
            }
            let surface = self.surfaces[index].layer.wl_surface();
            surface.damage_buffer(0, 0, SPRITE_W, SPRITE_H);
            if let Err(e) = buffer.attach_to(surface) {
                warn!("overlay attach: {e}");
            }
        }

        fn add_output(&mut self, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
            let surface = self.compositor.create_surface(qh);
            if let Ok(region) = Region::new(&self.compositor) {
                surface.set_input_region(Some(region.wl_region()));
            }
            let layer = self.layer_shell.create_layer_surface(
                qh,
                surface,
                Layer::Overlay,
                Some("pokey-cursor"),
                Some(&output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_size(SPRITE_W as u32, SPRITE_H as u32);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.commit();
            self.surfaces.push(CursorSurface {
                output,
                layer,
                configured: false,
                showing: false,
            });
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
            self.render();
        }

        fn output_destroyed(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            output: wl_output::WlOutput,
        ) {
            self.surfaces.retain(|s| s.output != output);
        }
    }

    impl LayerShellHandler for State {
        fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
            self.surfaces.retain(|s| &s.layer != layer);
        }

        fn configure(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            layer: &LayerSurface,
            _: LayerSurfaceConfigure,
            _: u32,
        ) {
            let Some(index) = self.surfaces.iter().position(|s| &s.layer == layer) else {
                return;
            };
            if !self.surfaces[index].configured {
                self.surfaces[index].configured = true;
                // A layer surface needs a buffer to map; start transparent.
                self.attach(index, None);
                self.surfaces[index].layer.commit();
            }
            self.render();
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

    #[test]
    fn sprite_has_opaque_fill_and_transparent_corner() {
        let sprite = cursor_sprite(Color::DEFAULT);
        let pixel = |x: i32, y: i32| {
            let i = ((y * SPRITE_W + x) * 4) as usize;
            [sprite[i], sprite[i + 1], sprite[i + 2], sprite[i + 3]]
        };
        assert_eq!(
            pixel(SPRITE_W - 1, 0)[3],
            0,
            "top-right corner is transparent"
        );
        let inside = pixel(5, 12);
        assert_eq!(inside[3], 255, "inside the arrow is opaque");
        assert_eq!(inside[2], Color::DEFAULT.r, "and filled with the color");
    }
}
