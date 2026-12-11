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
}

struct Visit {
    bounds: Rect,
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
        }
    }

    /// Points the bubble at the visitor (or stops it).
    fn follow(&self) {
        let Some(bubble) = &self.bubble else { return };
        let edge = self.settings.borrow().edge;
        bubble.follow(self.visit.as_ref().map(|visit| Target {
            bounds: visit.bounds,
            x: visit.pos.0,
            y: visit.pos.1,
            along: visit.bounds.along(edge, visit.pos.0, visit.pos.1),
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
        self.visit = Some(Visit {
            bounds,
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

    async fn send_home(&mut self, reason: HomeReason) {
        debug!(?reason, "sending visitor home");
        let _ = self.out.send(Message::SendHome { reason }).await;
        self.end_visit().await;
    }

    /// Releases everything the visitor holds and hides their cursor.
    async fn end_visit(&mut self) {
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
        if let Some(overlay) = &self.overlay {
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
