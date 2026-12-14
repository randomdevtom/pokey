//! The owner's side of a visit: shows the visitor's colored cursor and applies
//! their input.
//!
//! The visitor's cursor is drawn by the overlay; the real pointer stays with
//! the owner. A click briefly warps the real pointer to the visitor, clicks
//! and warps back; while a visitor button is held the real pointer follows
//! the visitor. Keys go to whichever window has focus.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use super::{
    Emulator,
    bubble::{Streamer, Target},
    effects::Effects,
    overlay::Overlay,
};
use crate::{
    config::{Color, Edge},
    desktop::{Desktop, Rect},
    protocol::{HomeReason, Input, Message, Outbox},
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
    /// Gun shots leave holes and go bang (the owner's "Allow effects").
    pub effects: bool,
    /// My neighbors, by the edge of my desktop that leads to each (where
    /// they enter).
    pub neighbors: Vec<(Edge, Visitor)>,
    /// Neighbors who are connected with their door open: a visitor walking
    /// past that edge goes on to them.
    pub open: Vec<Edge>,
    /// Neighbors I keep out, door open or not.
    pub blocked: Vec<Edge>,
}

/// How a neighbor's cursor looks on my screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Visitor {
    pub name: String,
    pub color: Color,
}

impl HostSettings {
    fn visitor(&self, edge: Edge) -> Visitor {
        self.neighbors
            .iter()
            .find(|(e, _)| *e == edge)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug)]
pub enum HostEvent {
    /// `Enter`, `Input` or `Leave` from the neighbor behind that edge.
    Message(Edge, Message),
    Disconnected(Edge),
    /// The owner pressed the eject key.
    Flick,
}

struct Visit {
    /// The edge leading to the visitor's own computer (or to the relay
    /// passing them on): where replies go.
    from: Edge,
    /// Who they are.
    who: Visitor,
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
    /// The visitor switched their cursor to the gun.
    gun: bool,
    /// Whether the gun (not the arrow) is on screen.
    showing_gun: bool,
    /// The visitor wants my whole screen at full size, not the bubble.
    full: bool,
}

pub struct Host {
    desktop: Arc<dyn Desktop>,
    emulator: Emulator,
    overlay: Option<Overlay>,
    settings: watch::Receiver<HostSettings>,
    out: Outbox,
    visitor_here: watch::Sender<bool>,
    bubble: Option<Streamer>,
    visit: Option<Visit>,
    /// Flicked visitors, by where they come from, and when they may return.
    flicked_until: HashMap<Edge, Instant>,
    /// A visitor I passed on to the next neighbor.
    relay: Option<Relay>,
    /// Where I'm relaying a visitor to, for the app's message routing.
    relaying: watch::Sender<Option<Edge>>,
    effects: Effects,
}

/// A visitor who walked through my screen to the next neighbor: their
/// input goes on there, the replies come back through me.
struct Relay {
    /// Where the visitor came from.
    from: Edge,
    /// Where they went on to.
    to: Edge,
    who: Visitor,
    gun: bool,
    full: bool,
    /// Where along `to` they crossed (where to put them if they are turned
    /// back), updated by `Returning`.
    along: f64,
}

/// What the host tells the rest of the app.
pub struct HostWatches {
    /// Whether a visitor is on my screen.
    pub visitor_here: watch::Sender<bool>,
    /// Where I'm passing a visitor on to.
    pub relaying: watch::Sender<Option<Edge>>,
}

impl Host {
    pub fn new(
        desktop: Arc<dyn Desktop>,
        emulator: Emulator,
        overlay: Option<Overlay>,
        settings: watch::Receiver<HostSettings>,
        out: Outbox,
        watches: HostWatches,
        bubble: Option<Streamer>,
    ) -> Self {
        let HostWatches {
            visitor_here,
            relaying,
        } = watches;
        Host {
            desktop,
            emulator,
            overlay,
            settings,
            out,
            visitor_here,
            bubble,
            visit: None,
            flicked_until: HashMap::new(),
            effects: Effects::default(),
            relay: None,
            relaying,
        }
    }

    /// Shows the visitor's pointer where they are: the gun while they hold
    /// it and effects are allowed, otherwise the arrow. `redraw` repaints it
    /// (a new visit); otherwise it is only moved, or swapped when that
    /// changed.
    fn draw_pointer(&mut self, redraw: bool) {
        let settings = self.settings.borrow();
        let (Some(visit), Some(overlay)) = (self.visit.as_mut(), self.overlay.as_ref()) else {
            return;
        };
        let gun = visit.gun && settings.effects;
        let (x, y) = visit.pos;
        if redraw || gun != visit.showing_gun {
            let visitor = &visit.who;
            if gun {
                overlay.hide_cursor();
                overlay.show_gun(x, y, visitor.color);
            } else {
                overlay.hide_gun();
                overlay.show_cursor(x, y, visitor.color, &visitor.name);
            }
            visit.showing_gun = gun;
        } else if gun {
            overlay.move_gun(x, y);
        } else {
            overlay.move_cursor(x, y);
        }
    }

    /// The visitor fired: a hole, a flash and a bang here, and a bang over
    /// there.
    async fn shoot(&mut self) {
        let Some(visit) = &self.visit else { return };
        if !self.settings.borrow().effects {
            return;
        }
        let (from, (x, y)) = (visit.from, visit.pos);
        if let Some(overlay) = &self.overlay {
            self.effects.shoot(overlay, x, y);
        }
        // An imaginary computer (tests, the fake friend) makes no sound.
        if matches!(self.emulator, Emulator::Native { .. }) {
            crate::sound::bang();
        }
        let _ = self.out.send((from, Message::Shot)).await;
    }

    /// Points the bubble at the visitor (or stops it).
    fn follow(&self) {
        let Some(bubble) = &self.bubble else { return };
        bubble.follow(self.visit.as_ref().map(|visit| {
            Target {
                to: visit.from,
                bounds: visit.bounds,
                screen: visit
                    .monitors
                    .iter()
                    .find(|m| m.contains(visit.pos.0, visit.pos.1))
                    .copied()
                    .unwrap_or(visit.bounds),
                x: visit.pos.0,
                y: visit.pos.1,
                along: visit.bounds.along(visit.from, visit.pos.0, visit.pos.1),
                full: visit.full,
            }
        }));
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<HostEvent>) {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None => break,
                    Some(HostEvent::Message(from, message)) => self.on_message(from, message).await,
                    Some(HostEvent::Disconnected(from)) => {
                        if self.visit.as_ref().is_some_and(|v| v.from == from) {
                            self.end_visit().await;
                        }
                        self.relay_lost(from).await;
                    }
                    Some(HostEvent::Flick) => self.flick().await,
                },
                changed = self.settings.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let (door_open, blocked) = {
                        let s = self.settings.borrow_and_update();
                        (s.door_open, s.blocked.clone())
                    };
                    let relay_from = self.relay.as_ref().map(|r| r.from);
                    if (!door_open || relay_from.is_some_and(|e| blocked.contains(&e)))
                        && let Some(relay) = self.end_relay(true).await
                    {
                        let _ = self
                            .out
                            .send((relay.from, Message::SendHome { reason: HomeReason::DoorClosed }))
                            .await;
                    }
                    let visitor_blocked =
                        self.visit.as_ref().is_some_and(|v| blocked.contains(&v.from));
                    if (!door_open || visitor_blocked) && self.visit.is_some() {
                        self.send_home(HomeReason::DoorClosed).await;
                    } else {
                        // "Allow effects" may have changed: gun or arrow.
                        self.draw_pointer(false);
                    }
                }
                _ = tick.tick() => self.release_stuck_buttons().await,
            }
        }
        self.end_visit().await;
    }

    async fn on_message(&mut self, from: Edge, message: Message) {
        if self.relay.is_some() {
            return self.on_relay_message(from, message).await;
        }
        if let Message::Enter { along } = message {
            return self.on_enter(from, along).await;
        }
        if self.visit.as_ref().is_none_or(|v| v.from != from) {
            return debug!(?from, "not visiting from there: ignored {message:?}");
        }
        match message {
            Message::Input(input) => {
                if self.visit.is_some() {
                    match self.on_input(input).await {
                        Ok(()) => crate::problems::clear(crate::problems::Area::Clicks),
                        Err(e) => {
                            warn!("could not apply the visitor's input: {e:#}");
                            crate::problems::set(
                                crate::problems::Area::Clicks,
                                format!("Pokey couldn't click or type for your visitor: {e:#}"),
                            );
                        }
                    }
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
            Message::Relayed { name, color } => {
                if let Some(visit) = self.visit.as_mut() {
                    info!("{name} is passing through from further down the row");
                    visit.who = Visitor { name, color };
                    self.draw_pointer(true);
                }
            }
            Message::Gun { on } => {
                if let Some(visit) = self.visit.as_mut() {
                    debug!(on, "visitor's gun");
                    visit.gun = on;
                    self.draw_pointer(false);
                }
            }
            Message::View { full } => {
                if let Some(visit) = self.visit.as_mut() {
                    debug!(full, "visitor's view");
                    visit.full = full;
                    self.follow();
                }
            }
            other => debug!("host ignores {other:?}"),
        }
    }

    async fn on_enter(&mut self, from: Edge, along: f64) {
        let refuse = |reason| (from, Message::SendHome { reason });
        if self
            .flicked_until
            .get(&from)
            .is_some_and(|until| Instant::now() < *until)
        {
            debug!("flicked visitor came back too soon");
            let _ = self.out.send(refuse(HomeReason::Flicked)).await;
            return;
        }
        let settings = self.settings.borrow().clone();
        if !settings.door_open || settings.blocked.contains(&from) {
            debug!("visitor knocked on a closed door");
            let _ = self.out.send(refuse(HomeReason::DoorClosed)).await;
            return;
        }
        match self.visit.as_ref().map(|v| v.from) {
            // Their cursor came back after a hiccup: start over.
            Some(current) if current == from => self.end_visit().await,
            Some(_) => {
                debug!(?from, "someone else is visiting");
                let _ = self.out.send(refuse(HomeReason::Busy)).await;
                return;
            }
            None => {}
        }
        let bounds = match self.desktop.bounds() {
            Ok(bounds) => bounds,
            Err(e) => {
                warn!("cannot host a visitor: {e:#}");
                let _ = self.out.send(refuse(HomeReason::DoorClosed)).await;
                return;
            }
        };
        let who = settings.visitor(from);
        info!("{} is visiting", who.name);
        self.begin_visit(from, from, along, who, false, false, bounds);
    }

    /// Puts a visitor on my screen: replies go to `from`, and they appear
    /// at `along` on the `entered` edge.
    #[allow(clippy::too_many_arguments)]
    fn begin_visit(
        &mut self,
        from: Edge,
        entered: Edge,
        along: f64,
        who: Visitor,
        gun: bool,
        full: bool,
        bounds: Rect,
    ) {
        let pos = bounds.point_on(entered, along);
        let now = Instant::now();
        let monitors = self.desktop.monitors().unwrap_or_else(|_| vec![bounds]);
        self.visit = Some(Visit {
            from,
            who,
            bounds,
            monitors,
            pos,
            buttons: HashSet::new(),
            keys: HashSet::new(),
            owner_pointer: None,
            last_input: now,
            last_warp: now,
            gun,
            showing_gun: false,
            full,
        });
        self.draw_pointer(true);
        self.visitor_here.send_replace(true);
        self.follow();
    }

    /// While a visitor is passing through: their messages go on, the next
    /// owner's come back.
    async fn on_relay_message(&mut self, from: Edge, message: Message) {
        let relay = self.relay.as_mut().expect("relaying");
        if from == relay.from {
            match message {
                Message::Enter { along } => {
                    // They came back in from home after a hiccup.
                    self.end_relay(true).await;
                    self.on_enter(from, along).await;
                }
                Message::Leave => {
                    let to = relay.to;
                    let _ = self.out.send((to, Message::Leave)).await;
                    self.end_relay(false).await;
                }
                Message::Gun { on } => {
                    relay.gun = on;
                    let to = relay.to;
                    let _ = self.out.send((to, message)).await;
                }
                Message::View { full } => {
                    relay.full = full;
                    let to = relay.to;
                    let _ = self.out.send((to, message)).await;
                }
                Message::Input(_) | Message::BubbleAck => {
                    let to = relay.to;
                    let _ = self.out.send((to, message)).await;
                }
                other => debug!("relay ignores {other:?} from the visitor"),
            }
        } else if from == relay.to {
            match message {
                Message::Returning { along } => relay.along = along,
                // Turned back (crossed back, busy, door closed): they come
                // back onto my screen where they left it.
                Message::SendHome {
                    reason: HomeReason::CrossedBack | HomeReason::Busy | HomeReason::DoorClosed,
                } => self.relay_comes_back().await,
                Message::SendHome { .. } | Message::Bubble { .. } | Message::Shot => {
                    let back = relay.from;
                    let ends = matches!(message, Message::SendHome { .. });
                    let _ = self.out.send((back, message)).await;
                    if ends {
                        self.end_relay(false).await;
                    }
                }
                other => debug!("relay ignores {other:?} from the next owner"),
            }
        } else if let Message::Enter { .. } = message {
            // My screen is free, but the visitor passing through would come
            // back onto it: one at a time.
            let _ = self
                .out
                .send((
                    from,
                    Message::SendHome {
                        reason: HomeReason::Busy,
                    },
                ))
                .await;
        }
    }

    /// Passes the visitor on to the neighbor behind `to`.
    async fn start_relay(&mut self, to: Edge, along: f64) {
        let Some(visit) = self.visit.as_ref() else {
            return;
        };
        let (from, who, gun, full) = (visit.from, visit.who.clone(), visit.gun, visit.full);
        info!(%to, "{} walks on to the next screen", who.name);
        self.finish_visit(true).await;
        let _ = self.out.send((to, Message::Enter { along })).await;
        let _ = self
            .out
            .send((
                to,
                Message::Relayed {
                    name: who.name.clone(),
                    color: who.color,
                },
            ))
            .await;
        if gun {
            let _ = self.out.send((to, Message::Gun { on: true })).await;
        }
        if full {
            let _ = self.out.send((to, Message::View { full: true })).await;
        }
        self.relay = Some(Relay {
            from,
            to,
            who,
            gun,
            full,
            along,
        });
        self.relaying.send_replace(Some(to));
    }

    /// Stops relaying; with `tell_next`, the next owner hears the visitor
    /// left.
    async fn end_relay(&mut self, tell_next: bool) -> Option<Relay> {
        let relay = self.relay.take()?;
        if tell_next {
            let _ = self.out.send((relay.to, Message::Leave)).await;
        }
        self.relaying.send_replace(None);
        Some(relay)
    }

    /// The visitor passing through is back on my screen.
    async fn relay_comes_back(&mut self) {
        let Some(relay) = self.end_relay(false).await else {
            return;
        };
        let Ok(bounds) = self.desktop.bounds() else {
            let _ = self
                .out
                .send((
                    relay.from,
                    Message::SendHome {
                        reason: HomeReason::DoorClosed,
                    },
                ))
                .await;
            return;
        };
        debug!("{} is back from the next screen", relay.who.name);
        self.begin_visit(
            relay.from,
            relay.to,
            relay.along,
            relay.who,
            relay.gun,
            relay.full,
            bounds,
        );
    }

    /// A neighbor went away: if a visitor was passing through to or from
    /// them, sort it out.
    async fn relay_lost(&mut self, edge: Edge) {
        match self.relay.as_ref() {
            Some(relay) if relay.from == edge => {
                self.end_relay(true).await;
            }
            Some(relay) if relay.to == edge => self.relay_comes_back().await,
            _ => {}
        }
    }

    async fn on_input(&mut self, input: Input) -> Result<()> {
        let Some(visit) = self.visit.as_mut() else {
            return Ok(());
        };
        let edge = visit.from;
        visit.last_input = Instant::now();
        match input {
            Input::Motion { dx, dy } => {
                let (x, y) = (visit.pos.0 + dx, visit.pos.1 + dy);
                if visit.buttons.is_empty() {
                    let past = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom]
                        .into_iter()
                        .find(|e| visit.bounds.is_past(*e, x, y));
                    if past == Some(edge) {
                        let along = visit.bounds.along(edge, x, y);
                        let _ = self.out.send((edge, Message::Returning { along })).await;
                        self.send_home(HomeReason::CrossedBack).await;
                        return Ok(());
                    }
                    if let Some(next) = past
                        && self.settings.borrow().open.contains(&next)
                    {
                        let along = visit.bounds.along(next, x, y);
                        self.start_relay(next, along).await;
                        return Ok(());
                    }
                }
                visit.pos = visit.bounds.clamp(x, y);
                if !visit.buttons.is_empty() && visit.last_warp.elapsed() >= DRAG_WARP_INTERVAL {
                    visit.last_warp = Instant::now();
                    self.desktop.warp(visit.pos.0, visit.pos.1)?;
                }
                self.draw_pointer(false);
                self.follow();
            }
            Input::Button { button, pressed } => {
                if pressed && visit.gun {
                    // A gun shoots instead of clicking (and with effects
                    // off, does nothing). Releases still go through, so a
                    // drag started before the gun came out ends properly.
                    self.shoot().await;
                    return Ok(());
                }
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
        let (side, from, bounds) = (visit.from, visit.pos, visit.bounds);
        info!("flicking {} out", visit.who.name);
        self.flicked_until
            .insert(side, Instant::now() + FLICK_COOLDOWN);
        let _ = self
            .out
            .send((
                side,
                Message::SendHome {
                    reason: HomeReason::Flicked,
                },
            ))
            .await;
        self.finish_visit(false).await;
        if let Some(overlay) = self.overlay.clone() {
            tokio::spawn(animate_flick(overlay, from, side, bounds));
        }
    }

    async fn send_home(&mut self, reason: HomeReason) {
        debug!(?reason, "sending visitor home");
        if let Some(visit) = &self.visit {
            let _ = self
                .out
                .send((visit.from, Message::SendHome { reason }))
                .await;
        }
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
        if let Some(overlay) = &self.overlay {
            overlay.hide_gun();
            if hide_cursor {
                overlay.hide_cursor();
            } else if visit.showing_gun {
                // The flick animates the arrow: bring it back for that.
                overlay.show_cursor(visit.pos.0, visit.pos.1, visit.who.color, &visit.who.name);
            }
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
