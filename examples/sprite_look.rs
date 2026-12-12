//! Writes the gun, a bullet hole and the flash side by side as raw BGRA
//! (`sprite_look <out.bgra>`, 152x48).

use pokey::{config::Color, visit::overlay};

fn main() -> anyhow::Result<()> {
    let out = std::env::args()
        .nth(1)
        .expect("usage: sprite_look <out.bgra>");
    let pieces = [
        (
            60,
            38,
            overlay::gun_sprite(Color {
                r: 0xe5,
                g: 0x48,
                b: 0x4d,
            }),
        ),
        (40, 40, overlay::hole_sprite(3, 1.0)),
        (48, 48, overlay::flash_sprite()),
    ];
    let (w, h) = (152usize, 48usize);
    let mut canvas = vec![0u8; w * h * 4];
    let mut left = 0;
    for (pw, ph, pixels) in pieces {
        for y in 0..ph {
            for x in 0..pw {
                let s = (y * pw + x) * 4;
                let d = (y * w + left + x) * 4;
                canvas[d..d + 4].copy_from_slice(&pixels[s..s + 4]);
            }
        }
        left += pw + 2;
    }
    std::fs::write(out, canvas)?;
    Ok(())
}
