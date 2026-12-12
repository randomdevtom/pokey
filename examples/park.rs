//! Live check of lending's parking: `park <window address> [seconds]`.
//! Parks the window on Pokey's hidden monitor, types "hi" + Enter into it,
//! waits, then brings it home. Leaves the owner's focus alone.

use std::time::Duration;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let address = args.next().expect("usage: park <window address> [seconds]");
    let seconds: u64 = args.next().map_or(Ok(5), |s| s.parse())?;
    let mut parking = pokey::lend::native_parking(None)?;
    let window = parking.window(&address)?.expect("no such window");
    println!("before: {window:?}");
    let rect = parking.park(&window, (800, 500))?;
    println!("parked at {rect:?}");
    // h, i, Enter.
    for key in [35, 23, 28] {
        parking.send_key(&address, &[], key)?;
    }
    std::thread::sleep(Duration::from_secs(seconds));
    let rect = parking.resize(&address, (640, 400))?;
    println!("resized to {rect:?}");
    parking.unpark(&window)?;
    println!("after: {:?}", parking.window(&address)?);
    parking.close();
    Ok(())
}
