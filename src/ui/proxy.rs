//! Proxy windows: my friend's lent windows, shown on my screen as ordinary
//! windows that my window manager places, sizes and focuses like any other.
//! Input on them goes back to the real window at my friend's.

use iced::{
    Alignment, Border, ContentFit, Element, Event, Length, Point, Size, keyboard, mouse,
    widget::{button, center, column, container, image, row, space, text},
    window,
};

use super::{Message, background, card, muted, secondary_button, text_color, to_iced};
use crate::{
    app::Command,
    config::{Color, Edge},
    keys,
    protocol::{Input, Peer},
    visit::video::VideoDecoder,
};

/// The frame around the picture, in the owner's color.
const BORDER: f32 = 3.0;
/// The bar above the picture: pass the window on, or give it back.
const BAR: f32 = 32.0;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

pub struct Proxy {
    pub id: u32,
    title: String,
    owner: String,
    color: Color,
    /// Whoever lent it to me.
    from: Peer,
    /// The latest picture and its size in pixels.
    frame: Option<(image::Handle, u32, u32)>,
    /// Turns the window's video back into pictures (made at the first
    /// frame).
    decoder: Option<VideoDecoder>,
    /// The window's size.
    size: Size,
    cursor: Option<Point>,
    /// Where on the picture the pointer last was (fractions).
    last_at: (f64, f64),
    buttons: Vec<u32>,
    /// Keys held down in this window.
    keys: Vec<u32>,
    /// The picture area size last reported to the owner.
    reported: Option<(u32, u32)>,
}

impl Proxy {
    pub fn new(
        id: u32,
        title: String,
        owner: String,
        color: Color,
        size: (u32, u32),
        from: Peer,
    ) -> Self {
        Proxy {
            id,
            title,
            owner,
            color,
            from,
            frame: None,
            decoder: None,
            size: outer(size),
            cursor: None,
            last_at: (0.5, 0.5),
            buttons: Vec::new(),
            keys: Vec::new(),
            reported: Some(size),
        }
    }

    pub fn settings(&self) -> window::Settings {
        #[allow(unused_mut)]
        let mut settings = window::Settings {
            size: self.size,
            min_size: Some(Size::new(160.0, 120.0)),
            icon: super::logo(),
            ..Default::default()
        };
        #[cfg(target_os = "linux")]
        {
            settings.platform_specific.application_id = "pokey-lent".into();
        }
        settings
    }

    pub fn title(&self) -> String {
        format!("{} (lent by {})", self.title, self.owner)
    }

    /// Shows the next frame of the window's video; `false` if there's no
    /// picture from it (yet).
    pub fn show(&mut self, video: &[u8]) -> bool {
        if self.decoder.is_none() {
            match VideoDecoder::new() {
                Ok(decoder) => self.decoder = Some(decoder),
                Err(e) => {
                    tracing::warn!("cannot show a lent window: {e:#}");
                    return false;
                }
            }
        }
        let decoder = self.decoder.as_mut().expect("made above");
        match decoder.decode(video) {
            Ok(None) => false,
            Ok(Some(frame)) => {
                let mut rgba = Vec::with_capacity(frame.rgb.len() / 3 * 4);
                for pixel in frame.rgb.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                }
                let handle = image::Handle::from_rgba(frame.width, frame.height, rgba);
                self.frame = Some((handle, frame.width, frame.height));
                true
            }
            Err(e) => {
                tracing::debug!("lent window frame skipped: {e:#}");
                false
            }
        }
    }

    /// The window: a bar to pass it on (to the open neighbors named) or
    /// give it back, over the picture.
    pub fn view<'a>(
        &'a self,
        left: Option<(Peer, &'a str)>,
        right: Option<(Peer, &'a str)>,
    ) -> Element<'a, Message> {
        let side = |edge: Edge, next: Option<(Peer, &'a str)>| -> Element<'a, Message> {
            let label = if next.is_some_and(|(peer, _)| peer == self.from) {
                "Give back".to_string()
            } else if let Some((_, name)) = next {
                format!("Pass to {name}")
            } else {
                return space().into();
            };
            let label = match edge {
                Edge::Left => format!("← {label}"),
                _ => format!("{label} →"),
            };
            button(text(label).size(12))
                .padding([4, 10])
                .style(secondary_button)
                .on_press(Message::PassBorrowed {
                    id: self.id,
                    to: edge,
                })
                .into()
        };
        let bar = container(
            row![
                side(Edge::Left, left),
                space::horizontal(),
                text(format!("{} · {}", self.title, self.owner))
                    .size(12)
                    .color(muted()),
                space::horizontal(),
                side(Edge::Right, right),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([0, 6])
        .height(BAR)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(card().into()),
            text_color: Some(text_color()),
            ..Default::default()
        });
        let picture: Element<'a, Message> = match &self.frame {
            Some((handle, _, _)) => image(handle.clone())
                .content_fit(ContentFit::Contain)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            None => center(
                text(format!("Waiting for {}'s window…", self.owner))
                    .size(14)
                    .color(muted()),
            )
            .into(),
        };
        let color = to_iced(self.color);
        container(column![bar, picture])
            .padding(BORDER)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(background().into()),
                border: Border {
                    color,
                    width: BORDER,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    /// Turns an event on this window into what the owner's side should do.
    pub fn on_event(&mut self, event: &Event) -> Vec<Command> {
        let id = self.id;
        let input = |at: (f64, f64), input: Input| Command::BorrowedInput { id, at, input };
        match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                self.cursor = Some(*position);
                match self.at(*position) {
                    Some(at) if !self.buttons.is_empty() => {
                        self.last_at = at;
                        vec![input(at, Input::Motion { dx: 0.0, dy: 0.0 })]
                    }
                    Some(at) => {
                        self.last_at = at;
                        Vec::new()
                    }
                    None if !self.buttons.is_empty() => {
                        // Dragging past the picture: keep to its edge.
                        let at = self.at_clamped(*position);
                        self.last_at = at;
                        vec![input(at, Input::Motion { dx: 0.0, dy: 0.0 })]
                    }
                    None => Vec::new(),
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                self.cursor = None;
                Vec::new()
            }
            Event::Mouse(mouse::Event::ButtonPressed(button)) => {
                let (Some(code), Some(at)) =
                    (button_code(*button), self.cursor.and_then(|p| self.at(p)))
                else {
                    return Vec::new();
                };
                self.last_at = at;
                self.buttons.push(code);
                vec![input(
                    at,
                    Input::Button {
                        button: code,
                        pressed: true,
                    },
                )]
            }
            Event::Mouse(mouse::Event::ButtonReleased(button)) => {
                let Some(code) = button_code(*button) else {
                    return Vec::new();
                };
                let Some(index) = self.buttons.iter().position(|b| *b == code) else {
                    return Vec::new();
                };
                self.buttons.remove(index);
                vec![input(
                    self.last_at,
                    Input::Button {
                        button: code,
                        pressed: false,
                    },
                )]
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let Some(at) = self.cursor.and_then(|p| self.at(p)) else {
                    return Vec::new();
                };
                let (x, y, discrete) = match *delta {
                    mouse::ScrollDelta::Lines { x, y } => (x, y, true),
                    mouse::ScrollDelta::Pixels { x, y } => (x, y, false),
                };
                let mut commands = Vec::new();
                for (axis, value) in [(0u8, y), (1u8, x)] {
                    if value == 0.0 {
                        continue;
                    }
                    // Toolkits count scrolling up as positive; Pokey, like
                    // Wayland, counts down.
                    let scroll = if discrete {
                        Input::ScrollDiscrete {
                            axis,
                            value: (-value * 120.0).round() as i32,
                        }
                    } else {
                        Input::Scroll {
                            axis,
                            value: f64::from(-value),
                        }
                    };
                    commands.push(input(at, scroll));
                }
                commands
            }
            Event::Keyboard(keyboard::Event::KeyPressed { physical_key, .. }) => {
                let Some(down) = key(physical_key, true) else {
                    return Vec::new();
                };
                if let Input::Key { key, .. } = down
                    && !self.keys.contains(&key)
                {
                    self.keys.push(key);
                }
                vec![input(self.last_at, down)]
            }
            Event::Keyboard(keyboard::Event::KeyReleased { physical_key, .. }) => {
                let Some(up) = key(physical_key, false) else {
                    return Vec::new();
                };
                if let Input::Key { key, .. } = up {
                    self.keys.retain(|held| *held != key);
                }
                vec![input(self.last_at, up)]
            }
            Event::Window(window::Event::Focused) => {
                vec![Command::BorrowedFocus { id, focused: true }]
            }
            Event::Window(window::Event::Unfocused) => {
                // Releases go to the window in use from here on (Super+2
                // leaves with Super down): let go of everything now.
                let at = self.last_at;
                let mut commands: Vec<Command> = self
                    .keys
                    .drain(..)
                    .map(|key| {
                        input(
                            at,
                            Input::Key {
                                key,
                                pressed: false,
                            },
                        )
                    })
                    .collect();
                commands.push(Command::BorrowedFocus { id, focused: false });
                commands
            }
            Event::Window(window::Event::Resized(size)) => {
                self.size = *size;
                let inner = (
                    (size.width - 2.0 * BORDER).max(1.0).round() as u32,
                    (size.height - 2.0 * BORDER - BAR).max(1.0).round() as u32,
                );
                if self.reported == Some(inner) {
                    return Vec::new();
                }
                self.reported = Some(inner);
                vec![Command::BorrowedResize { id, size: inner }]
            }
            _ => Vec::new(),
        }
    }

    /// Where the picture is drawn: origin and size.
    fn picture(&self) -> Option<(Point, Size)> {
        let (_, w, h) = self.frame.as_ref()?;
        let area = Size::new(
            (self.size.width - 2.0 * BORDER).max(1.0),
            (self.size.height - 2.0 * BORDER - BAR).max(1.0),
        );
        let scale = (area.width / *w as f32).min(area.height / *h as f32);
        let drawn = Size::new(*w as f32 * scale, *h as f32 * scale);
        let origin = Point::new(
            BORDER + (area.width - drawn.width) / 2.0,
            BORDER + BAR + (area.height - drawn.height) / 2.0,
        );
        Some((origin, drawn))
    }

    /// The pointer as fractions of the picture, if it is over it.
    fn at(&self, position: Point) -> Option<(f64, f64)> {
        let (origin, drawn) = self.picture()?;
        let x = f64::from((position.x - origin.x) / drawn.width);
        let y = f64::from((position.y - origin.y) / drawn.height);
        ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x, y))
    }

    fn at_clamped(&self, position: Point) -> (f64, f64) {
        match self.picture() {
            Some((origin, drawn)) => (
                f64::from((position.x - origin.x) / drawn.width).clamp(0.0, 1.0),
                f64::from((position.y - origin.y) / drawn.height).clamp(0.0, 1.0),
            ),
            None => self.last_at,
        }
    }
}

/// The window size that shows a picture of `size`.
/// The proxy window around a lent window of `size`. Capped: the size comes
/// from the neighbor, and a window bigger than any screen helps nobody.
fn outer(size: (u32, u32)) -> Size {
    const MAX: (u32, u32) = (7680, 4320);
    Size::new(
        size.0.clamp(1, MAX.0) as f32 + 2.0 * BORDER,
        size.1.clamp(1, MAX.1) as f32 + 2.0 * BORDER + BAR,
    )
}

fn button_code(button: mouse::Button) -> Option<u32> {
    Some(match button {
        mouse::Button::Left => BTN_LEFT,
        mouse::Button::Right => BTN_RIGHT,
        mouse::Button::Middle => BTN_MIDDLE,
        mouse::Button::Back => BTN_SIDE,
        mouse::Button::Forward => BTN_EXTRA,
        mouse::Button::Other(_) => return None,
    })
}

fn key(physical: &keyboard::key::Physical, pressed: bool) -> Option<Input> {
    let keyboard::key::Physical::Code(code) = physical else {
        return None;
    };
    keys::evdev_from_code(*code).map(|key| Input::Key { key, pressed })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy_with_frame(window: Size, frame: (u32, u32)) -> Proxy {
        let mut proxy = Proxy::new(
            1,
            "Notes".into(),
            "Sam".into(),
            Color::DEFAULT,
            frame,
            Peer(2),
        );
        proxy.size = window;
        proxy.frame = Some((
            image::Handle::from_rgba(1, 1, vec![0u8; 4]),
            frame.0,
            frame.1,
        ));
        proxy
    }

    #[test]
    fn pointer_maps_to_fractions_of_a_letterboxed_picture() {
        // 806x438 window, 3 px border, 32 px bar: an 800x400 area showing a
        // 400x400 picture, centered (200 px bars left and right).
        let top = 3.0 + BAR;
        let proxy = proxy_with_frame(Size::new(806.0, 438.0), (400, 400));
        assert_eq!(proxy.at(Point::new(3.0 + 200.0, top)), Some((0.0, 0.0)));
        assert_eq!(
            proxy.at(Point::new(3.0 + 400.0, top + 200.0)),
            Some((0.5, 0.5))
        );
        assert_eq!(proxy.at(Point::new(100.0, 200.0)), None);
        // The bar isn't the picture.
        assert_eq!(proxy.at(Point::new(403.0, 10.0)), None);
        assert_eq!(proxy.at_clamped(Point::new(100.0, top + 200.0)), (0.0, 0.5));
    }

    #[test]
    fn clicks_carry_where_they_land_and_resizes_are_reported_once() {
        let mut proxy = proxy_with_frame(Size::new(806.0, 438.0), (800, 400));
        assert!(
            proxy
                .on_event(&Event::Mouse(mouse::Event::CursorMoved {
                    position: Point::new(403.0, 3.0 + BAR + 200.0)
                }))
                .is_empty()
        );
        let pressed = proxy.on_event(&Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        )));
        assert!(matches!(
            pressed.as_slice(),
            [Command::BorrowedInput {
                at: (0.5, 0.5),
                input: Input::Button {
                    button: BTN_LEFT,
                    pressed: true
                },
                ..
            }]
        ));
        let resized = Event::Window(window::Event::Resized(Size::new(646.0, 486.0 + BAR)));
        assert!(matches!(
            proxy.on_event(&resized).as_slice(),
            [Command::BorrowedResize {
                size: (640, 480),
                ..
            }]
        ));
        assert!(proxy.on_event(&resized).is_empty());
    }

    #[test]
    fn keys_held_when_the_window_loses_focus_are_released() {
        use keyboard::key::{Code, Key, Physical};
        let mut proxy = proxy_with_frame(Size::new(806.0, 438.0), (800, 400));
        let physical_key = Physical::Code(Code::SuperLeft);
        let Some(Input::Key { key: code, .. }) = key(&physical_key, true) else {
            panic!("Super has a key code");
        };
        let down = Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Unidentified,
            modified_key: Key::Unidentified,
            physical_key,
            location: keyboard::Location::Left,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        });
        assert_eq!(proxy.on_event(&down).len(), 1);
        let left = Event::Window(window::Event::Unfocused);
        let sent = proxy.on_event(&left);
        assert!(
            matches!(
                sent.as_slice(),
                [
                    Command::BorrowedInput {
                        input: Input::Key { key, pressed: false },
                        ..
                    },
                    Command::BorrowedFocus { focused: false, .. }
                ] if *key == code
            ),
            "{sent:?}"
        );
        // Once is enough.
        assert_eq!(proxy.on_event(&left).len(), 1);
    }
}
