//! The row as a street: everyone's front door side by side, in their color.
//! An open door is lit and spills light onto the pavement; a closed one is
//! shut with a knob; a neighbor I keep out is boarded up; an empty seat is a
//! dashed doorway to pair someone into. The path to a neighbor lights up
//! when my cursor can cross to them.
//!
//! Things move when they change: a door swings open with a bounce or slams
//! shut and shakes, a neighbor who comes online pops up, and while someone
//! visits me their cursor bobs in my doorway.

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
/// Narrower than this, labels get shorter.
const NARROW: f32 = 340.0;

/// One place on the street.
pub enum Seat {
    /// Nobody sits there: pair someone. `adding`: the pairing form is open.
    Empty {
        adding: bool,
    },
    Door(Door),
}

pub struct Door {
    pub name: String,
    pub color: iced::Color,
    pub open: bool,
    pub online: bool,
    /// I keep them out.
    pub boarded: bool,
    /// Under the name: "door open", "offline", "you"...
    pub status: String,
    pub status_color: iced::Color,
}

pub struct Street {
    pub left: Seat,
    pub me: Door,
    pub right: Seat,
    /// The neighbor whose details show.
    pub selected: Option<Edge>,
    /// Whether my cursor can cross to each side now.
    pub cross_left: bool,
    pub cross_right: bool,
    /// Someone is visiting my screen right now.
    pub visitor: bool,
}

/// What the street remembers between frames, to animate changes.
#[derive(Default)]
pub struct Motion {
    /// Left, me, right.
    seats: [Track; 3],
    /// When the first frame was drawn: the visitor's bob counts from it.
    epoch: Option<Instant>,
    /// Whether someone was visiting at the last frame.
    visitor: bool,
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

/// Which seat, if any, a point is on (left, me, right as 0, 1, 2).
fn slot_at(bounds: Size, point: Point) -> Option<usize> {
    if point.y < 0.0 || point.y > GROUND + 60.0 {
        return None;
    }
    let slot = (point.x / (bounds.width / 3.0)).floor();
    (0.0..3.0).contains(&slot).then_some(slot as usize)
}

fn center(bounds: Size, slot: usize) -> f32 {
    bounds.width / 6.0 * (2 * slot + 1) as f32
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
    /// Whose sleeve knocks on my door: a neighbor who's online.
    fn visitor_color(&self) -> iced::Color {
        [&self.right, &self.left]
            .into_iter()
            .find_map(|seat| match seat {
                Seat::Door(door) if door.online => Some(door.color),
                _ => None,
            })
            .unwrap_or(ORANGE)
    }

    fn door(&self, slot: usize) -> Option<&Door> {
        match slot {
            1 => Some(&self.me),
            _ => match self.seat(slot)? {
                Seat::Door(door) => Some(door),
                Seat::Empty { .. } => None,
            },
        }
    }

    fn seat(&self, slot: usize) -> Option<&Seat> {
        match slot {
            0 => Some(&self.left),
            2 => Some(&self.right),
            _ => None,
        }
    }

    fn edge(slot: usize) -> Edge {
        if slot == 0 { Edge::Left } else { Edge::Right }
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
    ) {
        let narrow = frame.width() < NARROW;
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
            if narrow {
                9
            } else if me {
                14
            } else {
                12
            },
        );
    }

    fn label(&self, frame: &mut Frame, cx: f32, door: &Door, max: usize) {
        frame.fill_text(Text {
            content: fit(&door.name, max),
            position: Point::new(cx, GROUND + 32.0),
            color: if door.online { text_color() } else { muted() },
            size: 15.0.into(),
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

    fn draw_empty(&self, frame: &mut Frame, cx: f32, edge: Edge, adding: bool, hovered: bool) {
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
            content: if frame.width() < NARROW {
                "Add"
            } else {
                "Add someone"
            }
            .into(),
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
                "on your {}",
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
    fn draw_ground(&self, frame: &mut Frame, width: f32, tick: u32) {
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
        let mid = center(Size::new(width, 0.0), 1);
        for (cross, from, to) in [
            (
                self.cross_left,
                center(Size::new(width, 0.0), 0) + them_half,
                mid - me_half,
            ),
            (
                self.cross_right,
                mid + me_half,
                center(Size::new(width, 0.0), 2) - them_half,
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
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            state.epoch.get_or_insert(*now);
            let mut moving = self.visitor;
            for (slot, track) in state.seats.iter_mut().enumerate() {
                moving |= track.follow(self.door(slot), *now);
            }
            if self.visitor && !state.visitor {
                state.seats[1].knock(*now);
            }
            state.visitor = self.visitor;
            return Some(if moving {
                Action::request_redraw()
            } else {
                Action::request_redraw_at(*now + BOIL)
            });
        }
        let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event else {
            // Hover changes the drawing.
            return matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. }))
                .then(Action::request_redraw);
        };
        let point = cursor.position_in(bounds)?;
        let slot = slot_at(bounds.size(), point)?;
        if self.door(slot).is_some() {
            state.seats[slot].poke(Instant::now());
        }
        if slot == 1 {
            return Some(Action::request_redraw().and_capture());
        }
        let edge = Self::edge(slot);
        let message = match self.seat(slot)? {
            Seat::Empty { .. } => Message::AddFriend(edge),
            Seat::Door(_) => Message::SelectSeat(edge),
        };
        Some(Action::publish(message).and_capture())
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
        let now = Instant::now();
        let tick = state.epoch.map_or(0, |epoch| {
            (now.saturating_duration_since(epoch).as_millis() / BOIL.as_millis()) as u32
        });
        let pose_of = |slot: usize, door: &Door| Pose {
            boil: boil_at(slot as u32 + 1, tick),
            ..pose(&state.seats[slot], door.open, now)
        };
        let hovered = cursor
            .position_in(bounds)
            .and_then(|p| slot_at(bounds.size(), p));
        self.draw_ground(&mut frame, bounds.width, tick);
        for slot in [0, 2] {
            let cx = center(bounds.size(), slot);
            let hover = hovered == Some(slot);
            match self.seat(slot) {
                Some(Seat::Empty { adding }) => {
                    self.draw_empty(&mut frame, cx, Self::edge(slot), *adding, hover);
                }
                Some(Seat::Door(door)) => {
                    self.draw_door(&mut frame, cx, door, false, hover, pose_of(slot, door));
                    if self.selected == Some(Self::edge(slot)) {
                        let mark = Path::rounded_rectangle(
                            Point::new(cx - 14.0, GROUND + 64.0),
                            Size::new(28.0, 3.0),
                            1.5.into(),
                        );
                        frame.fill(&mark, door.color);
                    }
                }
                None => {}
            }
        }
        let mid = center(bounds.size(), 1);
        self.draw_door(&mut frame, mid, &self.me, true, false, pose_of(1, &self.me));
        // Words from poked doors, and knocking fingers.
        for (slot, track) in state.seats.iter().enumerate() {
            let Some(door) = self.door(slot) else {
                continue;
            };
            let cx = center(bounds.size(), slot);
            let top = GROUND - door_size(slot == 1).height;
            if let Some(e) = after(track.poked, now).filter(|e| *e < 0.8) {
                frame.fill_text(Text {
                    content: ouch(track.pokes, slot == 1).into(),
                    position: Point::new(cx, top - 10.0 - e * 18.0),
                    color: alpha(if slot == 1 { ORANGE } else { door.color }, 1.0 - e / 0.8),
                    size: 16.0.into(),
                    font: BOLD,
                    align_x: alignment::Horizontal::Center.into(),
                    align_y: alignment::Vertical::Bottom,
                    ..Text::default()
                });
            }
            if let Some(e) = after(track.finger, now).filter(|e| *e < KNOCK) {
                // From the outer edge on a neighbor's side, from the right on mine.
                let dir = if slot == 0 { 1.0 } else { -1.0 };
                let edge_x = if slot == 0 { 0.0 } else { bounds.width };
                let door_x = cx - dir * door_size(slot == 1).width / 2.0;
                let tip = Point::new(
                    edge_x + (door_x - edge_x) * reach(e),
                    GROUND - door_size(slot == 1).height * 0.45,
                );
                let sleeve = if slot == 1 {
                    self.visitor_color()
                } else {
                    door.color
                };
                finger(&mut frame, tip, dir, sleeve);
            }
        }
        if self.visitor {
            // The visitor's cursor, bobbing in my doorway.
            let t = state.epoch.map_or(0.0, |epoch| {
                now.saturating_duration_since(epoch).as_secs_f32()
            });
            let size = door_size(true);
            let at = Point::new(
                mid + 4.0,
                GROUND - size.height * 0.62 + (t * 5.0).sin() * 5.0,
            );
            let arrow = pointer(at, 1.6);
            frame.fill(&arrow, iced::Color::WHITE);
            frame.stroke(
                &arrow,
                Stroke::default().with_color(card_border()).with_width(2.0),
            );
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Motion,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match cursor
            .position_in(bounds)
            .and_then(|p| slot_at(bounds.size(), p))
        {
            Some(0..=2) => mouse::Interaction::Pointer,
            _ => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_land_on_the_seat_under_them() {
        let size = Size::new(420.0, HEIGHT);
        assert_eq!(slot_at(size, Point::new(30.0, 80.0)), Some(0));
        assert_eq!(slot_at(size, Point::new(210.0, 80.0)), Some(1));
        assert_eq!(slot_at(size, Point::new(400.0, 150.0)), Some(2));
        assert_eq!(
            slot_at(size, Point::new(400.0, 190.0)),
            None,
            "below the labels"
        );
    }

    fn door(open: bool, online: bool) -> Door {
        Door {
            name: "Sam".into(),
            color: ORANGE,
            open,
            online,
            boarded: false,
            status: String::new(),
            status_color: muted(),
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
