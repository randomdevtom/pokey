//! The visitor's side: captures the local mouse and keyboard when the cursor
//! hits the edge that leads to the friend, and forwards them.
//!
//! Capture uses lan-mouse's `input-capture` (layer-shell edge surfaces on
//! Hyprland, low-level hooks on Windows). `Ctrl+Alt+Q` brings the cursor home.

use std::{pin::pin, sync::Arc};

use futures::StreamExt;
use input_capture::{CaptureEvent, InputCapture, Position};
use input_event::{Event, KeyboardEvent, PointerEvent, scancode::Linux};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::{
    config::Edge,
    desktop::Desktop,
    protocol::{HomeReason, Input, Message},
};

const CAPTURE_ID: u64 = 0;

/// The eject key while visiting: Ctrl+Alt+Q.
const EJECT: [Linux; 3] = [Linux::KeyLeftCtrl, Linux::KeyLeftAlt, Linux::KeyQ];

fn position(edge: Edge) -> Position {
    match edge {
        Edge::Left => Position::Left,
        Edge::Right => Position::Right,
        Edge::Top => Position::Top,
        Edge::Bottom => Position::Bottom,
    }
}

/// Converts captured input to what goes on the wire. Modifier state is not
/// forwarded: the owner's side derives it from the keys.
pub fn to_input(event: Event) -> Option<Input> {
    Some(match event {
        Event::Pointer(PointerEvent::Motion { dx, dy, .. }) => Input::Motion { dx, dy },
        Event::Pointer(PointerEvent::Button { button, state, .. }) => Input::Button {
            button,
            pressed: state != 0,
        },
        Event::Pointer(PointerEvent::Axis { axis, value, .. }) => Input::Scroll { axis, value },
        Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value }) => {
            Input::ScrollDiscrete { axis, value }
        }
        Event::Keyboard(KeyboardEvent::Key { key, state, .. }) => Input::Key {
            key,
            pressed: state != 0,
        },
        Event::Keyboard(KeyboardEvent::Modifiers { .. }) => return None,
    })
}

/// Runs the capture side until `permit` is dropped.
///
/// `permit` is `Some(edge)` while visiting is allowed (friend connected with
/// their door open), with `edge` the edge of my desktop leading to them.
pub async fn run(
    desktop: Arc<dyn Desktop>,
    mut permit: watch::Receiver<Option<Edge>>,
    mut home: mpsc::Receiver<HomeReason>,
    out: mpsc::Sender<Message>,
    visiting: watch::Sender<bool>,
) {
    let mut capture: Option<InputCapture> = None;
    let mut armed: Option<Edge> = None;
    let mut failed = false;

    loop {
        let wanted = *permit.borrow_and_update();
        if wanted != armed {
            if *visiting.borrow() {
                release(&mut capture, &visiting).await;
            }
            if let (Some(c), Some(_)) = (capture.as_mut(), armed) {
                let _ = c.destroy(CAPTURE_ID).await;
            }
            armed = None;
            if let Some(edge) = wanted {
                if capture.is_none() && !failed {
                    match create_capture().await {
                        Ok(c) => capture = Some(c),
                        Err(e) => {
                            warn!("cannot capture the cursor, so you can't visit: {e:#}");
                            failed = true;
                        }
                    }
                }
                if let Some(c) = capture.as_mut() {
                    match c.create(CAPTURE_ID, position(edge)).await {
                        Ok(()) => {
                            debug!(%edge, "edge armed");
                            armed = Some(edge);
                        }
                        Err(e) => warn!("could not watch the {edge} edge: {e}"),
                    }
                }
            }
        }

        let next_capture = async {
            match capture.as_mut() {
                Some(c) => pin!(c).next().await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            changed = permit.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            reason = home.recv() => match reason {
                None => break,
                Some(reason) => {
                    if *visiting.borrow() {
                        info!(?reason, "back home");
                        release(&mut capture, &visiting).await;
                    }
                }
            },
            event = next_capture => match event {
                None => {
                    warn!("cursor capture stopped");
                    capture = None;
                    armed = None;
                    failed = true;
                }
                Some(Err(e)) => {
                    warn!("cursor capture failed: {e}");
                    capture = None;
                    armed = None;
                    failed = true;
                }
                Some(Ok((_, CaptureEvent::Released))) => {
                    if *visiting.borrow() {
                        info!("the compositor took the cursor back: coming home");
                        let _ = out.send(Message::Leave).await;
                        visiting.send_replace(false);
                    }
                }
                Some(Ok((_, CaptureEvent::Begin))) => {
                    let Some(edge) = armed else { continue };
                    let along = match (desktop.bounds(), desktop.cursor()) {
                        (Ok(bounds), Ok((x, y))) => bounds.along(edge, x, y),
                        _ => 0.5,
                    };
                    info!("crossing to your friend");
                    visiting.send_replace(true);
                    let _ = out.send(Message::Enter { along }).await;
                }
                Some(Ok((_, CaptureEvent::Input(event)))) => {
                    if !*visiting.borrow() {
                        continue;
                    }
                    let ejecting = matches!(event, Event::Keyboard(KeyboardEvent::Key { state: 1, .. }))
                        && capture.as_ref().is_some_and(|c| c.keys_pressed(&EJECT));
                    if ejecting {
                        info!("eject key: coming home");
                        let _ = out.send(Message::Leave).await;
                        release(&mut capture, &visiting).await;
                    } else if let Some(input) = to_input(event) {
                        let _ = out.send(Message::Input(input)).await;
                    }
                }
            },
        }
    }

    if *visiting.borrow() {
        let _ = out.send(Message::Leave).await;
        release(&mut capture, &visiting).await;
    }
    if let Some(mut c) = capture {
        let _ = c.terminate().await;
    }
}

async fn create_capture() -> anyhow::Result<InputCapture> {
    #[cfg(target_os = "linux")]
    let backend = Some(input_capture::Backend::LayerShell);
    #[cfg(not(target_os = "linux"))]
    let backend = None;
    Ok(InputCapture::new(backend).await?)
}

async fn release(capture: &mut Option<InputCapture>, visiting: &watch::Sender<bool>) {
    if let Some(c) = capture.as_mut()
        && let Err(e) = c.release().await
    {
        warn!("could not release the cursor: {e}");
    }
    visiting.send_replace(false);
}
