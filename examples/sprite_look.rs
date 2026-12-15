//! Writes the gun pictures, holes and burst frames as one raw BGRA contact
//! sheet (`sprite_look <out.bgra>`), and prints its size.

use pokey::{
    config::Color,
    protocol::Weapon,
    visit::fx::{self, BURST_H, BURST_W, GUN_H, GUN_W, HOLE},
};

fn main() -> anyhow::Result<()> {
    let out = std::env::args()
        .nth(1)
        .expect("usage: sprite_look <out.bgra>");
    let red = Color {
        r: 0xe5,
        g: 0x48,
        b: 0x4d,
    };
    let guns = [
        fx::gun(Weapon::Pistol, red, fx::AIM_LEFT, 0.0, 0.0, true),
        fx::gun(Weapon::Pistol, red, fx::AIM_LEFT, 26.0, 12.0, true),
        fx::gun(Weapon::Ak, red, -0.6, 0.0, 0.0, true),
        fx::gun(Weapon::Shotgun, red, 0.0, 0.0, 0.0, true),
        fx::gun(Weapon::Sniper, red, 1.9, 0.0, 0.0, true),
    ];
    let holes = [
        fx::hole(1, 1.0, 1.0),
        fx::hole(2, 1.0, 1.0),
        fx::hole(3, 0.62, 1.0),
        fx::hole(4, 1.0, 0.5),
    ];
    let times = [0.01, 0.05, 0.09, 0.2, 0.4, 0.8];
    let pistol: Vec<_> = times
        .iter()
        .map(|&t| fx::burst(Weapon::Pistol, 5, t))
        .collect();
    let ak: Vec<_> = times.iter().map(|&t| fx::burst(Weapon::Ak, 5, t)).collect();
    let rows: [(&[Vec<u8>], i32, i32); 4] = [
        (&guns, GUN_W, GUN_H),
        (&holes, HOLE, HOLE),
        (&pistol, BURST_W, BURST_H),
        (&ak, BURST_W, BURST_H),
    ];
    let w = rows
        .iter()
        .map(|(p, pw, _)| p.len() as i32 * pw)
        .max()
        .unwrap_or(0);
    let h: i32 = rows.iter().map(|(_, _, ph)| ph).sum();
    let mut canvas = vec![0u8; (w * h * 4) as usize];
    let mut top = 0;
    for (pictures, pw, ph) in rows {
        for (n, pixels) in pictures.iter().enumerate() {
            let left = n as i32 * pw;
            for y in 0..ph {
                for x in 0..pw {
                    let s = ((y * pw + x) * 4) as usize;
                    let d = (((top + y) * w + left + x) * 4) as usize;
                    canvas[d..d + 4].copy_from_slice(&pixels[s..s + 4]);
                }
            }
        }
        top += ph;
    }
    std::fs::write(out, canvas)?;
    println!("{w}x{h}");
    Ok(())
}
