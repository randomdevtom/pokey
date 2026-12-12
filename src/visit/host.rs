//! The owner's side of a visit: shows the visitor's colored cursor and applies
//! their input.
//!
//! The visitor's cursor is drawn by the overlay; the real pointer stays with
//! the owner. A click briefly warps the real pointer to the visitor, clicks
//! and warps back; while a visitor button is held the real pointer follows
//! the visitor. Keys go to whichever window has focus.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use super::{
    Emulator,
    bubble::{Streamer, Target},
    overlay::Overlay,
};
use crate::{
    config::{Color, Edge},
    desktop::{Desktop, Rect},
    protocol::{HomeReason, Input, Message},
};

/// A visitor holding a button this long without sending anything gets their
/// buttons released, so nothing stays stuck down.
const STUCK_BUTTON_TIMEOUT: Duration = Duration::from_secs(2);
/// Minimum time between pointer warps while dragging.
const DRAG_WARP_INTERVAL: Duration = Duration::from_millis(8);
/// A flicked visitor can't come back for this long.
pub const FLICK_COOLDOWN: Duration = Duration::from_secs(10);
/// One frame of the flick animation.
const FLICK_FRAME: Duration = Duration::from_millis(16);

/// What the owner side needs to know, kept current by the app.
#[derive(Debug, Clone, PartialEq)]
pub struct HostSettings {
    pub door_open: bool,
    /// The edge of my desktop that leads to the friend (where they enter).
    pub edge: Edge,
    pub friend_name: String,
    pub friend_color: Color,
}

#[derive(Debug)]
pub enum HostEvent {
    /// `Enter`, `Input` or `Leave` from the friend.
    Message(Message),
    Disconnected,
    /// The owner pressed the eject key.
    Flick,
}

struct Visit {
    bounds: Rect,
    /// The monitors, for the visitor's bubble (it shows the one they're on).
    monitors: Vec<Rect>,
    pos: (f64, f64),
    buttons: HashSet<u32>,
    keys: HashSet<u32>,
    /// Where the owner's pointer was before a click or drag took it.
    owner_pointer: Option<(f64, f64)>,
    last_input: Instant,
    last_warp: Instant,
}

pub struct Host {
    desktop: Arc<dyn Desktop>,
    emulator: Emulator,
    overlay: Option<Overlay>,
    settings: watch::Receiver<HostSettings>,
    out: mpsc::Sender<Message>,
    visitor_here: watch::Sender<bool>,
    bubble: Option<Streamer>,
    visit: Option<Visit>,
    flicked_until: Option<Instant>,
}

impl Host {
    pub fn new(
        desktop: Arc<dyn Desktop>,
        emulator: Emulator,
        overlay: Option<Overlay>,
        settings: watch::Receiver<HostSettings>,
        out: mpsc::Sender<Message>,
        visitor_here: watch::Sender<bool>,
        bubble: Option<Streamer>,
    ) -> Self {
        Host {
            desktop,
            emulator,
            overlay,
            settings,
            out,
            visitor_here,
            bubble,
            visit: None,
            flicked_until: None,
        }
    }

    /// Points the bubble at the visitor (or stops it).
    fn follow(&self) {
        let Some(bubble) = &self.bubble else { return };
        let edge = self.settings.borrow().edge;
        bubble.follow(self.visit.as_ref().map(|visit| {
            Target {
                bounds: visit.bounds,
                screen: visit
                    .monitors
                    .iter()
                    .find(|m| m.contains(visit.pos.0, visit.pos.1))
                    .copied()
                    .unwrap_or(visit.bounds),
                x: visit.pos.0,
                y: visit.pos.1,
                along: visit.bounds.along(edge, visit.pos.0, visit.pos.1),
            }
        }));
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<HostEvent>) {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None => break,
                    Some(HostEvent::Message(message)) => self.on_message(message).await,
                    Some(HostEvent::Disconnected) => self.end_visit().await,
                    Some(HostEvent::Flick) => self.flick().await,
                },
                changed = self.settings.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let door_open = self.settings.borrow_and_update().door_open;
                    if !door_open && self.visit.is_some() {
                        self.send_home(HomeReason::DoorClosed).await;
                    }
                }
                _ = tick.tick() => self.release_stuck_buttons().await,
            }
        }
        self.end_visit().await;
    }

    async fn on_message(&mut self, message: Message) {
        match message {
            Message::Enter { along } => self.on_enter(along).await,
            Message::Input(input) => {
                if self.visit.is_some()
                    && let Err(e) = self.on_input(input).await
                {
                    warn!("could not apply the visitor's input: {e:#}");
                }
            }
            Message::Leave => {
                info!("visitor went home");
                self.end_visit().await;
            }
            Message::BubbleAck => {
                if let Some(bubble) = &self.bubble {
                    bubble.acknowledged();
                }
            }
            other => debug!("host ignores {other:?}"),
        }
    }

    async fn on_enter(&mut self, along: f64) {
        if self
            .flicked_until
            .is_some_and(|until| Instant::now() < until)
        {
            debug!("flicked visitor came back too soon");
            let _ = self
                .out
                .send(Message::SendHome {
                    reason: HomeReason::Flicked,
                })
                .await;
            return;
        }
        let settings = self.settings.borrow().clone();
        if !settings.door_open {
            debug!("visitor knocked on a closed door");
            let _ = self
                .out
                .send(Message::SendHome {
                    reason: HomeReason::DoorClosed,
                })
                .await;
            return;
        }
        let bounds = match self.desktop.bounds() {
            Ok(bounds) => bounds,
            Err(e) => {
                warn!("cannot host a visitor: {e:#}");
                let _ = self
                    .out
                    .send(Message::SendHome {
                        reason: HomeReason::DoorClosed,
                    })
                    .await;
                return;
            }
        };
        let pos = bounds.point_on(settings.edge, along);
        info!("{} is visiting", settings.friend_name);
        if let Some(overlay) = &self.overlay {
            overlay.show_cursor(pos.0, pos.1, settings.friend_color, &settings.friend_name);
        }
        let now = Instant::now();
        let monitors = self.desktop.monitors().unwrap_or_else(|_| vec![bounds]);
        self.visit = Some(Visit {
            bounds,
            monitors,
            pos,
            buttons: HashSet::new(),
            keys: HashSet::new(),
            owner_pointer: None,
            last_input: now,
            last_warp: now,
        });
        self.visitor_here.send_replace(true);
        self.follow();
    }

    async fn on_input(&mut self, input: Input) -> Result<()> {
        let edge = self.settings.borrow().edge;
        let Some(visit) = self.visit.as_mut() else {
            return Ok(());
        };
        visit.last_input = Instant::now();
        match input {
            Input::Motion { dx, dy } => {
                let (x, y) = (visit.pos.0 + dx, visit.pos.1 + dy);
                if visit.bounds.is_past(edge, x, y) && visit.buttons.is_empty() {
                    self.send_home(HomeReason::CrossedBack).await;
                    return Ok(());
                }
                visit.pos = visit.bounds.clamp(x, y);
                if let Some(overlay) = &self.overlay {
                    overlay.move_cursor(visit.pos.0, visit.pos.1);
                }
                if !visit.buttons.is_empty() && visit.last_warp.elapsed() >= DRAG_WARP_INTERVAL {
                    visit.last_warp = Instant::now();
                    self.desktop.warp(visit.pos.0, visit.pos.1)?;
                }
                self.follow();
            }
            Input::Button { button, pressed } => {
                if pressed {
                    if visit.buttons.is_empty() {
                        visit.owner_pointer = self.desktop.cursor().ok();
                    }
                    self.desktop.warp(visit.pos.0, visit.pos.1)?;
                    visit.last_warp = Instant::now();
                    visit.buttons.insert(button);
                } else {
                    if !visit.buttons.remove(&button) {
                        return Ok(());
                    }
                    self.desktop.warp(visit.pos.0, visit.pos.1)?;
                }
                self.emulator.apply(input).await?;
                let visit = self.visit.as_mut().expect("still visiting");
                if !pressed
                    && visit.buttons.is_empty()
                    && let Some((x, y)) = visit.owner_pointer.take()
                {
                    self.desktop.warp(x, y)?;
                }
            }
            Input::Scroll { .. } | Input::ScrollDiscrete { .. } => {
                let owner = if visit.buttons.is_empty() {
                    self.desktop.cursor().ok()
                } else {
                    None
                };
                self.desktop.warp(visit.pos.0, visit.pos.1)?;
                self.emulator.apply(input).await?;
                if let Some((x, y)) = owner {
                    self.desktop.warp(x, y)?;
                }
            }
            Input::Key { key, pressed } => {
                if pressed {
                    visit.keys.insert(key);
                } else if !visit.keys.remove(&key) {
                    return Ok(());
                }
                self.emulator.apply(input).await?;
            }
        }
        Ok(())
    }

    /// Flicks the visitor out: a finger flicks their cursor over the edge
    /// and they can't come back for [`FLICK_COOLDOWN`].
    async fn flick(&mut self) {
        let Some(visit) = self.visit.as_ref() else {
            debug!("eject key, but nobody is visiting");
            return;
        };
        let (from, bounds) = (visit.pos, visit.bounds);
        let settings = self.settings.borrow().clone();
        info!("flicking {} out", settings.friend_name);
        self.flicked_until = Some(Instant::now() + FLICK_COOLDOWN);
        let _ = self
            .out
            .send(Message::SendHome {
                reason: HomeReason::Flicked,
            })
            .await;
        self.finish_visit(false).await;
        if let Some(overlay) = self.overlay.clone() {
            tokio::spawn(animate_flick(overlay, from, settings.edge, bounds));
        }
    }

    async fn send_home(&mut self, reason: HomeReason) {
        debug!(?reason, "sending visitor home");
        let _ = self.out.send(Message::SendHome { reason }).await;
        self.end_visit().await;
    }

    /// Releases everything the visitor holds and hides their cursor.
    async fn end_visit(&mut self) {
        self.finish_visit(true).await;
    }

    async fn finish_visit(&mut self, hide_cursor: bool) {
        let Some(visit) = self.visit.take() else {
            return;
        };
        for button in visit.buttons {
            let _ = self
                .emulator
                .apply(Input::Button {
                    button,
                    pressed: false,
                })
                .await;
        }
        for key in visit.keys {
            let _ = self
                .emulator
                .apply(Input::Key {
                    key,
                    pressed: false,
                })
                .await;
        }
        if let Some((x, y)) = visit.owner_pointer {
            let _ = self.desktop.warp(x, y);
        }
        if hide_cursor && let Some(overlay) = &self.overlay {
            overlay.hide_cursor();
        }
        self.follow();
        self.visitor_here.send_replace(false);
    }

    async fn release_stuck_buttons(&mut self) {
        let Some(visit) = self.visit.as_mut() else {
            return;
        };
        if visit.buttons.is_empty() || visit.last_input.elapsed() < STUCK_BUTTON_TIMEOUT {
            return;
        }
        warn!("visitor went quiet while holding a button; releasing it");
        let buttons: Vec<u32> = visit.buttons.drain().collect();
        let owner_pointer = visit.owner_pointer.take();
        for button in buttons {
            let _ = self
                .emulator
                .apply(Input::Button {
                    button,
                    pressed: false,
                })
                .await;
        }
        if let Some((x, y)) = owner_pointer {
            let _ = self.desktop.warp(x, y);
        }
    }
}

/// The finger slides in from inside the screen, taps the visitor's cursor,
/// and the cursor flies out over `edge`.
async fn animate_flick(overlay: Overlay, from: (f64, f64), edge: Edge, bounds: Rect) {
    let toward = match edge {
        Edge::Left => (-1.0, 0.0),
        Edge::Right => (1.0, 0.0),
        Edge::Top => (0.0, -1.0),
        Edge::Bottom => (0.0, 1.0),
    };
    // How far the cursor flies: past the edge and a bit more.
    let distance = match edge {
        Edge::Left => from.0 - bounds.x,
        Edge::Right => bounds.right() - from.0,
        Edge::Top => from.1 - bounds.y,
        Edge::Bottom => bounds.bottom() - from.1,
    } + 80.0;
    let at = |d: f64| (from.0 + toward.0 * d, from.1 + toward.1 * d);
    let mut frame = tokio::time::interval(FLICK_FRAME);

    // Wind up: the fingertip comes in from behind the cursor.
    const APPROACH: u32 = 12;
    for i in 0..=APPROACH {
        frame.tick().await;
        let t = i as f64 / APPROACH as f64;
        let ease = 1.0 - (1.0 - t).powi(3);
        let (x, y) = at(-90.0 + 84.0 * ease);
        overlay.show_finger(x, y, (i == 0).then_some(edge), edge);
    }
    for _ in 0..3 {
        frame.tick().await;
    }
    // Flick: the cursor shoots off, the finger follows through and goes.
    const FLY: u32 = 24;
    for i in 1..=FLY {
        frame.tick().await;
        let t = i as f64 / FLY as f64;
        let (cx, cy) = at(distance * t * t);
        overlay.move_cursor(cx, cy);
        if i <= FLY / 2 {
            let (x, y) = at(-6.0 + 26.0 * (t * 2.0).min(1.0));
            overlay.show_finger(x, y, None, edge);
        } else if i == FLY / 2 + 1 {
            overlay.hide_finger();
        }
    }
    overlay.hide_cursor();
    overlay.hide_finger();
}
