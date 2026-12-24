//! Lending windows, the owner's side: a window you lend leaves your screen
//! and keeps running at home on a hidden monitor, while your friend sees and
//! uses it through a proxy window on theirs.
//!
//! Hyprland: the window is parked on `POKEY-PARK`, a headless monitor far to
//! the side of the real ones, floating at the size of the friend's proxy.
//! Its pixels are captured there and streamed; clicks borrow the real pointer
//! (like a visitor's), keys go to the window by address without focusing it.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::{
    config::Edge,
    desktop::{Desktop, Rect},
    keys::modifier_name,
    protocol::{Input, Message, Outbox, Peer},
    visit::{
        Emulator,
        bubble::STALL,
        screen::{Image, Screen, prefetching},
        video::{self, Tuning, VideoEncoder},
    },
};

/// A lent window is H.264 video, like the full-screen view: smooth
/// rather than sharp.
const FPS: u64 = 30;
/// Frames on their way at once: enough to keep a far friend's stream
/// going while acknowledgements come back.
const IN_FLIGHT: usize = 6;
/// Bigger windows are scaled down to fit this before sending.
const MAX_FRAME_WIDTH: u32 = 1280;
const MAX_FRAME_HEIGHT: u32 = 800;
/// Bits a second for a lent window's video.
const BITRATE: u32 = 3_000_000;
/// How often lent windows are checked (still there? resized?).
const CHECK_EVERY: Duration = Duration::from_millis(500);

/// Where the windows parked right now are listed, with where they came from,
/// in Pokey's config folder: if Pokey dies without bringing them home, the
/// next start does.
pub const PARKED_FILE: &str = "parked.json";

/// A window on the owner's desktop.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WindowInfo {
    pub address: String,
    pub title: String,
    /// The app it belongs to (Wayland app id).
    pub class: String,
    /// The workspace's name (Hyprland 0.57 names them, ids are gone).
    pub workspace: String,
    pub rect: Rect,
    pub floating: bool,
}

/// Where lent windows wait while they are away.
pub trait Parking: Send {
    /// The window the owner is using.
    fn focused(&mut self) -> Result<Option<WindowInfo>>;
    /// The window in use and where the pointer is, to spot a window being
    /// dragged against an edge (`None` where that can't be told).
    fn drag_probe(&mut self) -> Result<Option<(WindowInfo, (f64, f64))>> {
        Ok(None)
    }
    /// The window on top at `x`,`y` (where a visitor's pointer is).
    fn window_at(&mut self, _x: f64, _y: f64) -> Result<Option<WindowInfo>> {
        self.focused()
    }
    /// Moves the window to the hidden monitor at `size`; returns where it is.
    fn park(&mut self, window: &WindowInfo, size: (u32, u32)) -> Result<Rect>;
    /// The window as it is now, or `None` if it closed.
    fn window(&mut self, address: &str) -> Result<Option<WindowInfo>>;
    fn resize(&mut self, address: &str, size: (u32, u32)) -> Result<Rect>;
    /// Puts the window back where it was.
    fn unpark(&mut self, window: &WindowInfo) -> Result<()>;
    /// Hands a pointer event at `at` (desktop coordinates, inside the
    /// parked window) straight to the window; `false` if this parking
    /// can't, and the pointer must go there instead.
    fn pointer(&mut self, _address: &str, _at: (f64, f64), _input: &Input) -> Result<bool> {
        Ok(false)
    }
    /// Presses `key` (an evdev code) with `mods` held, in that window,
    /// without focusing it.
    fn send_key(&mut self, address: &str, mods: &[&str], key: u32) -> Result<()>;
    /// Whether `window` is still where it was parked (not back on a screen
    /// of mine, moved there by me or the compositor).
    fn is_parked(&mut self, _window: &WindowInfo) -> bool {
        true
    }
    /// A parked window closed: no longer one to bring home.
    fn forget(&mut self, _address: &str) {}
    /// The window I'm using, to give focus back to after my friend's click
    /// on a lent window took it.
    fn active(&mut self) -> Option<String> {
        None
    }
    fn refocus(&mut self, _address: &str) {}
    /// Removes the hidden monitor once nothing is parked.
    fn close(&mut self);
}

#[derive(Debug)]
pub enum LenderEvent {
    /// The owner pressed Ctrl+Alt+S: lend the focused window to the
    /// neighbor behind one of these edges (the nearest to the window).
    LendFocused(Vec<(Edge, Peer)>),
    /// A visitor from that edge took the window under their pointer.
    LendAt { at: (f64, f64), to: Peer },
    /// The edges whose neighbors' doors are open now: a window dragged
    /// against one of them is lent there.
    Open(Vec<(Edge, Peer)>),
    /// Bring every lent window home.
    ReturnAll,
    /// Bring home the windows lent to that neighbor (they went away or
    /// closed their door).
    ReturnFrom(Peer),
    /// `LendInput`, `LendResize`, `LendReturn` or `LendFrameAck` from the
    /// neighbor behind that edge.
    FromFriend(Peer, Message),
}

struct Lent {
    /// Who has it.
    to: Peer,
    window: WindowInfo,
    rect: Rect,
    streamer: Streamer,
    buttons: HashSet<u32>,
    /// Where on my desktop my friend last pointed.
    point: (f64, f64),
    mods: Vec<u32>,
    owner_pointer: Option<(f64, f64)>,
    /// The window I was using when my friend's click began.
    owner_focus: Option<String>,
    /// When my friend last used it.
    used: Instant,
}

pub struct Lender {
    parking: Box<dyn Parking>,
    desktop: Arc<dyn Desktop>,
    emulator: Emulator,
    screen: fn() -> Result<Box<dyn Screen>>,
    out: Outbox,
    lent: HashMap<u32, Lent>,
    next_id: u32,
    lending: watch::Sender<usize>,
    /// Where a window dragged against them goes.
    open: Vec<(Edge, Peer)>,
    /// The window in use, where it was, where the pointer held it, and
    /// when it last moved with the pointer.
    drag: Option<DragSeen>,
    /// The window last lent by dragging it, and when: not dragged off
    /// again straight away.
    drag_lent: Option<(String, Instant)>,
}

impl Lender {
    pub fn new(
        parking: Box<dyn Parking>,
        desktop: Arc<dyn Desktop>,
        emulator: Emulator,
        screen: fn() -> Result<Box<dyn Screen>>,
        out: Outbox,
        lending: watch::Sender<usize>,
    ) -> Lender {
        Lender {
            parking,
            desktop,
            emulator,
            screen,
            out,
            lent: HashMap::new(),
            next_id: 1,
            lending,
            open: Vec::new(),
            drag: None,
            drag_lent: None,
        }
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<LenderEvent>) {
        let mut check = tokio::time::interval(CHECK_EVERY);
        let mut drag_check = tokio::time::interval(DRAG_EVERY);
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None => break,
                    Some(LenderEvent::LendFocused(candidates)) => {
                        use crate::problems::{Area, clear, set_briefly};
                        match self.lend_focused(&candidates).await {
                            Ok(()) => clear(Area::Lending),
                            Err(e) => {
                                warn!("could not lend the window: {e:#}");
                                set_briefly(Area::Lending, lend_problem(&e));
                            }
                        }
                    }
                    Some(LenderEvent::Open(open)) => {
                        self.open = open;
                        self.drag = None;
                    }
                    Some(LenderEvent::LendAt { at, to }) => {
                        let found = self.parking.window_at(at.0, at.1);
                        let result = match found {
                            Ok(Some(window)) => self.lend(window, to).await,
                            Ok(None) => Err(anyhow::anyhow!("there's no window there")),
                            Err(e) => Err(e),
                        };
                        if let Err(e) = result {
                            warn!("the visitor couldn't take the window: {e:#}");
                        }
                    }
                    Some(LenderEvent::ReturnAll) => self.return_all(None, true).await,
                    Some(LenderEvent::ReturnFrom(edge)) => self.return_all(Some(edge), true).await,
                    Some(LenderEvent::FromFriend(from, message)) => self.on_message(from, message).await,
                },
                _ = check.tick() => self.check().await,
                _ = drag_check.tick(), if !self.open.is_empty() => self.drag_check().await,
            }
        }
        // Quitting: the windows come home, and whoever has them hears so.
        self.return_all(None, true).await;
        self.parking.close();
    }

    async fn lend_focused(&mut self, candidates: &[(Edge, Peer)]) -> Result<()> {
        // (The words of these errors are matched in `lend_problem`.)
        let Some(window) = self.parking.focused()? else {
            bail!("no window is focused");
        };
        // Pokey's own windows stay: a borrowed one is passed on from its
        // bar instead (re-lending it would stream a stream).
        if window.class.starts_with("pokey") {
            bail!(
                "that's one of Pokey's windows ({}), not yours to lend",
                window.title
            );
        }
        let bounds = self.desktop.bounds().ok();
        let Some(to) = nearest_edge(candidates, window.rect, bounds) else {
            bail!("nobody to lend to");
        };
        self.lend(window, to).await
    }

    /// Lends `window` to the neighbor behind `to`.
    async fn lend(&mut self, window: WindowInfo, to: Peer) -> Result<()> {
        if window.class.starts_with("pokey") {
            bail!(
                "that's one of Pokey's windows ({}), not yours to lend",
                window.title
            );
        }
        if self
            .lent
            .values()
            .any(|l| l.window.address == window.address)
        {
            return Ok(());
        }
        let size = (window.rect.w.round() as u32, window.rect.h.round() as u32);
        let rect = match self.parking.park(&window, size) {
            Ok(rect) => rect,
            Err(e) => {
                // Halfway there it would be out of sight, and not listed as
                // lent: put it back.
                if let Err(e) = self.parking.unpark(&window) {
                    warn!("could not put the window back: {e:#}");
                }
                if self.lent.is_empty() {
                    self.parking.close();
                }
                return Err(e);
            }
        };
        let id = self.next_id;
        self.next_id += 1;
        info!(title = %window.title, %to, "lending a window");
        let _ = self
            .out
            .send((
                to,
                Message::Lend {
                    id,
                    title: window.title.clone(),
                    size,
                    by: None,
                },
            ))
            .await;
        let streamer = Streamer::spawn(id, to, self.screen, self.out.clone());
        streamer.follow(Some(rect));
        self.lent.insert(
            id,
            Lent {
                to,
                window,
                rect,
                streamer,
                buttons: HashSet::new(),
                point: (rect.x, rect.y),
                mods: Vec::new(),
                owner_pointer: None,
                owner_focus: None,
                used: Instant::now(),
            },
        );
        self.lending.send_replace(self.lent.len());
        Ok(())
    }

    async fn on_message(&mut self, from: Peer, message: Message) {
        let id = match &message {
            Message::LendFrameAck { id }
            | Message::LendReturn { id }
            | Message::LendResize { id, .. }
            | Message::LendInput { id, .. } => *id,
            _ => return,
        };
        if self.lent.get(&id).is_none_or(|lent| lent.to != from) {
            return debug!(id, "not lent there: ignored {message:?}");
        }
        match message {
            Message::LendFrameAck { id } => {
                if let Some(lent) = self.lent.get(&id) {
                    lent.streamer.acknowledged();
                }
            }
            Message::LendReturn { id } => self.return_window(id, false).await,
            Message::LendResize { id, size } => {
                let Some(lent) = self.lent.get_mut(&id) else {
                    return;
                };
                match self.parking.resize(&lent.window.address, size) {
                    Ok(rect) => {
                        lent.rect = rect;
                        lent.streamer.follow(Some(rect));
                    }
                    Err(e) => debug!("could not resize a lent window: {e:#}"),
                }
            }
            Message::LendInput { id, at, input } => {
                if let Err(e) = self.on_input(id, at, input).await {
                    warn!("could not apply input to a lent window: {e:#}");
                }
            }
            other => debug!("lender ignores {other:?}"),
        }
    }

    async fn on_input(&mut self, id: u32, at: (f64, f64), input: Input) -> Result<()> {
        let Some(lent) = self.lent.get_mut(&id) else {
            return Ok(());
        };
        lent.used = Instant::now();
        let point = (
            lent.rect.x + (at.0.clamp(0.0, 1.0) * lent.rect.w).min(lent.rect.w - 1.0),
            lent.rect.y + (at.1.clamp(0.0, 1.0) * lent.rect.h).min(lent.rect.h - 1.0),
        );
        if !matches!(input, Input::Key { .. }) {
            lent.point = point;
            if self.parking.pointer(&lent.window.address, point, &input)? {
                // Noted here too, so that it's let go of if the release
                // never comes.
                match input {
                    Input::Button {
                        button,
                        pressed: true,
                    } => {
                        lent.buttons.insert(button);
                    }
                    Input::Button { button, .. } => {
                        lent.buttons.remove(&button);
                    }
                    _ => {}
                }
                return Ok(());
            }
        }
        match input {
            Input::Motion { .. } => {
                if !lent.buttons.is_empty() {
                    self.desktop.warp(point.0, point.1)?;
                }
            }
            Input::Button { button, pressed } => {
                if pressed {
                    if lent.buttons.is_empty() {
                        lent.owner_pointer = self.desktop.cursor().ok();
                        lent.owner_focus = self.parking.active();
                    }
                    let lent = self.lent.get_mut(&id).expect("still lent");
                    lent.buttons.insert(button);
                } else if !lent.buttons.remove(&button) {
                    return Ok(());
                }
                // Whatever fails, a release still lets go and my pointer
                // still comes back from the hidden monitor.
                let there = self.desktop.warp(point.0, point.1);
                let done = if there.is_ok() || !pressed {
                    self.emulator.apply(input).await
                } else {
                    Ok(())
                };
                let lent = self.lent.get_mut(&id).expect("still lent");
                if pressed && (there.is_err() || done.is_err()) {
                    lent.buttons.remove(&button);
                }
                if lent.buttons.is_empty() {
                    let (pointer, focus) = (lent.owner_pointer.take(), lent.owner_focus.take());
                    self.back_to_owner(pointer, focus);
                }
                there.and(done)?;
            }
            Input::Scroll { .. } | Input::ScrollDiscrete { .. } => {
                let held = !lent.buttons.is_empty();
                let owner = (!held).then(|| self.desktop.cursor().ok()).flatten();
                let focus = if held { None } else { self.parking.active() };
                let there = self.desktop.warp(point.0, point.1);
                let done = if there.is_ok() {
                    self.emulator.apply(input).await
                } else {
                    Ok(())
                };
                self.back_to_owner(owner, focus);
                there.and(done)?;
            }
            Input::Key { key, pressed } => {
                if let Some(modifier) = modifier_name(key) {
                    if pressed {
                        lent.mods.push(key);
                    } else {
                        lent.mods.retain(|k| *k != key);
                    }
                    debug!(modifier, pressed, "lent window modifier");
                } else if pressed {
                    let mut mods: Vec<&str> =
                        lent.mods.iter().filter_map(|k| modifier_name(*k)).collect();
                    mods.sort_unstable();
                    mods.dedup();
                    let address = lent.window.address.clone();
                    self.parking.send_key(&address, &mods, key)?;
                }
            }
        }
        Ok(())
    }

    /// Notices lent windows that closed or changed size at home.
    /// A window being dragged against an edge with an open door is lent
    /// to that neighbor.
    async fn drag_check(&mut self) {
        let Ok(Some((window, cursor))) = self.parking.drag_probe() else {
            self.drag = None;
            return;
        };
        let now = std::time::Instant::now();
        // Dragged: the window moved and kept its place under the pointer.
        // It stays "dragged" a moment after it stops (held against the edge).
        let grip = (cursor.0 - window.rect.x, cursor.1 - window.rect.y);
        let dragged_now = self
            .drag
            .as_ref()
            .is_some_and(|(address, rect, last_grip, _)| {
                *address == window.address
                    && (rect.x != window.rect.x || rect.y != window.rect.y)
                    && (rect.w - window.rect.w).abs() < 1.0
                    && (rect.h - window.rect.h).abs() < 1.0
                    && (last_grip.0 - grip.0).hypot(last_grip.1 - grip.1) < 4.0
            });
        let last_moved = match &self.drag {
            _ if dragged_now => Some(now),
            Some((address, _, _, moved)) if *address == window.address => *moved,
            _ => None,
        };
        let moving = last_moved.is_some_and(|at| now.duration_since(at) < DRAG_STILL);
        self.drag = Some((window.address.clone(), window.rect, grip, last_moved));
        let just_lent = self
            .drag_lent
            .as_ref()
            .is_some_and(|(address, at)| *address == window.address && at.elapsed() < DRAG_AGAIN);
        let lent = self
            .lent
            .values()
            .any(|l| l.window.address == window.address);
        if !moving || window.class.starts_with("pokey") || lent || just_lent {
            return;
        }
        let Ok(bounds) = self.desktop.bounds() else {
            return;
        };
        let Some((edge, to)) = against(&self.open, bounds, cursor, window.rect) else {
            return;
        };
        info!(title = %window.title, %edge, "a window dragged off the screen");
        self.drag = None;
        self.drag_lent = Some((window.address.clone(), Instant::now()));
        // Let go of it for the hand still holding it: the compositor would
        // otherwise keep dragging it back onto my screen after it's parked.
        let _ = self
            .emulator
            .apply(Input::Button {
                button: BTN_LEFT,
                pressed: false,
            })
            .await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        if let Err(e) = self.lend(window, to).await {
            warn!("could not lend the dragged window: {e:#}");
            return;
        }
        // The pointer stays home, a little way in.
        let (x, y) = cursor;
        let (x, y) = match edge {
            Edge::Left => (bounds.x + 60.0, y),
            Edge::Right => (bounds.right() - 60.0, y),
            Edge::Top => (x, bounds.y + 60.0),
            Edge::Bottom => (x, bounds.bottom() - 60.0),
        };
        let _ = self.desktop.warp(x, y);
    }

    /// My pointer and focus go back to where I had them before my friend's
    /// click on a lent window borrowed them.
    fn back_to_owner(&mut self, pointer: Option<(f64, f64)>, focus: Option<String>) {
        if let Some((x, y)) = pointer
            && let Err(e) = self.desktop.warp(x, y)
        {
            warn!("could not put your pointer back: {e:#}");
        }
        if let Some(focus) = focus {
            self.parking.refocus(&focus);
        }
    }

    /// Lets go of buttons my friend holds on `lent` and gives my pointer
    /// back: they borrow my real pointer for clicks, so a lost release must
    /// never leave it stuck on the hidden monitor.
    async fn let_go(&mut self, id: u32) {
        let Some(lent) = self.lent.get_mut(&id) else {
            return;
        };
        let buttons: Vec<u32> = lent.buttons.drain().collect();
        let (address, point) = (lent.window.address.clone(), lent.point);
        let owner = lent.owner_pointer.take();
        let focus = lent.owner_focus.take();
        self.release(&address, point, buttons).await;
        self.back_to_owner(owner, focus);
    }

    /// Releases `buttons` the way they were pressed: in the window itself,
    /// or with my pointer.
    async fn release(&mut self, address: &str, point: (f64, f64), buttons: Vec<u32>) {
        for button in buttons {
            let up = Input::Button {
                button,
                pressed: false,
            };
            if !matches!(self.parking.pointer(address, point, &up), Ok(true)) {
                let _ = self.emulator.apply(up).await;
            }
        }
    }

    async fn check(&mut self) {
        let ids: Vec<u32> = self.lent.keys().copied().collect();
        for id in ids {
            let stuck =
                !self.lent[&id].buttons.is_empty() && self.lent[&id].used.elapsed() > HELD_AT_MOST;
            if stuck {
                warn!("your friend held a click on a lent window too long: letting go");
                self.let_go(id).await;
            }
            let address = self.lent[&id].window.address.clone();
            match self.parking.window(&address) {
                Ok(Some(window)) if !self.parking.is_parked(&window) => {
                    // Back on my screen (I moved it, or the compositor
                    // did): it's home, so my friend's copy closes. Showing
                    // it in both places would be confusing.
                    info!(title = %window.title, "a lent window came back to your screen");
                    self.let_go(id).await;
                    self.parking.forget(&address);
                    if let Some(lent) = self.lent.remove(&id) {
                        lent.streamer.follow(None);
                        let _ = self.out.send((lent.to, Message::LendEnded { id })).await;
                    }
                    self.lending.send_replace(self.lent.len());
                }
                Ok(Some(window)) => {
                    let lent = self.lent.get_mut(&id).expect("listed");
                    if window.rect != lent.rect {
                        lent.rect = window.rect;
                        lent.streamer.follow(Some(window.rect));
                    }
                }
                Ok(None) => {
                    info!("a lent window closed");
                    self.let_go(id).await;
                    self.parking.forget(&address);
                    if let Some(lent) = self.lent.remove(&id) {
                        lent.streamer.follow(None);
                        let _ = self.out.send((lent.to, Message::LendEnded { id })).await;
                    }
                    self.lending.send_replace(self.lent.len());
                }
                Err(e) => debug!("could not check a lent window: {e:#}"),
            }
        }
        if self.lent.is_empty() {
            self.parking.close();
        }
    }

    async fn return_window(&mut self, id: u32, tell_friend: bool) {
        let Some(mut lent) = self.lent.remove(&id) else {
            return;
        };
        lent.streamer.follow(None);
        let buttons = lent.buttons.drain().collect();
        self.release(&lent.window.address, lent.point, buttons)
            .await;
        self.back_to_owner(lent.owner_pointer.take(), lent.owner_focus.take());
        match self.parking.unpark(&lent.window) {
            Ok(()) => info!(title = %lent.window.title, "a lent window came home"),
            Err(e) => warn!("could not bring a lent window home: {e:#}"),
        }
        if tell_friend {
            let _ = self.out.send((lent.to, Message::LendEnded { id })).await;
        }
        self.lending.send_replace(self.lent.len());
        if self.lent.is_empty() {
            self.parking.close();
        }
    }

    /// Brings home every lent window, or those lent to `from`.
    async fn return_all(&mut self, from: Option<Peer>, tell_friend: bool) {
        let ids: Vec<u32> = self
            .lent
            .iter()
            .filter(|(_, lent)| from.is_none_or(|edge| lent.to == edge))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.return_window(id, tell_friend).await;
        }
    }
}

/// Of `candidates`, the edge of the desktop closest to the window's center.
/// A window as last seen for drag spotting: its address, where it was,
/// where the pointer held it, and when it last moved with the pointer.
type DragSeen = (String, Rect, (f64, f64), Option<std::time::Instant>);

/// How often to look for a window being dragged off the screen.
const DRAG_EVERY: Duration = Duration::from_millis(120);
/// A window that hasn't moved for this long isn't being dragged.
const DRAG_STILL: Duration = Duration::from_millis(300);
/// A window lent by dragging isn't dragged off again this soon.
const DRAG_AGAIN: Duration = Duration::from_secs(3);
/// The left mouse button.
const BTN_LEFT: u32 = 0x110;
/// A click my friend holds on a lent window with nothing else from them
/// for this long is let go (their release got lost).
const HELD_AT_MOST: Duration = Duration::from_secs(3);
/// How close to an edge the pointer must be, dragging, to throw the window.
const DRAG_REACH: f64 = 3.0;

/// The open edge a window is being dragged against: the pointer at that
/// edge of the desktop, with the window under it.
fn against<T: Copy>(
    open: &[(Edge, T)],
    bounds: Rect,
    (x, y): (f64, f64),
    window: Rect,
) -> Option<(Edge, T)> {
    let grown = Rect {
        x: window.x - 8.0,
        y: window.y - 8.0,
        w: window.w + 16.0,
        h: window.h + 16.0,
    };
    if !grown.contains(x, y) {
        return None;
    }
    open.iter().copied().find(|(edge, _)| match edge {
        Edge::Left => x <= bounds.x + DRAG_REACH,
        Edge::Right => x >= bounds.right() - 1.0 - DRAG_REACH,
        Edge::Top => y <= bounds.y + DRAG_REACH,
        Edge::Bottom => y >= bounds.bottom() - 1.0 - DRAG_REACH,
    })
}

fn nearest_edge<T: Copy>(
    candidates: &[(Edge, T)],
    window: Rect,
    bounds: Option<Rect>,
) -> Option<T> {
    let (cx, cy) = (window.x + window.w / 2.0, window.y + window.h / 2.0);
    let distance = |edge: &Edge| match bounds {
        None => 0.0,
        Some(b) => match edge {
            Edge::Left => cx - b.x,
            Edge::Right => b.right() - cx,
            Edge::Top => cy - b.y,
            Edge::Bottom => b.bottom() - cy,
        },
    };
    candidates
        .iter()
        .copied()
        .min_by(|(a, _), (b, _)| distance(a).total_cmp(&distance(b)))
        .map(|(_, to)| to)
}

/// Streams one lent window's pixels while it has a place.
struct Streamer {
    target: watch::Sender<Option<Rect>>,
    in_flight: Arc<AtomicUsize>,
}

impl Streamer {
    fn spawn(id: u32, to: Peer, screen: fn() -> Result<Box<dyn Screen>>, out: Outbox) -> Self {
        let (target, rx) = watch::channel(None);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let counter = in_flight.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("pokey-lend-{id}"))
            .spawn(move || stream(id, to, screen, rx, counter, out));
        if let Err(e) = spawned {
            warn!("cannot stream a lent window: {e}");
        }
        Streamer { target, in_flight }
    }

    /// `None` stops the stream for good.
    fn follow(&self, rect: Option<Rect>) {
        self.target.send_replace(rect);
    }

    fn acknowledged(&self) {
        if self.in_flight.load(Ordering::Relaxed) > 0 {
            self.in_flight.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn stream(
    id: u32,
    to: Peer,
    screen: fn() -> Result<Box<dyn Screen>>,
    target: watch::Receiver<Option<Rect>>,
    in_flight: Arc<AtomicUsize>,
    out: Outbox,
) {
    // The next picture is grabbed while the last one is encoded.
    let mut grabber = match prefetching(Arc::new(screen)) {
        Ok(grabber) => grabber,
        Err(e) => return warn!("cannot capture a lent window: {e:#}"),
    };
    let period = Duration::from_millis(1000 / FPS);
    let mut last: Option<Image> = None;
    let mut encoder: Option<VideoEncoder> = None;
    let mut started_once = false;
    let mut last_sent = Instant::now();
    loop {
        let started = Instant::now();
        if target.has_changed().is_err() {
            return;
        }
        // A frame dropped on the way never gets its acknowledgement; the
        // friend's decoder lost track too, so start a fresh picture.
        if last_sent.elapsed() > STALL && in_flight.load(Ordering::Relaxed) > 0 {
            in_flight.store(0, Ordering::Relaxed);
            if let Some(encoder) = &mut encoder {
                encoder.keyframe();
            }
        }
        let current = *target.borrow();
        match current {
            None if started_once => return,
            None => {}
            Some(rect) if in_flight.load(Ordering::Relaxed) < IN_FLIGHT => {
                started_once = true;
                match grabber.grab(rect) {
                    Ok(image) if last.as_ref() != Some(&image) => {
                        let frame =
                            video::even(image.shrunk_fast(MAX_FRAME_WIDTH, MAX_FRAME_HEIGHT));
                        match video_frame(&mut encoder, &frame) {
                            Ok(data) if data.is_empty() => {}
                            Ok(data) => {
                                in_flight.fetch_add(1, Ordering::Relaxed);
                                last_sent = Instant::now();
                                if out
                                    .blocking_send((to, Message::LendFrame { id, video: data }))
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            Err(e) => debug!("lent frame skipped: {e:#}"),
                        }
                        last = Some(image);
                    }
                    Ok(_) => {}
                    Err(e) => debug!("lent frame skipped: {e:#}"),
                }
            }
            Some(_) => started_once = true,
        }
        std::thread::sleep(period.saturating_sub(started.elapsed()));
    }
}

/// What a failed lend tells the person, in the window.
fn lend_problem(e: &anyhow::Error) -> String {
    let said = format!("{e:#}");
    if said.contains("no window is focused") {
        "Click the window you want to lend first, then press the lend keys again.".into()
    } else if said.contains("one of Pokey's windows") {
        "That's a Pokey window: pass a borrowed one on with the buttons on its bar.".into()
    } else {
        format!("It didn't work: {said}")
    }
}

/// Encodes `frame`, with a new encoder (and so a fresh picture) when the
/// window changed size.
fn video_frame(encoder: &mut Option<VideoEncoder>, frame: &Image) -> Result<Vec<u8>> {
    let size = (frame.width, frame.height);
    if encoder.as_ref().map(VideoEncoder::size) != Some(size) {
        *encoder = Some(VideoEncoder::tuned(
            size.0,
            size.1,
            FPS as f32,
            Tuning {
                bitrate: BITRATE,
                ..Tuning::default()
            },
        )?);
    }
    encoder.as_mut().expect("made above").encode(frame)
}

/// Parking for the simulated friend: one imaginary window that only logs.
pub struct FakeParking {
    window: WindowInfo,
}

impl Default for FakeParking {
    fn default() -> Self {
        FakeParking {
            window: WindowInfo {
                address: "fake-notes".into(),
                title: "Fake friend's notes".into(),
                class: "notes".into(),
                workspace: "1".into(),
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 640.0,
                    h: 420.0,
                },
                floating: true,
            },
        }
    }
}

impl Parking for FakeParking {
    fn focused(&mut self) -> Result<Option<WindowInfo>> {
        Ok(Some(self.window.clone()))
    }

    fn park(&mut self, window: &WindowInfo, size: (u32, u32)) -> Result<Rect> {
        self.resize(&window.address, size)
    }

    fn window(&mut self, address: &str) -> Result<Option<WindowInfo>> {
        Ok((address == self.window.address).then(|| self.window.clone()))
    }

    fn resize(&mut self, _address: &str, size: (u32, u32)) -> Result<Rect> {
        self.window.rect.w = f64::from(size.0.max(100));
        self.window.rect.h = f64::from(size.1.max(80));
        info!(w = size.0, h = size.1, "fake friend's window resized");
        Ok(self.window.rect)
    }

    fn unpark(&mut self, _window: &WindowInfo) -> Result<()> {
        Ok(())
    }

    fn send_key(&mut self, _address: &str, mods: &[&str], key: u32) -> Result<()> {
        info!(?mods, key, "fake friend's window got a key");
        Ok(())
    }

    fn close(&mut self) {}
}

/// This computer's parking, if lending works here. `saved`: the file that
/// lists parked windows ([`PARKED_FILE`]).
pub fn native_parking(saved: Option<std::path::PathBuf>) -> Result<Box<dyn Parking>> {
    #[cfg(target_os = "linux")]
    {
        let mut parking = hyprland::HyprlandParking::connect()?;
        parking.saved = saved;
        Ok(Box::new(parking))
    }
    #[cfg(windows)]
    {
        Ok(Box::new(windows::WindowsParking::new(saved)))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacParking::new(saved)))
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = saved;
        bail!("lending windows is not supported on this system yet")
    }
}

/// How lent windows are captured here: parked windows on Windows and macOS
/// sit off every monitor, so they are drawn by handle.
pub fn native_screen() -> Result<Box<dyn Screen>> {
    #[cfg(windows)]
    {
        windows::parked_screen()
    }
    #[cfg(target_os = "macos")]
    {
        macos::parked_screen()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        crate::visit::screen::native()
    }
}

#[cfg(windows)]
#[path = "lend_windows.rs"]
mod windows;

#[cfg(target_os = "macos")]
#[path = "lend_macos.rs"]
mod macos;

/// Brings home windows a previous Pokey left parked (it was killed, crashed,
/// or the computer lost power), and removes the hidden monitor. Run once at
/// start, by the Pokey that holds the single-instance lock.
pub fn rescue_left_behind(saved: &std::path::Path) {
    #[cfg(target_os = "linux")]
    hyprland::rescue(saved);
    #[cfg(windows)]
    windows::rescue(saved);
    #[cfg(target_os = "macos")]
    macos::rescue(saved);
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    let _ = std::fs::remove_file(saved);
}

#[cfg(target_os = "linux")]
mod hyprland {
    use anyhow::{Context, Result, bail};

    use super::{Parking, WindowInfo};
    use crate::desktop::{
        PARKING_X, Rect,
        hyprland::{Hyprland, lua_string},
    };

    const OUTPUT: &str = "POKEY-PARK";
    const PARKING_SIZE: (u32, u32) = (3840, 2400);
    /// Lent windows stay this far from the hidden monitor's edges, clear of
    /// bars (waybar starts on every monitor, the hidden one too).
    const INSET: u32 = 160;

    pub struct HyprlandParking {
        hyprland: Hyprland,
        /// The hidden monitor's workspace, once created.
        workspace: Option<String>,
        /// Where the parked windows are listed ([`super::PARKED_FILE`]).
        pub saved: Option<std::path::PathBuf>,
        /// The windows parked now, as they were before.
        parked: Vec<WindowInfo>,
    }

    impl HyprlandParking {
        pub fn connect() -> Result<Self> {
            Ok(HyprlandParking {
                hyprland: Hyprland::connect()?,
                workspace: None,
                saved: None,
                parked: Vec::new(),
            })
        }

        /// Writes the parked list (or removes the file when it's empty).
        fn save(&self) {
            let Some(path) = &self.saved else { return };
            let result = if self.parked.is_empty() {
                match std::fs::remove_file(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    other => other,
                }
            } else {
                serde_json::to_vec_pretty(&self.parked)
                    .map_err(std::io::Error::other)
                    .and_then(|json| std::fs::write(path, json))
            };
            if let Err(e) = result {
                tracing::warn!(
                    "cannot keep the list of lent windows in {}: {e}",
                    path.display()
                );
            }
        }

        fn dispatch(&self, lua: &str) -> Result<()> {
            let reply = self.hyprland.request(&format!("dispatch {lua}"))?;
            if reply.trim() != "ok" {
                bail!("Hyprland refused {lua}: {}", reply.trim());
            }
            Ok(())
        }

        fn window(&self, address: &str) -> Result<Option<WindowInfo>> {
            let clients = self.hyprland.json("j/clients")?;
            Ok(clients
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["address"] == address)
                .and_then(window_info))
        }

        fn ensure_output(&mut self) -> Result<String> {
            if let Some(workspace) = &self.workspace {
                return Ok(workspace.clone());
            }
            let workspace = match self.output_workspace()? {
                Some(workspace) => workspace,
                None => {
                    let rule = format!(
                        "hl.monitor({{ output = {}, mode = \"{}x{}@30\", position = \"{}x0\", scale = 1.0 }})",
                        lua_string(OUTPUT),
                        PARKING_SIZE.0,
                        PARKING_SIZE.1,
                        PARKING_X as i64
                    );
                    let reply = self.hyprland.request(&format!("eval {rule}"))?;
                    if reply.trim() != "ok" {
                        bail!(
                            "Hyprland refused the hidden monitor's rule: {}",
                            reply.trim()
                        );
                    }
                    self.hyprland
                        .request(&format!("output create headless {OUTPUT}"))?;
                    let mut found = None;
                    for _ in 0..20 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        found = self.output_workspace()?;
                        if found.is_some() {
                            break;
                        }
                    }
                    found.context("the hidden monitor did not appear")?
                }
            };
            self.workspace = Some(workspace.clone());
            Ok(workspace)
        }

        fn output_workspace(&self) -> Result<Option<String>> {
            let monitors = self.hyprland.json("j/monitors")?;
            Ok(monitors
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["name"] == OUTPUT)
                .and_then(|m| m["activeWorkspace"]["name"].as_str())
                .map(str::to_string))
        }
    }

    /// Numbered workspaces as numbers, named ones (`special:x`) as strings.
    fn lua_workspace(name: &str) -> String {
        match name.parse::<i64>() {
            Ok(number) => number.to_string(),
            Err(_) => lua_string(name),
        }
    }

    fn window_info(client: &serde_json::Value) -> Option<WindowInfo> {
        let at = client["at"].as_array()?;
        let size = client["size"].as_array()?;
        Some(WindowInfo {
            address: client["address"].as_str()?.to_string(),
            title: client["title"].as_str().unwrap_or_default().to_string(),
            class: client["class"].as_str().unwrap_or_default().to_string(),
            workspace: client["workspace"]["name"].as_str()?.to_string(),
            rect: Rect {
                x: at[0].as_f64()?,
                y: at[1].as_f64()?,
                w: size[0].as_f64()?,
                h: size[1].as_f64()?,
            },
            floating: client["floating"].as_bool().unwrap_or(false),
        })
    }

    impl Parking for HyprlandParking {
        fn focused(&mut self) -> Result<Option<WindowInfo>> {
            let active = self.hyprland.json("j/activewindow")?;
            Ok(window_info(&active))
        }

        fn drag_probe(&mut self) -> Result<Option<(WindowInfo, (f64, f64))>> {
            let active = self.hyprland.json("j/activewindow")?;
            let Some(window) = window_info(&active) else {
                return Ok(None);
            };
            let pos = self.hyprland.json("j/cursorpos")?;
            let (Some(x), Some(y)) = (pos["x"].as_f64(), pos["y"].as_f64()) else {
                return Ok(None);
            };
            Ok(Some((window, (x, y))))
        }

        fn window_at(&mut self, x: f64, y: f64) -> Result<Option<WindowInfo>> {
            // Only windows on a workspace someone can see: each monitor's
            // active one (and a special one opened over it).
            let monitors = self.hyprland.json("j/monitors")?;
            let shown: Vec<String> = monitors
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|m| {
                    [
                        m["activeWorkspace"]["name"].as_str(),
                        m["specialWorkspace"]["name"].as_str(),
                    ]
                })
                .flatten()
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect();
            let clients = self.hyprland.json("j/clients")?;
            Ok(clients
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| {
                    c["mapped"].as_bool() != Some(false) && c["hidden"].as_bool() != Some(true)
                })
                .filter_map(|c| {
                    let info = window_info(c)?;
                    let on_top = c["focusHistoryID"].as_i64().unwrap_or(i64::MAX);
                    (shown.contains(&info.workspace) && info.rect.contains(x, y))
                        .then_some((on_top, info))
                })
                // The most recently used is on top (floating ones above).
                .min_by_key(|(on_top, info)| (!info.floating, *on_top))
                .map(|(_, info)| info))
        }

        fn park(&mut self, window: &WindowInfo, size: (u32, u32)) -> Result<Rect> {
            let workspace = self.ensure_output()?;
            // Listed before it moves: if Pokey dies from here on, the next
            // start knows where it belongs.
            if !self.parked.iter().any(|w| w.address == window.address) {
                self.parked.push(window.clone());
                self.save();
            }
            let target = format!("address:{}", window.address);
            let target = lua_string(&target);
            self.dispatch(&format!(
                "hl.dsp.window.move({{ workspace = {}, follow = false, window = {target} }})",
                lua_workspace(&workspace)
            ))?;
            if !window.floating {
                self.dispatch(&format!(
                    "hl.dsp.window.float({{ action = \"enable\", window = {target} }})"
                ))?;
            }
            self.resize(&window.address, size)
        }

        fn window(&mut self, address: &str) -> Result<Option<WindowInfo>> {
            HyprlandParking::window(self, address)
        }

        fn resize(&mut self, address: &str, size: (u32, u32)) -> Result<Rect> {
            let target = lua_string(&format!("address:{address}"));
            let (w, h) = (
                size.0.clamp(100, PARKING_SIZE.0 - 2 * INSET),
                size.1.clamp(80, PARKING_SIZE.1 - 2 * INSET),
            );
            self.dispatch(&format!(
                "hl.dsp.window.resize({{ x = {w}, y = {h}, exact = true, window = {target} }})"
            ))?;
            self.dispatch(&format!(
                "hl.dsp.window.move({{ x = {}, y = {INSET}, exact = true, window = {target} }})",
                PARKING_X as u32 + INSET
            ))?;
            self.window(address)?
                .map(|w| w.rect)
                .context("the lent window closed")
        }

        fn unpark(&mut self, window: &WindowInfo) -> Result<()> {
            let listed = self.parked.len();
            self.parked.retain(|w| w.address != window.address);
            if self.parked.len() != listed {
                self.save();
            }
            if self.window(&window.address)?.is_none() {
                return Ok(());
            }
            let target = lua_string(&format!("address:{}", window.address));
            self.dispatch(&format!(
                "hl.dsp.window.move({{ workspace = {}, follow = false, window = {target} }})",
                lua_workspace(&window.workspace)
            ))?;
            if window.floating {
                let r = window.rect;
                self.dispatch(&format!(
                    "hl.dsp.window.resize({{ x = {}, y = {}, exact = true, window = {target} }})",
                    r.w as i64, r.h as i64
                ))?;
                self.dispatch(&format!(
                    "hl.dsp.window.move({{ x = {}, y = {}, exact = true, window = {target} }})",
                    r.x as i64, r.y as i64
                ))?;
            } else {
                self.dispatch(&format!(
                    "hl.dsp.window.float({{ action = \"disable\", window = {target} }})"
                ))?;
            }
            Ok(())
        }

        fn send_key(&mut self, address: &str, mods: &[&str], key: u32) -> Result<()> {
            let target = lua_string(&format!("address:{address}"));
            // `code:` takes xkb key codes: evdev + 8.
            self.dispatch(&format!(
                "hl.dsp.send_shortcut({{ mods = {}, key = \"code:{}\", window = {target} }})",
                lua_string(&mods.join(" ")),
                key + 8
            ))
        }

        fn close(&mut self) {
            // Also one a previous Pokey (or one that lost track) left: new
            // windows and keyboard focus could end up on it, out of sight.
            let made = self.workspace.take().is_some();
            if (made || self.output_workspace().ok().flatten().is_some()) && self.parked.is_empty()
            {
                let _ = self.hyprland.request(&format!("output remove {OUTPUT}"));
            }
        }

        fn active(&mut self) -> Option<String> {
            let active = self.hyprland.json("j/activewindow").ok()?;
            let window = window_info(&active)?;
            // Not a lent window itself: that focus is the one to undo.
            (!self.is_parked(&window)).then_some(window.address)
        }

        fn refocus(&mut self, address: &str) {
            let target = lua_string(&format!("address:{address}"));
            if let Err(e) = self.dispatch(&format!("hl.dsp.focus({{ window = {target} }})")) {
                tracing::debug!("could not give focus back: {e:#}");
            }
        }

        fn is_parked(&mut self, window: &WindowInfo) -> bool {
            self.workspace.as_deref() == Some(window.workspace.as_str())
        }

        fn forget(&mut self, address: &str) {
            let listed = self.parked.len();
            self.parked.retain(|w| w.address != address);
            if self.parked.len() != listed {
                self.save();
            }
        }
    }

    /// See [`super::rescue_left_behind`].
    pub fn rescue(saved: &std::path::Path) {
        let listed: Vec<WindowInfo> = std::fs::read(saved)
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default();
        let _ = std::fs::remove_file(saved);
        let Ok(mut parking) = HyprlandParking::connect() else {
            return;
        };
        let Ok(Some(hidden)) = parking.output_workspace() else {
            return;
        };
        let here = parking
            .hyprland
            .json("j/monitors")
            .ok()
            .and_then(|monitors| {
                monitors
                    .as_array()?
                    .iter()
                    .find(|m| m["focused"] == true)
                    .and_then(|m| m["activeWorkspace"]["name"].as_str())
                    .map(str::to_string)
            });
        let left: Vec<WindowInfo> = parking
            .hyprland
            .json("j/clients")
            .ok()
            .and_then(|clients| {
                Some(
                    clients
                        .as_array()?
                        .iter()
                        .filter(|c| c["workspace"]["name"] == hidden.as_str())
                        // A terminal hidden inside the window it started
                        // (Hyprland's swallowing) moves with that window.
                        .filter(|c| c["hidden"] != true)
                        .filter_map(window_info)
                        .collect(),
                )
            })
            .unwrap_or_default();
        for window in left {
            // Where it was, if listed; otherwise onto the screen I'm on.
            let home = match listed.iter().find(|w| w.address == window.address) {
                Some(was) => was.clone(),
                None => match &here {
                    Some(workspace) => WindowInfo {
                        workspace: workspace.clone(),
                        floating: false,
                        ..window.clone()
                    },
                    None => continue,
                },
            };
            tracing::warn!(title = %window.title, "bringing back a window a previous Pokey left lent");
            if let Err(e) = parking.unpark(&home) {
                tracing::warn!("could not bring {} back: {e:#}", window.title);
            }
        }
        parking.workspace = Some(hidden);
        parking.close();
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn a_window_dragged_to_an_open_edge_goes_there() {
        let window = Rect {
            x: 1500.0,
            y: 300.0,
            w: 600.0,
            h: 400.0,
        };
        assert_eq!(
            against(&[(Edge::Right, ())], SCREEN, (1919.0, 400.0), window),
            Some((Edge::Right, ()))
        );
        // Not to a closed door, not away from the edge, not without the window.
        assert_eq!(
            against(&[(Edge::Left, ())], SCREEN, (1919.0, 400.0), window),
            None
        );
        assert_eq!(
            against(&[(Edge::Right, ())], SCREEN, (1800.0, 400.0), window),
            None
        );
        assert_eq!(
            against(&[(Edge::Right, ())], SCREEN, (1919.0, 1000.0), window),
            None
        );
    }
}
