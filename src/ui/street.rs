//! The row as a street: everyone's front door side by side, in their color.
//! An open door is lit and spills light onto the pavement; a closed one is
//! shut with a knob; a neighbor I keep out is boarded up; an empty seat is a
//! dashed doorway to pair someone into. The path to a neighbor lights up
//! when my cursor can cross to them.
//!
//! Things move when they change: a door swings open with a bounce or slams
//! shut and shakes, a neighbor who comes online pops up, and while someone
//! visits me their cursor bobs in my doorway.
//!
//! My street is mine: my friends' doors on my left and right in the order I
//! put them, and a "+" doorway at each end to add someone. Click a door to
//! go straight onto that screen; drag it along the street to move it. When
//! they don't all fit, the street pans: drag the pavement, scroll it, or
//! click the arrows at its ends. It starts with me in the middle.

use std::collections::HashMap;

use iced::{
    Point, Rectangle, Renderer, Size, Theme, Vector, alignment, border, mouse,
    time::{Duration, Instant},
    widget::canvas::{
        self, Action, Event, Frame, Geometry, LineDash, Path, Stroke, Text, gradient,
    },
    window,
};

use super::{BOLD, Message, ORANGE, PORCH, SANS, card_border, muted, text_color};
use crate::config::Edge;

/// How tall the street is drawn.
pub const HEIGHT: f32 = 196.0;
/// Where the doors stand.
const GROUND: f32 = 124.0;
/// Seats narrower than this get shorter labels.
const NARROW_SEAT: f32 = 120.0;
/// A seat is never narrower than this (or a third of the street): past
/// that, the street pans.
const MIN_SEAT: f32 = 112.0;
/// How far in from each end the panning arrows reach.
const ARROW: f32 = 30.0;

pub struct Door {
    /// Whose door: the friend's id (mine: all zeros).
    pub id: [u8; 32],
    pub name: String,
    pub color: iced::Color,
    pub open: bool,
    pub online: bool,
    /// I keep them out.
    pub boarded: bool,
    /// Under the name: "door open", "offline", "you"...
    pub status: String,
    pub status_color: iced::Color,
    /// Who's on this screen right now: their name and color.
    pub guest: Option<(String, iced::Color)>,
    /// I can go in right now (connected, door open).
    pub cross: bool,
}

pub struct Street {
    /// My friends on my left, nearest first.
    pub left: Vec<Door>,
    pub me: Door,
    /// My friends on my right, nearest first.
    pub right: Vec<Door>,
    /// The friend whose details show.
    pub selected: Option<[u8; 32]>,
    /// The "+" at that end has its menu open.
    pub adding: Option<Edge>,
    /// Someone is visiting my screen right now.
    pub visitor: bool,
    /// Doors can't be moved (in a party the host decides).
    pub fixed: bool,
}

/// What stands at one place along the street.
enum Place<'a> {
    Me(&'a Door),
    /// A friend's door.
    Friend(&'a Door),
    /// The "+" at that end of the street.
    Add(Edge),
}

/// What the street remembers between frames, to animate changes and pan.
#[derive(Default)]
pub struct Motion {
    /// Each door's animation, by whose door it is.
    tracks: HashMap<[u8; 32], Track>,
    /// When the first frame was drawn: the visitor's bob counts from it.
    epoch: Option<Instant>,
    /// Whether someone was visiting at the last frame.
    visitor: bool,
    /// How far the street is panned, once panned by hand. Until then it
    /// keeps me in the middle.
    pan: Option<f32>,
    /// The left button is down: where (in the street and on screen) and
    /// the pan then. Moving it far enough makes it a drag.
    press: Option<Press>,
}

#[derive(Debug, Clone, Copy)]
struct Press {
    point: Point,
    screen_x: f32,
    pan: f32,
    dragged: bool,
    /// The press started on this friend's door: dragging moves it.
    door: Option<[u8; 32]>,
    /// Where a dragged door is now, along the street.
    at_x: f32,
}

/// Where the places stand along a street `width` wide.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    width: f32,
    places: usize,
    /// Each place's width.
    seat: f32,
}

impl Layout {
    fn new(width: f32, places: usize) -> Layout {
        let places = places.max(1);
        Layout {
            width,
            places,
            seat: (width / places as f32).max(MIN_SEAT.min(width / 3.0)),
        }
    }

    fn max_pan(&self) -> f32 {
        (self.seat * self.places as f32 - self.width).max(0.0)
    }

    fn clamp(&self, pan: f32) -> f32 {
        pan.clamp(0.0, self.max_pan())
    }

    /// The pan that puts place `i` in the middle, as far as the ends allow.
    fn centering(&self, i: usize) -> f32 {
        self.clamp(self.seat * (i as f32 + 0.5) - self.width / 2.0)
    }

    fn center(&self, i: usize, pan: f32) -> f32 {
        self.seat * (i as f32 + 0.5) - pan
    }

    /// Which place, if any, a point on the street is on.
    fn place_at(&self, point: Point, pan: f32) -> Option<usize> {
        if point.y < 0.0 || point.y > GROUND + 60.0 {
            return None;
        }
        let i = ((point.x + pan) / self.seat).floor();
        (0.0..self.places as f32).contains(&i).then_some(i as usize)
    }

    /// Whether the street goes on past the left and the right end.
    fn more(&self, pan: f32) -> (bool, bool) {
        (pan > 0.5, pan < self.max_pan() - 0.5)
    }

    /// The arrow at an end, if the point is on one: -1 left, 1 right.
    fn arrow_at(&self, point: Point, pan: f32) -> Option<f32> {
        if point.y < GROUND - 100.0 || point.y > GROUND + 20.0 {
            return None;
        }
        let (left, right) = self.more(pan);
        if left && point.x < ARROW {
            Some(-1.0)
        } else if right && point.x > self.width - ARROW {
            Some(1.0)
        } else {
            None
        }
    }
}

/// One door's last known state, and when it last changed.
#[derive(Default, Clone, Copy)]
struct Track {
    known: bool,
    open: bool,
    online: bool,
    opened: Option<Instant>,
    onlined: Option<Instant>,
    /// Clicked, or knocked on by a finger: it wobbles and says something.
    poked: Option<Instant>,
    pokes: usize,
    /// A neighbor's finger reaching in to knock on this door.
    finger: Option<Instant>,
}

/// How a door stands in this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    /// 0 shut, 1 open; a little past 1 while it bounces.
    open: f32,
    /// Size: below 1 while it pops up.
    pop: f32,
    /// Lean in radians, while it shakes after a slam or a poke.
    tilt: f32,
    /// The hand-drawn boil: a small shift and lean that changes a few
    /// times a second.
    boil: (f32, f32, f32),
}

const SWING: f32 = 0.55;
const SLAM: f32 = 0.22;
const SHAKE: f32 = 0.5;
const POP: f32 = 0.6;
const WOBBLE: f32 = 0.5;
const KNOCK: f32 = 1.3;
/// How often the lines redraw themselves.
const BOIL: Duration = Duration::from_millis(140);

/// A cheap repeatable noise in -1..1.
fn noise(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2c1b_3c6d);
    x ^= x >> 12;
    (x % 2001) as f32 / 1000.0 - 1.0
}

fn boil_at(seed: u32, tick: u32) -> (f32, f32, f32) {
    let n = seed
        .wrapping_mul(7919)
        .wrapping_add(tick.wrapping_mul(104_729));
    (noise(n) * 0.9, noise(n + 1) * 0.9, noise(n + 2) * 0.012)
}

/// Seconds since `at`, if it has come.
fn after(at: Option<Instant>, now: Instant) -> Option<f32> {
    at.and_then(|at| now.checked_duration_since(at))
        .map(|d| d.as_secs_f32())
}

/// Ease out with an overshoot: past 1, then back.
fn back_out(t: f32) -> f32 {
    let c1 = 2.2;
    let c3 = c1 + 1.0;
    let u = t.clamp(0.0, 1.0) - 1.0;
    1.0 + c3 * u * u * u + c1 * u * u
}

fn since(at: Option<Instant>, now: Instant) -> Option<f32> {
    at.map(|at| now.saturating_duration_since(at).as_secs_f32())
}

/// A door's pose `now`, given when it last opened or shut and came or went.
fn pose(track: &Track, open: bool, now: Instant) -> Pose {
    let mut pose = Pose {
        open: if open { 1.0 } else { 0.0 },
        pop: 1.0,
        tilt: 0.0,
        boil: (0.0, 0.0, 0.0),
    };
    if let Some(e) = after(track.poked, now).filter(|e| *e < WOBBLE) {
        pose.tilt += 0.13 * (e * 30.0).sin() * (1.0 - e / WOBBLE);
    }
    if track.known && track.open == open {
        match since(track.opened, now) {
            Some(e) if open && e < SWING => pose.open = back_out(e / SWING),
            Some(e) if !open && e < SLAM => {
                let c = e / SLAM;
                pose.open = 1.0 - c * c;
            }
            Some(e) if !open && e < SLAM + SHAKE => {
                let s = e - SLAM;
                pose.tilt = 0.06 * (s * 42.0).sin() * (1.0 - s / SHAKE);
            }
            _ => {}
        }
        match since(track.onlined, now) {
            Some(e) if track.online && e < POP => pose.pop = 0.4 + 0.6 * back_out(e / POP),
            Some(e) if !track.online && e < POP => {
                pose.pop = 1.0 - 0.12 * (std::f32::consts::PI * e / POP).sin();
            }
            _ => {}
        }
    }
    pose
}

impl Track {
    /// Notes a change in what the door shows; true while it still moves.
    fn follow(&mut self, door: Option<&Door>, now: Instant) -> bool {
        let Some(door) = door else {
            *self = Track::default();
            return false;
        };
        if !self.known {
            *self = Track {
                known: true,
                open: door.open,
                online: door.online,
                ..Track::default()
            };
            return false;
        }
        if door.open != self.open {
            self.open = door.open;
            self.opened = Some(now);
        }
        if door.online != self.online {
            self.online = door.online;
            self.onlined = Some(now);
            if door.online {
                self.knock(now);
            }
        }
        let busy = |at, long| since(at, now).is_some_and(|e| e < long);
        busy(self.opened, SWING.max(SLAM + SHAKE))
            || busy(self.onlined, POP)
            || busy(self.poked, WOBBLE + 1.0)
            || busy(self.finger, KNOCK)
    }
}

impl Track {
    fn poke(&mut self, now: Instant) {
        self.poked = Some(now);
        self.pokes += 1;
    }

    /// A finger reaches in; the door feels it once the finger gets there.
    fn knock(&mut self, now: Instant) {
        self.finger = Some(now);
        self.poked = Some(now + Duration::from_millis(450));
        self.pokes += 1;
    }
}

/// What a poked door says.
fn ouch(pokes: usize, me: bool) -> &'static str {
    let words: &[&str] = if me {
        &["hey!", "ow", "stop it", "rude"]
    } else {
        &["*knock*", "ding dong", "hello??"]
    };
    words[pokes % words.len()]
}

/// A drawn hand pointing `dir` (1 right, -1 left), fingertip at `tip`.
fn finger(frame: &mut Frame, tip: Point, dir: f32, sleeve: iced::Color) {
    let at = |x: f32, y: f32| Point::new(tip.x - dir * x, tip.y + y);
    let ink = Stroke::default().with_color(card_border()).with_width(2.2);
    let rect = |x0: f32, x1: f32, y0: f32, y1: f32| {
        Path::new(|p| {
            p.move_to(at(x0, y0));
            p.line_to(at(x1, y0));
            p.line_to(at(x1, y1));
            p.line_to(at(x0, y1));
            p.close();
        })
    };
    let arm = rect(52.0, 140.0, -14.0, 14.0);
    frame.fill(&arm, sleeve);
    frame.stroke(&arm, ink);
    let palm = Path::circle(at(44.0, 2.0), 15.0);
    frame.fill(&palm, iced::Color::WHITE);
    frame.stroke(&palm, ink);
    let digit = Path::rounded_rectangle(
        Point::new(tip.x.min(tip.x - dir * 38.0), tip.y - 5.5),
        Size::new(38.0, 11.0),
        5.5.into(),
    );
    frame.fill(&digit, iced::Color::WHITE);
    frame.stroke(&digit, ink);
}

/// How far a knocking finger reaches at `e` seconds: in, three jabs, out.
fn reach(e: f32) -> f32 {
    match e {
        e if e < 0.35 => e / 0.35,
        e if e < 0.95 => 1.0 - 0.18 * ((e - 0.35) / 0.2 * std::f32::consts::PI).sin().abs(),
        e if e < KNOCK => 1.0 - (e - 0.95) / (KNOCK - 0.95),
        _ => 0.0,
    }
}

/// A mouse pointer, tip at the origin.
fn pointer(at: Point, scale: f32) -> Path {
    let pts = [
        (0.0, 0.0),
        (0.0, 18.0),
        (4.5, 14.0),
        (8.0, 21.0),
        (11.0, 19.5),
        (7.5, 13.0),
        (13.0, 13.0),
    ];
    Path::new(|p| {
        for (i, (x, y)) in pts.iter().enumerate() {
            let point = Point::new(at.x + x * scale, at.y + y * scale);
            if i == 0 {
                p.move_to(point);
            } else {
                p.line_to(point);
            }
        }
        p.close();
    })
}

fn door_size(me: bool) -> Size {
    if me {
        Size::new(72.0, 108.0)
    } else {
        Size::new(58.0, 88.0)
    }
}

/// A doorway: square at the bottom, arched on top.
fn doorway(top_left: Point, size: Size) -> Path {
    let r = size.width / 2.0;
    Path::new(|p| {
        p.rounded_rectangle(
            top_left,
            size,
            border::Radius {
                top_left: r,
                top_right: r,
                bottom_right: 0.0,
                bottom_left: 0.0,
            },
        )
    })
}

fn shade(color: iced::Color, by: f32) -> iced::Color {
    iced::Color {
        r: color.r * by,
        g: color.g * by,
        b: color.b * by,
        a: color.a,
    }
}

/// `color` washed toward paper as `fade` drops: offline doors look faded,
/// not see-through.
fn mix_paper(color: iced::Color, fade: f32) -> iced::Color {
    let paper = super::card();
    let t = 1.0 - fade;
    iced::Color {
        r: color.r + (paper.r - color.r) * t,
        g: color.g + (paper.g - color.g) * t,
        b: color.b + (paper.b - color.b) * t,
        a: 1.0,
    }
}

fn alpha(color: iced::Color, a: f32) -> iced::Color {
    iced::Color { a, ..color }
}

/// Names longer than a door is wide are cut.
fn fit(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        name.to_string()
    } else {
        let cut: String = name.chars().take(max - 1).collect();
        format!("{}…", cut.trim_end())
    }
}

impl Street {
    /// Whose sleeve knocks on my door: a friend who's online.
    fn visitor_color(&self) -> iced::Color {
        self.right
            .iter()
            .chain(&self.left)
            .find(|door| door.online)
            .map_or(ORANGE, |door| door.color)
    }

    fn places(&self) -> usize {
        self.left.len() + self.right.len() + 3
    }

    /// Where I stand, counting places from the left end.
    fn me_at(&self) -> usize {
        self.left.len() + 1
    }

    fn place(&self, i: usize) -> Option<Place<'_>> {
        let me = self.me_at();
        let (l, r) = (self.left.len(), self.right.len());
        Some(match i {
            0 => Place::Add(Edge::Left),
            i if i == me => Place::Me(&self.me),
            i if i < me => Place::Friend(&self.left[me - 1 - i]),
            i if i <= me + r => Place::Friend(&self.right[i - me - 1]),
            i if i == l + r + 2 => Place::Add(Edge::Right),
            _ => return None,
        })
    }

    fn door(&self, i: usize) -> Option<&Door> {
        match self.place(i)? {
            Place::Me(door) | Place::Friend(door) => Some(door),
            Place::Add(_) => None,
        }
    }

    /// Where a door dropped at `x` along the street goes: which side and
    /// how many doors out.
    fn drop_at(&self, layout: &Layout, pan: f32, x: f32, moving: [u8; 32]) -> (Edge, usize) {
        let me = layout.center(self.me_at(), pan);
        let side = if x < me { Edge::Left } else { Edge::Right };
        let row = match side {
            Edge::Left => &self.left,
            _ => &self.right,
        };
        // Doors out from me that the drop point is past (not counting the
        // one moving).
        let past = row
            .iter()
            .enumerate()
            .filter(|(_, d)| d.id != moving)
            .filter(|(k, _)| {
                let i = match side {
                    Edge::Left => self.me_at() - 1 - k,
                    _ => self.me_at() + 1 + k,
                };
                let cx = layout.center(i, pan);
                match side {
                    Edge::Left => x < cx,
                    _ => x > cx,
                }
            })
            .count();
        (side, past)
    }

    /// How far the street is panned now.
    fn pan(&self, state: &Motion, layout: &Layout) -> f32 {
        state
            .pan
            .map_or_else(|| layout.centering(self.me_at()), |pan| layout.clamp(pan))
    }

    fn track(state: &Motion, id: &[u8; 32]) -> Track {
        state.tracks.get(id).copied().unwrap_or_default()
    }

    /// A click (a press and release that didn't drag) at `point`.
    fn click(
        &self,
        state: &mut Motion,
        layout: &Layout,
        pan: f32,
        point: Point,
    ) -> Option<Action<Message>> {
        if let Some(dir) = layout.arrow_at(point, pan) {
            state.pan = Some(layout.clamp(pan + dir * (layout.width - layout.seat)));
            return Some(Action::request_redraw().and_capture());
        }
        let i = layout.place_at(point, pan)?;
        if let Some(door) = self.door(i) {
            state
                .tracks
                .entry(door.id)
                .or_default()
                .poke(Instant::now());
        }
        let message = match self.place(i)? {
            Place::Add(edge) => Message::StreetAdd(edge),
            Place::Friend(door) => Message::DoorClicked(door.id),
            Place::Me(_) => return Some(Action::request_redraw().and_capture()),
        };
        Some(Action::publish(message).and_capture())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_door(
        &self,
        frame: &mut Frame,
        cx: f32,
        door: &Door,
        me: bool,
        hovered: bool,
        pose: Pose,
        short: bool,
    ) {
        let size = door_size(me);
        let top_left = Point::new(cx - size.width / 2.0, GROUND - size.height);
        let shape = doorway(top_left, size);
        let frame_shape = doorway(
            Point::new(top_left.x - 5.0, top_left.y - 5.0),
            Size::new(size.width + 10.0, size.height + 5.0),
        );
        let fade = if door.online { 1.0 } else { 0.4 };
        let open = pose.open.max(0.0);
        let lit = open.min(1.0);

        frame.with_save(|frame| {
            // Pops and shakes about the middle of its threshold.
            frame.translate(Vector::new(cx + pose.boil.0, GROUND + pose.boil.1));
            frame.rotate(pose.tilt + pose.boil.2);
            frame.scale(pose.pop);
            frame.translate(Vector::new(-cx, -GROUND));

            if lit > 0.0 {
                // Light pouring out onto the pavement.
                let spill = Path::new(|p| {
                    p.move_to(Point::new(top_left.x, GROUND));
                    p.line_to(Point::new(top_left.x + size.width, GROUND));
                    p.line_to(Point::new(top_left.x + size.width + 26.0, GROUND + 30.0));
                    p.line_to(Point::new(top_left.x - 26.0, GROUND + 30.0));
                    p.close();
                });
                let light =
                    gradient::Linear::new(Point::new(cx, GROUND), Point::new(cx, GROUND + 30.0))
                        .add_stop(0.0, alpha(PORCH, 0.8 * lit * fade))
                        .add_stop(1.0, alpha(PORCH, 0.0));
                frame.fill(&spill, light);
            }
            // Colors are printed a little off their ink outlines.
            let misfill = |frame: &mut Frame, path: &Path, color: iced::Color| {
                frame.with_save(|frame| {
                    frame.translate(Vector::new(4.0, 3.0));
                    frame.fill(path, color);
                });
            };

            if open > 0.02 {
                misfill(frame, &shape, alpha(PORCH, fade.max(0.6)));
                // The door, swung in on its hinge: narrower the more it's open.
                let w = size.width * (1.0 - 0.7 * open).max(0.08);
                let panel = Path::new(|p| {
                    p.move_to(Point::new(top_left.x, top_left.y + size.height * 0.3 * lit));
                    p.line_to(Point::new(
                        top_left.x + w,
                        top_left.y + size.height * 0.22 * lit,
                    ));
                    p.line_to(Point::new(
                        top_left.x + w,
                        GROUND - size.height * 0.06 * lit,
                    ));
                    p.line_to(Point::new(top_left.x, GROUND));
                    p.close();
                });
                misfill(frame, &panel, alpha(door.color, fade.max(0.5)));
                frame.stroke(
                    &panel,
                    Stroke::default().with_color(card_border()).with_width(2.0),
                );
            } else {
                misfill(frame, &shape, mix_paper(door.color, fade));
                // Two panels and a knob.
                let inset = size.width * 0.18;
                let panel_w = size.width - 2.0 * inset;
                for (y, h) in [
                    (top_left.y + size.height * 0.3, size.height * 0.24),
                    (top_left.y + size.height * 0.62, size.height * 0.28),
                ] {
                    let panel = Path::rounded_rectangle(
                        Point::new(top_left.x + inset, y),
                        Size::new(panel_w, h),
                        3.0.into(),
                    );
                    frame.stroke(
                        &panel,
                        Stroke::default()
                            .with_color(alpha(card_border(), 0.55))
                            .with_width(2.0),
                    );
                }
                let knob = Path::circle(
                    Point::new(
                        top_left.x + size.width * 0.8,
                        top_left.y + size.height * 0.58,
                    ),
                    if me { 4.5 } else { 3.6 },
                );
                frame.fill(&knob, PORCH);
                frame.stroke(
                    &knob,
                    Stroke::default().with_color(card_border()).with_width(1.5),
                );
            }

            frame.stroke(
                &shape,
                Stroke::default()
                    .with_color(alpha(card_border(), fade.max(0.6)))
                    .with_width(3.0),
            );

            if door.boarded {
                // Two planks nailed across.
                for angle in [-0.35_f32, 0.35] {
                    frame.with_save(|frame| {
                        frame.translate(Vector::new(cx, GROUND - size.height * 0.45));
                        frame.rotate(angle);
                        let plank = Path::rounded_rectangle(
                            Point::new(-size.width * 0.75, -6.0),
                            Size::new(size.width * 1.5, 12.0),
                            2.0.into(),
                        );
                        frame.fill(&plank, iced::Color::from_rgb8(0xc9, 0x93, 0x5e));
                        frame.stroke(
                            &plank,
                            Stroke::default().with_color(card_border()).with_width(2.0),
                        );
                    });
                }
            }

            if hovered {
                frame.stroke(
                    &frame_shape,
                    Stroke::default().with_color(ORANGE).with_width(3.0),
                );
            }
        });

        self.label(
            frame,
            cx,
            door,
            if short {
                9
            } else if me {
                14
            } else {
                12
            },
        );
    }

    fn label(&self, frame: &mut Frame, cx: f32, door: &Door, max: usize) {
        // A name a little too long is written smaller before it's cut.
        let long = door.name.chars().count() > max;
        let (max, size) = if long { (max + 3, 12.5) } else { (max, 15.0) };
        frame.fill_text(Text {
            content: fit(&door.name, max),
            position: Point::new(cx, GROUND + 32.0),
            color: if door.online { text_color() } else { muted() },
            size: size.into(),
            font: BOLD,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
        frame.fill_text(Text {
            content: door.status.clone(),
            position: Point::new(cx, GROUND + 51.0),
            color: shade(door.status_color, 0.62),
            size: 12.0.into(),
            font: SANS,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
    }

    fn draw_add(
        &self,
        frame: &mut Frame,
        cx: f32,
        edge: Edge,
        adding: bool,
        hovered: bool,
        short: bool,
    ) {
        let size = door_size(false);
        let top_left = Point::new(cx - size.width / 2.0, GROUND - size.height);
        let shape = doorway(top_left, size);
        let color = if adding || hovered {
            ORANGE
        } else {
            alpha(card_border(), 0.55)
        };
        frame.stroke(
            &shape,
            Stroke {
                line_dash: LineDash {
                    segments: &[6.0, 5.0],
                    offset: 0,
                },
                ..Stroke::default().with_color(color).with_width(2.0)
            },
        );
        frame.fill_text(Text {
            content: "+".into(),
            position: Point::new(cx, GROUND - size.height * 0.45),
            color,
            size: 30.0.into(),
            font: SANS,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
        frame.fill_text(Text {
            content: if short { "Add" } else { "Add a friend" }.into(),
            position: Point::new(cx, GROUND + 32.0),
            color: if adding || hovered {
                text_color()
            } else {
                muted()
            },
            size: 14.0.into(),
            font: SANS,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
        frame.fill_text(Text {
            content: format!(
                "on the {}",
                if edge == Edge::Left { "left" } else { "right" }
            ),
            position: Point::new(cx, GROUND + 51.0),
            color: muted(),
            size: 12.0.into(),
            font: SANS,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
    }

    /// The pavement, and the path to each neighbor (lit when I can cross).
    fn draw_ground(&self, frame: &mut Frame, layout: &Layout, pan: f32, tick: u32) {
        let width = layout.width;
        let ground = Path::new(|p| {
            let steps = (width / 24.0).ceil() as u32;
            for i in 0..=steps {
                let x = i as f32 * 24.0;
                let y = GROUND + 1.5 + noise(i * 13 + tick * 101) * 1.1;
                if i == 0 {
                    p.move_to(Point::new(x, y));
                } else {
                    p.line_to(Point::new(x, y));
                }
            }
        });
        frame.stroke(
            &ground,
            Stroke::default().with_color(card_border()).with_width(3.0),
        );
        let me_half = door_size(true).width / 2.0 + 10.0;
        let them_half = door_size(false).width / 2.0 + 10.0;
        let me = self.me_at();
        let mid = layout.center(me, pan);
        for (cross, from, to) in [
            (
                self.left.first().is_some_and(|d| d.cross),
                layout.center(me - 1, pan) + them_half,
                mid - me_half,
            ),
            (
                self.right.first().is_some_and(|d| d.cross),
                mid + me_half,
                layout.center(me + 1, pan) - them_half,
            ),
        ] {
            if !cross {
                continue;
            }
            let path = Path::line(Point::new(from, GROUND + 1.5), Point::new(to, GROUND + 1.5));
            frame.stroke(
                &path,
                Stroke {
                    line_dash: LineDash {
                        segments: &[5.0, 5.0],
                        offset: 0,
                    },
                    ..Stroke::default().with_color(ORANGE).with_width(4.0)
                },
            );
        }
    }

    /// At an end the street goes on past: a paper tab with an arrow and how
    /// many more doors lie that way.
    fn draw_ends(&self, frame: &mut Frame, layout: &Layout, pan: f32, hovered: Option<f32>) {
        let (left, right) = layout.more(pan);
        let paper = super::card();
        for (more, dir) in [(left, -1.0_f32), (right, 1.0)] {
            if !more {
                continue;
            }
            let hidden = (0..layout.places)
                .filter(|&i| {
                    let cx = layout.center(i, pan);
                    if dir < 0.0 {
                        cx < layout.seat * 0.25
                    } else {
                        cx > layout.width - layout.seat * 0.25
                    }
                })
                .count();
            // A paper tab drawn over the end of the street.
            let w = ARROW - 6.0;
            let x0 = if dir < 0.0 {
                3.0
            } else {
                layout.width - 3.0 - w
            };
            let tab = Path::rounded_rectangle(
                Point::new(x0, GROUND - 98.0),
                Size::new(w, 104.0),
                8.0.into(),
            );
            let color = if hovered == Some(dir) {
                ORANGE
            } else {
                text_color()
            };
            frame.fill(&tab, paper);
            frame.stroke(
                &tab,
                Stroke::default()
                    .with_color(if hovered == Some(dir) {
                        ORANGE
                    } else {
                        card_border()
                    })
                    .with_width(2.0),
            );
            let x = x0 + w / 2.0;
            frame.fill_text(Text {
                content: if dir < 0.0 { "‹" } else { "›" }.into(),
                position: Point::new(x, GROUND - 58.0),
                color,
                size: 34.0.into(),
                font: BOLD,
                align_x: alignment::Horizontal::Center.into(),
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
            if hidden > 0 {
                frame.fill_text(Text {
                    content: hidden.to_string(),
                    position: Point::new(x, GROUND - 24.0),
                    color,
                    size: 13.0.into(),
                    font: BOLD,
                    align_x: alignment::Horizontal::Center.into(),
                    align_y: alignment::Vertical::Center,
                    ..Text::default()
                });
            }
        }
    }
}

impl canvas::Program<Message> for Street {
    type State = Motion;

    fn update(
        &self,
        state: &mut Motion,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        let layout = Layout::new(bounds.width, self.places());
        let pan = self.pan(state, &layout);
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                state.epoch.get_or_insert(*now);
                let mut moving = self.visitor
                    || (0..self.places()).any(|i| self.door(i).is_some_and(|d| d.guest.is_some()));
                let ids: Vec<[u8; 32]> = (0..self.places())
                    .filter_map(|i| self.door(i).map(|d| d.id))
                    .collect();
                state.tracks.retain(|id, _| ids.contains(id));
                for i in 0..self.places() {
                    if let Some(door) = self.door(i) {
                        let track = state.tracks.entry(door.id).or_default();
                        moving |= track.follow(Some(door), *now);
                    }
                }
                if self.visitor && !state.visitor {
                    state.tracks.entry(self.me.id).or_default().knock(*now);
                }
                state.visitor = self.visitor;
                Some(if moving {
                    Action::request_redraw()
                } else {
                    Action::request_redraw_at(*now + BOIL)
                })
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if layout.max_pan() > 0.0 => {
                cursor.position_in(bounds)?;
                let (x, y) = match *delta {
                    mouse::ScrollDelta::Lines { x, y } => (x * 40.0, y * 40.0),
                    mouse::ScrollDelta::Pixels { x, y } => (x, y),
                };
                let by = if x.abs() > y.abs() { -x } else { -y };
                state.pan = Some(layout.clamp(pan + by));
                Some(Action::request_redraw().and_capture())
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                // A right click shows a friend's details instead of going in.
                let point = cursor.position_in(bounds)?;
                match self.place(layout.place_at(point, pan)?)? {
                    Place::Friend(door) => {
                        Some(Action::publish(Message::SelectFriend(door.id)).and_capture())
                    }
                    _ => None,
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let point = cursor.position_in(bounds)?;
                let door = layout
                    .place_at(point, pan)
                    .and_then(|i| match self.place(i) {
                        Some(Place::Friend(door)) if !self.fixed => Some(door.id),
                        _ => None,
                    });
                state.press = Some(Press {
                    point,
                    screen_x: cursor.position()?.x,
                    pan,
                    dragged: false,
                    door,
                    at_x: point.x,
                });
                Some(Action::capture())
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(press) = state.press.as_mut() {
                    let dx = position.x - press.screen_x;
                    if press.door.is_some() {
                        // Carrying a door along the street.
                        if press.dragged || dx.abs() > 6.0 {
                            press.dragged = true;
                            press.at_x = press.point.x + dx;
                            return Some(Action::request_redraw().and_capture());
                        }
                    } else if press.dragged || (dx.abs() > 4.0 && layout.max_pan() > 0.0) {
                        press.dragged = true;
                        state.pan = Some(layout.clamp(press.pan - dx));
                        return Some(Action::request_redraw().and_capture());
                    }
                }
                // Hover changes the drawing.
                Some(Action::request_redraw())
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let press = state.press.take()?;
                if press.dragged {
                    if let Some(id) = press.door {
                        let (side, index) = self.drop_at(&layout, pan, press.at_x, id);
                        return Some(
                            Action::publish(Message::MoveDoor { id, side, index }).and_capture(),
                        );
                    }
                    return Some(Action::request_redraw().and_capture());
                }
                self.click(state, &layout, pan, press.point)
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Motion,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let layout = Layout::new(bounds.width, self.places());
        let pan = self.pan(state, &layout);
        let short = layout.seat < NARROW_SEAT;
        let now = Instant::now();
        let tick = state.epoch.map_or(0, |epoch| {
            (now.saturating_duration_since(epoch).as_millis() / BOIL.as_millis()) as u32
        });
        let pose_of = |i: usize, door: &Door| Pose {
            boil: boil_at(i as u32 + 1, tick),
            ..pose(&Self::track(state, &door.id), door.open, now)
        };
        let dragging = state.press.is_some_and(|p| p.dragged);
        let carried = state
            .press
            .filter(|p| p.dragged)
            .and_then(|p| Some((p.door?, p.at_x)));
        let at = cursor.position_in(bounds).filter(|_| !dragging);
        let arrow = at.and_then(|p| layout.arrow_at(p, pan));
        let hovered = at
            .filter(|_| arrow.is_none())
            .and_then(|p| layout.place_at(p, pan));
        let in_view = |cx: f32| cx > -layout.seat && cx < layout.width + layout.seat;
        self.draw_ground(&mut frame, &layout, pan, tick);
        let me = self.me_at();
        for i in (0..self.places()).filter(|&i| i != me) {
            let cx = layout.center(i, pan);
            if !in_view(cx) {
                continue;
            }
            let hover = hovered == Some(i);
            match self.place(i) {
                Some(Place::Add(edge)) => {
                    self.draw_add(
                        &mut frame,
                        cx,
                        edge,
                        self.adding == Some(edge),
                        hover,
                        short,
                    );
                }
                Some(Place::Friend(door)) => {
                    if carried.is_some_and(|(id, _)| id == door.id) {
                        // Being carried: only a dashed outline stays.
                        let size = door_size(false);
                        let outline = doorway(
                            Point::new(cx - size.width / 2.0, GROUND - size.height),
                            size,
                        );
                        frame.stroke(
                            &outline,
                            Stroke {
                                line_dash: LineDash {
                                    segments: &[4.0, 4.0],
                                    offset: 0,
                                },
                                ..Stroke::default()
                                    .with_color(alpha(door.color, 0.6))
                                    .with_width(2.0)
                            },
                        );
                        continue;
                    }
                    self.draw_door(&mut frame, cx, door, false, hover, pose_of(i, door), short);
                    if self.selected == Some(door.id) {
                        let mark = Path::rounded_rectangle(
                            Point::new(cx - 14.0, GROUND + 64.0),
                            Size::new(28.0, 3.0),
                            1.5.into(),
                        );
                        frame.fill(&mark, door.color);
                    }
                }
                Some(Place::Me(_)) | None => {}
            }
        }
        let mid = layout.center(me, pan);
        self.draw_door(
            &mut frame,
            mid,
            &self.me,
            true,
            false,
            pose_of(me, &self.me),
            short,
        );
        // The door being carried, where it would land.
        if let Some((id, x)) = carried
            && let Some(door) = self.left.iter().chain(&self.right).find(|d| d.id == id)
        {
            let (side, index) = self.drop_at(&layout, pan, x, id);
            let row = if side == Edge::Left {
                &self.left
            } else {
                &self.right
            };
            let others = row.iter().filter(|d| d.id != id).count();
            // Between the doors it lands between, at the street.
            let slot = |k: usize| match side {
                Edge::Left => layout.center(self.me_at() - k, pan),
                _ => layout.center(self.me_at() + k, pan),
            };
            let near = slot(index.min(others));
            let far = slot(index.min(others) + 1);
            let mark_x = (near + far) / 2.0;
            let mark = Path::rounded_rectangle(
                Point::new(mark_x - 2.0, GROUND - door_size(false).height),
                Size::new(4.0, door_size(false).height),
                2.0.into(),
            );
            frame.fill(&mark, ORANGE);
            let pose = Pose {
                tilt: 0.06,
                ..pose_of(0, door)
            };
            self.draw_door(&mut frame, x, door, false, true, pose, short);
        }
        // Words from poked doors, and knocking fingers.
        for i in 0..self.places() {
            let Some(door) = self.door(i) else {
                continue;
            };
            let cx = layout.center(i, pan);
            if !in_view(cx) {
                continue;
            }
            let offset = i as i32 - self.me_at() as i32;
            let track = Self::track(state, &door.id);
            let top = GROUND - door_size(offset == 0).height;
            if let Some(e) = after(track.poked, now).filter(|e| *e < 0.8) {
                frame.fill_text(Text {
                    content: ouch(track.pokes, offset == 0).into(),
                    position: Point::new(cx, top - 10.0 - e * 18.0),
                    color: alpha(if offset == 0 { ORANGE } else { door.color }, 1.0 - e / 0.8),
                    size: 16.0.into(),
                    font: BOLD,
                    align_x: alignment::Horizontal::Center.into(),
                    align_y: alignment::Vertical::Bottom,
                    ..Text::default()
                });
            }
            if let Some(e) = after(track.finger, now).filter(|e| *e < KNOCK) {
                // From the end of the street on their side; on mine, from the right.
                let dir = if offset < 0 { 1.0 } else { -1.0 };
                let edge_x = if offset < 0 { 0.0 } else { layout.width };
                let door_x = cx - dir * door_size(offset == 0).width / 2.0;
                let tip = Point::new(
                    edge_x + (door_x - edge_x) * reach(e),
                    GROUND - door_size(offset == 0).height * 0.45,
                );
                let sleeve = if offset == 0 {
                    self.visitor_color()
                } else {
                    door.color
                };
                finger(&mut frame, tip, dir, sleeve);
            }
        }
        // Whoever is on each screen, bobbing in that doorway with their name.
        let t = state.epoch.map_or(0.0, |epoch| {
            now.saturating_duration_since(epoch).as_secs_f32()
        });
        for i in 0..self.places() {
            let Some(door) = self.door(i) else {
                continue;
            };
            let offset = i as i32 - self.me_at() as i32;
            let guest = match (&door.guest, offset == 0 && self.visitor) {
                (Some((name, color)), _) => Some((name.as_str(), *color)),
                (None, true) => Some(("", iced::Color::WHITE)),
                (None, false) => None,
            };
            let Some((name, color)) = guest else {
                continue;
            };
            let cx = layout.center(i, pan);
            if !in_view(cx) {
                continue;
            }
            let size = door_size(offset == 0);
            let scale = if offset == 0 { 1.6 } else { 1.2 };
            let at = Point::new(
                cx + 4.0,
                GROUND - size.height * 0.62 + (t * 5.0 + i as f32).sin() * 5.0,
            );
            let arrow = pointer(at, scale);
            frame.fill(&arrow, color);
            frame.stroke(
                &arrow,
                Stroke::default().with_color(card_border()).with_width(2.0),
            );
            if !name.is_empty() {
                frame.fill_text(Text {
                    content: name.to_string(),
                    position: Point::new(at.x + 6.0, at.y + 30.0 * scale),
                    color: card_border(),
                    size: 12.0.into(),
                    font: BOLD,
                    align_x: alignment::Horizontal::Center.into(),
                    align_y: alignment::Vertical::Top,
                    ..Text::default()
                });
            }
        }
        self.draw_ends(&mut frame, &layout, pan, arrow);
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Motion,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.press.is_some_and(|p| p.dragged) {
            return mouse::Interaction::Grabbing;
        }
        let layout = Layout::new(bounds.width, self.places());
        let pan = self.pan(state, &layout);
        let Some(point) = cursor.position_in(bounds) else {
            return mouse::Interaction::default();
        };
        if layout.arrow_at(point, pan).is_some() || layout.place_at(point, pan).is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_land_on_the_seat_under_them() {
        let layout = Layout::new(420.0, 3);
        assert_eq!(layout.max_pan(), 0.0, "three always fit");
        assert_eq!(layout.place_at(Point::new(30.0, 80.0), 0.0), Some(0));
        assert_eq!(layout.place_at(Point::new(210.0, 80.0), 0.0), Some(1));
        assert_eq!(layout.place_at(Point::new(400.0, 150.0), 0.0), Some(2));
        assert_eq!(
            layout.place_at(Point::new(400.0, 190.0), 0.0),
            None,
            "below the labels"
        );
    }

    #[test]
    fn three_fit_even_in_the_narrowest_window() {
        let layout = Layout::new(300.0, 3);
        assert_eq!(layout.seat, 100.0);
        assert_eq!(layout.max_pan(), 0.0);
    }

    #[test]
    fn a_long_row_pans_and_starts_with_me_in_the_middle() {
        // Ten friends: two past the left neighbor, six past the right.
        let layout = Layout::new(420.0, 11);
        assert_eq!(layout.seat, MIN_SEAT);
        assert!(layout.max_pan() > 0.0);
        let me = 3;
        let pan = layout.centering(me);
        assert!(
            (layout.center(me, pan) - 210.0).abs() < 0.01,
            "me in the middle"
        );
        assert_eq!(layout.place_at(Point::new(210.0, 80.0), pan), Some(me));
        assert_eq!(layout.more(pan), (true, true));
        // At the ends the pan stops.
        assert_eq!(layout.centering(0), 0.0);
        assert_eq!(layout.centering(10), layout.max_pan());
        assert_eq!(layout.more(0.0), (false, true));
        assert_eq!(layout.arrow_at(Point::new(5.0, 80.0), 0.0), None);
        assert_eq!(layout.arrow_at(Point::new(415.0, 80.0), 0.0), Some(1.0));
    }

    fn street(left: usize, right: usize) -> Street {
        let named = |name: String, n: u8| Door {
            id: [n; 32],
            name,
            ..door(false, true)
        };
        Street {
            left: (0..left)
                .map(|i| named(format!("L{i}"), 10 + i as u8))
                .collect(),
            me: named("me".into(), 0),
            right: (0..right)
                .map(|i| named(format!("R{i}"), 50 + i as u8))
                .collect(),
            selected: None,
            adding: None,
            visitor: false,
            fixed: false,
        }
    }

    fn names(street: &Street) -> Vec<String> {
        (0..street.places())
            .map(|i| match street.place(i) {
                Some(Place::Me(d) | Place::Friend(d)) => d.name.clone(),
                Some(Place::Add(_)) => "+".into(),
                None => "none".into(),
            })
            .collect()
    }

    #[test]
    fn my_street_runs_in_my_order_with_a_plus_at_each_end() {
        let long = street(2, 3);
        assert_eq!(
            names(&long),
            ["+", "L1", "L0", "me", "R0", "R1", "R2", "+"],
            "nearest first on both sides"
        );
        assert!(long.place(long.places()).is_none());
        assert_eq!(names(&street(0, 0)), ["+", "me", "+"]);
    }

    #[test]
    fn a_dropped_door_lands_between_the_doors_it_is_dropped_between() {
        let row = street(1, 3);
        let layout = Layout::new(2000.0, row.places());
        let pan = 0.0;
        let at = |i: usize| layout.center(i, pan);
        let r1 = [51; 32];
        // Dropped just past me on the right: next door.
        assert_eq!(
            row.drop_at(&layout, pan, at(2) + 10.0, r1),
            (Edge::Right, 0)
        );
        // Past R0 and R2 (R1 itself doesn't count): the far end.
        assert_eq!(
            row.drop_at(&layout, pan, at(5) + 10.0, r1),
            (Edge::Right, 2)
        );
        // Onto my left, past L0.
        assert_eq!(row.drop_at(&layout, pan, at(0) + 5.0, r1), (Edge::Left, 1));
    }

    fn door(open: bool, online: bool) -> Door {
        Door {
            id: [9; 32],
            cross: false,
            name: "Sam".into(),
            color: ORANGE,
            open,
            online,
            boarded: false,
            status: String::new(),
            status_color: muted(),
            guest: None,
        }
    }

    #[test]
    fn a_door_swings_open_past_open_and_settles() {
        let t0 = Instant::now();
        let mut track = Track::default();
        assert!(
            !track.follow(Some(&door(false, true)), t0),
            "first sight is still"
        );
        assert!(track.follow(Some(&door(true, true)), t0));
        let at = |s: f32| pose(&track, true, t0 + Duration::from_secs_f32(s)).open;
        assert!(at(0.0).abs() < 1e-3);
        assert!((0.3..SWING).any_over(|s| at(s) > 1.0), "it overshoots");
        assert_eq!(at(SWING + 0.1), 1.0);
    }

    #[test]
    fn a_slammed_door_shuts_then_shakes_then_stops() {
        let t0 = Instant::now();
        let mut track = Track::default();
        track.follow(Some(&door(true, true)), t0);
        track.follow(Some(&door(false, true)), t0);
        let at = |s: f32| pose(&track, false, t0 + Duration::from_secs_f32(s));
        assert!(at(0.05).open > 0.5, "still swinging shut");
        assert_eq!(at(SLAM + 0.01).open, 0.0);
        assert!((SLAM..SLAM + SHAKE).any_over(|s| at(s).tilt.abs() > 0.02));
        assert_eq!(at(SLAM + SHAKE + 0.1).tilt, 0.0);
        assert!(!track.follow(Some(&door(false, true)), t0 + Duration::from_secs(2)));
    }

    #[test]
    fn a_neighbor_who_comes_online_pops_up() {
        let t0 = Instant::now();
        let mut track = Track::default();
        track.follow(Some(&door(false, false)), t0);
        track.follow(Some(&door(false, true)), t0);
        let at = |s: f32| pose(&track, false, t0 + Duration::from_secs_f32(s)).pop;
        assert!(at(0.0) < 0.5);
        assert_eq!(at(POP + 0.1), 1.0);
    }

    trait AnyOver {
        fn any_over(self, f: impl Fn(f32) -> bool) -> bool;
    }

    impl AnyOver for std::ops::Range<f32> {
        fn any_over(self, f: impl Fn(f32) -> bool) -> bool {
            (0..50).any(|i| f(self.start + (self.end - self.start) * i as f32 / 50.0))
        }
    }

    #[test]
    fn a_neighbor_coming_online_knocks_and_the_door_wobbles_after() {
        let t0 = Instant::now();
        let mut track = Track::default();
        track.follow(Some(&door(false, false)), t0);
        assert!(track.follow(Some(&door(false, true)), t0));
        let tilt = |s: f32| pose(&track, false, t0 + Duration::from_secs_f32(s)).tilt;
        assert_eq!(tilt(0.2), 0.0, "the finger hasn't reached it yet");
        assert!((0.45..0.95).any_over(|s| tilt(s).abs() > 0.03));
        assert_eq!(reach(0.0), 0.0);
        assert_eq!(reach(KNOCK + 0.1), 0.0);
    }

    #[test]
    fn long_names_are_cut_to_fit() {
        assert_eq!(fit("Sam", 12), "Sam");
        assert_eq!(fit("Bartholomew the Third", 12), "Bartholomew…");
    }
}
