//! The row as a street: everyone's front door side by side, in their color.
//! An open door is lit and spills light onto the pavement; a closed one is
//! shut with a knob; a neighbor I keep out is boarded up; an empty seat is a
//! dashed doorway to pair someone into. The path to a neighbor lights up
//! when my cursor can cross to them.

use iced::{
    Point, Rectangle, Renderer, Size, Theme, Vector, alignment, border, mouse,
    widget::canvas::{
        self, Action, Event, Frame, Geometry, LineDash, Path, Stroke, Text, gradient,
    },
};

use super::{BOLD, CARD_BORDER, MUTED, Message, ORANGE, PORCH, SANS, TEXT};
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

    fn draw_door(&self, frame: &mut Frame, cx: f32, door: &Door, me: bool, hovered: bool) {
        let narrow = frame.width() < NARROW;
        let size = door_size(me);
        let top_left = Point::new(cx - size.width / 2.0, GROUND - size.height);
        let shape = doorway(top_left, size);
        let frame_shape = doorway(
            Point::new(top_left.x - 5.0, top_left.y - 5.0),
            Size::new(size.width + 10.0, size.height + 5.0),
        );
        let fade = if door.online { 1.0 } else { 0.35 };

        if door.open {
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
                    .add_stop(0.0, alpha(PORCH, 0.42 * fade))
                    .add_stop(1.0, alpha(PORCH, 0.0));
            frame.fill(&spill, light);
        }
        frame.fill(&frame_shape, alpha(CARD_BORDER, fade));

        if door.open {
            frame.fill(&shape, alpha(PORCH, 0.92 * fade));
            // The door itself, swung in on its hinge.
            let w = size.width * 0.3;
            let panel = Path::new(|p| {
                p.move_to(Point::new(top_left.x, top_left.y + size.height * 0.3));
                p.line_to(Point::new(top_left.x + w, top_left.y + size.height * 0.22));
                p.line_to(Point::new(top_left.x + w, GROUND - size.height * 0.06));
                p.line_to(Point::new(top_left.x, GROUND));
                p.close();
            });
            frame.fill(&panel, alpha(shade(door.color, 0.8), fade));
        } else {
            frame.fill(&shape, alpha(door.color, fade));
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
                        .with_color(alpha(shade(door.color, 0.7), fade))
                        .with_width(2.0),
                );
            }
            let knob = Path::circle(
                Point::new(
                    top_left.x + size.width * 0.8,
                    top_left.y + size.height * 0.58,
                ),
                if me { 4.0 } else { 3.2 },
            );
            frame.fill(&knob, alpha(TEXT, 0.9 * fade));
        }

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
                    frame.fill(&plank, iced::Color::from_rgb8(0x9b, 0x76, 0x52));
                    frame.stroke(
                        &plank,
                        Stroke::default()
                            .with_color(iced::Color::from_rgb8(0x6e, 0x52, 0x37))
                            .with_width(1.5),
                    );
                });
            }
        }

        if hovered {
            frame.stroke(
                &frame_shape,
                Stroke::default()
                    .with_color(alpha(TEXT, 0.55))
                    .with_width(1.5),
            );
        }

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
            color: if door.online { TEXT } else { MUTED },
            size: 15.0.into(),
            font: BOLD,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
        frame.fill_text(Text {
            content: door.status.clone(),
            position: Point::new(cx, GROUND + 51.0),
            color: door.status_color,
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
        let color = if adding {
            ORANGE
        } else if hovered {
            TEXT
        } else {
            CARD_BORDER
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
            color: if adding || hovered { TEXT } else { MUTED },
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
            color: MUTED,
            size: 12.0.into(),
            font: SANS,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });
    }

    /// The pavement, and the path to each neighbor (lit when I can cross).
    fn draw_ground(&self, frame: &mut Frame, width: f32) {
        frame.fill_rectangle(
            Point::new(0.0, GROUND),
            Size::new(width, 3.0),
            alpha(CARD_BORDER, 0.9),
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
                    ..Stroke::default().with_color(PORCH).with_width(3.0)
                },
            );
        }
    }
}

impl canvas::Program<Message> for Street {
    type State = ();

    fn update(
        &self,
        _state: &mut (),
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event else {
            // Hover changes the drawing.
            return matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. }))
                .then(Action::request_redraw);
        };
        let point = cursor.position_in(bounds)?;
        let slot = slot_at(bounds.size(), point)?;
        let edge = Self::edge(slot);
        let message = match self.seat(slot)? {
            Seat::Empty { .. } => Message::AddFriend(edge),
            Seat::Door(_) => Message::SelectSeat(edge),
        };
        Some(Action::publish(message).and_capture())
    }

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let hovered = cursor
            .position_in(bounds)
            .and_then(|p| slot_at(bounds.size(), p));
        self.draw_ground(&mut frame, bounds.width);
        for slot in [0, 2] {
            let cx = center(bounds.size(), slot);
            let hover = hovered == Some(slot);
            match self.seat(slot) {
                Some(Seat::Empty { adding }) => {
                    self.draw_empty(&mut frame, cx, Self::edge(slot), *adding, hover);
                }
                Some(Seat::Door(door)) => {
                    self.draw_door(&mut frame, cx, door, false, hover);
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
        self.draw_door(&mut frame, center(bounds.size(), 1), &self.me, true, false);
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &(),
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match cursor
            .position_in(bounds)
            .and_then(|p| slot_at(bounds.size(), p))
        {
            Some(0 | 2) => mouse::Interaction::Pointer,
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

    #[test]
    fn long_names_are_cut_to_fit() {
        assert_eq!(fit("Sam", 12), "Sam");
        assert_eq!(fit("Bartholomew the Third", 12), "Bartholomew…");
    }
}
