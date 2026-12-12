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

use super::{bubble, host::FLICK_COOLDOWN, overlay::Overlay};
use crate::{
    config::{Color, Edge},
    desktop::{Desktop, Rect},
    protocol::{HomeReason, Input, Message},
};

/// Gap between the bubble and the edge of the screen.
const BUBBLE_MARGIN: f64 = 16.0;
/// A crossing this soon after the edge starts watching is a cursor that was
/// already resting there, not one moving into it: ignored.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

const CAPTURE_ID: u64 = 0;

/// The eject key while visiting: Ctrl+Alt+Q.
const EJECT: [Linux; 3] = [Linux::KeyLeftCtrl, Linux::KeyLeftAlt, Linux::KeyQ];
/// The gun key while visiting: Ctrl+Alt+G switches arrow and gun.
const GUN: [Linux; 3] = [Linux::KeyLeftCtrl, Linux::KeyLeftAlt, Linux::KeyG];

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

/// What the friend sends the visitor's side.
#[derive(Debug)]
pub enum GuestEvent {
    Home(HomeReason),
    Bubble {
        along: f64,
        cursor: (f32, f32),
        jpeg: Vec<u8>,
    },
    /// My gun's shot landed over there.
    Shot,
}

/// The colors the bubble is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Colors {
    pub me: Color,
    pub friend: Color,
}

pub struct Guest {
    pub desktop: Arc<dyn Desktop>,
    pub overlay: Option<Overlay>,
    pub colors: watch::Receiver<Colors>,
    pub out: mpsc::Sender<Message>,
    pub visiting: watch::Sender<bool>,
    /// True for a while after the friend flicked me out.
    pub flicked: watch::Sender<bool>,
}

/// Where the bubble goes on my desktop: against `edge`, centered on how far
/// along it the visitor is, kept on the desktop.
pub fn bubble_position(bounds: Rect, edge: Edge, along: f64) -> (f64, f64) {
    let (w, h) = (
        super::overlay::BUBBLE_W as f64,
        super::overlay::BUBBLE_H as f64,
    );
    let (px, py) = bounds.point_on(edge, along);
    let x = (px - w / 2.0).clamp(
        bounds.x + BUBBLE_MARGIN,
        (bounds.right() - w - BUBBLE_MARGIN).max(bounds.x),
    );
    let y = (py - h / 2.0).clamp(
        bounds.y + BUBBLE_MARGIN,
        (bounds.bottom() - h - BUBBLE_MARGIN).max(bounds.y),
    );
    match edge {
        Edge::Left => (bounds.x + BUBBLE_MARGIN, y),
        Edge::Right => (bounds.right() - w - BUBBLE_MARGIN, y),
        Edge::Top => (x, bounds.y + BUBBLE_MARGIN),
        Edge::Bottom => (x, bounds.bottom() - h - BUBBLE_MARGIN),
    }
}

impl Guest {
    fn set_visiting(&self, visiting: bool) {
        self.visiting.send_replace(visiting);
        if !visiting && let Some(overlay) = &self.overlay {
            overlay.hide_bubble();
        }
    }

    async fn show_bubble(&self, edge: Edge, along: f64, cursor: (f32, f32), jpeg: &[u8]) {
        let _ = self.out.send(Message::BubbleAck).await;
        let Some(overlay) = &self.overlay else { return };
        let frame = match bubble::decode(jpeg) {
            Ok(frame) => frame,
            Err(e) => return debug!("bad bubble frame: {e:#}"),
        };
        let Ok(bounds) = self.desktop.bounds() else {
            return;
        };
        let (x, y) = bubble_position(bounds, edge, along);
        let colors = *self.colors.borrow();
        let pixels = super::overlay::bubble_sprite(&frame, cursor, colors.friend, colors.me);
        overlay.show_bubble(x, y, pixels);
    }
}

/// Runs the capture side until `permit` is dropped.
///
/// `permit` is `Some(edge)` while visiting is allowed (friend connected with
/// their door open), with `edge` the edge of my desktop leading to them.
pub async fn run(
    guest: Guest,
    mut permit: watch::Receiver<Option<Edge>>,
    mut events: mpsc::Receiver<GuestEvent>,
) {
    let mut capture: Option<InputCapture> = None;
    let mut armed: Option<Edge> = None;
    let mut armed_at = std::time::Instant::now();
    let mut failed = false;
    // After a flick, the edge stays closed until then.
    let mut cooldown: Option<tokio::time::Instant> = None;
    // The gun stays out across visits until switched off.
    let mut gun = false;
    // The gun key's G, whose release the friend never sees either.
    let mut swallowed: Option<u32> = None;

    loop {
        let permitted = *permit.borrow_and_update();
        let wanted = if cooldown.is_some() { None } else { permitted };
        if wanted != armed {
            if *guest.visiting.borrow() {
                release(&mut capture, &guest).await;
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
                            armed_at = std::time::Instant::now();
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

        let cooled_down = async {
            match cooldown {
                Some(until) => tokio::time::sleep_until(until).await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            changed = permit.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            () = cooled_down => {
                cooldown = None;
                guest.flicked.send_replace(false);
            }
            event = events.recv() => match event {
                None => break,
                Some(GuestEvent::Home(reason)) => {
                    if *guest.visiting.borrow() {
                        info!(?reason, "back home");
                        release(&mut capture, &guest).await;
                    }
                    if reason == HomeReason::Flicked {
                        info!("flicked out: you can visit again in {} s", FLICK_COOLDOWN.as_secs());
                        cooldown = Some(tokio::time::Instant::now() + FLICK_COOLDOWN);
                        guest.flicked.send_replace(true);
                    }
                }
                Some(GuestEvent::Bubble { along, cursor, jpeg }) => {
                    if *guest.visiting.borrow() && let Some(edge) = armed {
                        guest.show_bubble(edge, along, cursor, &jpeg).await;
                    }
                }
                Some(GuestEvent::Shot) => crate::sound::bang(),
            },
            event = next_capture => match event {
                None => {
                    warn!("cursor capture stopped");
                    capture = None;
                    armed = None;
                    failed = true;
                    guest.set_visiting(false);
                }
                Some(Err(e)) => {
                    warn!("cursor capture failed: {e}");
                    capture = None;
                    armed = None;
                    failed = true;
                    guest.set_visiting(false);
                }
                Some(Ok((_, CaptureEvent::Released))) => {
                    if *guest.visiting.borrow() {
                        info!("the compositor took the cursor back: coming home");
                        let _ = guest.out.send(Message::Leave).await;
                        guest.set_visiting(false);
                    }
                }
                Some(Ok((_, CaptureEvent::Begin))) => {
                    let Some(edge) = armed else { continue };
                    if armed_at.elapsed() < SETTLE {
                        debug!("cursor was already at the edge; move into it to visit");
                        release(&mut capture, &guest).await;
                        continue;
                    }
                    let along = match (guest.desktop.bounds(), guest.desktop.cursor()) {
                        (Ok(bounds), Ok((x, y))) => bounds.along(edge, x, y),
                        _ => 0.5,
                    };
                    info!("crossing to your friend");
                    guest.set_visiting(true);
                    let _ = guest.out.send(Message::Enter { along }).await;
                    if gun {
                        let _ = guest.out.send(Message::Gun { on: true }).await;
                    }
                }
                Some(Ok((_, CaptureEvent::Input(event)))) => {
                    if !*guest.visiting.borrow() {
                        continue;
                    }
                    let pressed = |keys: &[Linux]| {
                        matches!(event, Event::Keyboard(KeyboardEvent::Key { key, state: 1, .. }) if key == keys[2] as u32)
                            && capture.as_ref().is_some_and(|c| c.keys_pressed(keys))
                    };
                    if pressed(&EJECT) {
                        info!("eject key: coming home");
                        let _ = guest.out.send(Message::Leave).await;
                        release(&mut capture, &guest).await;
                    } else if pressed(&GUN) {
                        gun = !gun;
                        info!("gun {}", if gun { "out" } else { "away" });
                        swallowed = Some(Linux::KeyG as u32);
                        let _ = guest.out.send(Message::Gun { on: gun }).await;
                    } else if let Event::Keyboard(KeyboardEvent::Key { key, state: 0, .. }) = event
                        && swallowed == Some(key)
                    {
                        swallowed = None;
                    } else if let Some(input) = to_input(event) {
                        let _ = guest.out.send(Message::Input(input)).await;
                    }
                }
            },
        }
    }

    if *guest.visiting.borrow() {
        let _ = guest.out.send(Message::Leave).await;
        release(&mut capture, &guest).await;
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

async fn release(capture: &mut Option<InputCapture>, guest: &Guest) {
    if let Some(c) = capture.as_mut()
        && let Err(e) = c.release().await
    {
        warn!("could not release the cursor: {e}");
    }
    guest.set_visiting(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bubble_sits_against_the_edge_and_stays_on_screen() {
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1080.0,
        };
        let (bw, bh) = (
            super::super::overlay::BUBBLE_W as f64,
            super::super::overlay::BUBBLE_H as f64,
        );
        let (x, y) = bubble_position(bounds, Edge::Right, 0.5);
        assert_eq!(x, 1920.0 - bw - BUBBLE_MARGIN);
        assert!((y - (540.0 - bh / 2.0)).abs() < 2.0);
        let (_, y) = bubble_position(bounds, Edge::Left, 0.0);
        assert_eq!(y, BUBBLE_MARGIN, "kept on screen at the top");
        let (x, y) = bubble_position(bounds, Edge::Bottom, 1.0);
        assert_eq!(
            (x, y),
            (1920.0 - bw - BUBBLE_MARGIN, 1080.0 - bh - BUBBLE_MARGIN)
        );
    }
}
