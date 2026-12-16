//! The gun's pictures, drawn in software: the guns themselves (with their
//! kick), cracked-glass bullet holes, the burst of a shot (flash, shockwave,
//! sparks, debris, smoke and the spent casing) and the jolt, a shaken copy of
//! the screen around a hit. Everything comes out as premultiplied BGRA.

use std::f64::consts::TAU;

use crate::{config::Color, protocol::Weapon};

use super::screen::Image;

/// Size of the gun sprite: a pointer holding a gun, with room for the
/// longest gun turned any way, its kick and its climb.
pub const GUN_W: i32 = 400;
pub const GUN_H: i32 = 400;
/// Where the pointer is in the gun sprite: its middle.
pub const GUN_HOTSPOT: (f64, f64) = (GUN_W as f64 / 2.0, GUN_H as f64 / 2.0);
/// Where the pointer's hand holds the gun's grip, from the pointer's tip.
const HAND: (f64, f64) = (11.0, 19.0);
/// Which way a gun points at first: left, like the pictures.
pub const AIM_LEFT: f64 = std::f64::consts::PI;

/// Size of a bullet hole sprite.
pub const HOLE: i32 = 112;

/// Size of a burst sprite, centered on the hit.
pub const BURST_W: i32 = 320;
pub const BURST_H: i32 = 300;
const BURST_CENTER: (f64, f64) = (160.0, 150.0);

/// The skull marking a knocked-out pointer.
pub const SKULL: i32 = 96;
/// The crosshair a visitor aims their gun with, square.
pub const CROSS: i32 = 44;

/// How much screen the jolt shakes around a hit.
pub const JOLT_W: i32 = 420;
pub const JOLT_H: i32 = 300;
/// How far the jolt's edges fade into the real screen.
const JOLT_FEATHER: f64 = 48.0;

/// The guns' pictures: straight RGBA, pointing left.
struct Picture {
    rgba: &'static [u8],
    w: i32,
    h: i32,
    /// The muzzle's tip.
    muzzle: (f64, f64),
    /// What the kick turns around: the grip.
    pivot: (f64, f64),
}

const PISTOL: Picture = Picture {
    rgba: include_bytes!("../../assets/gun.rgba"),
    w: 60,
    h: 38,
    muzzle: (2.0, 7.0),
    pivot: (44.0, 30.0),
};

const AK: Picture = Picture {
    rgba: include_bytes!("../../assets/ak47.rgba"),
    w: 132,
    h: 46,
    muzzle: (2.0, 8.7),
    pivot: (88.0, 26.0),
};

const SHOTGUN: Picture = Picture {
    rgba: include_bytes!("../../assets/shotgun.rgba"),
    w: 128,
    h: 36,
    muzzle: (2.0, 8.2),
    pivot: (80.0, 20.0),
};

const SNIPER: Picture = Picture {
    rgba: include_bytes!("../../assets/sniper.rgba"),
    w: 164,
    h: 40,
    muzzle: (2.0, 16.6),
    pivot: (104.0, 24.0),
};

impl Weapon {
    fn picture(self) -> &'static Picture {
        match self {
            Weapon::Pistol => &PISTOL,
            Weapon::Ak => &AK,
            Weapon::Shotgun => &SHOTGUN,
            Weapon::Sniper => &SNIPER,
        }
    }
}

/// A picture being drawn: premultiplied RGBA, 0..1.
pub struct Canvas {
    w: i32,
    h: i32,
    px: Vec<[f32; 4]>,
}

type Rgb = [f64; 3];

impl Canvas {
    pub fn new(w: i32, h: i32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![[0.0; 4]; (w * h) as usize],
        }
    }

    /// Paints `rgb` (0..255) at `alpha` over pixel `x`,`y`.
    fn over(&mut self, x: i32, y: i32, rgb: Rgb, alpha: f64) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0) as f32;
        let p = &mut self.px[(y * self.w + x) as usize];
        for c in 0..3 {
            p[c] = rgb[c] as f32 / 255.0 * a + p[c] * (1.0 - a);
        }
        p[3] = a + p[3] * (1.0 - a);
    }

    /// Pixels a shape can touch, clipped to the canvas.
    fn span(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> (i32, i32, i32, i32) {
        (
            (x0.floor() as i32).max(0),
            (y0.floor() as i32).max(0),
            (x1.ceil() as i32).min(self.w - 1),
            (y1.ceil() as i32).min(self.h - 1),
        )
    }

    /// A solid disc with a soft, one-pixel edge.
    fn disc(&mut self, cx: f64, cy: f64, r: f64, rgb: Rgb, alpha: f64) {
        let (x0, y0, x1, y1) = self.span(cx - r - 1.0, cy - r - 1.0, cx + r + 1.0, cy + r + 1.0);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                self.over(x, y, rgb, alpha * (r - d + 0.5).clamp(0.0, 1.0));
            }
        }
    }

    /// A soft glow fading out to radius `r`.
    fn glow(&mut self, cx: f64, cy: f64, r: f64, rgb: Rgb, alpha: f64) {
        let (x0, y0, x1, y1) = self.span(cx - r, cy - r, cx + r, cy + r);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                let t = (1.0 - d / r).max(0.0);
                self.over(x, y, rgb, alpha * t * t);
            }
        }
    }

    /// A line with round ends; its color runs from `from` to `to`.
    #[allow(clippy::too_many_arguments)]
    fn line(&mut self, a: (f64, f64), b: (f64, f64), width: f64, from: Rgb, to: Rgb, alpha: f64) {
        let r = width / 2.0;
        let (x0, y0, x1, y1) = self.span(
            a.0.min(b.0) - r - 1.0,
            a.1.min(b.1) - r - 1.0,
            a.0.max(b.0) + r + 1.0,
            a.1.max(b.1) + r + 1.0,
        );
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length2 = (dx * dx + dy * dy).max(1e-9);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let t = (((px - a.0) * dx + (py - a.1) * dy) / length2).clamp(0.0, 1.0);
                let d = ((px - a.0 - t * dx).powi(2) + (py - a.1 - t * dy).powi(2)).sqrt();
                let coverage = (r - d + 0.5).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    let rgb = [
                        from[0] + (to[0] - from[0]) * t,
                        from[1] + (to[1] - from[1]) * t,
                        from[2] + (to[2] - from[2]) * t,
                    ];
                    self.over(x, y, rgb, alpha * coverage);
                }
            }
        }
    }

    /// Connected lines, each pixel covered once (no darker joints).
    fn polyline(&mut self, points: &[(f64, f64)], width: f64, rgb: Rgb, alpha: f64) {
        if points.len() < 2 {
            return;
        }
        let r = width / 2.0;
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in points {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let (x0, y0, x1, y1) = self.span(x0 - r - 1.0, y0 - r - 1.0, x1 + r + 1.0, y1 + r + 1.0);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let mut nearest = f64::MAX;
                for pair in points.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                    let length2 = (dx * dx + dy * dy).max(1e-9);
                    let t = (((px - a.0) * dx + (py - a.1) * dy) / length2).clamp(0.0, 1.0);
                    let d = (px - a.0 - t * dx).powi(2) + (py - a.1 - t * dy).powi(2);
                    nearest = nearest.min(d);
                }
                let coverage = (r - nearest.sqrt() + 0.5).clamp(0.0, 1.0);
                self.over(x, y, rgb, alpha * coverage);
            }
        }
    }

    /// A circle's outline.
    fn ring(&mut self, cx: f64, cy: f64, radius: f64, width: f64, rgb: Rgb, alpha: f64) {
        let outer = radius + width / 2.0 + 1.0;
        let (x0, y0, x1, y1) = self.span(cx - outer, cy - outer, cx + outer, cy + outer);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                let coverage = (width / 2.0 - (d - radius).abs() + 0.5).clamp(0.0, 1.0);
                self.over(x, y, rgb, alpha * coverage);
            }
        }
    }

    /// A filled polygon, 4×4 samples a pixel.
    fn polygon(&mut self, points: &[(f64, f64)], rgb: Rgb, alpha: f64) {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in points {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let (x0, y0, x1, y1) = self.span(x0, y0, x1, y1);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let mut inside = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = x as f64 + (sx as f64 + 0.5) / 4.0;
                        let py = y as f64 + (sy as f64 + 0.5) / 4.0;
                        if contains(points, px, py) {
                            inside += 1;
                        }
                    }
                }
                self.over(x, y, rgb, alpha * f64::from(inside) / 16.0);
            }
        }
    }

    /// Premultiplied BGRA bytes.
    pub fn bgra(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.px.len() * 4);
        for p in &self.px {
            let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[byte(p[2]), byte(p[1]), byte(p[0]), byte(p[3])]);
        }
        out
    }
}

fn contains(points: &[(f64, f64)], x: f64, y: f64) -> bool {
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

/// A small, repeatable random number source (no dependency, same pattern
/// for the same seed).
struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Dice {
        Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.next()
    }
}

/// The gun turns toward where the pointer goes: `aim` (radians, 0 right,
/// [`AIM_LEFT`] left) eased toward the way it just moved by `dx`,`dy`.
pub fn turn(aim: f64, dx: f64, dy: f64) -> f64 {
    if dx.hypot(dy) < 2.0 {
        return aim;
    }
    let target = dy.atan2(dx);
    let diff = (target - aim + 3.0 * std::f64::consts::PI).rem_euclid(TAU) - std::f64::consts::PI;
    (aim + diff * 0.35).rem_euclid(TAU)
}

/// The art's point `q` (relative to its grip), placed in the sprite for a
/// gun aimed at `aim`, kicked up `kick` degrees and pushed back `back`.
fn place(q: (f64, f64), aim: f64, kick: f64, back: f64) -> (f64, f64) {
    let rotate = |(x, y): (f64, f64), a: f64| {
        let (sin, cos) = a.sin_cos();
        (x * cos - y * sin, x * sin + y * cos)
    };
    // Kick in the picture's own frame (clockwise raises its left muzzle).
    let q = rotate((q.0 + back, q.1), kick.to_radians());
    // Aimed right, the picture is flipped so the gun isn't upside down.
    let q = if aim.cos() > 0.0 { (q.0, -q.1) } else { q };
    let (x, y) = rotate(q, aim - AIM_LEFT);
    (GUN_HOTSPOT.0 + HAND.0 + x, GUN_HOTSPOT.1 + HAND.1 + y)
}

/// Where a gun aimed at `aim` puts its round: its muzzle, from the pointer.
pub fn muzzle(weapon: Weapon, aim: f64) -> (f64, f64) {
    let picture = weapon.picture();
    let q = (
        picture.muzzle.0 - picture.pivot.0,
        picture.muzzle.1 - picture.pivot.1,
    );
    let (x, y) = place(q, aim, 0.0, 0.0);
    (x - GUN_HOTSPOT.0, y - GUN_HOTSPOT.1)
}

/// The gun sprite: `weapon` held at the pointer and aimed at `aim`, outlined
/// in `color`, kicked up by `kick` degrees and pushed back by `back` pixels.
/// With `arrow` the pointer itself is drawn too (a visitor's: mine is the
/// real one). The pointer's tip is at [`GUN_HOTSPOT`].
pub fn gun(weapon: Weapon, color: Color, aim: f64, kick: f64, back: f64, arrow: bool) -> Vec<u8> {
    let picture = weapon.picture();
    let (w, h) = (GUN_W, GUN_H);
    let flip = aim.cos() > 0.0;
    let (ksin, kcos) = kick.to_radians().sin_cos();
    let (asin, acos) = (aim - AIM_LEFT).sin_cos();
    let anchor = (GUN_HOTSPOT.0 + HAND.0, GUN_HOTSPOT.1 + HAND.1);
    let sample = |sx: f64, sy: f64| -> [f64; 4] {
        // Bilinear, straight RGBA.
        let (fx, fy) = (sx - 0.5, sy - 0.5);
        let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
        let (tx, ty) = (fx - ix as f64, fy - iy as f64);
        let mut out = [0.0; 4];
        for (dx, dy, weight) in [
            (0, 0, (1.0 - tx) * (1.0 - ty)),
            (1, 0, tx * (1.0 - ty)),
            (0, 1, (1.0 - tx) * ty),
            (1, 1, tx * ty),
        ] {
            let (x, y) = (ix + dx, iy + dy);
            if x < 0 || y < 0 || x >= picture.w || y >= picture.h {
                continue;
            }
            let i = ((y * picture.w + x) * 4) as usize;
            let a = f64::from(picture.rgba[i + 3]) / 255.0 * weight;
            for c in 0..3 {
                out[c] += f64::from(picture.rgba[i + c]) * a;
            }
            out[3] += a;
        }
        out
    };
    // Only the box the turned picture covers is worth sampling (plus a
    // pixel for the blur, and the outline's 2 around that).
    let (mut lo, mut hi) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
    for (cx, cy) in [
        (0.0, 0.0),
        (f64::from(picture.w), 0.0),
        (0.0, f64::from(picture.h)),
        (f64::from(picture.w), f64::from(picture.h)),
    ] {
        let (px, py) = place(
            (cx - picture.pivot.0, cy - picture.pivot.1),
            aim,
            kick,
            back,
        );
        lo = (lo.0.min(px), lo.1.min(py));
        hi = (hi.0.max(px), hi.1.max(py));
    }
    let (x0, x1) = (
        ((lo.0 - 2.0).floor() as i32).max(0),
        ((hi.0 + 2.0).ceil() as i32).min(w),
    );
    let (y0, y1) = (
        ((lo.1 - 2.0).floor() as i32).max(0),
        ((hi.1 + 2.0).ceil() as i32).min(h),
    );
    let bw = (x1 - x0).max(0);
    // The gun itself, premultiplied, in sprite space (only its box).
    let mut body = vec![[0.0f64; 4]; (bw * (y1 - y0).max(0)) as usize];
    for y in y0..y1 {
        for x in x0..x1 {
            // Undo the aim, the flip, the kick and the push back.
            let (rx, ry) = (x as f64 + 0.5 - anchor.0, y as f64 + 0.5 - anchor.1);
            let (ux, uy) = (rx * acos + ry * asin, -rx * asin + ry * acos);
            let uy = if flip { -uy } else { uy };
            let (vx, vy) = (ux * kcos + uy * ksin, -ux * ksin + uy * kcos);
            let (qx, qy) = (vx - back, vy);
            body[((y - y0) * bw + x - x0) as usize] =
                sample(qx + picture.pivot.0, qy + picture.pivot.1);
        }
    }
    let at = |x: i32, y: i32| -> [f64; 4] {
        if x < x0 || y < y0 || x >= x1 || y >= y1 {
            [0.0; 4]
        } else {
            body[((y - y0) * bw + x - x0) as usize]
        }
    };
    let alpha = |x: i32, y: i32| at(x, y)[3];
    let ring = [f64::from(color.r), f64::from(color.g), f64::from(color.b)];
    // Outside the box and its outline everything stays clear.
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in (y0 - 2).max(0)..(y1 + 2).min(h) {
        for x in (x0 - 2).max(0)..(x1 + 2).min(w) {
            let p = at(x, y);
            let a = p[3].min(1.0);
            // The outline: the gun grown by 2 px, under the gun.
            let mut grown: f64 = 0.0;
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    if dx * dx + dy * dy <= 4 {
                        grown = grown.max(alpha(x + dx, y + dy));
                    }
                }
            }
            let under = grown.min(1.0) * (1.0 - a);
            let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
            let d = ((y * w + x) * 4) as usize;
            pixels[d..d + 4].copy_from_slice(&[
                byte(p[2] + ring[2] * under),
                byte(p[1] + ring[1] * under),
                byte(p[0] + ring[0] * under),
                byte((a + under) * 255.0),
            ]);
        }
    }
    if arrow {
        // The pointer, on top, its tip at the hotspot.
        let sprite = super::overlay::cursor_sprite(color);
        let (sw, sh) = super::overlay::cursor_size();
        let (ox, oy) = (GUN_HOTSPOT.0 as i32 - 1, GUN_HOTSPOT.1 as i32 - 1);
        for sy in 0..sh {
            for sx in 0..sw {
                let (x, y) = (ox + sx, oy + sy);
                if x < 0 || y < 0 || x >= w || y >= h {
                    continue;
                }
                let s = ((sy * sw + sx) * 4) as usize;
                let d = ((y * w + x) * 4) as usize;
                let a = f32::from(sprite[s + 3]) / 255.0;
                for c in 0..4 {
                    pixels[d + c] = (f32::from(sprite[s + c])
                        + f32::from(pixels[d + c]) * (1.0 - a))
                        .round()
                        .min(255.0) as u8;
                }
            }
        }
    }
    pixels
}

/// A bullet hole in glass: a dark, jagged core and a spiderweb of cracks.
/// `seed` picks the pattern, `scale` its size (the AK's are smaller) and
/// `opacity` fades it out.
pub fn hole(seed: u64, scale: f64, opacity: f64) -> Vec<u8> {
    let mut canvas = Canvas::new(HOLE, HOLE);
    let c = HOLE as f64 / 2.0;
    let mut dice = Dice::new(seed + 1);
    let at = |x: f64, y: f64| (c + x * scale, c + y * scale);
    let mut cracks: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut jag = |dice: &mut Dice, x0: f64, y0: f64, angle: f64, length: f64, steps: u32| {
        let mut points = vec![at(x0, y0)];
        let (mut x, mut y) = (x0, y0);
        for _ in 0..steps {
            let a = angle + dice.range(-0.35, 0.35);
            let l = length / f64::from(steps) * dice.range(0.7, 1.3);
            x += a.cos() * l;
            y += a.sin() * l;
            points.push(at(x, y));
        }
        cracks.push(points);
    };
    let spokes = 9;
    for i in 0..spokes {
        let a = f64::from(i) / f64::from(spokes) * TAU + dice.range(-0.2, 0.2);
        let length = dice.range(26.0, 44.0);
        jag(&mut dice, a.cos() * 7.0, a.sin() * 7.0, a, length, 4);
        if dice.next() < 0.6 {
            let b = a + if dice.next() < 0.5 { -1.0 } else { 1.0 } * dice.range(0.4, 0.8);
            let r0 = dice.range(14.0, 22.0);
            let length = dice.range(8.0, 16.0);
            jag(&mut dice, a.cos() * r0, a.sin() * r0, b, length, 2);
        }
    }
    // Broken rings around the core.
    for r in [13.0, 22.0] {
        let start = dice.range(0.0, TAU);
        for k in 0..5 {
            let s = start + f64::from(k) / 5.0 * TAU + dice.range(0.0, 0.3);
            let e = s + dice.range(0.5, 1.0);
            let arc: Vec<(f64, f64)> = (0..=6)
                .map(|j| {
                    let t = s + (e - s) * f64::from(j) / 6.0;
                    at(t.cos() * r, t.sin() * r)
                })
                .collect();
            cracks.push(arc);
        }
    }
    canvas.disc(c, c, 12.0 * scale, [255.0; 3], 0.18 * opacity);
    for crack in &cracks {
        canvas.polyline(crack, 2.6, [255.0, 255.0, 255.0], 0.85 * opacity);
    }
    for crack in &cracks {
        canvas.polyline(crack, 1.1, [20.0, 20.0, 30.0], 0.75 * opacity);
    }
    let core: Vec<(f64, f64)> = (0..12)
        .map(|i| {
            let a = f64::from(i) / 12.0 * TAU;
            let r = dice.range(5.5, 8.5);
            at(a.cos() * r, a.sin() * r)
        })
        .collect();
    let mut rim = core.clone();
    rim.push(core[0]);
    canvas.polyline(&rim, 2.8, [255.0, 255.0, 255.0], 0.9 * opacity);
    canvas.polygon(&core, [13.0, 13.0, 20.0], opacity);
    canvas.bgra()
}

/// The crosshair on a visitor's pointer while they hold a gun: a ring and
/// four ticks in their color, outlined dark, [`CROSS`] square, centered.
pub fn crosshair(color: Color) -> Vec<u8> {
    let mut c = Canvas::new(CROSS, CROSS);
    let ink: Rgb = [16.0, 16.0, 22.0];
    let mine: Rgb = [f64::from(color.r), f64::from(color.g), f64::from(color.b)];
    let m = f64::from(CROSS) / 2.0;
    let ticks = [
        ((m, 3.0), (m, m - 7.0)),
        ((m, m + 7.0), (m, f64::from(CROSS) - 3.0)),
        ((3.0, m), (m - 7.0, m)),
        ((m + 7.0, m), (f64::from(CROSS) - 3.0, m)),
    ];
    for (width, rgb) in [(5.5, ink), (2.5, mine)] {
        c.ring(m, m, 12.0, width, rgb, 1.0);
        for &(a, b) in &ticks {
            c.line(a, b, width, rgb, rgb, 1.0);
        }
    }
    c.disc(m, m, 2.6, ink, 1.0);
    c.disc(m, m, 1.4, mine, 1.0);
    c.bgra()
}

/// A cartoon skull over crossed bones, [`SKULL`] square, faded to `opacity`.
pub fn skull(opacity: f64) -> Vec<u8> {
    let mut c = Canvas::new(SKULL, SKULL);
    let ink: Rgb = [24.0, 22.0, 30.0];
    let bone: Rgb = [246.0, 240.0, 226.0];
    let a = opacity.clamp(0.0, 1.0);
    // Crossed bones behind, ink first so they get an outline.
    for (from, to) in [((14.0, 86.0), (82.0, 50.0)), ((14.0, 50.0), (82.0, 86.0))] {
        c.line(from, to, 14.0, ink, ink, a);
        for (x, y) in [from, to] {
            c.disc(x, y, 9.0, ink, a);
        }
    }
    for (from, to) in [((14.0, 86.0), (82.0, 50.0)), ((14.0, 50.0), (82.0, 86.0))] {
        c.line(from, to, 9.0, bone, bone, a);
        for (x, y) in [from, to] {
            c.disc(x, y, 6.5, bone, a);
        }
    }
    // Head and jaw.
    c.disc(48.0, 38.0, 31.0, ink, a);
    c.polygon(
        &[(29.0, 52.0), (67.0, 52.0), (65.0, 80.0), (31.0, 80.0)],
        ink,
        a,
    );
    c.disc(48.0, 38.0, 28.0, bone, a);
    c.polygon(
        &[(32.0, 54.0), (64.0, 54.0), (62.0, 77.0), (34.0, 77.0)],
        bone,
        a,
    );
    // Eyes, nose and teeth.
    c.disc(37.5, 40.0, 8.5, ink, a);
    c.disc(58.5, 40.0, 8.5, ink, a);
    c.polygon(&[(48.0, 49.0), (43.5, 58.0), (52.5, 58.0)], ink, a);
    for x in [40.0, 48.0, 56.0] {
        c.line((x, 64.0), (x, 77.0), 2.2, ink, ink, a);
    }
    c.line((34.0, 70.0), (62.0, 70.0), 2.0, ink, ink, a);
    c.bgra()
}

/// How long a shot's burst lasts, in seconds.
pub fn burst_length(weapon: Weapon) -> f64 {
    match weapon {
        Weapon::Pistol | Weapon::Shotgun => 1.45,
        Weapon::Sniper => 1.8,
        Weapon::Ak => 1.0,
    }
}

fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

fn ease_in(t: f64) -> f64 {
    t.clamp(0.0, 1.0).powi(2)
}

/// Height of something thrown up `up` pixels that then falls `fall` below
/// where it started, at progress `p` (0..1). Negative is up.
fn toss(p: f64, up: f64, fall: f64) -> f64 {
    if p < 0.3 {
        -up * ease_out(p / 0.3)
    } else {
        -up + (up + fall) * ease_in((p - 0.3) / 0.7)
    }
}

/// One frame of a shot's burst, `t` seconds after it, centered on the hit
/// (and, for the casing, the muzzle). `casing_dx` says where the gun throws
/// its casing from, right of the muzzle.
pub fn burst(weapon: Weapon, seed: u64, t: f64) -> Vec<u8> {
    let mut canvas = Canvas::new(BURST_W, BURST_H);
    let (cx, cy) = BURST_CENTER;
    let big = weapon != Weapon::Ak;
    let size: f64 = match weapon {
        Weapon::Ak => 0.62,
        Weapon::Sniper => 1.35,
        _ => 1.0,
    };
    let mut dice = Dice::new(seed + 77);

    // Smoke, under everything else.
    let puffs: &[f64] = if big { &[0.04, 0.14, 0.26] } else { &[0.04] };
    let smoke_length = if big { 1.15 } else { 0.8 };
    for &delay in puffs {
        let (dx, rise, drift) = (
            dice.range(-10.0, 10.0),
            dice.range(40.0, 70.0),
            dice.range(-20.0, 20.0),
        );
        let p = (t - delay) / smoke_length;
        if (0.0..1.0).contains(&p) {
            let e = ease_out(p);
            let r = 22.0 * (0.3 + 1.7 * e) * size.max(0.8);
            canvas.glow(
                cx + dx * size + drift * e,
                cy - rise * e,
                r,
                [200.0, 200.0, 210.0],
                0.8 * (1.0 - p),
            );
        }
    }

    // The flash's glow and the shockwave ring.
    if t < 0.15 {
        let k = 1.0 - t / 0.15;
        canvas.glow(cx, cy, 48.0 * size, [255.0, 220.0, 120.0], 0.9 * k);
    }
    if big && t < 0.32 {
        let p = t / 0.32;
        let r = 30.0 * (0.2 + 2.4 * ease_out(p));
        let fade = 1.0 - p;
        canvas.ring(
            cx,
            cy,
            r,
            3.0 + 4.0 * fade,
            [255.0, 180.0, 60.0],
            0.6 * fade,
        );
        canvas.ring(
            cx,
            cy,
            r,
            1.5 + 3.0 * fade,
            [255.0, 255.0, 255.0],
            0.95 * fade,
        );
    }

    // Sparks: streaks shooting out, white-hot heads and orange tails.
    let sparks = if big { 16 } else { 7 };
    for k in 0..sparks {
        let angle = f64::from(k) / f64::from(sparks) * TAU + dice.range(-0.17, 0.17);
        let reach = dice.range(55.0, 120.0) * size;
        let length = dice.range(260.0, 420.0) / 1000.0;
        let streak = dice.range(8.0, 16.0) * size;
        let p = t / length;
        if p < 1.0 {
            let head = 6.0 + (reach - 6.0) * ease_out(p);
            let tail = (head - streak * (1.4 - 1.1 * p)).max(0.0);
            let (dx, dy) = angle.sin_cos();
            let (dx, dy) = (dy, dx);
            canvas.line(
                (cx + dx * tail, cy + dy * tail),
                (cx + dx * head, cy + dy * head),
                3.0,
                [255.0, 140.0, 30.0],
                [255.0, 255.0, 235.0],
                1.0 - p,
            );
        }
    }

    // Debris: chips of screen tossed out, spinning, falling.
    let chips = if big { 8 } else { 3 };
    for _ in 0..chips {
        let dx = dice.range(-80.0, 80.0) * size;
        let up = dice.range(25.0, 55.0) * size;
        let fall = dice.range(70.0, 140.0) * size;
        let chip = dice.range(3.0, 6.0) * size.max(0.7);
        let length = dice.range(0.6, 0.9);
        let spin = dice.range(300.0, 900.0) * if dice.next() < 0.5 { -1.0 } else { 1.0 };
        let p = t / length;
        if p < 1.0 {
            let (x, y) = (cx + dx * p, cy + toss(p, up, fall));
            let (s, c) = (spin * p).to_radians().sin_cos();
            let corner = |u: f64, v: f64| (x + u * c - v * s, y + u * s + v * c);
            let (hw, hh) = (chip / 2.0, chip * 0.35);
            let quad = [
                corner(-hw, -hh),
                corner(hw, -hh),
                corner(hw, hh),
                corner(-hw, hh),
            ];
            let fade = if p > 0.85 { (1.0 - p) / 0.15 } else { 1.0 };
            let mut edge = quad.to_vec();
            edge.push(quad[0]);
            canvas.polyline(&edge, 1.6, [255.0, 255.0, 255.0], 0.7 * fade);
            canvas.polygon(&quad, [58.0, 58.0, 70.0], fade);
        }
    }

    // The spent casing, thrown up and right from the gun.
    let casing_dx = match weapon {
        Weapon::Pistol => 28.0,
        Weapon::Ak => 70.0,
        Weapon::Shotgun => 66.0,
        Weapon::Sniper => 90.0,
    };
    let p = t / 0.8;
    if p < 1.0 {
        let (x, y) = (cx + casing_dx + 70.0 * p, cy - 3.0 + toss(p, 48.0, 120.0));
        let (s, c) = (900.0 * p).to_radians().sin_cos();
        let corner = |u: f64, v: f64| (x + u * c - v * s, y + u * s + v * c);
        let quad = [
            corner(-4.5, -2.0),
            corner(4.5, -2.0),
            corner(4.5, 2.0),
            corner(-4.5, 2.0),
        ];
        let mut edge = quad.to_vec();
        edge.push(quad[0]);
        canvas.polyline(&edge, 1.4, [107.0, 74.0, 16.0], 1.0);
        canvas.polygon(&quad, [230.0, 184.0, 84.0], 1.0);
        canvas.line(
            corner(-3.5, -1.0),
            corner(3.5, -1.0),
            1.0,
            [255.0, 232.0, 150.0],
            [255.0, 232.0, 150.0],
            0.9,
        );
    }

    // The muzzle flash: a star that pops in three steps.
    if t < 0.12 {
        let step = (t / 0.04) as usize;
        let (grow, turn, alpha): (f64, f64, f64) =
            [(1.35, 0.0, 1.0), (1.0, 22.0, 1.0), (0.7, -10.0, 0.8)][step.min(2)];
        let star = |scale: f64| -> Vec<(f64, f64)> {
            (0..16)
                .map(|i| {
                    let long = if i % 4 == 0 { 34.0 } else { 34.0 * 0.7 };
                    let r = if i % 2 == 0 { long } else { 9.0 } * scale * grow * size;
                    let a = f64::from(i) / 16.0 * TAU + turn.to_radians();
                    (cx + a.cos() * r, cy + a.sin() * r * 0.8)
                })
                .collect()
        };
        canvas.polygon(&star(1.0), [255.0, 90.0, 31.0], alpha);
        canvas.polygon(&star(0.72), [255.0, 176.0, 32.0], alpha);
        canvas.polygon(&star(0.45), [255.0, 243.0, 176.0], alpha);
        canvas.disc(cx, cy, 6.0 * size, [255.0; 3], alpha);
    }
    canvas.bgra()
}

/// The jolt: `image` (the whole monitor that was hit) moved by `dx`,`dy`,
/// its edges fading into the real screen so it looks like the screen
/// itself shook. Premultiplied BGRA, the image's size.
pub fn jolt(image: &Image, dx: i32, dy: i32) -> Vec<u8> {
    let (w, h) = (image.width as i32, image.height as i32);
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let sy = (y - dy).clamp(0, h - 1);
        for x in 0..w {
            let sx = (x - dx).clamp(0, w - 1);
            let i = ((sy * w + sx) * 3) as usize;
            let edge = x.min(y).min(w - 1 - x).min(h - 1 - y);
            if f64::from(edge) >= JOLT_FEATHER {
                pixels.extend_from_slice(&[image.rgb[i + 2], image.rgb[i + 1], image.rgb[i], 255]);
                continue;
            }
            let t = (f64::from(edge) / JOLT_FEATHER).clamp(0.0, 1.0);
            let a = t * t * (3.0 - 2.0 * t);
            let byte = |v: u8| (f64::from(v) * a).round() as u8;
            pixels.extend_from_slice(&[
                byte(image.rgb[i + 2]),
                byte(image.rgb[i + 1]),
                byte(image.rgb[i]),
                (a * 255.0).round() as u8,
            ]);
        }
    }
    pixels
}

/// The door you go through to a neighbor's screen, for the crossing
/// animation.
pub const PORTAL_W: i32 = 150;
pub const PORTAL_H: i32 = 210;

/// One frame of the crossing animation, `t` from 0 to 1: a door in the
/// neighbor's color swings open against the edge, my arrow flies into the
/// dark doorway (or, `coming_home`, out of it), and the door shuts again.
/// `edge` is the side of my screen the door stands on: the arrow moves
/// toward it. Premultiplied BGRA, [`PORTAL_W`]×[`PORTAL_H`].
pub fn portal(
    t: f64,
    door: Color,
    me: Color,
    edge: crate::config::Edge,
    coming_home: bool,
) -> Vec<u8> {
    use crate::config::Edge;
    let t = t.clamp(0.0, 1.0);
    let (w, h) = (PORTAL_W as f64, PORTAL_H as f64);
    // Fade in, hold, fade out.
    let alpha = (t / 0.12).min(1.0) * ((1.0 - t) / 0.15).min(1.0);
    // How open the door is: opens, stays open while the arrow passes, shuts.
    let open = if t < 0.3 {
        smooth(t / 0.3)
    } else if t < 0.7 {
        1.0
    } else {
        1.0 - smooth((t - 0.7) / 0.3)
    };
    // The doorway: an arch, its top a half circle.
    let (dx0, dx1, dy0, dy1) = (25.0, w - 25.0, 20.0, h - 12.0);
    let radius = (dx1 - dx0) / 2.0;
    let inside_arch = |x: f64, y: f64| {
        x >= dx0 && x <= dx1 && y <= dy1 && {
            let top = dy0 + radius;
            y >= top || ((x - (dx0 + radius)).powi(2) + (y - top).powi(2)) <= radius * radius
        }
    };
    // The door leaf, hinged on the side away from the edge, narrows as it
    // opens (seen edge-on).
    let hinge_right = matches!(edge, Edge::Left | Edge::Top);
    let leaf = (dx1 - dx0) * (1.0 - 0.85 * open);
    let (lx0, lx1) = if hinge_right {
        (dx1 - leaf, dx1)
    } else {
        (dx0, dx0 + leaf)
    };
    // The arrow: in through the doorway's middle, shrinking as it goes in.
    let pass = ((t - 0.3) / 0.4).clamp(0.0, 1.0);
    let pass = if coming_home { 1.0 - pass } else { pass };
    let arrow = cursor_frames(me);
    let scale = 2.4 - 2.0 * pass;
    let (ax, ay) = (w / 2.0, dy1 - 20.0 - (dy1 - dy0 - 60.0) * pass);
    let mut pixels = vec![0u8; (PORTAL_W * PORTAL_H * 4) as usize];
    for py in 0..PORTAL_H {
        for px in 0..PORTAL_W {
            let (x, y) = (px as f64 + 0.5, py as f64 + 0.5);
            let mut c = [0.0f64; 4]; // r, g, b, a (straight)
            if inside_arch(x, y) {
                // The dark room behind, a soft glow in the neighbor's color.
                let glow = 0.35 * (1.0 - ((y - dy0) / (dy1 - dy0)));
                c = [
                    12.0 + f64::from(door.r) * glow,
                    12.0 + f64::from(door.g) * glow,
                    18.0 + f64::from(door.b) * glow,
                    1.0,
                ];
            }
            // Frame around the doorway.
            if !inside_arch(x, y) && inside_arch_grown(x, y, dx0, dx1, dy0, dy1, radius, 6.0) {
                c = [240.0, 240.0, 240.0, 1.0];
            }
            // The arrow, while it's in the doorway.
            if pass > 0.0 && pass < 1.0 && inside_arch(x, y) {
                let sx = (x - ax) / scale + super::overlay::HOTSPOT.0;
                let sy = (y - ay) / scale + super::overlay::HOTSPOT.1;
                if sx >= 0.0 && sy >= 0.0 {
                    let (ix, iy) = (sx as i32, sy as i32);
                    if ix < super::overlay::SPRITE_W && iy < super::overlay::SPRITE_H {
                        let i = ((iy * super::overlay::SPRITE_W + ix) * 4) as usize;
                        let a = f64::from(arrow[i + 3]) / 255.0;
                        if a > 0.0 {
                            // Premultiplied BGRA in the sprite.
                            let (b, g, r) = (
                                f64::from(arrow[i]) / a.max(1e-6),
                                f64::from(arrow[i + 1]) / a.max(1e-6),
                                f64::from(arrow[i + 2]) / a.max(1e-6),
                            );
                            c = [
                                r * a + c[0] * (1.0 - a),
                                g * a + c[1] * (1.0 - a),
                                b * a + c[2] * (1.0 - a),
                                a + c[3] * (1.0 - a),
                            ];
                        }
                    }
                }
            }
            // The door leaf, over everything in the doorway.
            if inside_arch(x, y) && x >= lx0 && x <= lx1 {
                let shade = 0.75 + 0.25 * (1.0 - open);
                let mut rgb = [
                    f64::from(door.r) * shade,
                    f64::from(door.g) * shade,
                    f64::from(door.b) * shade,
                ];
                // Two panels and a knob, while it faces me.
                let u = (x - lx0) / (lx1 - lx0).max(1.0);
                let v = (y - dy0) / (dy1 - dy0);
                let panel = |v0: f64, v1: f64| u > 0.18 && u < 0.82 && v > v0 && v < v1;
                let border = |v0: f64, v1: f64| {
                    panel(v0, v1) && !(u > 0.24 && u < 0.76 && v > v0 + 0.03 && v < v1 - 0.03)
                };
                if open < 0.6 && (border(0.18, 0.5) || border(0.56, 0.88)) {
                    rgb = rgb.map(|c| (c + 255.0) / 2.0);
                }
                let knob_u = if hinge_right { 0.16 } else { 0.84 };
                if open < 0.6 && (u - knob_u).abs() < 0.07 && (v - 0.55).abs() < 0.03 {
                    rgb = [250.0, 200.0, 60.0];
                }
                c = [rgb[0], rgb[1], rgb[2], 1.0];
            }
            let a = c[3] * alpha;
            let i = ((py * PORTAL_W + px) * 4) as usize;
            pixels[i] = (c[2].clamp(0.0, 255.0) * a) as u8;
            pixels[i + 1] = (c[1].clamp(0.0, 255.0) * a) as u8;
            pixels[i + 2] = (c[0].clamp(0.0, 255.0) * a) as u8;
            pixels[i + 3] = (a * 255.0) as u8;
        }
    }
    pixels
}

fn smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[allow(clippy::too_many_arguments)]
fn inside_arch_grown(x: f64, y: f64, x0: f64, x1: f64, y0: f64, y1: f64, r: f64, by: f64) -> bool {
    let (x0, x1, y0, y1, r) = (x0 - by, x1 + by, y0 - by, y1 + by, r + by);
    x >= x0 && x <= x1 && y <= y1 && {
        let top = y0 + r;
        y >= top || ((x - (x0 + r)).powi(2) + (y - top).powi(2)) <= r * r
    }
}

/// My arrow's sprite, made once per color.
fn cursor_frames(me: Color) -> std::sync::Arc<Vec<u8>> {
    use std::sync::{Arc, Mutex};
    static CACHE: Mutex<Option<(Color, Arc<Vec<u8>>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((color, pixels)) = cache.as_ref()
        && *color == me
    {
        return pixels.clone();
    }
    let pixels = Arc::new(super::overlay::cursor_sprite(me));
    *cache = Some((me, pixels.clone()));
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = Color {
        r: 0xe5,
        g: 0x48,
        b: 0x4d,
    };

    fn coverage(pixels: &[u8]) -> usize {
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count()
    }

    #[test]
    fn sprites_have_their_sizes() {
        assert_eq!(crosshair(RED).len(), (CROSS * CROSS * 4) as usize);
        for weapon in Weapon::ALL {
            assert_eq!(
                gun(weapon, RED, AIM_LEFT, 0.0, 0.0, true).len(),
                (GUN_W * GUN_H * 4) as usize
            );
            assert_eq!(
                gun(weapon, RED, 0.3, 26.0, 12.0, false).len(),
                (GUN_W * GUN_H * 4) as usize
            );
            assert_eq!(
                burst(weapon, 3, 0.05).len(),
                (BURST_W * BURST_H * 4) as usize
            );
        }
        assert_eq!(hole(1, 1.0, 1.0).len(), (HOLE * HOLE * 4) as usize);
        assert_eq!(skull(1.0).len(), (SKULL * SKULL * 4) as usize);
    }

    #[test]
    fn the_muzzle_is_where_the_round_goes() {
        for weapon in Weapon::ALL {
            for aim in [AIM_LEFT, 0.0, 1.2, -2.0] {
                let pixels = gun(weapon, RED, aim, 0.0, 0.0, false);
                let (dx, dy) = muzzle(weapon, aim);
                let (x, y) = (
                    (GUN_HOTSPOT.0 + dx).round() as i32,
                    (GUN_HOTSPOT.1 + dy).round() as i32,
                );
                let near = (-3..=3).any(|oy| {
                    (-3..=3).any(|ox| pixels[(((y + oy) * GUN_W + x + ox) * 4 + 3) as usize] > 0)
                });
                assert!(near, "{weapon:?} aimed at {aim}");
            }
        }
    }

    #[test]
    fn the_gun_turns_toward_where_the_pointer_goes() {
        let mut aim = AIM_LEFT;
        for _ in 0..30 {
            aim = turn(aim, 0.0, -10.0);
        }
        // Up is -π/2, the same as 3π/2.
        assert!((aim - 1.5 * std::f64::consts::PI).abs() < 0.05, "{aim}");
        // Standing still changes nothing.
        assert_eq!(turn(aim, 0.5, 0.5), aim);
        // Aimed right, the muzzle is right of the pointer.
        assert!(muzzle(Weapon::Ak, 0.0).0 > 40.0);
        assert!(muzzle(Weapon::Ak, AIM_LEFT).0 < -40.0);
    }

    #[test]
    fn the_kick_turns_the_muzzle_up() {
        let rest = gun(Weapon::Pistol, RED, AIM_LEFT, 0.0, 0.0, false);
        let kicked = gun(Weapon::Pistol, RED, AIM_LEFT, 26.0, 12.0, false);
        let top = |pixels: &[u8]| {
            (0..GUN_H)
                .find(|y| (0..GUN_W).any(|x| pixels[((y * GUN_W + x) * 4 + 3) as usize] > 0))
                .unwrap()
        };
        assert!(top(&kicked) < top(&rest));
    }

    #[test]
    fn a_burst_dies_away() {
        for weapon in Weapon::ALL {
            assert!(coverage(&burst(weapon, 9, 0.02)) > 1000);
            assert_eq!(coverage(&burst(weapon, 9, burst_length(weapon))), 0);
        }
    }

    #[test]
    fn holes_differ_and_fade() {
        assert_ne!(hole(1, 1.0, 1.0), hole(2, 1.0, 1.0));
        assert!(coverage(&hole(1, 0.62, 1.0)) < coverage(&hole(1, 1.0, 1.0)));
        assert_eq!(coverage(&hole(1, 1.0, 0.0)), 0);
    }

    #[test]
    fn the_jolt_moves_and_fades_at_the_edges() {
        let image = Image {
            width: JOLT_W as u32,
            height: JOLT_H as u32,
            rgb: (0..JOLT_W * JOLT_H)
                .flat_map(|i| [(i % 251) as u8, 0, 0])
                .collect(),
        };
        let still = jolt(&image, 0, 0);
        let moved = jolt(&image, 6, -4);
        assert_eq!(still.len(), (JOLT_W * JOLT_H * 4) as usize);
        assert_ne!(still, moved);
        assert_eq!(still[3], 0, "corner fades out");
        let middle = (((JOLT_H / 2) * JOLT_W + JOLT_W / 2) * 4 + 3) as usize;
        assert_eq!(still[middle], 255);
    }
}
