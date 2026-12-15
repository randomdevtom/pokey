//! Fires the visitor's gun on the monitor at `x y w h` through the real
//! overlay (`gun_look X Y W H`): the gunman walks and aims at the
//! crosshair, fires the pistol, then sprays the AK, so the gun, crosshair,
//! kick, holes, bursts and jolt can be watched or screenshotted.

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
    let target = (cx + 150.0, cy - 80.0);
    let mut body = (cx - 250.0, cy + 120.0);
    effects.show_gun(&overlay, body, target, Weapon::Pistol, red);
    // Walk right under the crosshair, turning to keep aim.
    for _ in 0..40 {
        body.0 += 12.0;
        effects.move_gun(&overlay, body, target);
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
    println!("pistol");
    effects.shoot(
        &overlay,
        target.0,
        target.1,
        Weapon::Pistol,
        0,
        Some(monitor),
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let target = (cx - 200.0, cy - 150.0);
    effects.show_gun(&overlay, body, target, Weapon::Ak, red);
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("ak");
    for round in 0..12u32 {
        let (sx, sy) = (
            target.0 + f64::from(round % 3) * 4.0,
            target.1 - f64::from(round) * 5.0,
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
