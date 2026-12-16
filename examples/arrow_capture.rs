//! Shows a visitor's arrow at a spot (`arrow_capture X Y SECONDS`), to
//! check whether screen capture sees it.

use pokey::{config::Color, visit::overlay::Overlay};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args()
        .skip(1)
        .map(|a| a.parse::<f64>().expect("number"));
    let (x, y, secs) = (
        args.next().unwrap(),
        args.next().unwrap(),
        args.next().unwrap(),
    );
    let overlay = Overlay::spawn()?;
    let green = Color {
        r: 0xff,
        g: 0,
        b: 0xff,
    };
    overlay.show_cursor(x, y, green, "probe");
    std::thread::sleep(std::time::Duration::from_secs_f64(secs));
    overlay.hide_cursor();
    std::thread::sleep(std::time::Duration::from_millis(200));
    Ok(())
}
