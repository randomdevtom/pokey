//! How long drawing the gun takes (`gun_cost`), in this build.
use pokey::visit::fx;
use pokey::{config::Color, protocol::Weapon};
use std::time::Instant;

fn main() {
    let color = Color {
        r: 220,
        g: 60,
        b: 60,
    };
    for weapon in [Weapon::Pistol, Weapon::Ak] {
        let start = Instant::now();
        let n = 30;
        for i in 0..n {
            std::hint::black_box(fx::gun(weapon, color, i as f64 * 0.2, 0.0, 0.0, true));
        }
        println!(
            "{weapon:?}: {:.1} ms a drawing",
            start.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
    }
}
