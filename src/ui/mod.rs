//! The Pokey window, built with iced.
//!
//! Runs as an iced *daemon*: closing the window keeps Pokey running in the
//! tray, which can open it again. Without a tray, closing the window quits.

mod proxy;

use std::{collections::HashMap, sync::Mutex};

use iced::{
    Alignment, Border, Element, Event, Font, Length, Subscription, Task, Theme, event,
    font::Weight,
    futures::{StreamExt, stream},
    theme::Palette,
    widget::{button, column, container, row, scrollable, space, text, text_input, toggler},
    window,
};
use tokio::sync::{mpsc, watch};

use crate::{
    app::{AppState, Command, FriendState, Pairing, ProxyEvent},
    config::{Color, Edge, Profile},
};

/// Channels between the window and the running app.
pub struct Handles {
    pub commands: mpsc::UnboundedSender<Command>,
    pub state: watch::Receiver<AppState>,
    /// Requests (from the tray) to show the window.
    pub open_window: mpsc::UnboundedReceiver<()>,
    /// My friend's lent windows, to show in proxy windows.
    pub proxies: mpsc::UnboundedReceiver<ProxyEvent>,
    /// Whether a tray icon can bring the window back after it is closed.
    pub has_tray: bool,
    /// Start in the tray without opening the window.
    pub start_hidden: bool,
}

/// Runs the window loop on the current (main) thread until Pokey quits.
pub fn run(handles: Handles) -> iced::Result {
    let handles = Mutex::new(Some(handles));
    iced::daemon(
        move || {
            Ui::boot(
                handles
                    .lock()
                    .expect("ui handles")
                    .take()
                    .expect("ui boots once"),
            )
        },
        Ui::update,
        Ui::view,
    )
    .title(Ui::title)
    .theme(|_: &Ui, _| theme())
    .subscription(Ui::subscription)
    .run()
}

const BACKGROUND: iced::Color = rgb(0x14, 0x12, 0x18);
const CARD: iced::Color = rgb(0x1e, 0x1b, 0x23);
const CARD_BORDER: iced::Color = rgb(0x2d, 0x29, 0x33);
const TEXT: iced::Color = rgb(0xf3, 0xef, 0xe8);
const MUTED: iced::Color = rgb(0x9a, 0x94, 0xa3);
const ORANGE: iced::Color = rgb(0xff, 0x6b, 0x1a);
const GREEN: iced::Color = rgb(0x3d, 0xd6, 0x8c);
const YELLOW: iced::Color = rgb(0xf5, 0xc5, 0x42);
const RED: iced::Color = rgb(0xff, 0x5c, 0x5c);

const BOLD: Font = Font {
    weight: Weight::Bold,
    ..Font::DEFAULT
};

/// Colors offered for "your color".
const SWATCHES: [Color; 8] = [
    Color::DEFAULT,
    Color {
        r: 0xe5,
        g: 0x48,
        b: 0x4d,
    },
    Color {
        r: 0xe9,
        g: 0x3d,
        b: 0x82,
    },
    Color {
        r: 0x8e,
        g: 0x4e,
        b: 0xc6,
    },
    Color {
        r: 0x3e,
        g: 0x63,
        b: 0xdd,
    },
    Color {
        r: 0x00,
        g: 0xa2,
        b: 0xc7,
    },
    Color {
        r: 0x30,
        g: 0xa4,
        b: 0x6c,
    },
    Color {
        r: 0xf5,
        g: 0xd9,
        b: 0x0a,
    },
];

const fn rgb(r: u8, g: u8, b: u8) -> iced::Color {
    iced::Color::from_rgb8(r, g, b)
}

fn to_iced(c: Color) -> iced::Color {
    iced::Color::from_rgb8(c.r, c.g, c.b)
}

fn theme() -> Theme {
    Theme::custom(
        "Pokey",
        Palette {
            background: BACKGROUND,
            text: TEXT,
            primary: ORANGE,
            success: GREEN,
            warning: YELLOW,
            danger: RED,
        },
    )
}

struct Ui {
    commands: mpsc::UnboundedSender<Command>,
    state: AppState,
    window: Option<window::Id>,
    has_tray: bool,
    /// The name field, saved on Enter or with the Save button.
    name: String,
    /// The "enter their code" field.
    code: String,
    /// Where the friend will sit, chosen before getting a code.
    pair_edge: Edge,
    confirm_forget: bool,
    /// Proxy windows of my friend's lent windows.
    proxies: HashMap<window::Id, proxy::Proxy>,
    /// Lent window id to its proxy window.
    proxy_windows: HashMap<u32, window::Id>,
}

#[derive(Debug, Clone)]
enum Message {
    State(AppState),
    ReturnLent,
    Proxy(ProxyEvent),
    Event(window::Id, Event),
    CoreStopped,
    OpenWindow,
    WindowOpened,
    WindowClosed(window::Id),
    ToggleDoor,
    KeepDoorOpen(bool),
    AutoUpdate(bool),
    Effects(bool),
    NameChanged(String),
    SaveName,
    ColorPicked(Color),
    EdgePicked(Edge),
    PairEdgePicked(Edge),
    GetCode,
    CodeChanged(String),
    Join,
    CancelPairing,
    Forget,
    ConfirmForget(bool),
    CopyCode(String),
}

impl Ui {
    fn boot(handles: Handles) -> (Ui, Task<Message>) {
        let state = handles.state.borrow().clone();
        let ui = Ui {
            commands: handles.commands,
            name: state.me.name.clone(),
            state,
            window: None,
            has_tray: handles.has_tray,
            code: String::new(),
            pair_edge: Edge::Right,
            confirm_forget: false,
            proxies: HashMap::new(),
            proxy_windows: HashMap::new(),
        };

        let states = stream::unfold(handles.state, |mut state| async move {
            state.changed().await.ok()?;
            let next = state.borrow_and_update().clone();
            Some((Message::State(next), state))
        })
        .chain(stream::once(async { Message::CoreStopped }));
        let opens = stream::unfold(handles.open_window, |mut opens| async move {
            opens.recv().await.map(|()| (Message::OpenWindow, opens))
        });

        let lent = stream::unfold(handles.proxies, |mut proxies| async move {
            proxies
                .recv()
                .await
                .map(|event| (Message::Proxy(event), proxies))
        });

        let mut tasks = vec![
            Task::run(states, |m| m),
            Task::run(opens, |m| m),
            Task::run(lent, |m| m),
        ];
        if !handles.start_hidden {
            tasks.push(Task::done(Message::OpenWindow));
        }
        (ui, Task::batch(tasks))
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::State(state) => {
                if state.me.name != self.state.me.name {
                    self.name = state.me.name.clone();
                }
                if state.friend.is_none() {
                    self.confirm_forget = false;
                } else {
                    self.code.clear();
                }
                self.state = state;
            }
            Message::CoreStopped => return iced::exit(),
            Message::OpenWindow => {
                if let Some(id) = self.window {
                    return window::gain_focus(id);
                }
                let (id, open) = window::open(window_settings());
                self.window = Some(id);
                return open.map(|_| Message::WindowOpened);
            }
            Message::WindowOpened => {}
            Message::Proxy(event) => return self.on_proxy(event),
            Message::Event(window, event) => {
                if let Some(proxy) = self.proxies.get_mut(&window) {
                    for command in proxy.on_event(&event) {
                        let _ = self.commands.send(command);
                    }
                }
            }
            Message::WindowClosed(id) => {
                if let Some(proxy) = self.proxies.remove(&id) {
                    self.proxy_windows.remove(&proxy.id);
                    self.send(Command::BorrowedClosed { id: proxy.id });
                } else if self.window == Some(id) {
                    self.window = None;
                    if !self.has_tray {
                        self.send(Command::Quit);
                    }
                }
            }
            Message::ToggleDoor => self.send(Command::SetDoor(!self.state.door_open)),
            Message::KeepDoorOpen(keep) => self.send(Command::SetKeepDoorOpen(keep)),
            Message::AutoUpdate(on) => self.send(Command::SetAutoUpdate(on)),
            Message::Effects(on) => self.send(Command::SetEffects(on)),
            Message::NameChanged(name) => self.name = name,
            Message::SaveName => {
                let name = self.name.trim();
                if !name.is_empty() && name != self.state.me.name {
                    self.send(Command::SetProfile(Profile {
                        name: name.to_string(),
                        color: self.state.me.color,
                    }));
                }
            }
            Message::ColorPicked(color) => self.send(Command::SetProfile(Profile {
                name: self.state.me.name.clone(),
                color,
            })),
            Message::EdgePicked(edge) => self.send(Command::SetEdge(edge)),
            Message::PairEdgePicked(edge) => self.pair_edge = edge,
            Message::GetCode => self.send(Command::StartPairing {
                edge: self.pair_edge,
            }),
            Message::CodeChanged(code) => self.code = code,
            Message::Join => {
                let code = self.code.trim();
                if !code.is_empty() {
                    self.send(Command::JoinPairing {
                        code: code.to_string(),
                    });
                }
            }
            Message::CancelPairing => self.send(Command::CancelPairing),
            Message::Forget => self.confirm_forget = true,
            Message::ReturnLent => self.send(Command::ReturnLent),
            Message::ConfirmForget(yes) => {
                self.confirm_forget = false;
                if yes {
                    self.send(Command::ForgetFriend);
                }
            }
            Message::CopyCode(code) => return iced::clipboard::write(code),
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            window::close_events().map(Message::WindowClosed),
            event::listen_with(|event, _status, window| match event {
                Event::Mouse(_) | Event::Keyboard(_) | Event::Window(window::Event::Resized(_)) => {
                    Some(Message::Event(window, event))
                }
                _ => None,
            }),
        ])
    }

    fn title(&self, window: window::Id) -> String {
        match self.proxies.get(&window) {
            Some(proxy) => proxy.title(),
            None => String::from("Pokey"),
        }
    }

    fn on_proxy(&mut self, event: ProxyEvent) -> Task<Message> {
        match event {
            ProxyEvent::Open {
                id,
                title,
                size,
                owner,
                color,
            } => {
                let proxy = proxy::Proxy::new(id, title, owner, color, size);
                let (window, open) = window::open(proxy.settings());
                self.proxies.insert(window, proxy);
                self.proxy_windows.insert(id, window);
                open.map(|_| Message::WindowOpened)
            }
            ProxyEvent::Frame { id, jpeg } => {
                if let Some(proxy) = self
                    .proxy_windows
                    .get(&id)
                    .and_then(|window| self.proxies.get_mut(window))
                {
                    proxy.show(&jpeg);
                    self.send(Command::BorrowedFrameShown { id });
                }
                Task::none()
            }
            ProxyEvent::Close { id } => match self.proxy_windows.remove(&id) {
                Some(window) => {
                    self.proxies.remove(&window);
                    window::close(window)
                }
                None => Task::none(),
            },
        }
    }

    fn view(&self, window: window::Id) -> Element<'_, Message> {
        if let Some(proxy) = self.proxies.get(&window) {
            return proxy.view();
        }
        let friend_card = match &self.state.friend {
            Some(friend) => self.friend_card(friend),
            None => self.pairing_card(),
        };
        let content = column![header(), self.door_card(), friend_card, self.me_card()]
            .spacing(16)
            .padding(24)
            .max_width(560);
        scrollable(container(content).center_x(Length::Fill)).into()
    }

    fn door_card(&self) -> Element<'_, Message> {
        let open = self.state.door_open;
        let visitor = self
            .state
            .friend
            .as_ref()
            .map_or_else(|| "Your friend".to_string(), |f| f.name.clone());
        let (title, detail) = if open {
            ("Door open", format!("{visitor} can visit your computer."))
        } else {
            ("Door closed", "Nobody can visit your computer.".to_string())
        };

        let toggle = button(
            text(if open {
                "Close the door"
            } else {
                "Open the door"
            })
            .size(16)
            .width(Length::Fill)
            .center(),
        )
        .padding([12, 20])
        .width(Length::Fill)
        .style(if open {
            secondary_button
        } else {
            primary_button
        })
        .on_press(Message::ToggleDoor);

        let keep = toggler(self.state.keep_door_open)
            .label("Keep the door as I leave it when Pokey restarts")
            .text_size(14)
            .on_toggle(Message::KeepDoorOpen);

        let mut body = column![
            row![
                door_badge(open),
                column![
                    text(title).size(22).font(BOLD),
                    text(detail).size(14).color(MUTED)
                ]
                .spacing(2)
            ]
            .spacing(16)
            .align_y(Alignment::Center),
            toggle,
            keep,
        ]
        .spacing(16);
        if self.state.keep_door_open {
            body = body.push(
                text(format!(
                    "{visitor} can visit even while you're away from your computer."
                ))
                .size(13)
                .color(YELLOW),
            );
        }
        card(body)
    }

    fn friend_card<'a>(&'a self, friend: &'a FriendState) -> Element<'a, Message> {
        let status = if self.state.visiting {
            pill("Visiting", ORANGE)
        } else if friend.connected {
            pill("Connected", GREEN)
        } else {
            pill("Offline", MUTED)
        };
        let detail = if let Some(theirs) = friend.mismatch {
            if theirs < crate::protocol::PROTOCOL_VERSION {
                format!(
                    "{} runs an older Pokey. They need to update: run the install command again.",
                    friend.name
                )
            } else {
                format!(
                    "{} runs a newer Pokey. Update yours: run the install command again, or wait for the automatic update.",
                    friend.name
                )
            }
        } else if self.state.flicked {
            format!(
                "{} flicked you out! You can visit again in a few seconds.",
                friend.name
            )
        } else if self.state.visiting {
            format!(
                "You're on {}'s screen. Ctrl+Alt+Q brings you back.",
                friend.name
            )
        } else if friend.connected && friend.door_open {
            format!(
                "Their door is open: move your cursor past the {} edge to visit.",
                friend.edge
            )
        } else if friend.connected {
            "Their door is closed.".to_string()
        } else {
            format!("Waiting for {} to start Pokey.", friend.name)
        };
        let lent: Element<'_, Message> = if self.state.lending > 0 {
            row![
                text(match self.state.lending {
                    1 => format!("1 of your windows is on {}'s screen.", friend.name),
                    n => format!("{n} of your windows are on {}'s screen.", friend.name),
                })
                .size(14),
                space().width(Length::Fill),
                button(text("Bring back").size(13))
                    .style(secondary_button)
                    .on_press(Message::ReturnLent),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        } else if friend.connected && friend.door_open {
            text("Ctrl+Alt+S lends the window you're using.")
                .size(13)
                .color(MUTED)
                .into()
        } else {
            space().height(0).into()
        };
        let visitor: Element<'_, Message> = if self.state.visitor_here {
            row![
                dot(to_iced(friend.color), 10.0),
                text(format!(
                    "{} is on your screen. Ctrl+Alt+Q flicks them out.",
                    friend.name
                ))
                .size(14)
                .color(to_iced(friend.color)),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        } else {
            space().height(0).into()
        };

        let forget: Element<'_, Message> = if self.confirm_forget {
            column![
                text(format!(
                    "Forget {}? You'll need a new code to pair again.",
                    friend.name
                ))
                .size(13)
                .color(MUTED),
                row![
                    button(text("Forget").size(14))
                        .style(danger_button)
                        .on_press(Message::ConfirmForget(true)),
                    button(text("Keep").size(14))
                        .style(secondary_button)
                        .on_press(Message::ConfirmForget(false)),
                ]
                .spacing(8),
            ]
            .spacing(8)
            .into()
        } else {
            button(text("Forget friend").size(13).color(MUTED))
                .padding(0)
                .style(button::text)
                .on_press(Message::Forget)
                .into()
        };

        card(
            column![
                section_title("Your friend"),
                row![
                    dot(to_iced(friend.color), 14.0),
                    text(&friend.name).size(22).font(BOLD),
                    space().width(Length::Fill),
                    status,
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                text(detail).size(14).color(MUTED),
                visitor,
                lent,
                text(format!("{} sits on your", friend.name)).size(14),
                edge_picker(friend.edge, Message::EdgePicked),
                forget,
            ]
            .spacing(12),
        )
    }

    fn pairing_card(&self) -> Element<'_, Message> {
        let cancel = button(text("Cancel").size(14))
            .style(secondary_button)
            .on_press(Message::CancelPairing);

        let body = match &self.state.pairing {
            Pairing::Contacting => column![
                section_title("Pair with a friend"),
                text("Contacting the pairing server…").size(15),
                cancel,
            ],
            Pairing::Joining => column![
                section_title("Pair with a friend"),
                text("Pairing…").size(15),
                cancel,
            ],
            Pairing::ShowingCode(code) => column![
                section_title("Your code"),
                container(text(code).size(30).font(Font::MONOSPACE).color(ORANGE))
                    .padding(18)
                    .center_x(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(BACKGROUND.into()),
                        border: Border {
                            color: CARD_BORDER,
                            width: 1.0,
                            radius: 12.0.into(),
                        },
                        ..Default::default()
                    }),
                text("Tell your friend to type this code into their Pokey.").size(14),
                text("Waiting for your friend…").size(13).color(MUTED),
                row![
                    button(text("Copy code").size(14))
                        .style(primary_button)
                        .on_press(Message::CopyCode(code.clone())),
                    cancel,
                ]
                .spacing(8),
            ],
            Pairing::Idle | Pairing::Failed(_) => {
                let join = button(text("Join").size(15))
                    .padding([10, 18])
                    .style(primary_button)
                    .on_press_maybe((!self.code.trim().is_empty()).then_some(Message::Join));
                let mut body = column![
                    section_title("Pair with a friend"),
                    text("One of you gets a code, the other types it in. You only do this once.")
                        .size(14)
                        .color(MUTED),
                    text("Your friend sits on your").size(14),
                    edge_picker(self.pair_edge, Message::PairEdgePicked),
                    button(text("Get a code").size(15).width(Length::Fill).center())
                        .padding([12, 20])
                        .width(Length::Fill)
                        .style(primary_button)
                        .on_press(Message::GetCode),
                    row![line(), text("or").size(13).color(MUTED), line()]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    row![
                        text_input("Their code, like 7-guitar-ocean", &self.code)
                            .on_input(Message::CodeChanged)
                            .on_submit(Message::Join)
                            .padding(10)
                            .size(15)
                            .style(input_style),
                        join,
                    ]
                    .spacing(8),
                ];
                if let Pairing::Failed(error) = &self.state.pairing {
                    body = body.push(text(error).size(13).color(RED));
                }
                body
            }
        };
        card(body.spacing(12))
    }

    fn me_card(&self) -> Element<'_, Message> {
        let changed = !self.name.trim().is_empty() && self.name.trim() != self.state.me.name;
        let mut name_row = row![
            text_input("Your name", &self.name)
                .on_input(Message::NameChanged)
                .on_submit(Message::SaveName)
                .padding(10)
                .size(15)
                .style(input_style)
        ]
        .spacing(8);
        if changed {
            name_row = name_row.push(
                button(text("Save").size(15))
                    .padding([10, 18])
                    .style(primary_button)
                    .on_press(Message::SaveName),
            );
        }

        let swatches = SWATCHES.iter().fold(row![].spacing(8), |swatches, &color| {
            swatches.push(swatch(color, color == self.state.me.color))
        });

        card(
            column![
                section_title("You"),
                text("Name").size(13).color(MUTED),
                name_row,
                text("Color").size(13).color(MUTED),
                swatches,
                text("Your cursor and the windows you lend show up in this color on your friend's screen.")
                    .size(12)
                    .color(MUTED),
                toggler(self.state.effects)
                    .label("Allow effects")
                    .text_size(14)
                    .on_toggle(Message::Effects),
                text("A visitor can press Ctrl+Alt+G for a gun: clicks shoot holes in your screen, with a bang. Off: their shots do nothing here.")
                    .size(12)
                    .color(MUTED),
                toggler(self.state.auto_update)
                    .label(format!(
                        "Update automatically (Pokey {})",
                        crate::update::CURRENT
                    ))
                    .text_size(14)
                    .on_toggle(Message::AutoUpdate),
                text("New versions install in the background and Pokey restarts into them when nothing is going on. You and your friend need the same version.")
                    .size(12)
                    .color(MUTED),
            ]
            .spacing(10),
        )
    }
}

fn window_settings() -> window::Settings {
    #[allow(unused_mut)]
    let mut settings = window::Settings {
        size: iced::Size::new(480.0, 760.0),
        min_size: Some(iced::Size::new(380.0, 480.0)),
        icon: logo(),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    {
        settings.platform_specific.application_id = "pokey".into();
    }
    settings
}

fn logo() -> Option<window::Icon> {
    window::icon::from_rgba(
        crate::icon::rgba(false),
        crate::icon::SIZE,
        crate::icon::SIZE,
    )
    .ok()
}

fn header<'a>() -> Element<'a, Message> {
    column![
        row![dot(ORANGE, 16.0), text("Pokey").size(30).font(BOLD)]
            .spacing(10)
            .align_y(Alignment::Center),
        text("Two friends, two computers, one shared desktop.")
            .size(14)
            .color(MUTED),
    ]
    .spacing(4)
    .padding([8, 4])
    .into()
}

fn card<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(20)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(CARD.into()),
            border: Border {
                color: CARD_BORDER,
                width: 1.0,
                radius: 16.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn section_title<'a>(title: &'a str) -> Element<'a, Message> {
    text(title.to_uppercase())
        .size(12)
        .font(BOLD)
        .color(MUTED)
        .into()
}

fn dot<'a>(color: iced::Color, size: f32) -> Element<'a, Message> {
    container(space())
        .width(size)
        .height(size)
        .style(move |_| container::Style {
            background: Some(color.into()),
            border: Border {
                radius: (size / 2.0).into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

fn door_badge<'a>(open: bool) -> Element<'a, Message> {
    container(space())
        .width(44)
        .height(44)
        .style(move |_| container::Style {
            background: open.then_some(ORANGE.into()),
            border: Border {
                color: if open { ORANGE } else { MUTED },
                width: if open { 0.0 } else { 4.0 },
                radius: 22.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn pill<'a>(label: &'a str, color: iced::Color) -> Element<'a, Message> {
    container(text(label).size(12).font(BOLD).color(color))
        .padding([4, 10])
        .style(move |_| container::Style {
            background: Some(iced::Color { a: 0.15, ..color }.into()),
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

fn line<'a>() -> Element<'a, Message> {
    container(space())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(CARD_BORDER.into()),
            ..Default::default()
        })
        .into()
}

fn edge_picker<'a>(selected: Edge, on_pick: fn(Edge) -> Message) -> Element<'a, Message> {
    let options = [
        (Edge::Left, "← Left"),
        (Edge::Top, "↑ Top"),
        (Edge::Bottom, "↓ Bottom"),
        (Edge::Right, "Right →"),
    ];
    options
        .into_iter()
        .fold(row![].spacing(6), |picker, (edge, label)| {
            picker.push(
                button(text(label).size(13).width(Length::Fill).center())
                    .padding([8, 4])
                    .width(Length::Fill)
                    .style(if edge == selected {
                        primary_button
                    } else {
                        secondary_button
                    })
                    .on_press(on_pick(edge)),
            )
        })
        .into()
}

fn swatch<'a>(color: Color, selected: bool) -> Element<'a, Message> {
    let fill = to_iced(color);
    button(space().width(28).height(28))
        .padding(0)
        .style(move |_, status| button::Style {
            background: Some(
                if matches!(status, button::Status::Hovered) {
                    iced::Color { a: 0.8, ..fill }
                } else {
                    fill
                }
                .into(),
            ),
            border: Border {
                color: TEXT,
                width: if selected { 3.0 } else { 0.0 },
                radius: 14.0.into(),
            },
            ..Default::default()
        })
        .on_press(Message::ColorPicked(color))
        .into()
}

fn rounded(style: button::Style) -> button::Style {
    button::Style {
        border: Border {
            radius: 10.0.into(),
            ..style.border
        },
        ..style
    }
}

fn primary_button(theme: &Theme, status: button::Status) -> button::Style {
    rounded(button::primary(theme, status))
}

fn secondary_button(theme: &Theme, status: button::Status) -> button::Style {
    let base = button::Style {
        background: Some(
            match status {
                button::Status::Hovered | button::Status::Pressed => CARD_BORDER,
                _ => BACKGROUND,
            }
            .into(),
        ),
        text_color: TEXT,
        border: Border {
            color: CARD_BORDER,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..button::secondary(theme, status)
    };
    rounded(base)
}

fn danger_button(theme: &Theme, status: button::Status) -> button::Style {
    rounded(button::danger(theme, status))
}

fn input_style(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let base = text_input::default(theme, status);
    text_input::Style {
        background: BACKGROUND.into(),
        border: Border {
            color: match status {
                text_input::Status::Focused { .. } => ORANGE,
                _ => CARD_BORDER,
            },
            width: 1.0,
            radius: 10.0.into(),
        },
        placeholder: MUTED,
        ..base
    }
}
