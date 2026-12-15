//! Writes the crossing animation's frames side by side to a PPM file
//! (`portal_look OUT.ppm`), on a grey background, to check how it looks.

use pokey::{
    config::{Color, Edge},
    visit::fx::{PORTAL_H, PORTAL_W, portal},
};

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1).expect("usage: portal_look OUT.ppm");
    let door = Color {
        r: 0xe8,
        g: 0x3e,
        b: 0x8c,
    };
    let me = Color {
        r: 0xff,
        g: 0x5a,
        b: 0x36,
    };
    let times = [0.05, 0.2, 0.35, 0.45, 0.55, 0.65, 0.8, 0.95];
    let (w, h) = (PORTAL_W as usize, PORTAL_H as usize);
    let mut rgb = vec![70u8; w * times.len() * h * 3];
    for (n, &t) in times.iter().enumerate() {
        let frame = portal(t, door, me, Edge::Right, false);
        for y in 0..h {
            for x in 0..w {
                let p = &frame[(y * w + x) * 4..][..4];
                let a = f64::from(p[3]) / 255.0;
                let o = (y * w * times.len() + n * w + x) * 3;
                for (c, s) in [(0, 2), (1, 1), (2, 0)] {
                    rgb[o + c] = (f64::from(p[s]) + 70.0 * (1.0 - a)) as u8;
                }
            }
        }
    }
    let mut ppm = format!("P6 {} {h} 255\n", w * times.len()).into_bytes();
    ppm.extend_from_slice(&rgb);
    std::fs::write(out, ppm)?;
    Ok(())
}
