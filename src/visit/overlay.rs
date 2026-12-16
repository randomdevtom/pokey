//! Click-through pictures drawn above everything: the visitor's cursor on
//! the owner's screen, and the bubble on the visitor's.
//!
//! On Hyprland each monitor gets one small layer-shell surface per picture,
//! on the overlay layer, placed with margins; they ignore input. Other
//! platforms only log for now.

use std::sync::Arc;

use super::fx::{BURST_H, BURST_W, CROSS, GUN_H, GUN_HOTSPOT, GUN_W, HOLE, JOLT_H, JOLT_W, SKULL};
use crate::{
    config::{Color, Edge},
    protocol::FULL_HEALTH,
    visit::screen::Image,
};

/// Handle to the overlay thread. Clones share it; the overlays close when
/// the last one is dropped.
#[derive(Clone)]
pub struct Overlay {
    #[cfg(target_os = "linux")]
    tx: smithay_client_toolkit::reexports::calloop::channel::Sender<Command>,
    #[cfg(windows)]
    tx: windows::Sender,
    #[cfg(target_os = "macos")]
    tx: macos::Sender,
    /// Which visitor's pointer, gun, crosshair and finger this draws: each
    /// visitor on my screen at once has their own (see [`VISITORS`]).
    slot: u8,
}

/// How many visitors can be on my screen at once.
pub const VISITORS: u8 = 3;

#[derive(Debug, Clone)]
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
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
    /// Shows `pixels` (premultiplied BGRA, `w`×`h`) with its top-left
    /// corner at `x`,`y`: the neighbor's whole screen over one of mine.
    ShowScreen {
        /// [`SpriteKind::Screen`], or [`SpriteKind::Jolt`] shaking a
        /// whole monitor.
        sprite: SpriteKind,
        x: f64,
        y: f64,
        w: i32,
        h: i32,
        pixels: Arc<Vec<u8>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
enum SpriteKind {
    /// A neighbor's whole screen over one of my monitors, while I visit.
    /// Its size is the monitor's; the others have fixed sizes.
    Screen,
    Cursor(u8),
    Bubble,
    Finger(u8),
    /// A shaken copy of my screen around a hit.
    Jolt,
    /// The visitor's gun, in place of the arrow.
    Gun(u8),
    /// Where the visitor's gun aims: on their pointer.
    Crosshair(u8),
    /// Bullet holes, reused in turn.
    Hole(u8),
    /// A shot's flash, sparks, debris, smoke and casing, reused in turn.
    Burst(u8),
    /// Where a pointer was knocked out, in battle.
    Skull,
    /// My own gun at home, in battle, in place of my pointer.
    MyGun,
    /// Both health bars, at the top of my screen, while a visitor and I
    /// battle.
    Hud,
    /// My own pointer over a neighbor's whole screen while I visit, drawn
    /// here as I move rather than waiting for their next frame.
    Ghost,
}

impl SpriteKind {
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    const ALL: [SpriteKind; SPRITES] = {
        // In stacking order: the screen first, so everything else is above
        // it, then the jolt over it, the holes, the pointers and the bursts.
        let mut all = [SpriteKind::Screen; SPRITES];
        all[1] = SpriteKind::Jolt;
        let mut i = 0;
        while i < HOLES as usize {
            all[2 + i] = SpriteKind::Hole(i as u8);
            i += 1;
        }
        let mut at = 2 + HOLES as usize;
        let mut v = 0;
        while v < VISITORS {
            all[at] = SpriteKind::Cursor(v);
            all[at + 1] = SpriteKind::Finger(v);
            all[at + 2] = SpriteKind::Gun(v);
            all[at + 3] = SpriteKind::Crosshair(v);
            at += 4;
            v += 1;
        }
        all[at] = SpriteKind::Bubble;
        at += 1;
        let mut j = 0;
        while j < BURSTS as usize {
            all[at + j] = SpriteKind::Burst(j as u8);
            j += 1;
        }
        at += BURSTS as usize;
        all[at] = SpriteKind::Skull;
        all[at + 1] = SpriteKind::MyGun;
        all[at + 2] = SpriteKind::Hud;
        all[at + 3] = SpriteKind::Ghost;
        all
    };

    /// Left out of screen pictures, where the system can (Windows and
    /// macOS): a visitor's arrow, which their own computer draws over the
    /// picture of my screen at once; in the picture it'd trail behind it.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn hidden_from_capture(self) -> bool {
        matches!(self, SpriteKind::Cursor(_))
    }

    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    fn size(self) -> (i32, i32) {
        match self {
            SpriteKind::Screen => (1, 1),
            SpriteKind::Cursor(_) => (SPRITE_W, SPRITE_H),
            SpriteKind::Bubble => (BUBBLE_W, BUBBLE_H),
            SpriteKind::Finger(_) => (FINGER, FINGER),
            SpriteKind::Jolt => (JOLT_W, JOLT_H),
            SpriteKind::Gun(_) => (GUN_W, GUN_H),
            SpriteKind::Crosshair(_) => (CROSS, CROSS),
            SpriteKind::Hole(_) => (HOLE, HOLE),
            SpriteKind::Burst(_) => (BURST_W, BURST_H),
            SpriteKind::Skull => (SKULL, SKULL),
            SpriteKind::MyGun => (GUN_W, GUN_H),
            SpriteKind::Hud => (HUD_W, HUD_H),
            SpriteKind::Ghost => (SPRITE_W, SPRITE_H),
        }
    }

    /// The point of the picture that decides which monitor shows it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn probe(self) -> (f64, f64) {
        match self {
            SpriteKind::Screen => (1.0, 1.0),
            SpriteKind::Cursor(_) => HOTSPOT,
            SpriteKind::Bubble => (BUBBLE_W as f64 / 2.0, BUBBLE_H as f64 / 2.0),
            SpriteKind::Finger(_) => (FINGER as f64 / 2.0, FINGER as f64 / 2.0),
            SpriteKind::Jolt => (JOLT_W as f64 / 2.0, JOLT_H as f64 / 2.0),
            SpriteKind::Gun(_) => GUN_HOTSPOT,
            SpriteKind::Crosshair(_) => (CROSS as f64 / 2.0, CROSS as f64 / 2.0),
            SpriteKind::Hole(_) => (HOLE as f64 / 2.0, HOLE as f64 / 2.0),
            SpriteKind::Burst(_) => (BURST_W as f64 / 2.0, BURST_H as f64 / 2.0),
            SpriteKind::Skull => (SKULL as f64 / 2.0, SKULL as f64 / 2.0),
            SpriteKind::MyGun => GUN_HOTSPOT,
            SpriteKind::Hud => (HUD_W as f64 / 2.0, HUD_H as f64 / 2.0),
            SpriteKind::Ghost => HOTSPOT,
        }
    }
}

impl Overlay {
    /// The same overlay, drawing visitor `slot`'s pointer and gun.
    pub fn for_visitor(&self, slot: u8) -> Overlay {
        Overlay {
            slot: slot.min(VISITORS - 1),
            ..self.clone()
        }
    }

    /// Starts the overlay on its own thread.
    pub fn spawn() -> anyhow::Result<Overlay> {
        #[cfg(target_os = "linux")]
        {
            Ok(Overlay {
                tx: linux::spawn()?,
                slot: 0,
            })
        }
        #[cfg(windows)]
        {
            Ok(Overlay {
                tx: windows::spawn()?,
                slot: 0,
            })
        }
        #[cfg(target_os = "macos")]
        {
            Ok(Overlay {
                tx: macos::spawn()?,
                slot: 0,
            })
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            Ok(Overlay { slot: 0 })
        }
    }

    /// Shows the visitor's arrow with its tip at `x`,`y`.
    pub fn show_cursor(&self, x: f64, y: f64, color: Color, _name: &str) {
        self.send(Command::Show {
            sprite: SpriteKind::Cursor(self.slot),
            x: x - HOTSPOT.0,
            y: y - HOTSPOT.1,
            pixels: Some(Arc::new(cursor_sprite(color))),
        });
    }

    pub fn move_cursor(&self, x: f64, y: f64) {
        self.send(Command::Show {
            sprite: SpriteKind::Cursor(self.slot),
            x: x - HOTSPOT.0,
            y: y - HOTSPOT.1,
            pixels: None,
        });
    }

    pub fn hide_cursor(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Cursor(self.slot),
        });
    }

    /// My own pointer over the neighbor's screen, tip at `x`,`y`: with
    /// `color` the first time, then only moved.
    pub fn show_ghost(&self, x: f64, y: f64, color: Option<Color>) {
        self.send(Command::Show {
            sprite: SpriteKind::Ghost,
            x: x - HOTSPOT.0,
            y: y - HOTSPOT.1,
            pixels: color.map(|c| Arc::new(cursor_sprite(c))),
        });
    }

    pub fn hide_ghost(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Ghost,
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

    /// Shows the flicking finger with its fingertip at `x`,`y`, pointing
    /// toward `edge`. `None` moves it without redrawing.
    pub fn show_finger(&self, x: f64, y: f64, pointing: Option<Edge>, toward: Edge) {
        let (tx, ty) = finger_tip(toward);
        self.send(Command::Show {
            sprite: SpriteKind::Finger(self.slot),
            x: x - tx,
            y: y - ty,
            pixels: pointing.map(|edge| Arc::new(finger_sprite(edge))),
        });
    }

    pub fn hide_finger(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Finger(self.slot),
        });
    }

    /// Shows the visitor's gun (a [`fx::gun`] picture) with its muzzle at
    /// `x`,`y`; without `pixels` it only moves.
    pub fn show_gun(&self, x: f64, y: f64, pixels: Option<Vec<u8>>) {
        self.send(Command::Show {
            sprite: SpriteKind::Gun(self.slot),
            x: x - GUN_HOTSPOT.0,
            y: y - GUN_HOTSPOT.1,
            pixels: pixels.map(Arc::new),
        });
    }

    pub fn hide_gun(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Gun(self.slot),
        });
    }

    /// Shows the visitor's crosshair (a [`fx::crosshair`]) centered on
    /// `x`,`y`; `None` only moves it.
    pub fn show_crosshair(&self, x: f64, y: f64, pixels: Option<Vec<u8>>) {
        self.send(Command::Show {
            sprite: SpriteKind::Crosshair(self.slot),
            x: x - CROSS as f64 / 2.0,
            y: y - CROSS as f64 / 2.0,
            pixels: pixels.map(Arc::new),
        });
    }

    pub fn hide_crosshair(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Crosshair(self.slot),
        });
    }

    /// Shows bullet hole `slot` (of [`HOLES`], a [`fx::hole`] picture)
    /// centered on `x`,`y`.
    pub fn show_hole(&self, slot: u8, x: f64, y: f64, pixels: Vec<u8>) {
        self.send(Command::Show {
            sprite: SpriteKind::Hole(slot % HOLES),
            x: x - HOLE as f64 / 2.0,
            y: y - HOLE as f64 / 2.0,
            pixels: Some(Arc::new(pixels)),
        });
    }

    pub fn hide_hole(&self, slot: u8) {
        self.send(Command::Hide {
            sprite: SpriteKind::Hole(slot % HOLES),
        });
    }

    /// Shows a frame of burst `slot` (of [`BURSTS`], a [`fx::burst`]
    /// picture) centered on `x`,`y`.
    pub fn show_burst(&self, slot: u8, x: f64, y: f64, pixels: Vec<u8>) {
        self.send(Command::Show {
            sprite: SpriteKind::Burst(slot % BURSTS),
            x: x - BURST_W as f64 / 2.0,
            y: y - BURST_H as f64 / 2.0,
            pixels: Some(Arc::new(pixels)),
        });
    }

    pub fn hide_burst(&self, slot: u8) {
        self.send(Command::Hide {
            sprite: SpriteKind::Burst(slot % BURSTS),
        });
    }

    /// Shows a frame of the jolt (a [`fx::jolt`] picture) with its top-left
    /// corner at `x`,`y`.
    /// Shows the jolt: `pixels` (premultiplied BGRA, `w`×`h`) at `x`,`y`.
    pub fn show_jolt(&self, x: f64, y: f64, w: i32, h: i32, pixels: Vec<u8>) {
        self.send(Command::ShowScreen {
            sprite: SpriteKind::Jolt,
            x,
            y,
            w,
            h,
            pixels: Arc::new(pixels),
        });
    }

    pub fn hide_jolt(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Jolt,
        });
    }

    /// Shows a skull (a [`fx::skull`] picture) centered on `x`,`y`.
    pub fn show_skull(&self, x: f64, y: f64, pixels: Vec<u8>) {
        self.send(Command::Show {
            sprite: SpriteKind::Skull,
            x: x - SKULL as f64 / 2.0,
            y: y - SKULL as f64 / 2.0,
            pixels: Some(Arc::new(pixels)),
        });
    }

    pub fn hide_skull(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Skull,
        });
    }

    /// Shows my own gun (a [`fx::gun`] picture) with its muzzle at `x`,`y`;
    /// without `pixels` it only moves.
    pub fn show_my_gun(&self, x: f64, y: f64, pixels: Option<Vec<u8>>) {
        self.send(Command::Show {
            sprite: SpriteKind::MyGun,
            x: x - GUN_HOTSPOT.0,
            y: y - GUN_HOTSPOT.1,
            pixels: pixels.map(Arc::new),
        });
    }

    pub fn hide_my_gun(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::MyGun,
        });
    }

    /// Shows the health bars (a [`hud_sprite`]) centered at the top of
    /// `screen`.
    pub fn show_hud(&self, screen: crate::desktop::Rect, pixels: Vec<u8>) {
        self.send(Command::Show {
            sprite: SpriteKind::Hud,
            x: screen.x + (screen.w - HUD_W as f64) / 2.0,
            y: screen.y + 12.0,
            pixels: Some(Arc::new(pixels)),
        });
    }

    pub fn hide_hud(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Hud,
        });
    }

    /// Shows a neighbor's whole screen (from [`screen_sprite`], `w`×`h`)
    /// with its top-left corner at `x`,`y`.
    pub fn show_screen(&self, x: f64, y: f64, w: i32, h: i32, pixels: Vec<u8>) {
        self.send(Command::ShowScreen {
            sprite: SpriteKind::Screen,
            x,
            y,
            w,
            h,
            pixels: Arc::new(pixels),
        });
    }

    pub fn hide_screen(&self) {
        self.send(Command::Hide {
            sprite: SpriteKind::Screen,
        });
    }

    fn send(&self, command: Command) {
        #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
        {
            let _ = self.tx.send(command);
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            tracing::trace!(?command, "overlay");
        }
    }
}

/// Cursor sprite size and hotspot.
pub const SPRITE_W: i32 = 24;
pub const SPRITE_H: i32 = 32;
pub const HOTSPOT: (f64, f64) = (1.0, 1.0);

/// Bubble size: the frame plus its border.
pub const BUBBLE_BORDER: i32 = 4;
pub const BUBBLE_W: i32 = 480 + 2 * BUBBLE_BORDER;
pub const BUBBLE_H: i32 = 300 + 2 * BUBBLE_BORDER;
const BUBBLE_RADIUS: f64 = 14.0;

/// Finger sprite size.
const FINGER: i32 = 64;

/// Maps a finger-sprite pixel to the drawing of a finger pointing right.
fn finger_base(edge: Edge, sx: f64, sy: f64) -> (f64, f64) {
    let last = FINGER as f64;
    match edge {
        Edge::Right => (sx, sy),
        Edge::Left => (last - sx, sy),
        Edge::Bottom => (sy, last - sx),
        Edge::Top => (last - sy, sx),
    }
}

/// Where the fingertip is in the sprite.
fn finger_tip(edge: Edge) -> (f64, f64) {
    let last = FINGER as f64;
    match edge {
        Edge::Right => (61.0, 30.0),
        Edge::Left => (last - 61.0, 30.0),
        Edge::Bottom => (last - 30.0, 61.0),
        Edge::Top => (30.0, last - 61.0),
    }
}

/// A cartoon fist with its index finger out, pointing toward `edge`.
/// Premultiplied ARGB8888, little-endian.
pub fn finger_sprite(edge: Edge) -> Vec<u8> {
    fn capsule(x: f64, y: f64, a: (f64, f64), b: (f64, f64), r: f64) -> f64 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((x - a.0 - t * dx).powi(2) + (y - a.1 - t * dy).powi(2)).sqrt() - r
    }
    fn rounded_box(x: f64, y: f64, min: (f64, f64), max: (f64, f64), r: f64) -> f64 {
        let cx = x.clamp(min.0 + r, max.0 - r);
        let cy = y.clamp(min.1 + r, max.1 - r);
        ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r
    }
    const SKIN: [f64; 3] = [242.0, 194.0, 155.0];
    const NAIL: [f64; 3] = [252.0, 222.0, 214.0];
    const LINE: [f64; 3] = [110.0, 66.0, 40.0];
    let mut pixels = Vec::with_capacity((FINGER * FINGER * 4) as usize);
    for py in 0..FINGER {
        for px in 0..FINGER {
            let (mut rgb, mut alpha) = ([0.0f64; 3], 0.0f64);
            for sy in 0..3 {
                for sx in 0..3 {
                    let (x, y) = finger_base(
                        edge,
                        px as f64 + (sx as f64 + 0.5) / 3.0,
                        py as f64 + (sy as f64 + 0.5) / 3.0,
                    );
                    let finger = capsule(x, y, (22.0, 30.0), (54.0, 30.0), 7.0);
                    let fist = rounded_box(x, y, (3.0, 22.0), (30.0, 54.0), 9.0);
                    let knuckle = capsule(x, y, (14.0, 44.0), (28.0, 44.0), 0.0) - 0.6;
                    let nail = capsule(x, y, (47.0, 27.5), (54.5, 27.5), 2.6);
                    let shape = finger.min(fist);
                    let color = if shape > -1.6 || knuckle.abs() < 0.8 {
                        LINE
                    } else if nail < 0.0 {
                        NAIL
                    } else {
                        SKIN
                    };
                    if shape < 0.0 {
                        for c in 0..3 {
                            rgb[c] += color[c] / 9.0;
                        }
                        alpha += 1.0 / 9.0;
                    }
                }
            }
            // Already premultiplied: rgb sums only the covered samples.
            pixels.extend_from_slice(&[
                rgb[2].round() as u8,
                rgb[1].round() as u8,
                rgb[0].round() as u8,
                (alpha * 255.0).round() as u8,
            ]);
        }
    }
    pixels
}

/// The classic arrow, in sprite pixels.
/// How many bullet holes can be on screen at once (an AK spray makes many).
pub const HOLES: u8 = 24;
/// How many shots' bursts can play at once.
pub const BURSTS: u8 = 4;
/// Every sprite: screen, jolt, cursor, bubble, finger, gun, the holes, the
/// bursts, the skull, my own gun and the health bars.
const SPRITES: usize = 7 + 4 * VISITORS as usize + HOLES as usize + BURSTS as usize;

/// The health bars at the top of the owner's screen in battle.
pub const HUD_W: i32 = 520;
pub const HUD_H: i32 = 40;

const ARROW: [(f64, f64); 7] = [
    (1.5, 1.5),
    (1.5, 24.0),
    (7.0, 18.5),
    (11.0, 27.5),
    (15.0, 25.8),
    (11.0, 17.0),
    (18.5, 17.0),
];

/// The cursor sprite's size.
pub fn cursor_size() -> (i32, i32) {
    (SPRITE_W, SPRITE_H)
}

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
/// A neighbor's whole screen filling `w`×`h`: scaled to fit, keeping its
/// shape, centered on black, with the visitor's arrow at `cursor` (fractions
/// of the frame) drawn at full size on top.
/// Where a `fw0`×`fh0` frame goes inside a `w`×`h` picture, scaled to fit
/// and centered: its left, top, width and height.
pub fn fit_frame(fw0: u32, fh0: u32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    let (w, h) = (w.max(1), h.max(1));
    let (fw0, fh0) = (f64::from(fw0.max(1)), f64::from(fh0.max(1)));
    let scale = (w as f64 / fw0).min(h as f64 / fh0);
    let fw = ((fw0 * scale).round() as i32).clamp(1, w);
    let fh = ((fh0 * scale).round() as i32).clamp(1, h);
    ((w - fw) / 2, (h - fh) / 2, fw, fh)
}

/// A neighbor's whole screen, fitted into `w`×`h`, with my arrow at
/// `cursor` (a fraction of the frame) unless that's drawn on its own.
pub fn screen_sprite(
    frame: &Image,
    cursor: Option<(f32, f32)>,
    arrow: Color,
    w: i32,
    h: i32,
    battle: Option<&BattleView>,
) -> Vec<u8> {
    let (w, h) = (w.max(1), h.max(1));
    // Opaque black everywhere first: the bars around a frame of another shape.
    let mut pixels = [0u8, 0, 0, 255].repeat((w * h) as usize);
    let (fw0, fh0) = (frame.width.max(1) as f64, frame.height.max(1) as f64);
    if frame.width == 0
        || frame.height == 0
        || frame.rgb.len() < (frame.width as usize * frame.height as usize * 3)
    {
        return pixels;
    }
    let scale = (w as f64 / fw0).min(h as f64 / fh0);
    let (fx, fy, fw, fh) = fit_frame(frame.width, frame.height, w, h);
    // Nearest source column for each target column, worked out once.
    let columns: Vec<usize> = (0..fw)
        .map(|x| (((x as f64 + 0.5) / scale) as u32).min(frame.width - 1) as usize)
        .collect();
    for y in 0..fh {
        let sy = (((y as f64 + 0.5) / scale) as u32).min(frame.height - 1) as usize;
        let src = &frame.rgb[sy * frame.width as usize * 3..];
        let row = ((fy + y) * w + fx) as usize * 4;
        for (x, &sx) in columns.iter().enumerate() {
            let s = sx * 3;
            let d = row + x * 4;
            pixels[d] = src[s + 2];
            pixels[d + 1] = src[s + 1];
            pixels[d + 2] = src[s];
        }
    }

    if let Some(battle) = battle {
        battle_marks(&mut pixels, w, h, (fx, fy, fw, fh), arrow, battle);
    }

    // The visitor's arrow, at its real size.
    let Some(cursor) = cursor else {
        return pixels;
    };
    let sprite = cursor_sprite(arrow);
    let tip_x = fx as f64 + cursor.0 as f64 * fw as f64 - HOTSPOT.0;
    let tip_y = fy as f64 + cursor.1 as f64 * fh as f64 - HOTSPOT.1;
    for sy in 0..SPRITE_H {
        for sx in 0..SPRITE_W {
            let (px, py) = (tip_x.round() as i32 + sx, tip_y.round() as i32 + sy);
            if px < 0 || py < 0 || px >= w || py >= h {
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

pub fn bubble_sprite(
    frame: &Image,
    cursor: (f32, f32),
    border: Color,
    arrow: Color,
    battle: Option<&BattleView>,
) -> Vec<u8> {
    let (w, h) = (BUBBLE_W, BUBBLE_H);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    // The frame (a whole screen, shrunk to fit) sits centered; the bubble's
    // frame hugs it, and the rest of the sprite stays transparent.
    let inside = (w - 2 * BUBBLE_BORDER, h - 2 * BUBBLE_BORDER);
    let fw = (frame.width as i32).min(inside.0);
    let fh = (frame.height as i32).min(inside.1);
    let fx = BUBBLE_BORDER + (inside.0 - fw) / 2;
    let fy = BUBBLE_BORDER + (inside.1 - fh) / 2;
    let (bx, by) = (fx - BUBBLE_BORDER, fy - BUBBLE_BORDER);
    let (bw, bh) = (fw + 2 * BUBBLE_BORDER, fh + 2 * BUBBLE_BORDER);
    let background = [24u8, 18, 20]; // BGR of the app's dark background

    for py in 0..h {
        for px in 0..w {
            let coverage = rounded_rect_coverage(px - bx, py - by, bw, bh, BUBBLE_RADIUS);
            if coverage <= 0.0 {
                continue;
            }
            let inner = rounded_rect_coverage(
                px - bx - BUBBLE_BORDER + 1,
                py - by - BUBBLE_BORDER + 1,
                bw - 2 * BUBBLE_BORDER + 2,
                bh - 2 * BUBBLE_BORDER + 2,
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

    if let Some(battle) = battle {
        battle_marks(&mut pixels, w, h, (fx, fy, fw, fh), arrow, battle);
    }

    // The visitor's arrow, composited on top.
    let sprite = cursor_sprite(arrow);
    let tip_x = fx as f64 + cursor.0 as f64 * fw as f64 - HOTSPOT.0;
    let tip_y = fy as f64 + cursor.1 as f64 * fh as f64 - HOTSPOT.1;
    for sy in 0..SPRITE_H {
        for sx in 0..SPRITE_W {
            let (px, py) = (tip_x.round() as i32 + sx, tip_y.round() as i32 + sy);
            if px < fx || py < fy || px >= fx + fw || py >= fy + fh {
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

/// What a visitor in battle sees over the neighbor's screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BattleView {
    /// Where the owner's pointer is in the frame (0..1 each way), when it
    /// is in it.
    pub owner: Option<(f32, f32)>,
    pub owner_color: Color,
    pub owner_health: u8,
    pub my_health: u8,
}

/// Draws the battle over a view: a red ring on the owner's pointer with
/// their health under it, and both health bars at the top of the frame
/// (mine on the left in `me`, theirs on the right). `frame` is where the
/// picture sits inside the `w`×`h` premultiplied BGRA `pixels`.
fn battle_marks(
    pixels: &mut [u8],
    w: i32,
    h: i32,
    frame: (i32, i32, i32, i32),
    me: Color,
    view: &BattleView,
) {
    let (fx, fy, fw, fh) = frame;
    let red = Color {
        r: 235,
        g: 45,
        b: 45,
    };
    let mut canvas = Paint {
        pixels,
        w,
        clip: (fx.max(0), fy.max(0), (fx + fw).min(w), (fy + fh).min(h)),
    };
    // The bars at the top: mine left of the middle, theirs right.
    let (bw, bh) = ((fw / 4).clamp(60, 240), 12);
    let top = fy + 14;
    let mid = fx + fw / 2;
    canvas.bar(mid - 12 - bw, top, bw, bh, view.my_health, me);
    canvas.bar(mid + 12, top, bw, bh, view.owner_health, view.owner_color);
    // The ring on the owner's pointer.
    if let Some((ox, oy)) = view.owner
        && (0.0..=1.0).contains(&ox)
        && (0.0..=1.0).contains(&oy)
    {
        let (cx, cy) = (
            fx as f64 + ox as f64 * fw as f64,
            fy as f64 + oy as f64 * fh as f64,
        );
        let (r, width) = (22.0, 3.0);
        for py in (cy - r - 12.0) as i32..=(cy + r + 12.0) as i32 {
            for px in (cx - r - 12.0) as i32..=(cx + r + 12.0) as i32 {
                let (dx, dy) = (px as f64 + 0.5 - cx, py as f64 + 0.5 - cy);
                let d = (dx * dx + dy * dy).sqrt();
                let ring = (width / 2.0 - (d - r).abs() + 0.5).clamp(0.0, 1.0);
                // Crosshair ticks through the ring.
                let tick = if (dx.abs() < 1.5 && (r - 8.0..r + 10.0).contains(&dy.abs()))
                    || (dy.abs() < 1.5 && (r - 8.0..r + 10.0).contains(&dx.abs()))
                {
                    1.0
                } else {
                    0.0
                };
                let a = f64::max(ring, tick);
                if a > 0.0 {
                    canvas.dot(px, py, red, a);
                }
            }
        }
        canvas.bar(
            cx as i32 - 30,
            (cy + r + 14.0) as i32,
            60,
            7,
            view.owner_health,
            view.owner_color,
        );
    }
}

/// Premultiplied BGRA pixels to paint on, `w` wide, only inside `clip`
/// (left, top, right, bottom).
struct Paint<'a> {
    pixels: &'a mut [u8],
    w: i32,
    clip: (i32, i32, i32, i32),
}

impl Paint<'_> {
    fn dot(&mut self, x: i32, y: i32, color: Color, alpha: f64) {
        let (l, t, r, b) = self.clip;
        if x < l || y < t || x >= r || y >= b {
            return;
        }
        let i = ((y * self.w + x) * 4) as usize;
        let a = alpha.clamp(0.0, 1.0);
        let px = &mut self.pixels[i..i + 4];
        for (c, v) in [color.b, color.g, color.r].into_iter().enumerate() {
            px[c] = (v as f64 * a + px[c] as f64 * (1.0 - a)).round() as u8;
        }
        px[3] = (255.0 * a + px[3] as f64 * (1.0 - a)).round() as u8;
    }

    /// A health bar: `health` of [`FULL_HEALTH`] filled in `color`, on a
    /// dark frame.
    fn bar(&mut self, x: i32, y: i32, bw: i32, bh: i32, health: u8, color: Color) {
        let ink = Color {
            r: 20,
            g: 20,
            b: 26,
        };
        for py in y - 2..y + bh + 2 {
            for px in x - 2..x + bw + 2 {
                self.dot(px, py, ink, 0.85);
            }
        }
        let filled = (bw as f64 * f64::from(health.min(FULL_HEALTH)) / f64::from(FULL_HEALTH))
            .round() as i32;
        for py in y..y + bh {
            for px in x..x + filled {
                self.dot(px, py, color, 1.0);
            }
        }
    }
}

/// The health bars for the top of the owner's screen in battle,
/// [`HUD_W`]×[`HUD_H`]: `left` (mine) and `right` (the visitor's), each a
/// health and a color.
pub fn hud_sprite(left: (u8, Color), right: (u8, Color)) -> Vec<u8> {
    let mut pixels = vec![0u8; (HUD_W * HUD_H * 4) as usize];
    let mut canvas = Paint {
        pixels: &mut pixels,
        w: HUD_W,
        clip: (0, 0, HUD_W, HUD_H),
    };
    let (bw, bh) = (HUD_W / 2 - 24, 14);
    let y = (HUD_H - bh) / 2;
    canvas.bar(8, y, bw, bh, left.0, left.1);
    canvas.bar(HUD_W - 8 - bw, y, bw, bh, right.0, right.1);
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
        // Hyprland animates layers appearing and moving: no sliding holes.
        if let Ok(hyprland) = crate::desktop::hyprland::Hyprland::connect()
            && let Err(e) = hyprland.still_overlays()
        {
            warn!("overlays may animate: {e:#}");
        }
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
                dims: kind.size(),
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
        /// The size the compositor last configured.
        size: (i32, i32),
        /// The version of the pixels attached, `None` when transparent.
        shown: Option<u64>,
    }

    struct Sprite {
        kind: SpriteKind,
        /// The pictures' size: fixed, except for the screen.
        dims: (i32, i32),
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
        sprites: [Sprite; super::SPRITES],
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
                Command::ShowScreen {
                    sprite,
                    x,
                    y,
                    w,
                    h,
                    pixels,
                } => {
                    let index = self.sprite(sprite);
                    let sprite = &mut self.sprites[index];
                    sprite.dims = (w, h);
                    sprite.pixels = Some(pixels);
                    sprite.version += 1;
                    sprite.at = Some((x, y));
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
                        let dims = sprite.dims;
                        let surface = &sprite.surfaces[i];
                        surface
                            .layer
                            .set_margin(top.round() as i32, 0, 0, left.round() as i32);
                        if surface.size != dims {
                            // A new size: attach once the compositor agrees.
                            surface.layer.set_size(dims.0 as u32, dims.1 as u32);
                            surface.layer.commit();
                            continue;
                        }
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
            let (w, h) = self.sprites[index].surfaces[surface].size;
            let (buffer, canvas) =
                match self
                    .pool
                    .create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)
                {
                    Ok(created) => created,
                    Err(e) => return warn!("overlay buffer: {e}"),
                };
            // The pool may round the buffer up, so only its start is ours.
            let len = (w * h * 4) as usize;
            match pixels {
                Some(pixels) if pixels.len() == len && canvas.len() >= len => {
                    canvas[..len].copy_from_slice(pixels);
                }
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
                    SpriteKind::Screen => "pokey-screen",
                    SpriteKind::Cursor(_) => "pokey-cursor",
                    SpriteKind::Bubble => "pokey-bubble",
                    SpriteKind::Finger(_) => "pokey-finger",
                    SpriteKind::Jolt => "pokey-jolt",
                    SpriteKind::Gun(_) => "pokey-gun",
                    SpriteKind::Crosshair(_) => "pokey-crosshair",
                    SpriteKind::Hole(_) => "pokey-hole",
                    SpriteKind::Burst(_) => "pokey-burst",
                    SpriteKind::Skull => "pokey-skull",
                    SpriteKind::MyGun => "pokey-my-gun",
                    SpriteKind::Hud => "pokey-health",
                    SpriteKind::Ghost => "pokey-ghost",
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
                    size: (w, h),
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
            configure: LayerSurfaceConfigure,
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
                let (w, h) = configure.new_size;
                if w > 0 && h > 0 {
                    let surface = &mut self.sprites[index].surfaces[i];
                    if surface.size != (w as i32, h as i32) {
                        surface.size = (w as i32, h as i32);
                        // Whatever was attached is the old size.
                        surface.shown = None;
                    }
                }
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

#[cfg(target_os = "macos")]
mod macos {
    //! One borderless, click-through window per picture, floating above
    //! everything on every Space. AppKit wants windows made and changed on
    //! the main thread, where iced runs the app, so commands go there through
    //! the main dispatch queue. (Without the window, as with `--headless`,
    //! nothing drains that queue and the overlays stay hidden.)

    use std::{cell::RefCell, collections::HashMap, sync::Arc};

    use anyhow::Result;
    use dispatch2::DispatchQueue;
    use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, rc::Retained};
    use objc2_app_kit::{
        NSBackingStoreType, NSColor, NSImage, NSImageScaling, NSImageView,
        NSScreenSaverWindowLevel, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType,
        NSWindowStyleMask,
    };
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGDisplayBounds,
        CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGMainDisplayID,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use super::{Command, SpriteKind};

    /// Sends commands to the main thread. The pictures hide when the last
    /// clone goes.
    #[derive(Clone)]
    pub struct Sender {
        _alive: Arc<Alive>,
    }

    struct Alive;

    impl Drop for Alive {
        fn drop(&mut self) {
            DispatchQueue::main().exec_async(|| {
                WINDOWS.with_borrow_mut(|windows| {
                    for window in windows.values_mut() {
                        hide(window);
                    }
                });
            });
        }
    }

    impl Sender {
        pub fn send(&self, command: Command) -> Result<()> {
            DispatchQueue::main().exec_async(move || {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                WINDOWS.with_borrow_mut(|windows| apply(windows, command, mtm));
            });
            Ok(())
        }
    }

    pub fn spawn() -> Result<Sender> {
        Ok(Sender {
            _alive: Arc::new(Alive),
        })
    }

    struct Window {
        window: Retained<NSWindow>,
        view: Retained<NSImageView>,
        size: (i32, i32),
        painted: bool,
        shown: bool,
    }

    thread_local! {
        /// The windows, made the first time each picture shows (main thread).
        static WINDOWS: RefCell<HashMap<SpriteKind, Window>> = RefCell::new(HashMap::new());
    }

    fn make(kind: SpriteKind, mtm: MainThreadMarker) -> Window {
        let (w, h) = kind.size();
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w as f64, h as f64));
        // SAFETY: a plain borderless window, made on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: Pokey keeps its own reference, so AppKit must not free the
        // window when it closes.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        if kind.hidden_from_capture() {
            window.setSharingType(NSWindowSharingType::None);
        }
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect);
        view.setImageScaling(NSImageScaling::ScaleAxesIndependently);
        window.setContentView(Some(&view));
        Window {
            window,
            view,
            size: (w, h),
            painted: false,
            shown: false,
        }
    }

    fn hide(window: &mut Window) {
        if window.shown {
            window.window.orderOut(None);
            window.shown = false;
        }
    }

    fn apply(windows: &mut HashMap<SpriteKind, Window>, command: Command, mtm: MainThreadMarker) {
        match command {
            Command::Show {
                sprite,
                x,
                y,
                pixels,
            } => {
                let window = windows.entry(sprite).or_insert_with(|| make(sprite, mtm));
                if let Some(pixels) = pixels {
                    let Some(image) = picture(&pixels, window.size) else {
                        return;
                    };
                    window.view.setImage(Some(&image));
                    window.painted = true;
                }
                if !window.painted {
                    return;
                }
                // Cocoa counts from the main display's bottom-left corner,
                // upwards; Pokey from its top-left, downwards.
                let main = CGDisplayBounds(CGMainDisplayID());
                let bottom = main.size.height - y - f64::from(window.size.1);
                window.window.setFrameOrigin(NSPoint::new(x, bottom));
                if !window.shown {
                    window.window.orderFrontRegardless();
                    window.shown = true;
                }
            }
            Command::Hide { sprite } => {
                if let Some(window) = windows.get_mut(&sprite) {
                    hide(window);
                }
            }
            Command::ShowScreen {
                sprite,
                x,
                y,
                w,
                h,
                pixels,
            } => {
                let window = windows.entry(sprite).or_insert_with(|| make(sprite, mtm));
                if window.size != (w, h) {
                    let size = NSSize::new(f64::from(w), f64::from(h));
                    window.window.setContentSize(size);
                    window
                        .view
                        .setFrame(NSRect::new(NSPoint::new(0.0, 0.0), size));
                    window.size = (w, h);
                }
                let Some(image) = picture(&pixels, window.size) else {
                    return;
                };
                window.view.setImage(Some(&image));
                window.painted = true;
                let main = CGDisplayBounds(CGMainDisplayID());
                let bottom = main.size.height - y - f64::from(h);
                window.window.setFrameOrigin(NSPoint::new(x, bottom));
                if !window.shown {
                    window.window.orderFrontRegardless();
                    window.shown = true;
                }
            }
        }
    }

    /// Premultiplied BGRA pixels as an image of `w`×`h` points.
    fn picture(bgra: &[u8], (w, h): (i32, i32)) -> Option<Retained<NSImage>> {
        let (w, h) = (w as usize, h as usize);
        if bgra.len() != w * h * 4 {
            return None;
        }
        let data = CFData::from_bytes(bgra);
        let provider = CGDataProvider::with_cf_data(Some(&data))?;
        let space = CGColorSpace::new_device_rgb()?;
        // Little-endian 32-bit words with alpha first: B, G, R, A in memory.
        let info = CGBitmapInfo(
            CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0,
        );
        // SAFETY: the provider holds `w`×`h` pixels of 4 bytes, rows packed;
        // no decode array.
        let image = unsafe {
            CGImage::new(
                w,
                h,
                8,
                32,
                w * 4,
                Some(&space),
                info,
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }?;
        Some(NSImage::initWithCGImage_size(
            NSImage::alloc(),
            &image,
            NSSize::new(w as f64, h as f64),
        ))
    }
}

#[cfg(windows)]
mod windows {
    //! One layered, click-through, topmost window per picture.

    use std::{collections::HashMap, sync::mpsc};

    use anyhow::{Result, bail};
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, SIZE},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
            CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
            ReleaseDC, SelectObject,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_TOPMOST, MSG,
            PostThreadMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
            SWP_NOSIZE, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
            ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WM_APP, WNDCLASSW,
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
            WS_POPUP,
        },
    };

    use super::{Command, SpriteKind};

    /// Sends commands to the overlay thread and wakes it.
    #[derive(Clone)]
    pub struct Sender {
        tx: mpsc::Sender<Command>,
        thread: u32,
    }

    impl Sender {
        pub fn send(&self, command: Command) -> Result<()> {
            self.tx.send(command)?;
            // SAFETY: posts a message to our own overlay thread.
            unsafe { PostThreadMessageW(self.thread, WM_APP, 0, 0) };
            Ok(())
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    pub fn spawn() -> Result<Sender> {
        let (tx, rx) = mpsc::channel::<Command>();
        let (ready_tx, ready) = mpsc::channel::<Option<u32>>();
        std::thread::Builder::new()
            .name("pokey-overlay".into())
            .spawn(move || {
                // SAFETY: Win32 window creation and a message loop on this
                // thread; handles stay on this thread.
                unsafe { run(rx, ready_tx) }
            })?;
        match ready.recv() {
            Ok(Some(thread)) => Ok(Sender { tx, thread }),
            _ => bail!("could not create the overlay windows"),
        }
    }

    struct Window {
        hwnd: HWND,
        size: (i32, i32),
        pixels: Option<std::sync::Arc<Vec<u8>>>,
        shown: bool,
    }

    unsafe fn run(rx: mpsc::Receiver<Command>, ready: mpsc::Sender<Option<u32>>) {
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class = wide("PokeyOverlay");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let mut windows = HashMap::new();
            for kind in SpriteKind::ALL {
                let (w, h) = kind.size();
                let title = wide("Pokey");
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    w,
                    h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    let _ = ready.send(None);
                    return;
                }
                if kind.hidden_from_capture() {
                    // Windows 10 2004 and newer; older ones still show it.
                    SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
                windows.insert(
                    kind,
                    Window {
                        hwnd,
                        size: (w, h),
                        pixels: None,
                        shown: false,
                    },
                );
            }
            let _ = ready.send(Some(GetCurrentThreadId()));

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_APP {
                    while let Ok(command) = rx.try_recv() {
                        apply(&mut windows, command);
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe fn apply(windows: &mut HashMap<SpriteKind, Window>, command: Command) {
        unsafe {
            match command {
                Command::Show {
                    sprite,
                    x,
                    y,
                    pixels,
                } => {
                    let Some(window) = windows.get_mut(&sprite) else {
                        return;
                    };
                    let (x, y) = (x.round() as i32, y.round() as i32);
                    match pixels {
                        Some(pixels) => {
                            window.pixels = Some(pixels);
                            paint(window, x, y);
                        }
                        None if window.pixels.is_some() => {
                            SetWindowPos(
                                window.hwnd,
                                HWND_TOPMOST,
                                x,
                                y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                        None => return,
                    }
                    if !window.shown {
                        ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
                        window.shown = true;
                    }
                }
                Command::Hide { sprite } => {
                    if let Some(window) = windows.get_mut(&sprite)
                        && window.shown
                    {
                        ShowWindow(window.hwnd, SW_HIDE);
                        window.shown = false;
                    }
                }
                Command::ShowScreen {
                    sprite,
                    x,
                    y,
                    w,
                    h,
                    pixels,
                } => {
                    let Some(window) = windows.get_mut(&sprite) else {
                        return;
                    };
                    window.size = (w, h);
                    window.pixels = Some(pixels);
                    paint(window, x.round() as i32, y.round() as i32);
                    if !window.shown {
                        ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
                        window.shown = true;
                    }
                }
            }
        }
    }

    /// Puts the window's pixels on screen at `x`,`y`.
    unsafe fn paint(window: &Window, x: i32, y: i32) {
        let Some(pixels) = window.pixels.as_ref() else {
            return;
        };
        let (w, h) = window.size;
        if pixels.len() != (w * h * 4) as usize {
            return;
        }
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let memory = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                memory,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if !bitmap.is_null() && !bits.is_null() {
                // Premultiplied BGRA top-down: exactly what the DIB wants.
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
                let old = SelectObject(memory, bitmap);
                let position = POINT { x, y };
                let size = SIZE { cx: w, cy: h };
                let origin = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                UpdateLayeredWindow(
                    window.hwnd,
                    screen,
                    &position,
                    &size,
                    memory,
                    &origin,
                    0,
                    &blend,
                    ULW_ALPHA,
                );
                SelectObject(memory, old);
                DeleteObject(bitmap);
            }
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_fills_and_keeps_shape() {
        // A 4x2 red frame shown on an 8x8 screen: it fills the width, sits
        // in the middle, black bars above and below.
        let frame = Image {
            width: 4,
            height: 2,
            rgb: [255u8, 0, 0].repeat(8),
        };
        let white = Color {
            r: 255,
            g: 255,
            b: 255,
        };
        let pixels = screen_sprite(&frame, Some((2.0, 2.0)), white, 8, 8, None);
        assert_eq!(pixels.len(), 8 * 8 * 4);
        let at = |x: usize, y: usize| &pixels[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4];
        assert_eq!(at(0, 0), &[0, 0, 0, 255], "bar above");
        assert_eq!(at(0, 7), &[0, 0, 0, 255], "bar below");
        assert_eq!(at(0, 2), &[0, 0, 255, 255], "red, as BGRA");
        assert_eq!(at(7, 5), &[0, 0, 255, 255]);
    }

    #[test]
    fn screen_survives_a_bad_frame() {
        let frame = Image {
            width: 10,
            height: 10,
            rgb: vec![0; 5],
        };
        let red = Color { r: 255, g: 0, b: 0 };
        assert_eq!(
            screen_sprite(&frame, Some((0.5, 0.5)), red, 3, 2, None).len(),
            3 * 2 * 4
        );
    }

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
    fn finger_points_toward_the_edge() {
        for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            let sprite = finger_sprite(edge);
            let (tx, ty) = finger_tip(edge);
            // Just behind the tip (toward the fist) is finger; just past it is not.
            let (dx, dy) = match edge {
                Edge::Right => (1.0, 0.0),
                Edge::Left => (-1.0, 0.0),
                Edge::Bottom => (0.0, 1.0),
                Edge::Top => (0.0, -1.0),
            };
            let behind = pixel(
                &sprite,
                FINGER,
                (tx - dx * 6.0) as i32,
                (ty - dy * 6.0) as i32,
            );
            let past = pixel(
                &sprite,
                FINGER,
                (tx + dx * 2.0) as i32,
                (ty + dy * 2.0) as i32,
            );
            assert!(behind[3] > 200, "{edge}: finger behind the tip");
            assert_eq!(past[3], 0, "{edge}: nothing past the tip");
        }
    }

    #[test]
    fn bubble_has_round_corners_a_border_and_the_frame() {
        let frame = Image {
            width: 480,
            height: 300,
            rgb: [10u8, 200, 30].repeat(480 * 300),
        };
        let border = Color { r: 250, g: 0, b: 0 };
        let pixels = bubble_sprite(&frame, (0.9, 0.9), border, Color::DEFAULT, None);
        assert_eq!(pixel(&pixels, BUBBLE_W, 0, 0)[3], 0, "rounded corner");
        let edge = pixel(&pixels, BUBBLE_W, BUBBLE_W / 2, 1);
        assert_eq!(edge, [0, 0, 250, 255], "border in the friend's color");
        let middle = pixel(&pixels, BUBBLE_W, BUBBLE_W / 2, BUBBLE_H / 2);
        assert_eq!(middle, [30, 200, 10, 255], "the frame, as BGRA");
    }
}
