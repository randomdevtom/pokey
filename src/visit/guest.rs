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

use super::{
    bubble,
    host::{FLICK_COOLDOWN, KNOCKOUT},
    overlay::{BattleView, Overlay},
    screen::Image,
    video::VideoDecoder,
};
use crate::{
    config::{Color, Edge},
    desktop::{Desktop, Rect},
    protocol::{HomeReason, Input, Message, Outbox, Peer, Weapon},
    watchdog::CAPTURE,
};

/// Gap between the bubble and the edge of the screen.
const BUBBLE_MARGIN: f64 = 16.0;
/// A crossing this soon after the edge starts watching is a cursor that was
/// already resting there, not one moving into it: ignored.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// The eject key while visiting: Ctrl+Alt+Q.
const EJECT: [Linux; 3] = [Linux::KeyLeftCtrl, Linux::KeyLeftAlt, Linux::KeyQ];
/// The gun key while visiting: Ctrl+Alt+G goes pistol, AK-47, no gun.
const GUN: [Linux; 3] = [Linux::KeyLeftCtrl, Linux::KeyLeftAlt, Linux::KeyG];
/// The lend key while visiting: take the window under my pointer.
const STEAL: [Linux; 3] = [Linux::KeyLeftCtrl, Linux::KeyLeftAlt, Linux::KeyS];

/// Each edge is its own capture.
fn capture_id(edge: Edge) -> u64 {
    match edge {
        Edge::Left => 0,
        Edge::Right => 1,
        Edge::Top => 2,
        Edge::Bottom => 3,
    }
}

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
        /// In battle: where the owner's pointer is in the frame.
        owner: Option<(f32, f32)>,
    },
    /// A frame of the neighbor's screen as video, for the full-screen view.
    Video {
        along: f64,
        cursor: (f32, f32),
        size: (f32, f32),
        owner: Option<(f32, f32)>,
        data: Vec<u8>,
    },
    /// My gun's shot landed over there.
    Shot,
    /// The neighbor I'm visiting is still there (their ping).
    Alive,
    /// In battle: both pointers' health (the owner's, mine).
    Health {
        owner: u8,
        visitor: u8,
    },
    /// In battle: a pointer was knocked out, the owner's or mine.
    Down {
        owner: bool,
    },
    /// The gun key, caught by the system rather than by the capture: next
    /// gun. The edge it comes with means nothing.
    Gun,
    /// The eject key, caught by the system rather than by the capture (on
    /// Windows a capture can lose the keyboard): come home from wherever I
    /// am. The peer it comes with means nothing.
    Eject,
    /// The friend I'm visiting says my pointer went past their far side.
    Onward {
        along: f64,
    },
    /// Go straight to that friend (their door was clicked): the next
    /// crossing at `side` goes to them.
    Jump {
        side: Edge,
    },
}

/// The colors the bubble is drawn in.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Colors {
    pub me: Color,
    /// Each friend's color.
    pub neighbors: Vec<(Peer, Color)>,
}

impl Colors {
    pub fn neighbor(&self, peer: Peer) -> Color {
        self.neighbors
            .iter()
            .find(|(p, _)| *p == peer)
            .map(|(_, c)| *c)
            .unwrap_or_default()
    }
}

/// My street as the visiting side sees it: the friends to my left and to
/// my right, nearest first, each with whether I may go in now (connected,
/// door open).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Way {
    pub left: Vec<(Peer, bool)>,
    pub right: Vec<(Peer, bool)>,
}

impl Way {
    fn side(&self, edge: Edge) -> &[(Peer, bool)] {
        match edge {
            Edge::Left => &self.left,
            Edge::Right => &self.right,
            Edge::Top | Edge::Bottom => &[],
        }
    }

    /// May I go in to them now?
    fn open(&self, peer: Peer) -> bool {
        self.left
            .iter()
            .chain(&self.right)
            .any(|(p, open)| *p == peer && *open)
    }
}

/// Who I'm visiting, and which side of my desktop leads that way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct To {
    pub peer: Peer,
    pub side: Edge,
    /// How many doors away on my street, if they're on it.
    pub index: Option<usize>,
}

pub struct Guest {
    pub desktop: Arc<dyn Desktop>,
    pub overlay: Option<Overlay>,
    pub colors: watch::Receiver<Colors>,
    pub out: Outbox,
    /// Which friend I'm visiting, if any.
    pub visiting: watch::Sender<Option<Peer>>,
    /// True for a while after the friend flicked me out.
    pub flicked: watch::Sender<bool>,
    /// Show the neighbor's whole screen over mine while visiting.
    pub whole_screen: watch::Receiver<bool>,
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
    pub(crate) fn set_visiting(&self, visiting: Option<Peer>) {
        self.visiting.send_replace(visiting);
        if visiting.is_none()
            && let Some(overlay) = &self.overlay
        {
            overlay.hide_bubble();
            overlay.hide_screen();
            overlay.hide_ghost();
        }
    }

    /// Shows a frame of the neighbor's screen: over my whole monitor where I
    /// crossed (`crossed` along `edge`), or in the bubble.
    async fn show_bubble(
        &self,
        to: To,
        along: f64,
        cursor: (f32, f32),
        jpeg: &[u8],
        crossed: f64,
        battle: Option<&BattleView>,
    ) {
        let _ = self.out.try_send((to.peer, Message::BubbleAck));
        if self.overlay.is_none() {
            return;
        }
        let frame = match bubble::decode(jpeg) {
            Ok(frame) => frame,
            Err(e) => return warn!("bad frame of your neighbor's screen: {e:#}"),
        };
        self.show_frame(to, along, cursor, &frame, crossed, battle);
    }

    /// Shows a frame of the neighbor's screen video over my monitor.
    #[allow(clippy::too_many_arguments)]
    async fn show_video(
        &self,
        decoder: &mut Option<VideoDecoder>,
        to: To,
        along: f64,
        cursor: (f32, f32),
        data: &[u8],
        crossed: f64,
        battle: Option<&BattleView>,
    ) -> Option<Rect> {
        let _ = self.out.try_send((to.peer, Message::BubbleAck));
        if decoder.is_none() {
            match VideoDecoder::new() {
                Ok(made) => *decoder = Some(made),
                Err(e) => {
                    warn!("can't show your neighbor's screen: {e:#}");
                    return None;
                }
            }
        }
        let decoded = decoder.as_mut().expect("just made").decode(data);
        match decoded {
            Ok(Some(frame)) => self.show_frame(to, along, cursor, frame, crossed, battle),
            Ok(None) => None,
            Err(e) => {
                debug!("video broke, asking for a fresh picture: {e:#}");
                *decoder = None;
                let _ = self.out.try_send((to.peer, Message::Keyframe));
                None
            }
        }
    }

    /// The crossing animation: a door in the neighbor's color at the edge
    /// where I crossed, my arrow going in (or `coming_home`, out).
    fn portal(&self, to: To, along: f64, coming_home: bool) {
        let edge = to.side;
        use super::fx::{PORTAL_H, PORTAL_W, portal};
        let Some(overlay) = self.overlay.clone() else {
            return;
        };
        let Ok(bounds) = self.desktop.bounds() else {
            return;
        };
        let (px, py) = bounds.point_on(edge, along);
        let (w, h) = (f64::from(PORTAL_W), f64::from(PORTAL_H));
        let (x, y) = match edge {
            Edge::Left => (bounds.x, py - h / 2.0),
            Edge::Right => (bounds.right() - w, py - h / 2.0),
            Edge::Top => (px - w / 2.0, bounds.y),
            Edge::Bottom => (px - w / 2.0, bounds.bottom() - h),
        };
        let (x, y) = (
            x.clamp(bounds.x, (bounds.right() - w).max(bounds.x)),
            y.clamp(bounds.y, (bounds.bottom() - h).max(bounds.y)),
        );
        let colors = self.colors.borrow().clone();
        let (door, me) = (colors.neighbor(to.peer), colors.me);
        let _ = std::thread::Builder::new()
            .name("pokey-portal".into())
            .spawn(move || {
                const FRAMES: u32 = 20;
                let frame = std::time::Duration::from_millis(32);
                for i in 0..=FRAMES {
                    let t = f64::from(i) / f64::from(FRAMES);
                    let pixels = portal(t, door, me, edge, coming_home);
                    overlay.show_jolt(x, y, PORTAL_W, PORTAL_H, pixels);
                    std::thread::sleep(frame);
                }
                overlay.hide_jolt();
            });
    }

    /// Puts a picture of the neighbor's screen on mine: over my whole
    /// monitor where I crossed (returning where on my desktop the frame
    /// went, for my own arrow, which is drawn on its own), or in the bubble.
    fn show_frame(
        &self,
        to: To,
        along: f64,
        cursor: (f32, f32),
        frame: &Image,
        crossed: f64,
        battle: Option<&BattleView>,
    ) -> Option<Rect> {
        let overlay = self.overlay.as_ref()?;
        let bounds = match self.desktop.bounds() {
            Ok(bounds) => bounds,
            Err(e) => {
                warn!("cannot show your neighbor's screen: {e:#}");
                return None;
            }
        };
        let colors = self.colors.borrow().clone();
        let edge = to.side;
        if *self.whole_screen.borrow() {
            let monitors = self.desktop.monitors().unwrap_or_else(|_| vec![bounds]);
            let monitor = monitor_on(&monitors, bounds, edge, crossed);
            let (w, h) = (monitor.w.round() as i32, monitor.h.round() as i32);
            let pixels = super::overlay::screen_sprite(frame, None, colors.me, w, h, battle);
            overlay.hide_bubble();
            overlay.show_screen(monitor.x, monitor.y, w, h, pixels);
            debug!(w, h, "showed your neighbor's whole screen");
            let (fx, fy, fw, fh) = super::overlay::fit_frame(frame.width, frame.height, w, h);
            Some(Rect {
                x: monitor.x + f64::from(fx),
                y: monitor.y + f64::from(fy),
                w: f64::from(fw),
                h: f64::from(fh),
            })
        } else {
            let (x, y) = bubble_position(bounds, edge, along);
            let pixels = super::overlay::bubble_sprite(
                frame,
                cursor,
                colors.neighbor(to.peer),
                colors.me,
                battle,
            );
            overlay.hide_screen();
            overlay.hide_ghost();
            overlay.show_bubble(x, y, pixels);
            debug!("showed your neighbor's screen in the bubble");
            None
        }
    }
}

/// My monitor at fraction `along` of `edge` of my desktop.
pub fn monitor_on(monitors: &[Rect], bounds: Rect, edge: Edge, along: f64) -> Rect {
    let (x, y) = bounds.point_on(edge, along);
    // Just inside the edge, which is the desktop's far border.
    let (x, y) = match edge {
        Edge::Left => (x + 1.0, y),
        Edge::Right => (x - 1.0, y),
        Edge::Top => (x, y + 1.0),
        Edge::Bottom => (x, y - 1.0),
    };
    monitors
        .iter()
        .find(|m| m.contains(x, y))
        .copied()
        .unwrap_or(bounds)
}

/// Runs the capture side until `way` is dropped.
///
/// `way` is my street: my left and right edges lead to the first friend on
/// each side (when I may go in), and walking past a friend's far side
/// goes on to the next one.
pub async fn run(
    guest: &Guest,
    way: &mut watch::Receiver<Way>,
    events: &mut mpsc::Receiver<(Peer, GuestEvent)>,
) {
    // Declared first so it's dropped last, after the capture.
    let _resting = CAPTURE.rest_at_end();
    let mut capture: Option<InputCapture> = None;
    let mut armed: Vec<Edge> = Vec::new();
    let mut armed_at = std::time::Instant::now();
    // Capture broke or couldn't start: try again then.
    let mut retry_at: Option<tokio::time::Instant> = None;
    // Who my cursor is visiting now.
    let mut visiting: Option<To> = None;
    // After a flick, that friend stays closed to me until then.
    let mut cooldown: Option<(Peer, tokio::time::Instant)> = None;
    // A door was clicked: the next crossing at that side goes to them.
    let mut jump: Option<(Peer, Edge, tokio::time::Instant)> = None;
    // Where along my edge I crossed: the monitor the full view covers.
    let mut crossed = 0.5;
    // The gun stays out across visits until switched off.
    let mut gun: Option<Weapon> = None;
    // The gun key's G, whose release the friend never sees either.
    let mut swallowed: Option<u32> = None;
    // In battle with the friend I'm visiting: what I see over their screen.
    let mut battle: Option<BattleView> = None;
    // Their screen's video, for this visit.
    let mut decoder: Option<VideoDecoder> = None;
    // My own arrow over their whole screen, moved as I move.
    let mut ghost: Option<Ghost> = None;
    // Frames shown, for the log.
    let mut shown = (std::time::Instant::now(), 0u32);
    // Last word from the friend I'm visiting.
    let mut heard = tokio::time::Instant::now();
    // Recent Escape presses while visiting.
    let mut escapes: Vec<std::time::Instant> = Vec::new();

    loop {
        // Watched only while it holds the mouse.
        if visiting.is_some() {
            CAPTURE.beat();
        } else {
            CAPTURE.rest();
        }
        let street = way.borrow_and_update().clone();
        if jump.is_some_and(|(_, _, until)| tokio::time::Instant::now() >= until) {
            jump = None;
        }
        // They closed their door or went away while I was there. (Off my
        // street, reached by their door, only they can tell.)
        if let Some(to) = visiting
            && to.index.is_some()
            && !street.open(to.peer)
        {
            info!("{} closed their door or went away: coming home", to.peer);
            visiting = None;
            battle = None;
            release(&mut capture, &mut armed, guest).await;
        }
        let cooled = cooldown.map(|(peer, _)| peer);
        let mut wanted: Vec<Edge> = [Edge::Left, Edge::Right]
            .into_iter()
            .filter(|edge| {
                street
                    .side(*edge)
                    .first()
                    .is_some_and(|(peer, open)| *open && Some(*peer) != cooled)
                    || jump.is_some_and(|(_, side, _)| side == *edge)
                    // The edge holding my mouse now stays, whoever is next
                    // door there: taking it down mid-visit left the mouse
                    // neither here nor there.
                    || visiting.is_some_and(|to| to.side == *edge)
            })
            .collect();
        wanted.sort();
        if wanted != armed {
            if let Some(c) = capture.as_mut() {
                for edge in armed.iter().filter(|e| !wanted.contains(e)) {
                    let _ = c.destroy(capture_id(*edge)).await;
                }
            }
            armed.retain(|e| wanted.contains(e));
            let new: Vec<Edge> = wanted
                .iter()
                .filter(|e| !armed.contains(e))
                .copied()
                .collect();
            if !new.is_empty() && capture.is_none() && retry_at.is_none() {
                match create_capture().await {
                    Ok(c) => {
                        capture = Some(c);
                        crate::problems::clear(crate::problems::Area::Crossing);
                    }
                    Err(e) => {
                        warn!("cannot capture the cursor, so you can't visit: {e:#}");
                        crate::problems::set(crate::problems::Area::Crossing, capture_problem(&e));
                        retry_at = Some(tokio::time::Instant::now() + CAPTURE_RETRY);
                    }
                }
            }
            if let Some(c) = capture.as_mut() {
                for edge in new {
                    match c.create(capture_id(edge), position(edge)).await {
                        Ok(()) => {
                            debug!(%edge, "edge armed");
                            armed.push(edge);
                            armed_at = std::time::Instant::now();
                        }
                        Err(e) => {
                            warn!("could not watch the {edge} edge: {e}");
                            crate::problems::set(
                                crate::problems::Area::Crossing,
                                format!("Pokey can't watch your {edge} screen edge: {e}"),
                            );
                            retry_at = Some(tokio::time::Instant::now() + CAPTURE_RETRY);
                        }
                    }
                }
            }
            armed.sort();
            if armed != wanted {
                debug!(?wanted, ?armed, "not every edge could be armed");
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
                Some((_, until)) => tokio::time::sleep_until(until).await,
                None => std::future::pending().await,
            }
        };
        let jump_over = async {
            match jump {
                Some((_, _, until)) => tokio::time::sleep_until(until).await,
                None => std::future::pending().await,
            }
        };
        let retry = async {
            match retry_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let lost = async {
            if visiting.is_some() {
                tokio::time::sleep_until(heard + LOST_AFTER).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            () = lost => {
                if let Some(to) = visiting.take() {
                    warn!("no word from {} for {} s: coming home", to.peer, LOST_AFTER.as_secs());
                    guest.portal(to, crossed, true);
                    battle = None;
                    let _ = guest.out.try_send((to.peer, Message::Leave));
                    release(&mut capture, &mut armed, guest).await;
                    // A link that died under me gets no trust: drop the whole
                    // capture (the compositor frees all it held), put the
                    // cursor where it can be seen, and leave that edge alone
                    // for a while, or the next nudge takes the mouse again.
                    capture = None;
                    armed.clear();
                    if let Ok(b) = guest.desktop.bounds() {
                        let (x, y) = ((b.x + b.right()) / 2.0, (b.y + b.bottom()) / 2.0);
                        if let Err(e) = guest.desktop.warp(x, y) {
                            warn!("could not move the cursor back: {e}");
                        }
                    }
                    cooldown = Some((to.peer, tokio::time::Instant::now() + LOST_COOLDOWN));
                }
            }
            changed = way.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            () = retry => {
                retry_at = None;
                if capture.is_some() {
                    // An edge failed to arm: start over from scratch.
                    if let Some(to) = visiting.take() {
                        battle = None;
                        let _ = guest.out.try_send((to.peer, Message::Leave));
                    }
                    release(&mut capture, &mut armed, guest).await;
                    if let Some(mut c) = capture.take() {
                        let _ = c.terminate().await;
                    }
                    armed.clear();
                }
            }
            () = cooled_down => {
                cooldown = None;
                guest.flicked.send_replace(false);
            }
            () = jump_over => {
                debug!("the door click wasn't followed by a crossing");
                jump = None;
            }
            event = events.recv() => match event {
                None => break,
                Some((peer, GuestEvent::Jump { side })) => {
                    if visiting.is_none() {
                        debug!(%peer, %side, "going straight to their screen");
                        jump = Some((peer, side, tokio::time::Instant::now() + JUMP_WAIT));
                    }
                }
                Some((from, GuestEvent::Alive)) => {
                    if visiting.is_some_and(|to| to.peer == from) {
                        heard = tokio::time::Instant::now();
                    }
                }
                Some((from, GuestEvent::Onward { along })) => {
                    let Some(to) = visiting.filter(|to| to.peer == from) else { continue };
                    let next = to
                        .index
                        .and_then(|i| street.side(to.side).get(i + 1))
                        .filter(|(peer, open)| *open && Some(*peer) != cooled)
                        .map(|(peer, _)| *peer);
                    let Some(next) = next else { continue };
                    info!(from = %to.peer, to = %next, "walking on down the street");
                    let _ = guest.out.try_send((to.peer, Message::Leave));
                    let onward = To {
                        peer: next,
                        side: to.side,
                        index: to.index.map(|i| i + 1),
                    };
                    visiting = Some(onward);
                    battle = None;
                    decoder = None;
                    ghost = None;
                    heard = tokio::time::Instant::now();
                    guest.set_visiting(Some(next));
                    enter(guest, onward, along, gun);
                }
                Some((from, GuestEvent::Home(reason))) => {
                    if let Some(to) = visiting.filter(|to| to.peer == from) {
                        info!(?reason, "back home");
                        guest.portal(to, crossed, true);
                        visiting = None;
                        battle = None;
                        release(&mut capture, &mut armed, guest).await;
                    }
                    let wait = match reason {
                        HomeReason::Flicked => Some(FLICK_COOLDOWN),
                        HomeReason::KnockedOut => Some(KNOCKOUT),
                        _ => None,
                    };
                    if let Some(wait) = wait {
                        info!(?reason, "you can visit again in {} s", wait.as_secs());
                        cooldown = Some((from, tokio::time::Instant::now() + wait));
                        guest.flicked.send_replace(true);
                    }
                }
                Some((from, GuestEvent::Bubble { along, cursor, jpeg, owner })) => {
                    if let Some(to) = visiting.filter(|to| to.peer == from) {
                        heard = tokio::time::Instant::now();
                        if let Some(view) = battle.as_mut() {
                            view.owner = owner;
                            view.owner_color = guest.colors.borrow().neighbor(from);
                        }
                        guest
                            .show_bubble(to, along, cursor, &jpeg, crossed, battle.as_ref())
                            .await;
                    }
                }
                Some((from, GuestEvent::Video { along, cursor, size, owner, data })) => {
                    if let Some(to) = visiting.filter(|to| to.peer == from) {
                        heard = tokio::time::Instant::now();
                        if let Some(view) = battle.as_mut() {
                            view.owner = owner;
                            view.owner_color = guest.colors.borrow().neighbor(from);
                        }
                        let area = guest
                            .show_video(&mut decoder, to, along, cursor, &data, crossed, battle.as_ref())
                            .await;
                        if let Some(area) = area {
                            let color = guest.colors.borrow().me;
                            Ghost::frame(&mut ghost, area, cursor, size).draw(guest, color);
                        }
                        shown.1 += 1;
                        if shown.0.elapsed() >= std::time::Duration::from_secs(5) {
                            info!(
                                fps = format!("{:.1}", f64::from(shown.1) / shown.0.elapsed().as_secs_f64()),
                                "showing your neighbor's screen"
                            );
                            shown = (std::time::Instant::now(), 0);
                        }
                    }
                }
                Some((from, GuestEvent::Health { owner, visitor })) => {
                    if visiting.is_some_and(|to| to.peer == from) {
                        let view = battle.get_or_insert_with(|| {
                            info!("battle: your neighbor has battle mode on too");
                            BattleView {
                                owner: None,
                                owner_color: guest.colors.borrow().neighbor(from),
                                owner_health: owner,
                                my_health: visitor,
                            }
                        });
                        view.owner_health = owner;
                        view.my_health = visitor;
                        debug!(owner, visitor, "health");
                    }
                }
                Some((from, GuestEvent::Down { owner })) => {
                    if visiting.is_some_and(|to| to.peer == from) {
                        if owner {
                            info!("you knocked your neighbor's pointer out");
                        } else {
                            info!("your pointer was knocked out");
                        }
                    }
                }
                Some((_, GuestEvent::Gun)) => {
                    if let Some(to) = visiting {
                        gun = Weapon::next(gun);
                        let _ = guest.out.try_send((to.peer, Message::Gun { weapon: gun }));
                    }
                }
                Some((from, GuestEvent::Shot)) => {
                    if visiting.is_some_and(|to| to.peer == from) {
                        debug!("your shot landed");
                        crate::sound::shot(gun.unwrap_or(Weapon::Pistol));
                    }
                }
                Some((_, GuestEvent::Eject)) => {
                    battle = None;
                    if let Some(to) = visiting.take() {
                        info!("eject key: coming home");
                        guest.portal(to, crossed, true);
                        let _ = guest.out.try_send((to.peer, Message::Leave));
                        release(&mut capture, &mut armed, guest).await;
                    }
                }
            },
            event = next_capture => match event {
                None => {
                    warn!("cursor capture stopped");
                    capture = None;
                    armed.clear();
                    retry_at = Some(tokio::time::Instant::now() + CAPTURE_RETRY);
                    if let Some(to) = visiting.take() {
                        let _ = guest.out.try_send((to.peer, Message::Leave));
                    }
                    guest.set_visiting(None);
                }
                Some(Err(e)) => {
                    warn!("cursor capture failed: {e}");
                    capture = None;
                    armed.clear();
                    retry_at = Some(tokio::time::Instant::now() + CAPTURE_RETRY);
                    if let Some(to) = visiting.take() {
                        let _ = guest.out.try_send((to.peer, Message::Leave));
                    }
                    guest.set_visiting(None);
                }
                Some(Ok((_, CaptureEvent::Released))) => {
                    if let Some(to) = visiting.take() {
                        info!("the compositor took the cursor back: coming home");
                        let _ = guest.out.try_send((to.peer, Message::Leave));
                        guest.set_visiting(None);
                    }
                }
                Some(Ok((id, CaptureEvent::Begin))) => {
                    // From here on Pokey holds the mouse.
                    CAPTURE.beat();
                    let Some(edge) = armed.iter().copied().find(|e| capture_id(*e) == id) else {
                        // The mouse is taken already: give it back.
                        debug!("crossed an edge that leads nowhere any more");
                        release(&mut capture, &mut armed, guest).await;
                        continue;
                    };
                    if armed_at.elapsed() < SETTLE && jump.is_none() {
                        debug!("cursor was already at the edge; move into it to visit");
                        release(&mut capture, &mut armed, guest).await;
                        continue;
                    }
                    // A clicked door, else the friend next door on that side.
                    let to = match jump.take() {
                        Some((peer, side, _)) if side == edge => To {
                            peer,
                            side,
                            index: street.side(side).iter().position(|(p, _)| *p == peer),
                        },
                        _ => match street.side(edge).first() {
                            Some((peer, true)) if Some(*peer) != cooled => To {
                                peer: *peer,
                                side: edge,
                                index: Some(0),
                            },
                            _ => {
                                release(&mut capture, &mut armed, guest).await;
                                continue;
                            }
                        },
                    };
                    let along = match (guest.desktop.bounds(), guest.desktop.cursor()) {
                        (Ok(bounds), Ok((x, y))) => bounds.along(edge, x, y),
                        _ => 0.5,
                    };
                    info!(%edge, peer = %to.peer, "crossing to your neighbor");
                    visiting = Some(to);
                    heard = tokio::time::Instant::now();
                    escapes.clear();
                    crate::problems::clear(crate::problems::Area::Crossing);
                    battle = None;
                    decoder = None;
                    ghost = None;
                    guest.set_visiting(Some(to.peer));
                    crossed = along;
                    guest.portal(to, along, false);
                    enter(guest, to, along, gun);
                }
                Some(Ok((_, CaptureEvent::Input(event)))) => {
                    let Some(to) = visiting else { continue };
                    let pressed = |keys: &[Linux]| {
                        matches!(event, Event::Keyboard(KeyboardEvent::Key { key, state: 1, .. }) if key == keys[2] as u32)
                            && capture.as_ref().is_some_and(|c| c.keys_pressed(keys))
                    };
                    let escaped = matches!(
                        event,
                        Event::Keyboard(KeyboardEvent::Key { key, state: 1, .. }) if key == Linux::KeyEsc as u32
                    ) && {
                        let now = std::time::Instant::now();
                        escapes.retain(|at| now.duration_since(*at) < ESCAPE_WINDOW);
                        escapes.push(now);
                        escapes.len() >= ESCAPES
                    };
                    if pressed(&EJECT) || escaped {
                        escapes.clear();
                        guest.portal(to, crossed, true);
                        info!("eject key: coming home");
                        let _ = guest.out.try_send((to.peer, Message::Leave));
                        visiting = None;
                        release(&mut capture, &mut armed, guest).await;
                    } else if pressed(&STEAL) {
                        info!("taking the window under your pointer");
                        swallowed = Some(Linux::KeyS as u32);
                        let _ = guest.out.try_send((to.peer, Message::Steal));
                    } else if pressed(&GUN) {
                        gun = Weapon::next(gun);
                        match gun {
                            Some(weapon) => info!("gun out: {}", weapon.name()),
                            None => info!("gun away"),
                        }
                        swallowed = Some(Linux::KeyG as u32);
                        let _ = guest.out.try_send((to.peer, Message::Gun { weapon: gun }));
                    } else if let Event::Keyboard(KeyboardEvent::Key { key, state: 0, .. }) = event
                        && swallowed == Some(key)
                    {
                        swallowed = None;
                    } else if let Some(input) = to_input(event) {
                        if let (Input::Motion { dx, dy }, Some(g)) = (&input, ghost.as_mut()) {
                            g.moved(*dx, *dy);
                            let color = guest.colors.borrow().me;
                            g.draw(guest, color);
                        }
                        let _ = guest.out.try_send((to.peer, Message::Input(input)));
                    }
                }
            },
        }
    }

    if let Some(to) = visiting {
        let _ = guest.out.try_send((to.peer, Message::Leave));
        release(&mut capture, &mut armed, guest).await;
    }
    if let Some(mut c) = capture {
        let _ = c.terminate().await;
    }
}

/// Starts a visit: I come in on their side facing me on my street.
fn enter(guest: &Guest, to: To, along: f64, gun: Option<Weapon>) {
    let side = to.side.mirror();
    let _ = guest
        .out
        .try_send((to.peer, Message::Enter { along, side }));
    let full = *guest.whole_screen.borrow();
    let _ = guest.out.try_send((to.peer, Message::View { full }));
    if gun.is_some() {
        let _ = guest.out.try_send((to.peer, Message::Gun { weapon: gun }));
    }
}

/// After a door click, how long the crossing it starts may take.
const JUMP_WAIT: std::time::Duration = std::time::Duration::from_secs(4);

/// How long to wait before trying cursor capture again after it failed.
const CAPTURE_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// Why crossing doesn't work, for the window.
fn capture_problem(e: &anyhow::Error) -> String {
    if cfg!(target_os = "macos") {
        format!(
            "macOS won't let Pokey follow your cursor. In System Settings, Privacy & \
             Security, turn Pokey off and on again under Accessibility and Input \
             Monitoring. Pokey keeps trying. ({e})"
        )
    } else {
        format!("Pokey can't follow your cursor to the screen edge. It keeps trying. ({e})")
    }
}

async fn create_capture() -> anyhow::Result<InputCapture> {
    #[cfg(target_os = "linux")]
    {
        // Layer shell where the compositor has it (Hyprland, Sway, KDE);
        // else the desktop portal's input capture (GNOME, KDE).
        match InputCapture::new(Some(input_capture::Backend::LayerShell)).await {
            Ok(capture) => Ok(capture),
            Err(layer) => {
                debug!(
                    "layer-shell cursor capture unavailable ({layer}), trying the desktop portal"
                );
                InputCapture::new(Some(input_capture::Backend::InputCapturePortal))
                    .await
                    .map_err(|portal| anyhow::anyhow!("{layer}; the desktop portal: {portal}"))
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(InputCapture::new(None).await?)
    }
}

/// Gives the cursor back. A compositor that doesn't answer within
/// [`RELEASE_WAIT`] gets the whole capture dropped instead (that frees the
/// cursor too), and it's made again afterwards: the cursor never stays
/// stuck.
async fn release(capture: &mut Option<InputCapture>, armed: &mut Vec<Edge>, guest: &Guest) {
    // The mouse first: nothing that tells the rest of Pokey may hold it up.
    if let Some(c) = capture.as_mut() {
        let released = match tokio::time::timeout(RELEASE_WAIT, c.release()).await {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                warn!("could not release the cursor, starting the capture over: {e}");
                false
            }
            Err(_) => {
                warn!("releasing the cursor hung, starting the capture over");
                false
            }
        };
        if !released {
            *capture = None;
            armed.clear();
        }
    }
    guest.set_visiting(None);
}

/// How long giving the cursor back may take.
const RELEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// With no word from the neighbor I'm visiting for this long (they ping
/// twice a second), the link is gone: come home.
const LOST_AFTER: std::time::Duration = std::time::Duration::from_secs(4);
/// After losing them like that, how long their edge stays off.
const LOST_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
/// Escape pressed this many times, quickly, always brings me home.
const ESCAPES: usize = 3;
const ESCAPE_WINDOW: std::time::Duration = std::time::Duration::from_millis(1500);

/// My own arrow over a neighbor's whole screen, drawn here: moved by my
/// mouse at once rather than with their next frame, which comes a network
/// trip and a video frame later. Their frames correct it when I stop.
pub struct Ghost {
    /// Where it is, as a fraction of their frame.
    at: (f64, f64),
    /// Their frame's size in their pixels (what my moves are counted in).
    size: (f64, f64),
    /// Where their frame is on my desktop.
    area: Rect,
    /// When I last moved it.
    moved: std::time::Instant,
    /// Since when their frames put my pointer far from it.
    apart: Option<std::time::Instant>,
    /// Drawn at least once (so it has its picture).
    drawn: bool,
}

/// After I stop moving this long, their frame says where I am.
const GHOST_SETTLE: std::time::Duration = std::time::Duration::from_millis(250);
/// Their frames putting my pointer this far off (a fraction of the frame)
/// for [`GHOST_SETTLE`] wins even while I move: they warped it, or it went
/// onto another of their monitors.
const GHOST_APART: f64 = 0.2;

impl Ghost {
    /// A frame came, `cursor` being where they have my pointer.
    fn frame(
        ghost: &mut Option<Ghost>,
        area: Rect,
        cursor: (f32, f32),
        size: (f32, f32),
    ) -> &mut Ghost {
        let theirs = (f64::from(cursor.0), f64::from(cursor.1));
        let g = ghost.get_or_insert_with(|| Ghost {
            at: theirs,
            size: (1.0, 1.0),
            area,
            moved: std::time::Instant::now() - GHOST_SETTLE,
            apart: None,
            drawn: false,
        });
        g.area = area;
        g.size = (f64::from(size.0).max(1.0), f64::from(size.1).max(1.0));
        let now = std::time::Instant::now();
        let far = (g.at.0 - theirs.0).hypot(g.at.1 - theirs.1) > GHOST_APART;
        g.apart = if far { g.apart.or(Some(now)) } else { None };
        let settled = now.duration_since(g.moved) >= GHOST_SETTLE;
        let stuck = g
            .apart
            .is_some_and(|at| now.duration_since(at) >= GHOST_SETTLE);
        if settled || stuck {
            g.at = theirs;
            g.apart = None;
        }
        g
    }

    /// I moved my mouse by `dx`,`dy` (their pixels).
    fn moved(&mut self, dx: f64, dy: f64) {
        self.at = (
            (self.at.0 + dx / self.size.0).clamp(0.0, 1.0),
            (self.at.1 + dy / self.size.1).clamp(0.0, 1.0),
        );
        self.moved = std::time::Instant::now();
    }

    fn draw(&mut self, guest: &Guest, color: crate::config::Color) {
        let Some(overlay) = &guest.overlay else {
            return;
        };
        let (x, y) = (
            self.area.x + self.at.0 * self.area.w,
            self.area.y + self.at.1 * self.area.h,
        );
        overlay.show_ghost(x, y, (!self.drawn).then_some(color));
        self.drawn = true;
    }
}

#[cfg(test)]
mod tests {
    use super::{GHOST_SETTLE, Ghost};
    use crate::desktop::Rect;

    fn area() -> Rect {
        Rect {
            x: 100.0,
            y: 0.0,
            w: 1000.0,
            h: 500.0,
        }
    }

    #[test]
    fn my_arrow_moves_at_once_and_their_frames_correct_it_when_i_stop() {
        let mut ghost = None;
        let g = Ghost::frame(&mut ghost, area(), (0.5, 0.5), (2000.0, 1000.0));
        assert_eq!(g.at, (0.5, 0.5));
        // 200 of their pixels right: a tenth of their screen, at once.
        g.moved(200.0, 0.0);
        assert!((g.at.0 - 0.6).abs() < 1e-9);
        // A late frame still has me where I was: it doesn't pull me back.
        let g = Ghost::frame(&mut ghost, area(), (0.5, 0.5), (2000.0, 1000.0));
        assert!((g.at.0 - 0.6).abs() < 1e-9);
        // Once I've stopped, their word goes.
        g.moved = std::time::Instant::now() - GHOST_SETTLE;
        let g = Ghost::frame(&mut ghost, area(), (0.61, 0.5), (2000.0, 1000.0));
        assert!((g.at.0 - 0.61).abs() < 1e-6);
        // It stays on their screen.
        g.moved(-1e6, 1e6);
        assert_eq!(g.at, (0.0, 1.0));
    }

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
