//! Shows a fake neighbor's screen over the monitor at `x y w h` for a few
//! seconds, through the real overlay (`screen_look X Y W H [SECONDS]`):
//! a gradient with a grid, so scaling and placement are easy to check.

use std::time::Duration;

use pokey::{
    config::Color,
    visit::{overlay, screen::Image},
};

fn main() -> anyhow::Result<()> {
    let args: Vec<f64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("numbers"))
        .collect();
    let [x, y, w, h] = args[..4] else {
        panic!("usage: screen_look X Y W H [SECONDS]");
    };
    let seconds = args.get(4).copied().unwrap_or(4.0);
    let (fw, fh) = (640u32, 400u32);
    let mut rgb = Vec::with_capacity((fw * fh * 3) as usize);
    for py in 0..fh {
        for px in 0..fw {
            let line = px % 80 == 0 || py % 80 == 0;
            let r = if line { 255 } else { (px * 255 / fw) as u8 };
            let g = if line { 255 } else { (py * 255 / fh) as u8 };
            rgb.extend_from_slice(&[r, g, 120]);
        }
    }
    let frame = Image {
        width: fw,
        height: fh,
        rgb,
    };
    let me = Color {
        r: 0xff,
        g: 0x5a,
        b: 0x36,
    };
    let overlay = overlay::Overlay::spawn()?;
    std::thread::sleep(Duration::from_millis(300));
    let (w, h) = (w as i32, h as i32);
    let pixels = overlay::screen_sprite(&frame, Some((0.5, 0.5)), me, w, h, None);
    overlay.show_screen(x, y, w, h, pixels);
    std::thread::sleep(Duration::from_secs_f64(seconds));
    overlay.hide_screen();
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}
