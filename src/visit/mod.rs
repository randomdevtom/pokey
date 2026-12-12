//! Visiting: your cursor on your friend's screen, and theirs on yours.

pub mod bubble;
pub mod effects;
pub mod guest;
pub mod host;
pub mod overlay;
pub mod screen;

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use input_emulation::InputEmulation;
use input_event::{Event, KeyboardEvent, PointerEvent};
use tracing::{debug, info};

use crate::protocol::Input;

const EMULATION_HANDLE: u64 = 0;

/// Linux evdev codes of modifier keys and their xkb modifier mask bits.
const MODIFIERS: [(u32, u32); 8] = [
    (42, 1),    // left shift
    (54, 1),    // right shift
    (29, 4),    // left ctrl
    (97, 4),    // right ctrl
    (56, 8),    // left alt
    (100, 128), // right alt (AltGr, level 3)
    (125, 64),  // left super
    (126, 64),  // right super
];
const CAPS_LOCK: u32 = 58;
const LOCK_MASK: u32 = 2;

/// Injects the visitor's clicks, scrolls and keys on this computer.
pub enum Emulator {
    /// The real input emulation, created on first use.
    Native {
        emulation: Option<InputEmulation>,
        pressed: Vec<u32>,
        caps_locked: bool,
    },
    /// Logs instead of injecting (the simulated friend).
    Fake,
}

impl Emulator {
    pub fn native() -> Self {
        Emulator::Native {
            emulation: None,
            pressed: Vec::new(),
            caps_locked: false,
        }
    }

    pub async fn apply(&mut self, input: Input) -> Result<()> {
        let Emulator::Native {
            emulation,
            pressed,
            caps_locked,
        } = self
        else {
            debug!(?input, "fake friend's computer receives input");
            return Ok(());
        };
        if emulation.is_none() {
            let mut created = InputEmulation::new(None).await?;
            created.create(EMULATION_HANDLE).await;
            info!("input emulation ready");
            *emulation = Some(created);
        }
        let emulation = emulation.as_mut().expect("just created");
        let time = now_ms();
        let event = match input {
            Input::Motion { dx, dy } => Event::Pointer(PointerEvent::Motion { time, dx, dy }),
            Input::Button { button, pressed } => Event::Pointer(PointerEvent::Button {
                time,
                button,
                state: pressed.into(),
            }),
            Input::Scroll { axis, value } => {
                Event::Pointer(PointerEvent::Axis { time, axis, value })
            }
            Input::ScrollDiscrete { axis, value } => {
                Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value })
            }
            Input::Key { key, pressed: down } => {
                let is_modifier = key == CAPS_LOCK || MODIFIERS.iter().any(|(k, _)| *k == key);
                if down {
                    if !pressed.contains(&key) {
                        pressed.push(key);
                    }
                    if key == CAPS_LOCK {
                        *caps_locked = !*caps_locked;
                    }
                } else {
                    pressed.retain(|k| *k != key);
                }
                emulation
                    .consume(
                        Event::Keyboard(KeyboardEvent::Key {
                            time,
                            key,
                            state: down.into(),
                        }),
                        EMULATION_HANDLE,
                    )
                    .await?;
                if is_modifier {
                    let depressed = MODIFIERS
                        .iter()
                        .filter(|(k, _)| pressed.contains(k))
                        .fold(0, |mask, (_, bit)| mask | bit);
                    let locked = if *caps_locked { LOCK_MASK } else { 0 };
                    emulation
                        .consume(
                            Event::Keyboard(KeyboardEvent::Modifiers {
                                depressed,
                                latched: 0,
                                locked,
                                group: 0,
                            }),
                            EMULATION_HANDLE,
                        )
                        .await?;
                }
                return Ok(());
            }
        };
        emulation.consume(event, EMULATION_HANDLE).await?;
        Ok(())
    }
}

fn now_ms() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u32)
        .unwrap_or(0)
}
