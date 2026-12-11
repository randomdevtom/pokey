//! Moves the real pointer like a mouse would (relative motion through the
//! compositor's virtual pointer), for testing edge crossing by hand.
//!
//! cargo run --example nudge -- <dx>,<dy>,<steps> [wait:<ms>] ...
//!
//! Every step of a move is 8 ms apart. One virtual pointer is used for the
//! whole run, like one real mouse.

use std::time::Duration;

use anyhow::Context;
use input_emulation::InputEmulation;
use input_event::{Event, PointerEvent};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut emulation = InputEmulation::new(None).await?;
    emulation.create(0).await;
    for arg in std::env::args().skip(1) {
        if let Some(ms) = arg.strip_prefix("wait:") {
            tokio::time::sleep(Duration::from_millis(ms.parse()?)).await;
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
