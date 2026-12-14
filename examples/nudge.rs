//! Moves the real pointer like a mouse would (relative motion through the
//! compositor's virtual pointer), for testing edge crossing by hand.
//!
//! cargo run --example nudge -- <dx>,<dy>,<steps> [wait:<ms>] [click]
//!     [keys:<code>+<code>+...] ...
//!
//! `click` presses and releases the left button (`press` and `release`
//! do one each); `keys:` holds Linux key
//! codes down in order and lets them go in reverse (29+56+16 is
//! Ctrl+Alt+Q).
//!
//! Every step of a move is 8 ms apart. One virtual pointer is used for the
//! whole run, like one real mouse.

use std::time::Duration;

use anyhow::Context;
use input_emulation::InputEmulation;
use input_event::{BTN_LEFT, Event, KeyboardEvent, PointerEvent};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    // The Windows and macOS emulation start key repeats with spawn_local.
    tokio::task::LocalSet::new().run_until(nudge()).await
}

async fn nudge() -> anyhow::Result<()> {
    let mut emulation = InputEmulation::new(None).await?;
    emulation.create(0).await;
    for arg in std::env::args().skip(1) {
        if let Some(ms) = arg.strip_prefix("wait:") {
            tokio::time::sleep(Duration::from_millis(ms.parse()?)).await;
            continue;
        }
        if arg == "press" || arg == "release" {
            let button = Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state: u8::from(arg == "press").into(),
            });
            emulation.consume(button, 0).await?;
            continue;
        }
        if arg == "click" {
            for state in [1, 0] {
                let button = Event::Pointer(PointerEvent::Button {
                    time: 0,
                    button: BTN_LEFT,
                    state,
                });
                emulation.consume(button, 0).await?;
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
            let key = |key, state| {
                Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key,
                    state,
                })
            };
            for &code in &codes {
                emulation.consume(key(code, 1), 0).await?;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            for &code in codes.iter().rev() {
                emulation.consume(key(code, 0), 0).await?;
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
            let motion = Event::Pointer(PointerEvent::Motion { time: 0, dx, dy });
            emulation.consume(motion, 0).await?;
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    }
    emulation.terminate().await;
    Ok(())
}
