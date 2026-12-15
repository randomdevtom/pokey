//! Writes what the bubble looks like for a fake 1366x768 screen, as raw
//! BGRA (`bubble_look <out.bgra>`); the size is printed.

use pokey::{
    config::Color,
    desktop::Rect,
    visit::{
        bubble::{HEIGHT, WIDTH},
        overlay::bubble_sprite,
        screen::{FakeScreen, Screen},
    },
};

fn main() -> anyhow::Result<()> {
    let out = std::env::args()
        .nth(1)
        .expect("usage: bubble_look <out.bgra>");
    let screen = FakeScreen.grab(Rect {
        x: 0.0,
        y: 0.0,
        w: 1366.0,
        h: 768.0,
    })?;
    let frame = screen.shrunk_to_fit(WIDTH as u32, HEIGHT as u32);
    let sprite = bubble_sprite(
        &frame,
        (0.3, 0.6),
        Color::DEFAULT,
        Color {
            r: 0x3e,
            g: 0x63,
            b: 0xdd,
        },
        None,
    );
    std::fs::write(out, sprite)?;
    println!("frame {}x{}", frame.width, frame.height);
    Ok(())
}
