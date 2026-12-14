//! Fires the visitor's gun on the monitor at `x y w h` through the real
//! overlay (`gun_look X Y W H`): the pistol twice, then an AK spray, so the
//! gun, kick, holes, bursts and jolt can be watched or screenshotted.

use std::time::Duration;

use pokey::{
    config::Color,
    desktop::Rect,
    protocol::Weapon,
    visit::{effects::Effects, overlay::Overlay},
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<f64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("numbers"))
        .collect();
    let [x, y, w, h] = args[..4] else {
        panic!("usage: gun_look X Y W H");
    };
    let monitor = Rect { x, y, w, h };
    let overlay = Overlay::spawn()?;
    let mut effects = Effects::default();
    let red = Color {
        r: 0xe5,
        g: 0x48,
        b: 0x4d,
    };
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    tokio::time::sleep(Duration::from_millis(800)).await;
    effects.show_gun(&overlay, cx - 200.0, cy, Weapon::Pistol, red);
    tokio::time::sleep(Duration::from_millis(600)).await;
    println!("pistol");
    effects.shoot(&overlay, cx - 200.0, cy, Weapon::Pistol, 0, Some(monitor));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    effects.show_gun(&overlay, cx + 100.0, cy + 60.0, Weapon::Ak, red);
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("ak");
    for round in 0..12u32 {
        let (sx, sy) = (
            cx + 100.0 + f64::from(round % 3) * 4.0,
            cy + 60.0 - f64::from(round) * 5.0,
        );
        effects.climb(&overlay, (f64::from(round) * 1.6).min(14.0));
        effects.shoot(&overlay, sx, sy, Weapon::Ak, round, Some(monitor));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    effects.climb(&overlay, 0.0);
    println!("done");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    Ok(())
}
