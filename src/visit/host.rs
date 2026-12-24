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
    range::Range,
};
use crate::{
    config::{Color, Edge},
    desktop::{Desktop, Rect},
    protocol::{FULL_HEALTH, HomeReason, Input, Message, Outbox, Peer, Weapon},
};

/// A visitor holding a button this long without sending anything gets their
/// buttons released, so nothing stays stuck down.
const STUCK_BUTTON_TIMEOUT: Duration = Duration::from_secs(2);
/// Minimum time between pointer warps while dragging.
const DRAG_WARP_INTERVAL: Duration = Duration::from_millis(8);
/// The AK fires this often while its trigger is held.
const AK_INTERVAL: Duration = Duration::from_millis(100);
/// Rounds in the AK's magazine: a held trigger stops after these.
const MAGAZINE: u32 = 30;
/// In battle, a shot within this many pixels of a pointer hits it.
pub const HIT_RADIUS: f64 = 30.0;
/// In battle, a knocked-out pointer is out for this long: a visitor can't
/// come back, an owner can't shoot.
pub const KNOCKOUT: Duration = Duration::from_secs(5);
/// My gun goes away by itself after this long without a shot, so the left
/// button never stays taken by mistake.
const GUN_IDLE: Duration = Duration::from_secs(120);
/// How often my gun follows my pointer, and a visitor's gunman walks.
const GUN_FOLLOW: Duration = Duration::from_millis(16);
/// How fast a visitor's gunman walks with W, A, S and D, in pixels a second.
const WALK_SPEED: f64 = 650.0;
/// Where a visitor's gunman stands when the gun comes out: this far behind
/// and below their pointer.
const GUNMAN_START: (f64, f64) = (-140.0, 70.0);
/// Where my own gunman stands for my pointer at `x`,`y`: behind and below
/// it, on the other side near the left edge of my desktop.
fn gunman_spot(bounds: Option<Rect>, x: f64, y: f64) -> (f64, f64) {
    let (mut dx, dy) = GUNMAN_START;
    if bounds.is_some_and(|b| x + dx < b.x + 20.0) {
        dx = -dx;
    }
    let (gx, gy) = (x + dx, y + dy);
    match bounds {
        Some(b) => b.clamp(gx, gy),
        None => (gx, gy),
    }
}

/// W, A, S and D (evdev codes): walk up, left, down, right.
const WALK_KEYS: [(u32, (f64, f64)); 4] = [
    (17, (0.0, -1.0)),
    (30, (-1.0, 0.0)),
    (31, (0.0, 1.0)),
    (32, (1.0, 0.0)),
];
/// A trigger this soon after a visitor's own click is that click (Hyprland
/// binds see emulated clicks too): ignored.
const VISITOR_CLICK: Duration = Duration::from_millis(150);
/// How often, in a battle visit, the owner's pointer is looked up for the
/// visitor's view (and a knocked-out owner checked for coming back).
const BATTLE_TICK: Duration = Duration::from_millis(100);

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
    /// Visitors can take my windows (Ctrl+Alt+S on my screen).
    pub steal: bool,
    /// My friends: how each one's pointer looks here.
    pub neighbors: Vec<(Peer, Visitor)>,
    /// Friends I keep out, door open or not.
    pub blocked: Vec<Peer>,
    /// Friends I'm in battle with (both of us have battle mode on).
    pub battle: Vec<Peer>,
    /// My own color: my gun and my health bar.
    pub me: Color,
    /// The neighbor I'm out visiting: they can't visit me at the same time
    /// (each would see the other seeing them, a picture in a picture
    /// forever).
    pub away_at: Option<Peer>,
}

/// How a neighbor's cursor looks on my screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Visitor {
    pub name: String,
    pub color: Color,
}

impl HostSettings {
    fn visitor(&self, peer: Peer) -> Visitor {
        self.neighbors
            .iter()
            .find(|(p, _)| *p == peer)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug)]
pub enum HostEvent {
    /// `Enter`, `Input` or `Leave` from that friend.
    Message(Peer, Message),
    Disconnected(Peer),
    /// The owner pressed the eject key.
    Flick,
    /// The owner pressed the gun key at home: next gun (battle mode).
    Gun,
    /// My left button went down (`true`) or up while my gun is out.
    Trigger(bool),
    /// I'm off visiting: my gun goes away.
    GunAway,
}

struct Visit {
    /// The visitor: where replies go.
    from: Peer,
    /// The edge of my desktop they came in by.
    side: Edge,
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
    /// The visitor's gun, if they switched their cursor to one.
    gun: Option<Weapon>,
    /// Which gun (not the arrow) is on screen.
    showing_gun: Option<Weapon>,
    /// Where the gunman stands while the gun is out: it aims at `pos`.
    gunman: (f64, f64),
    /// The walk keys (W, A, S, D) held, kept from the desktop.
    walking: HashSet<u32>,
    /// When the gunman last took a step.
    walked: Instant,
    /// The AK's trigger, while it is held.
    trigger: Option<Trigger>,
    /// The visitor wants my whole screen at full size, not the bubble.
    full: bool,
    /// We're in battle: pointers can be shot.
    battle: bool,
    /// The visitor's pointer's health, in battle.
    health: u8,
    /// Where my own pointer was last seen, for the visitor's view (battle).
    owner_seen: Option<(f64, f64)>,
}

/// The AK firing: which button holds the trigger, when the next round goes
/// and how many went already.
#[derive(Debug, Clone, Copy)]
struct Trigger {
    button: u32,
    next: Instant,
    round: u32,
}

pub struct Host {
    desktop: Arc<dyn Desktop>,
    emulator: Emulator,
    overlay: Option<Overlay>,
    settings: watch::Receiver<HostSettings>,
    out: Outbox,
    visitor_here: watch::Sender<Option<Visitor>>,
    bubble: Option<Streamer>,
    visit: Option<Visit>,
    /// Flicked visitors, by where they come from, and when they may return.
    flicked_until: HashMap<Peer, Instant>,
    steals: mpsc::UnboundedSender<(Peer, (f64, f64))>,
    effects: Effects,
    /// My own pointer's health, in battle.
    owner_health: u8,
    /// My pointer was knocked out; it comes back then.
    owner_down_until: Option<Instant>,
    /// My own gun, out at home in battle.
    my_gun: Option<Weapon>,
    /// My left button fires while this is open.
    range: Option<Range>,
    /// My AK, while its trigger is held: next round and the round count.
    my_trigger: Option<(Instant, u32)>,
    /// My last shot (or when the gun came out).
    my_gun_used: Instant,
    /// My gun: where my gunman stands, which way the gun points (at my
    /// pointer), and which way it was drawn pointing.
    my_aim: (f64, f64, f64, f64),
    /// When my gun was last drawn.
    my_drawn_at: Instant,
    /// My desktop while my gun is out, to keep my gunman on it.
    my_bounds: Option<Rect>,
    /// When the visitor's gun and mine last fired: the shotgun and the
    /// sniper rifle need a moment between shots.
    visitor_fired: Instant,
    my_fired: Instant,
    /// The last time a visitor pressed a button here.
    visitor_clicked: Option<Instant>,
    /// Trigger presses from the range (Windows).
    triggers: (mpsc::UnboundedSender<bool>, mpsc::UnboundedReceiver<bool>),
}

/// What the host tells the rest of the app.
pub struct HostWatches {
    /// Whether a visitor is on my screen.
    pub visitor_here: watch::Sender<Option<Visitor>>,
    /// A visitor wants the window under their pointer, at that point: lend
    /// it to them.
    pub steals: mpsc::UnboundedSender<(Peer, (f64, f64))>,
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
            steals,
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
            steals,
            owner_health: FULL_HEALTH,
            owner_down_until: None,
            my_gun: None,
            range: None,
            my_trigger: None,
            my_gun_used: Instant::now(),
            my_drawn_at: Instant::now(),
            my_aim: (0.0, 0.0, super::fx::AIM_LEFT, super::fx::AIM_LEFT),
            my_bounds: None,
            visitor_fired: Instant::now() - Duration::from_secs(5),
            my_fired: Instant::now() - Duration::from_secs(5),
            visitor_clicked: None,
            triggers: mpsc::unbounded_channel(),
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
        let gun = visit.gun.filter(|_| settings.effects);
        let (x, y) = visit.pos;
        if redraw || gun != visit.showing_gun {
            let visitor = &visit.who;
            if let Some(weapon) = gun {
                overlay.hide_cursor();
                if visit.showing_gun.is_none() {
                    // The gun just came out: the gunman steps in beside the
                    // pointer, which becomes the crosshair.
                    visit.gunman = visit.bounds.clamp(x + GUNMAN_START.0, y + GUNMAN_START.1);
                }
                self.effects
                    .show_gun(overlay, visit.gunman, (x, y), weapon, visitor.color);
            } else {
                visit.walking.clear();
                self.effects.hide_gun(overlay);
                overlay.show_cursor(x, y, visitor.color, &visitor.name);
            }
            visit.showing_gun = gun;
        } else if gun.is_some() {
            self.effects.move_gun(overlay, visit.gunman, (x, y));
        } else {
            overlay.move_cursor(x, y);
        }
    }

    /// The visitor fired: a hole, a burst and a bang here, and a bang over
    /// there. `round` counts the AK's shots in one spray: it climbs and
    /// spreads as it keeps firing.
    async fn shoot(&mut self, round: u32) {
        let Some(visit) = &self.visit else { return };
        let effects = self.settings.borrow().effects;
        if !effects && !visit.battle {
            return;
        }
        let weapon = visit.gun.unwrap_or(Weapon::Pistol);
        if self.visitor_fired.elapsed() < weapon.reload() {
            debug!("{} still reloading", weapon.name());
            return;
        }
        self.visitor_fired = Instant::now();
        // The round lands on the crosshair (the visitor's pointer).
        let (from, (x, y)) = (visit.from, visit.pos);
        let (x, y) = aim(weapon, round, x, y);
        let (x, y) = visit.bounds.clamp(x, y);
        if visit.battle {
            self.battle_hit(x, y, weapon).await;
            for (px, py) in super::effects::pellets(weapon, x, y) {
                self.battle_hit(px, py, weapon).await;
            }
        }
        if !effects {
            return;
        }
        let Some(visit) = &self.visit else { return };
        // An imaginary computer (tests, the fake friend) shakes nothing and
        // makes no sound.
        let native = matches!(self.emulator, Emulator::Native { .. });
        let monitor = visit
            .monitors
            .iter()
            .find(|m| m.contains(x, y))
            .copied()
            .filter(|_| native);
        if let Some(overlay) = &self.overlay {
            if weapon == Weapon::Ak {
                self.effects
                    .climb(overlay, (f64::from(round) * 1.6).min(14.0));
            }
            self.effects.shoot(overlay, x, y, weapon, round, monitor);
        }
        if native {
            crate::sound::shot(weapon);
        }
        let _ = self.out.send((from, Message::Shot)).await;
    }

    /// In battle, the visitor's shot at `x`,`y` may hit my own pointer.
    async fn battle_hit(&mut self, x: f64, y: f64, weapon: Weapon) {
        if self.owner_down() {
            return;
        }
        let Ok((ox, oy)) = self.desktop.cursor() else {
            return;
        };
        if (x - ox).hypot(y - oy) > HIT_RADIUS {
            return;
        }
        self.owner_health = self.owner_health.saturating_sub(weapon.damage());
        let name = self
            .visit
            .as_ref()
            .map(|v| v.who.name.clone())
            .unwrap_or_default();
        info!(health = self.owner_health, "{name} hit your pointer");
        self.send_health().await;
        if self.owner_health == 0 {
            self.knock_owner_out((ox, oy), &name).await;
        }
    }

    /// My pointer is out: it drops to the bottom of its screen, a skull
    /// marks it, and it can't shoot for [`KNOCKOUT`].
    async fn knock_owner_out(&mut self, at: (f64, f64), by: &str) {
        info!("{by} knocked your pointer out");
        self.owner_down_until = Some(Instant::now() + KNOCKOUT);
        if let Some(visit) = &self.visit {
            let _ = self
                .out
                .send((visit.from, Message::Down { owner: true }))
                .await;
        }
        let native = matches!(self.emulator, Emulator::Native { .. });
        let floor = self
            .visit
            .as_ref()
            .and_then(|v| v.monitors.iter().find(|m| m.contains(at.0, at.1)).copied())
            .or_else(|| self.desktop.bounds().ok())
            .map(|m| m.bottom() - 2.0)
            .unwrap_or(at.1);
        tokio::spawn(drop_pointer(
            native.then(|| self.desktop.clone()),
            self.overlay.clone(),
            at,
            floor,
        ));
    }

    /// Whether my pointer is knocked out; once its time is up it comes
    /// back at full health.
    fn owner_down(&mut self) -> bool {
        match self.owner_down_until {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                self.owner_down_until = None;
                self.owner_health = FULL_HEALTH;
                false
            }
            None => false,
        }
    }

    /// Tells the visitor both pointers' health, and shows it here.
    async fn send_health(&mut self) {
        self.draw_hud();
        let Some(visit) = self.visit.as_ref().filter(|v| v.battle) else {
            return;
        };
        let health = Message::Health {
            owner: self.owner_health,
            visitor: visit.health,
        };
        let _ = self.out.send((visit.from, health)).await;
    }

    /// Both health bars at the top of my screen while a visitor and I
    /// battle; none otherwise.
    fn draw_hud(&self) {
        let Some(overlay) = &self.overlay else { return };
        let Some(visit) = self.visit.as_ref().filter(|v| v.battle) else {
            return overlay.hide_hud();
        };
        let me = self.settings.borrow().me;
        let screen = self
            .desktop
            .cursor()
            .ok()
            .and_then(|(x, y)| visit.monitors.iter().find(|m| m.contains(x, y)))
            .or(visit.monitors.first())
            .copied()
            .unwrap_or(visit.bounds);
        overlay.show_hud(
            screen,
            super::overlay::hud_sprite((self.owner_health, me), (visit.health, visit.who.color)),
        );
    }

    /// The gun key at home: pistol, AK, put away. Only in battle (with a
    /// neighbor who has it on too), and only where there's a range.
    async fn cycle_gun(&mut self) {
        let next = Weapon::next(self.my_gun);
        if next.is_some() && self.range.is_none() {
            let triggers = self.triggers.0.clone();
            match Range::start(move |pressed| {
                let _ = triggers.send(pressed);
            }) {
                Ok(range) => self.range = Some(range),
                Err(e) => {
                    warn!("can't pull your gun: {e:#}");
                    return;
                }
            }
        }
        self.set_my_gun(next);
    }

    /// Puts my gun in my hand (or away): it follows my pointer, and while
    /// it's out my left button fires it.
    fn set_my_gun(&mut self, gun: Option<Weapon>) {
        self.my_gun = gun;
        self.my_trigger = None;
        self.my_gun_used = Instant::now();
        if gun.is_none() {
            self.range = None;
        }
        match gun {
            Some(weapon) => info!("your gun: {} (click to fire)", weapon.name()),
            None => info!("your gun is away"),
        }
        let Some(overlay) = &self.overlay else { return };
        let me = self.settings.borrow().me;
        match (gun, self.desktop.cursor()) {
            (Some(weapon), Ok((x, y))) => {
                // My gunman steps out beside my pointer and aims at it.
                self.my_bounds = self.desktop.bounds().ok();
                let (gx, gy) = gunman_spot(self.my_bounds, x, y);
                let aim = super::effects::aim_from((gx, gy), (x, y), self.my_aim.2);
                self.my_aim = (gx, gy, aim, aim);
                overlay.show_my_gun(
                    gx,
                    gy,
                    Some(super::fx::gun(weapon, me, aim, 0.0, 0.0, true)),
                )
            }
            _ => overlay.hide_my_gun(),
        }
    }

    /// My left button, while my gun is out.
    async fn on_trigger(&mut self, pressed: bool) {
        let Some(weapon) = self.my_gun else { return };
        if !pressed {
            self.my_trigger = None;
            return;
        }
        if self
            .visitor_clicked
            .is_some_and(|at| at.elapsed() < VISITOR_CLICK)
        {
            debug!("that was the visitor's click, not your trigger");
            return;
        }
        self.my_gun_used = Instant::now();
        if weapon == Weapon::Ak {
            self.my_trigger = Some((Instant::now() + AK_INTERVAL, 1));
        }
        self.fire_my_gun(weapon, 0).await;
    }

    /// My AK's next round, while I hold its trigger.
    async fn my_auto_fire(&mut self) {
        let (Some((next, round)), Some(weapon)) = (self.my_trigger, self.my_gun) else {
            return;
        };
        self.my_trigger =
            (round + 1 < MAGAZINE).then(|| ((next + AK_INTERVAL).max(Instant::now()), round + 1));
        self.my_gun_used = Instant::now();
        self.fire_my_gun(weapon, round).await;
    }

    /// I fire at my own pointer: effects here, and in battle maybe a hit on
    /// my visitor.
    async fn fire_my_gun(&mut self, weapon: Weapon, round: u32) {
        if self.owner_down() {
            debug!("your pointer is knocked out: you can't shoot yet");
            return;
        }
        if self.my_fired.elapsed() < weapon.reload() {
            return;
        }
        self.my_fired = Instant::now();
        let Ok((x, y)) = self.desktop.cursor() else {
            return;
        };
        // The round lands on my pointer: my gunman aims at it.
        let (x, y) = aim(weapon, round, x, y);
        let native = matches!(self.emulator, Emulator::Native { .. });
        if self.settings.borrow().effects
            && let Some(overlay) = &self.overlay
        {
            let monitor = self
                .desktop
                .monitors()
                .ok()
                .and_then(|ms| ms.into_iter().find(|m| m.contains(x, y)))
                .filter(|_| native);
            self.effects.shoot(overlay, x, y, weapon, round, monitor);
            if native {
                crate::sound::shot(weapon);
            }
        }
        let mut landed = vec![(x, y)];
        landed.extend(super::effects::pellets(weapon, x, y));
        let hits = self.visit.as_ref().map_or(0, |v| {
            if !v.battle {
                return 0;
            }
            landed
                .iter()
                .filter(|(lx, ly)| {
                    // The visitor is their pointer, or their gunman while
                    // the gun is out.
                    let at = if v.showing_gun.is_some() {
                        v.gunman
                    } else {
                        v.pos
                    };
                    (at.0 - lx).hypot(at.1 - ly) <= HIT_RADIUS
                })
                .count() as u8
        });
        if hits > 0 {
            self.hit_visitor(weapon.damage().saturating_mul(hits)).await;
        }
    }

    /// A visitor's gunman is walking (W, A, S or D held, gun out).
    /// Whether the visitor has a gun out.
    fn visitor_gun(&self) -> bool {
        self.visit.as_ref().is_some_and(|v| v.gun.is_some())
    }

    fn walking(&self) -> bool {
        self.visit
            .as_ref()
            .is_some_and(|v| !v.walking.is_empty() && v.showing_gun.is_some())
    }

    /// The visitor's gunman takes a step for the walk keys held.
    fn walk(&mut self) {
        let Some(visit) = self.visit.as_mut() else {
            return;
        };
        if visit.walking.is_empty() || visit.showing_gun.is_none() {
            return;
        }
        let now = Instant::now();
        let dt = now.duration_since(visit.walked).as_secs_f64().min(0.05);
        visit.walked = now;
        let (mut dx, mut dy) = (0.0, 0.0);
        for (key, (kx, ky)) in WALK_KEYS {
            if visit.walking.contains(&key) {
                dx += kx;
                dy += ky;
            }
        }
        let length = f64::hypot(dx, dy);
        if length == 0.0 {
            return;
        }
        let step = WALK_SPEED * dt / length;
        let (x, y) = visit.gunman;
        visit.gunman = visit.bounds.clamp(x + dx * step, y + dy * step);
        self.draw_pointer(false);
    }

    /// My gun follows my pointer, and goes away after a while unused.
    fn gun_follow(&mut self) {
        if self.my_gun.is_none() {
            return;
        }
        if self.my_trigger.is_none() && self.my_gun_used.elapsed() > GUN_IDLE {
            info!("you didn't shoot for a while: gun away");
            return self.set_my_gun(None);
        }
        if let (Some(overlay), Ok((x, y)), Some(weapon)) =
            (&self.overlay, self.desktop.cursor(), self.my_gun)
        {
            // My gunman trails my pointer and keeps aiming at it.
            let (gx, gy, aim, drawn) = self.my_aim;
            let (goal_x, goal_y) = gunman_spot(self.my_bounds, x, y);
            let (gx, gy) = (gx + (goal_x - gx) * 0.12, gy + (goal_y - gy) * 0.12);
            let aim = super::effects::aim_from((gx, gy), (x, y), aim);
            let redraw = super::effects::angle_between(aim, drawn) > super::effects::TURN_STEP
                && self.my_drawn_at.elapsed() >= super::effects::REDRAW;
            if redraw {
                self.my_drawn_at = Instant::now();
            }
            let me = self.settings.borrow().me;
            overlay.show_my_gun(
                gx,
                gy,
                redraw.then(|| super::fx::gun(weapon, me, aim, 0.0, 0.0, true)),
            );
            self.my_aim = (gx, gy, aim, if redraw { aim } else { drawn });
        }
    }

    /// In battle: I shot the visitor's pointer for `damage`; at zero they
    /// go home and can't come back for [`KNOCKOUT`].
    async fn hit_visitor(&mut self, damage: u8) {
        let Some(visit) = self.visit.as_mut().filter(|v| v.battle) else {
            return;
        };
        visit.health = visit.health.saturating_sub(damage);
        info!(health = visit.health, "you hit {}", visit.who.name);
        if visit.health > 0 {
            return self.send_health().await;
        }
        let (side, at, bounds, name) =
            (visit.from, visit.pos, visit.bounds, visit.who.name.clone());
        info!("you knocked {name} out");
        self.send_health().await;
        let _ = self.out.send((side, Message::Down { owner: false })).await;
        self.flicked_until.insert(side, Instant::now() + KNOCKOUT);
        let _ = self
            .out
            .send((
                side,
                Message::SendHome {
                    reason: HomeReason::KnockedOut,
                },
            ))
            .await;
        self.finish_visit(false).await;
        if let Some(overlay) = self.overlay.clone() {
            tokio::spawn(animate_knockout(overlay, at, bounds));
        }
    }

    /// In a battle visit: where my pointer is, for the visitor's view, and
    /// whether a knocked-out pointer is back.
    async fn battle_tick(&mut self) {
        if !self.visit.as_ref().is_some_and(|v| v.battle) {
            return;
        }
        let was_down = self.owner_down_until.is_some();
        if was_down && !self.owner_down() {
            info!("your pointer is back");
            self.send_health().await;
        }
        let seen = self.desktop.cursor().ok();
        let visit = self.visit.as_mut().expect("checked above");
        if visit.owner_seen != seen {
            visit.owner_seen = seen;
            self.follow();
        }
    }

    /// The AK's next round, while its trigger is held.
    async fn auto_fire(&mut self) {
        let Some(visit) = self.visit.as_mut() else {
            return;
        };
        let Some(trigger) = visit.trigger.as_mut() else {
            return;
        };
        if visit.gun != Some(Weapon::Ak) {
            visit.trigger = None;
            return;
        }
        let round = trigger.round;
        trigger.round += 1;
        // Never fire a catch-up burst after a stall.
        trigger.next = (trigger.next + AK_INTERVAL).max(Instant::now());
        if trigger.round >= MAGAZINE {
            debug!("the AK's magazine is empty");
            visit.trigger = None;
        }
        self.shoot(round).await;
        if self.visit.as_ref().is_some_and(|v| v.trigger.is_none()) {
            self.level_gun();
        }
    }

    /// The AK stops climbing once it stops firing.
    fn level_gun(&self) {
        if let Some(overlay) = &self.overlay {
            self.effects.climb(overlay, 0.0);
        }
    }

    /// Points the bubble at the visitor (or stops it). Not while I'm on
    /// their screen: mine shows theirs then, and they'd see themselves
    /// watching me watching them, over and over.
    fn follow(&self) {
        let Some(bubble) = &self.bubble else { return };
        let away_at = self.settings.borrow().away_at;
        let visit = self.visit.as_ref().filter(|v| Some(v.from) != away_at);
        bubble.follow(visit.map(|visit| {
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
                along: visit.bounds.along(visit.side, visit.pos.0, visit.pos.1),
                full: visit.full,
                owner: visit.owner_seen.filter(|_| visit.battle),
            }
        }));
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<HostEvent>) {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        let mut battle_tick = tokio::time::interval(BATTLE_TICK);
        battle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut gun_tick = tokio::time::interval(GUN_FOLLOW);
        gun_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let next_round = self.visit.as_ref().and_then(|v| v.trigger).map(|t| t.next);
            let my_next_round = self.my_trigger.map(|(next, _)| next);
            tokio::select! {
                _ = fire_at(next_round) => self.auto_fire().await,
                _ = fire_at(my_next_round) => self.my_auto_fire().await,
                Some(pressed) = self.triggers.1.recv() => self.on_trigger(pressed).await,
                _ = gun_tick.tick(), if self.my_gun.is_some() || self.walking() || self.visitor_gun() => {
                    self.gun_follow();
                    self.walk();
                    if let Some(overlay) = &self.overlay {
                        self.effects.settle_gun(overlay);
                    }
                }
                event = events.recv() => match event {
                    None => break,
                    Some(HostEvent::Message(from, message)) => self.on_message(from, message).await,
                    Some(HostEvent::Disconnected(from)) => {
                        if self.visit.as_ref().is_some_and(|v| v.from == from) {
                            self.end_visit().await;
                        }
                    }
                    Some(HostEvent::Flick) => self.flick().await,
                    Some(HostEvent::Gun) => self.cycle_gun().await,
                    Some(HostEvent::Trigger(pressed)) => self.on_trigger(pressed).await,
                    Some(HostEvent::GunAway) => {
                        if self.my_gun.is_some() {
                            self.set_my_gun(None);
                        }
                    }
                },
                changed = self.settings.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let (door_open, blocked, battle) = {
                        let s = self.settings.borrow_and_update();
                        (s.door_open, s.blocked.clone(), !s.battle.is_empty())
                    };
                    let _ = battle;
                    let visitor_blocked =
                        self.visit.as_ref().is_some_and(|v| blocked.contains(&v.from));
                    if (!door_open || visitor_blocked) && self.visit.is_some() {
                        self.send_home(HomeReason::DoorClosed).await;
                    } else {
                        // "Allow effects" may have changed: gun or arrow.
                        self.draw_pointer(false);
                        // I may have gone to their screen, or come back: they
                        // see mine again without having to move first.
                        self.follow();
                    }
                }
                _ = tick.tick() => {
                    // The visitor knows I'm here.
                    if let Some(to) = self.visit.as_ref().map(|v| v.from) {
                        let _ = self.out.try_send((to, Message::Ping));
                    }
                    self.release_stuck_buttons().await;
                }
                _ = battle_tick.tick() => self.battle_tick().await,
            }
        }
        self.end_visit().await;
        self.set_my_gun(None);
    }

    async fn on_message(&mut self, from: Peer, message: Message) {
        if let Message::Enter { along, side } = message {
            return self.on_enter(from, side, along).await;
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
            Message::Steal => {
                let Some(visit) = &self.visit else { return };
                if self.settings.borrow().steal {
                    info!("{} takes the window under their pointer", visit.who.name);
                    let _ = self.steals.send((visit.from, visit.pos));
                } else {
                    info!(
                        "{} tried to take a window: you don't let visitors",
                        visit.who.name
                    );
                }
            }
            Message::BubbleAck => {
                if let Some(bubble) = &self.bubble {
                    bubble.acknowledged();
                }
            }
            Message::Keyframe => {
                if let Some(bubble) = &self.bubble {
                    bubble.want_keyframe();
                }
            }
            Message::Gun { weapon } => {
                if let Some(visit) = self.visit.as_mut() {
                    debug!(?weapon, "visitor's gun");
                    visit.gun = weapon;
                    visit.trigger = None;
                    self.level_gun();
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

    async fn on_enter(&mut self, from: Peer, side: Edge, along: f64) {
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
        self.begin_visit(from, side, along, who, None, false, bounds);
    }

    /// Puts a visitor on my screen: replies go to `from`, and they appear
    /// at `along` on the `entered` edge.
    #[allow(clippy::too_many_arguments)]
    fn begin_visit(
        &mut self,
        from: Peer,
        entered: Edge,
        along: f64,
        who: Visitor,
        gun: Option<Weapon>,
        full: bool,
        bounds: Rect,
    ) {
        let pos = bounds.point_on(entered, along);
        let now = Instant::now();
        let monitors = self.desktop.monitors().unwrap_or_else(|_| vec![bounds]);
        self.visit = Some(Visit {
            from,
            side: entered,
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
            showing_gun: None,
            gunman: pos,
            walking: HashSet::new(),
            walked: now,
            trigger: None,
            full,
            battle: false,
            health: FULL_HEALTH,
            owner_seen: None,
        });
        let battle = self.settings.borrow().battle.contains(&from);
        if battle {
            self.owner_down();
            let seen = self.desktop.cursor().ok();
            let owner = self.owner_health;
            let visit = self.visit.as_mut().expect("just set");
            visit.battle = true;
            visit.owner_seen = seen;
            info!("{} came in battle mode", visit.who.name);
            let _ = self.out.try_send((
                from,
                Message::Health {
                    owner,
                    visitor: FULL_HEALTH,
                },
            ));
            self.draw_hud();
        }
        self.draw_pointer(true);
        let who = self.visit.as_ref().map(|v| v.who.clone());
        self.visitor_here.send_replace(who);
        self.follow();
    }

    async fn on_input(&mut self, input: Input) -> Result<()> {
        let Some(visit) = self.visit.as_mut() else {
            return Ok(());
        };
        let edge = visit.side;
        let from = visit.from;
        visit.last_input = Instant::now();
        match input {
            Input::Motion { dx, dy } => {
                let (x, y) = (visit.pos.0 + dx, visit.pos.1 + dy);
                if visit.buttons.is_empty() {
                    let past = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom]
                        .into_iter()
                        .find(|e| visit.bounds.is_past(*e, x, y));
                    if past == Some(edge) {
                        self.send_home(HomeReason::CrossedBack).await;
                        return Ok(());
                    }
                    // The far side: the visitor's own Pokey decides whether
                    // they walk on (to the next friend on their street).
                    if let Some(far) = past
                        && far == edge.mirror()
                        && !visit.bounds.is_past(far, visit.pos.0, visit.pos.1)
                    {
                        let along = visit.bounds.along(far, x, y);
                        let _ = self.out.try_send((from, Message::Onward { along }));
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
                if pressed && visit.gun.is_some() {
                    // A gun shoots instead of clicking (and with effects
                    // off, does nothing); the AK keeps firing until the
                    // button comes up. Releases still go through, so a drag
                    // started before the gun came out ends properly.
                    if visit.gun == Some(Weapon::Ak) {
                        visit.trigger = Some(Trigger {
                            button,
                            next: Instant::now() + AK_INTERVAL,
                            round: 1,
                        });
                    }
                    self.shoot(0).await;
                    return Ok(());
                }
                if !pressed && visit.trigger.is_some_and(|t| t.button == button) {
                    // The trigger's button never went down here: the gun
                    // took it.
                    visit.trigger = None;
                    self.level_gun();
                    return Ok(());
                }
                if pressed {
                    self.visitor_clicked = Some(Instant::now());
                    let owner = if visit.buttons.is_empty() {
                        self.desktop.cursor().ok()
                    } else {
                        None
                    };
                    self.desktop.warp(visit.pos.0, visit.pos.1)?;
                    if owner.is_some() {
                        visit.owner_pointer = owner;
                    }
                    visit.last_warp = Instant::now();
                    visit.buttons.insert(button);
                } else {
                    if !visit.buttons.remove(&button) {
                        return Ok(());
                    }
                    // Whatever goes wrong, the button comes up: it would
                    // stay held down on my computer.
                    if let Err(e) = self.desktop.warp(visit.pos.0, visit.pos.1) {
                        warn!("could not move to where the visitor let go: {e:#}");
                    }
                }
                let applied = self.emulator.apply(input).await;
                let visit = self.visit.as_mut().expect("still visiting");
                if !pressed
                    && visit.buttons.is_empty()
                    && let Some((x, y)) = visit.owner_pointer.take()
                {
                    self.desktop.warp(x, y)?;
                }
                applied?;
            }
            Input::Scroll { .. } | Input::ScrollDiscrete { .. } => {
                let owner = if visit.buttons.is_empty() {
                    self.desktop.cursor().ok()
                } else {
                    None
                };
                self.desktop.warp(visit.pos.0, visit.pos.1)?;
                let applied = self.emulator.apply(input).await;
                if let Some((x, y)) = owner {
                    self.desktop.warp(x, y)?;
                }
                applied?;
            }
            Input::Key { key, pressed } => {
                // With the gun out, W, A, S and D walk the gunman instead of
                // typing (a key held from before still lets go normally).
                let walk_key = WALK_KEYS.iter().any(|(k, _)| *k == key);
                if walk_key && pressed && visit.showing_gun.is_some() {
                    if visit.walking.is_empty() {
                        visit.walked = Instant::now();
                    }
                    visit.walking.insert(key);
                    return Ok(());
                }
                if walk_key && !pressed && visit.walking.remove(&key) {
                    return Ok(());
                }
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
        if visit.battle {
            info!("battle mode: no flicking, shoot {} instead", visit.who.name);
            return;
        }
        let (peer, side, from, bounds) = (visit.from, visit.side, visit.pos, visit.bounds);
        info!("flicking {} out", visit.who.name);
        self.flicked_until
            .insert(peer, Instant::now() + FLICK_COOLDOWN);
        let _ = self
            .out
            .send((
                peer,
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
            self.effects.hide_gun(overlay);
            overlay.hide_hud();
            if hide_cursor {
                overlay.hide_cursor();
            } else if visit.showing_gun.is_some() {
                // The flick animates the arrow: bring it back for that.
                overlay.show_cursor(visit.pos.0, visit.pos.1, visit.who.color, &visit.who.name);
            }
        }
        self.follow();
        self.visitor_here.send_replace(None);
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

/// A knocked-out visitor's arrow drops off the bottom of the screen; a
/// skull stays where it was hit for a moment.
async fn animate_knockout(overlay: Overlay, from: (f64, f64), bounds: Rect) {
    overlay.show_skull(from.0, from.1, super::fx::skull(1.0));
    let mut frame = tokio::time::interval(FLICK_FRAME);
    let fall = bounds.bottom() + 40.0 - from.1;
    const FALL: u32 = 30;
    for i in 1..=FALL {
        frame.tick().await;
        let t = i as f64 / FALL as f64;
        overlay.move_cursor(from.0 + 14.0 * t, from.1 + fall * t * t);
    }
    overlay.hide_cursor();
    fade_skull(&overlay, from, Duration::from_millis(1800)).await;
}

/// My knocked-out pointer drops to `floor` (only on a real computer: the
/// `desktop` given), and a skull marks where it lands until it's back.
async fn drop_pointer(
    desktop: Option<Arc<dyn Desktop>>,
    overlay: Option<Overlay>,
    from: (f64, f64),
    floor: f64,
) {
    let mut frame = tokio::time::interval(FLICK_FRAME);
    const FALL: u32 = 24;
    if let Some(desktop) = &desktop {
        for i in 1..=FALL {
            frame.tick().await;
            let t = i as f64 / FALL as f64;
            let _ = desktop.warp(from.0, from.1 + (floor - from.1) * t * t);
        }
    }
    let Some(overlay) = overlay else { return };
    let at = (from.0, floor - super::fx::SKULL as f64 / 2.0);
    overlay.show_skull(at.0, at.1, super::fx::skull(1.0));
    tokio::time::sleep(KNOCKOUT - Duration::from_millis(600)).await;
    fade_skull(&overlay, at, Duration::from_millis(600)).await;
}

/// Fades the skull at `at` out over `time`.
async fn fade_skull(overlay: &Overlay, at: (f64, f64), time: Duration) {
    let steps = (time.as_millis() / FLICK_FRAME.as_millis()).max(1) as u32;
    let mut frame = tokio::time::interval(time / steps);
    for i in 0..steps {
        frame.tick().await;
        let opacity = 1.0 - f64::from(i) / f64::from(steps);
        overlay.show_skull(at.0, at.1, super::fx::skull(opacity));
    }
    overlay.hide_skull();
}

/// Where round `round` of a spray lands, fired at `x`,`y`: the AK climbs
/// and spreads as it keeps firing.
fn aim(weapon: Weapon, round: u32, x: f64, y: f64) -> (f64, f64) {
    match weapon {
        // A hand isn't steady: a few pixels off, never quite the same.
        Weapon::Pistol | Weapon::Shotgun => {
            let t = f64::from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .subsec_nanos(),
            ) / 1e6;
            let r = (round as f64 * 7.13 + t).sin() * 43_758.545;
            let (a, d) = (
                r.fract() * std::f64::consts::TAU,
                (r * 3.7).fract().abs() * 7.0,
            );
            (x + a.cos() * d, y + a.sin() * d)
        }
        Weapon::Sniper => (x, y),
        Weapon::Ak => {
            let wobble = ((f64::from(round) * 12.9898).sin() * 43_758.545).fract();
            let spread = (3.0 + f64::from(round) * 1.1).min(18.0);
            (x + wobble * spread, y - (f64::from(round) * 5.0).min(60.0))
        }
    }
}

/// Waits until `at`, or forever without one.
async fn fire_at(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

/// Several visitors on my screen at once: one [`Host`] each (`hosts`, with
/// who it has on my screen), up to [`super::overlay::VISITORS`]. A friend's
/// messages go to the host that has them; a new visitor gets a free one, or
/// is told I'm busy. My own gun is the first host's. `here` says who's
/// visiting (the first, when there are several).
pub async fn route(
    hosts: Vec<(mpsc::Sender<HostEvent>, watch::Receiver<Option<Visitor>>)>,
    here: watch::Sender<Option<Visitor>>,
    out: Outbox,
    mut events: mpsc::Receiver<HostEvent>,
) {
    let (senders, mut visitors): (Vec<_>, Vec<_>) = hosts.into_iter().unzip();
    let mut serving: HashMap<Peer, usize> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        // A host whose visitor left is free again.
        for (i, visitor) in visitors.iter_mut().enumerate() {
            if visitor.has_changed().unwrap_or(false) && visitor.borrow_and_update().is_none() {
                serving.retain(|_, host| *host != i);
            }
        }
        let first = visitors.iter().find_map(|v| v.borrow().clone());
        // Only locked for writing when it changes, not for every event.
        if *here.borrow() != first {
            here.send_replace(first);
        }
        let event = tokio::select! {
            event = events.recv() => match event {
                Some(event) => event,
                None => return,
            },
            _ = tick.tick() => continue,
        };
        let to: Vec<usize> = match &event {
            HostEvent::Message(from, Message::Enter { .. }) => {
                let free = serving.get(from).copied().or_else(|| {
                    (0..senders.len()).find(|i| {
                        !serving.values().any(|host| host == i) && visitors[*i].borrow().is_none()
                    })
                });
                match free {
                    Some(i) => {
                        serving.insert(*from, i);
                        vec![i]
                    }
                    None => {
                        debug!(?from, "my screen is full of visitors");
                        let _ = out
                            .send((
                                *from,
                                Message::SendHome {
                                    reason: HomeReason::Busy,
                                },
                            ))
                            .await;
                        continue;
                    }
                }
            }
            HostEvent::Message(from, _) => vec![serving.get(from).copied().unwrap_or(0)],
            HostEvent::Disconnected(_) | HostEvent::Flick => (0..senders.len()).collect(),
            HostEvent::Gun | HostEvent::Trigger(_) | HostEvent::GunAway => vec![0],
        };
        for i in to {
            let event = match &event {
                HostEvent::Message(from, message) => HostEvent::Message(*from, message.clone()),
                HostEvent::Disconnected(from) => HostEvent::Disconnected(*from),
                HostEvent::Flick => HostEvent::Flick,
                HostEvent::Gun => HostEvent::Gun,
                HostEvent::Trigger(pressed) => HostEvent::Trigger(*pressed),
                HostEvent::GunAway => HostEvent::GunAway,
            };
            let _ = senders[i].send(event).await;
        }
    }
}
