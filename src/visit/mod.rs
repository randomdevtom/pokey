//! Visiting: your cursor on your friend's screen, and theirs on yours.

pub mod bubble;
pub mod effects;
pub mod fx;
pub mod guest;
pub mod host;
pub mod overlay;
pub mod range;
pub mod screen;
pub mod video;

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
    /// The real input emulation, on a thread of its own (started on first
    /// use).
    Native { thread: Option<EmulatorThread> },
    /// Logs instead of injecting (the simulated friend).
    Fake,
}

type Job = (Input, tokio::sync::oneshot::Sender<Result<()>>);

/// The thread that owns the input emulation. On Windows and macOS it starts
/// key repeats with `spawn_local`, which panics outside a `LocalSet`: the
/// thread runs everything inside one.
pub struct EmulatorThread {
    jobs: tokio::sync::mpsc::UnboundedSender<Job>,
    /// The answer to an input that took longer than [`APPLY_WAIT`], while
    /// it's still not there.
    late: Option<tokio::sync::oneshot::Receiver<Result<()>>>,
}

/// How long to wait for the system to take one input. It can take forever: a
/// compositor that stopped answering, a permission dialog nobody clicks, a
/// computer without a keyboard. Whoever waited along froze with it.
const APPLY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

impl EmulatorThread {
    fn spawn() -> Result<EmulatorThread> {
        let (jobs, mut rx) = tokio::sync::mpsc::unbounded_channel::<Job>();
        std::thread::Builder::new()
            .name("pokey-emulation".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => return tracing::warn!("cannot start input emulation: {e}"),
                };
                tokio::task::LocalSet::new().block_on(&runtime, async move {
                    let mut native = Native::default();
                    while let Some((input, reply)) = rx.recv().await {
                        let _ = reply.send(native.apply(input).await);
                    }
                    if let Some(mut emulation) = native.emulation.take() {
                        emulation.terminate().await;
                    }
                });
            })?;
        Ok(EmulatorThread { jobs, late: None })
    }
}

impl Emulator {
    pub fn native() -> Self {
        Emulator::Native { thread: None }
    }

    pub async fn apply(&mut self, input: Input) -> Result<()> {
        let Emulator::Native { thread } = self else {
            debug!(?input, "fake friend's computer receives input");
            return Ok(());
        };
        if thread.is_none() {
            *thread = Some(EmulatorThread::spawn()?);
        }
        let running = thread.as_mut().expect("just made");
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        if let Some(late) = running.late.as_mut() {
            if let Err(tokio::sync::oneshot::error::TryRecvError::Empty) = late.try_recv() {
                // Still busy with an earlier one. Presses and releases line
                // up behind it, so nothing stays held; moves and scrolls
                // would only play back later, out of place.
                if matches!(input, Input::Button { .. } | Input::Key { .. }) {
                    let _ = running.jobs.send((input, reply));
                }
                anyhow::bail!("the system isn't taking any input yet");
            }
            running.late = None;
        }
        if running.jobs.send((input, reply)).is_err() {
            // The thread is gone (it crashed): start a new one next time.
            *thread = None;
            anyhow::bail!("input emulation stopped");
        }
        match tokio::time::timeout(APPLY_WAIT, &mut answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                *thread = None;
                anyhow::bail!("input emulation stopped")
            }
            Err(_) => {
                running.late = Some(answer);
                anyhow::bail!("the system takes too long to take input")
            }
        }
    }
}

/// The emulation itself, living on [`EmulatorThread`].
#[derive(Default)]
struct Native {
    emulation: Option<InputEmulation>,
    /// KDE: KWin's own fake input, with no permission dialog.
    #[cfg(target_os = "linux")]
    kde: Option<crate::kde::FakeInput>,
    pressed: Vec<u32>,
    caps_locked: bool,
}

impl Native {
    async fn apply(&mut self, input: Input) -> Result<()> {
        #[cfg(target_os = "linux")]
        if self.emulation.is_none() && crate::kde::running() {
            if self.kde.is_none() {
                self.kde = Some(crate::kde::FakeInput::connect()?);
                info!("input emulation ready (KWin)");
            }
            let kde = self.kde.as_mut().expect("just made");
            let result = match input {
                Input::Motion { dx, dy } => kde.motion(dx, dy),
                Input::Button { button, pressed } => kde.button(button, pressed),
                Input::Scroll { axis, value } => kde.axis(u32::from(axis), value),
                // A notch is 120; KWin scrolls 15 a notch.
                Input::ScrollDiscrete { axis, value } => {
                    kde.axis(u32::from(axis), f64::from(value) / 120.0 * 15.0)
                }
                Input::Key { key, pressed } => kde.key(key, pressed),
            };
            if result.is_err() {
                // KWin went away: connect again next time.
                self.kde = None;
            }
            return result;
        }
        let Native {
            emulation,
            pressed,
            caps_locked,
            ..
        } = self;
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

/// Puts my pointer just inside `edge`, where it is along it now, and pushes
/// it across: the crossing starts as if I'd slid it there myself.
pub async fn go_in(
    desktop: &dyn crate::desktop::Desktop,
    edge: crate::config::Edge,
    crossed: &tokio::sync::watch::Receiver<Option<crate::protocol::Peer>>,
) -> Result<()> {
    use crate::config::Edge;
    let bounds = desktop.bounds()?;
    // A monitor whose side is the desktop's edge there: with monitors of
    // different sizes, a point picked on the whole desktop's edge can be
    // off every screen, and nothing crosses.
    let monitors = desktop.monitors().unwrap_or_else(|_| vec![bounds]);
    let touches = |m: &crate::desktop::Rect| match edge {
        Edge::Left => (m.x - bounds.x).abs() < 1.0,
        Edge::Right => (m.right() - bounds.right()).abs() < 1.0,
        Edge::Top => (m.y - bounds.y).abs() < 1.0,
        Edge::Bottom => (m.bottom() - bounds.bottom()).abs() < 1.0,
    };
    let cursor = desktop.cursor().ok();
    let monitor = monitors
        .iter()
        .filter(|m| touches(m))
        .find(|m| cursor.is_some_and(|(x, y)| m.contains(x, y)))
        .or_else(|| monitors.iter().find(|m| touches(m)))
        .copied()
        .unwrap_or(bounds);
    let along = cursor.map_or(0.5, |(x, y)| monitor.along(edge, x, y));
    let (x, y) = monitor.point_on(edge, along);
    let (inward_x, inward_y) = match edge {
        Edge::Left => (40.0, 0.0),
        Edge::Right => (-40.0, 0.0),
        Edge::Top => (0.0, 40.0),
        Edge::Bottom => (0.0, -40.0),
    };
    let mut emulator = Emulator::native();
    // A few tries: the first push can land before the edge is listening.
    for attempt in 0..4 {
        // A little way in, so the push below is movement into the edge.
        desktop.warp(x + inward_x, y + inward_y)?;
        tokio::time::sleep(std::time::Duration::from_millis(80 + 120 * attempt)).await;
        for _ in 0..14 {
            if crossed.borrow().is_some() {
                return Ok(());
            }
            let (dx, dy) = (-inward_x / 4.0, -inward_y / 4.0);
            emulator
                .apply(crate::protocol::Input::Motion { dx, dy })
                .await?;
            tokio::time::sleep(std::time::Duration::from_millis(16)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        if crossed.borrow().is_some() {
            return Ok(());
        }
        tracing::debug!(attempt, "the pointer didn't cross yet, trying again");
    }
    anyhow::bail!("the pointer didn't cross: is their door open, and the edge free?")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 0x110;

    fn click(pressed: bool) -> Input {
        Input::Button {
            button: LEFT,
            pressed,
        }
    }

    #[tokio::test]
    async fn a_system_that_takes_no_input_freezes_nobody() {
        // A thread that takes jobs and never answers, until told to.
        let (jobs, mut rx) = tokio::sync::mpsc::unbounded_channel::<Job>();
        let mut emulator = Emulator::Native {
            thread: Some(EmulatorThread { jobs, late: None }),
        };
        assert!(emulator.apply(click(true)).await.is_err(), "it gives up");
        // The release waits its turn behind the press; the move doesn't.
        let started = tokio::time::Instant::now();
        assert!(emulator.apply(click(false)).await.is_err());
        let moved = Input::Motion { dx: 1.0, dy: 0.0 };
        assert!(emulator.apply(moved).await.is_err());
        assert!(started.elapsed() < APPLY_WAIT, "without waiting again");
        // It wakes up: the press, then the release, and nothing else.
        for pressed in [true, false] {
            let (input, reply) = rx.try_recv().expect("in line");
            assert!(
                matches!(input, Input::Button { button: LEFT, pressed: p } if p == pressed),
                "{input:?}"
            );
            let _ = reply.send(Ok(()));
        }
        assert!(rx.try_recv().is_err());
        // From here on it works again.
        let answers = tokio::spawn(async move {
            let (_, reply) = rx.recv().await.expect("the next one");
            let _ = reply.send(Ok(()));
        });
        emulator.apply(click(true)).await.unwrap();
        answers.await.unwrap();
    }
}
