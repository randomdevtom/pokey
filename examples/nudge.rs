//! Moves the real pointer like a mouse would (relative motion through
//! Pokey's own input emulation, as a visitor's moves arrive), for testing
//! edge crossing by hand.
//!
//! cargo run --example nudge -- <dx>,<dy>,<steps> [wait:<ms>] [click]
//!     [keys:<code>+<code>+...] ...
//!
//! `click` presses and releases the left button (`press` and `release`
//! do one each); `keys:` holds Linux key
//! codes down in order and lets them go in reverse (29+56+16 is
//! Ctrl+Alt+Q).
//!
//! Every step of a move is 8 ms apart. One emulated pointer is used for
//! the whole run, like one real mouse.

use std::time::Duration;

use anyhow::Context;
use input_event::BTN_LEFT;
use pokey::{protocol::Input, visit::Emulator};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut emulator = Emulator::native();
    for arg in std::env::args().skip(1) {
        if let Some(ms) = arg.strip_prefix("wait:") {
            tokio::time::sleep(Duration::from_millis(ms.parse()?)).await;
            continue;
        }
        if arg == "press" || arg == "release" {
            emulator
                .apply(Input::Button {
                    button: BTN_LEFT,
                    pressed: arg == "press",
                })
                .await?;
            continue;
        }
        if arg == "click" {
            for pressed in [true, false] {
                emulator
                    .apply(Input::Button {
                        button: BTN_LEFT,
                        pressed,
                    })
                    .await?;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            continue;
        }
        if let Some(codes) = arg.strip_prefix("keys:") {
            let codes: Vec<u32> = codes
                .split('+')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .with_context(|| format!("not keys:<code>+<code>: {arg}"))?;
            for &key in &codes {
                emulator.apply(Input::Key { key, pressed: true }).await?;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            for &key in codes.iter().rev() {
                emulator
                    .apply(Input::Key {
                        key,
                        pressed: false,
                    })
                    .await?;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            continue;
        }
        let parts: Vec<f64> = arg
            .split(',')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .with_context(|| format!("not <dx>,<dy>,<steps>: {arg}"))?;
        let [dx, dy, steps] = parts[..] else {
            anyhow::bail!("not <dx>,<dy>,<steps>: {arg}");
        };
        for _ in 0..steps as u32 {
            emulator.apply(Input::Motion { dx, dy }).await?;
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    }
    Ok(())
}
