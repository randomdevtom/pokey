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
    widget::{
        button, column, container, progress_bar, row, scrollable, space, text, text_input, toggler,
    },
    window,
};
use tokio::sync::{mpsc, watch};

use crate::{
    app::{AppState, Command, FriendState, Pairing, ProxyEvent},
    config::{Color, Edge, Profile},
    files::{Direction, Outcome, size_text},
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
    /// The empty seat being filled: shows the pairing card for that side.
    adding: Option<Edge>,
    /// The neighbor whose details show.
    selected: Option<Edge>,
    /// Asking "forget them?" about the neighbor behind that edge.
    confirm_forget: Option<Edge>,
    /// Proxy windows of my friend's lent windows.
    proxies: HashMap<window::Id, proxy::Proxy>,
    /// Lent window id to its proxy window.
    proxy_windows: HashMap<u32, window::Id>,
    /// A file dropped on the window, waiting for "send it to whom?".
    dropped: Option<std::path::PathBuf>,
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
    StartAtLogin(bool),
    Effects(bool),
    NameChanged(String),
    SaveName,
    ColorPicked(Color),
    SelectSeat(Edge),
    AddFriend(Edge),
    CloseAdd,
    MoveFriend {
        from: Edge,
        to: Edge,
    },
    GetCode,
    CodeChanged(String),
    Join,
    CancelPairing,
    Forget(Edge),
    ConfirmForget(bool),
    CopyCode(String),
    /// A proxy's bar: hand the window on (or back).
    PassBorrowed {
        id: u32,
        to: Edge,
    },
    SendDropped(Edge),
    ForgetDropped,
    /// Closing the window without a tray: minimize instead.
    CloseRequested(window::Id),
    QuitPokey,
    PickFile,
    Picked(Option<std::path::PathBuf>),
    SetBlocked {
        edge: Edge,
        blocked: bool,
    },
    AcceptFile(u32),
    DeclineFile(u32),
    PassFile {
        id: u32,
        to: Edge,
    },
    CancelFile(u32),
    ShowFile(std::path::PathBuf),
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
            adding: None,
            selected: None,
            confirm_forget: None,
            proxies: HashMap::new(),
            proxy_windows: HashMap::new(),
            dropped: None,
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
                // A pairing finished: show who joined, close the pairing card.
                let new_friend = state
                    .friends
                    .iter()
                    .find(|f| {
                        !self
                            .state
                            .friends
                            .iter()
                            .any(|old| old.name == f.name && old.edge == f.edge)
                    })
                    .map(|f| f.edge);
                let paired = matches!(
                    self.state.pairing,
                    Pairing::ShowingCode(_) | Pairing::Joining | Pairing::Contacting
                ) && state.pairing == Pairing::Idle;
                if paired || new_friend.is_some() && self.adding.is_some() {
                    self.adding = None;
                    self.code.clear();
                    if new_friend.is_some() {
                        self.selected = new_friend;
                    }
                }
                if self
                    .confirm_forget
                    .is_some_and(|edge| state.friend_on(edge).is_none())
                {
                    self.confirm_forget = None;
                }
                // Someone offers me a file: a desktop notification, or (with
                // none) the window, opened if closed but never pulled to the
                // front: I might be typing somewhere else.
                let new_offers: Vec<_> = state
                    .files
                    .offers
                    .iter()
                    .filter(|o| !self.state.files.offers.iter().any(|old| old.id == o.id))
                    .cloned()
                    .collect();
                self.state = state;
                let mut notified = !new_offers.is_empty();
                for offer in &new_offers {
                    notified &= notify(
                        &format!("{} sent you a file", offer.owner.name),
                        &format!(
                            "{} ({}). Open Pokey to accept or decline.",
                            offer.name,
                            size_text(offer.size)
                        ),
                    );
                }
                if !new_offers.is_empty() && !notified && self.window.is_none() {
                    return Task::done(Message::OpenWindow);
                }
            }
            Message::CoreStopped => return iced::exit(),
            Message::OpenWindow => {
                if let Some(id) = self.window {
                    return Task::batch([window::minimize(id, false), window::gain_focus(id)]);
                }
                let (id, open) = window::open(window_settings(self.has_tray));
                self.window = Some(id);
                return open.map(|_| Message::WindowOpened);
            }
            Message::WindowOpened => {}
            Message::Proxy(event) => return self.on_proxy(event),
            Message::PassBorrowed { id, to } => self.send(Command::PassBorrowed { id, to }),
            Message::SendDropped(to) => {
                if let Some(path) = self.dropped.take() {
                    self.send(Command::SendFile { path, to: Some(to) });
                }
            }
            Message::ForgetDropped => self.dropped = None,
            Message::PickFile => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Send a file")
                            .pick_file()
                            .await
                            .map(|file| file.path().to_path_buf())
                    },
                    Message::Picked,
                );
            }
            Message::Picked(path) => {
                if path.is_some() {
                    self.dropped = path;
                }
            }
            Message::SetBlocked { edge, blocked } => {
                self.send(Command::SetBlocked { edge, blocked })
            }
            Message::AcceptFile(id) => self.send(Command::AcceptFile(id)),
            Message::DeclineFile(id) => self.send(Command::DeclineFile(id)),
            Message::PassFile { id, to } => self.send(Command::PassFile { id, to }),
            Message::CancelFile(id) => self.send(Command::CancelFile(id)),
            Message::ShowFile(path) => show_in_folder(&path),
            Message::Event(window, Event::Window(window::Event::FileDropped(path)))
                if Some(window) == self.window =>
            {
                self.dropped = Some(path);
            }
            Message::Event(window, event) => {
                if let Some(proxy) = self.proxies.get_mut(&window) {
                    for command in proxy.on_event(&event) {
                        let _ = self.commands.send(command);
                    }
                }
            }
            Message::CloseRequested(id) => {
                if self.window == Some(id) {
                    return window::minimize(id, true);
                }
                return window::close(id);
            }
            Message::QuitPokey => self.send(Command::Quit),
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
            Message::StartAtLogin(on) => self.send(Command::SetStartAtLogin(on)),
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
            Message::SelectSeat(edge) => {
                self.selected = Some(edge);
                self.adding = None;
            }
            Message::AddFriend(edge) => {
                self.adding = Some(edge);
                self.confirm_forget = None;
            }
            Message::CloseAdd => self.adding = None,
            Message::MoveFriend { from, to } => {
                self.selected = Some(to);
                self.send(Command::MoveFriend { from, to });
            }
            Message::GetCode => self.send(Command::StartPairing {
                edge: self.adding.unwrap_or(Edge::Right),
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
            Message::Forget(edge) => self.confirm_forget = Some(edge),
            Message::ReturnLent => self.send(Command::ReturnLent),
            Message::ConfirmForget(yes) => {
                if let (true, Some(edge)) = (yes, self.confirm_forget) {
                    self.send(Command::ForgetFriend(edge));
                }
                self.confirm_forget = None;
            }
            Message::CopyCode(code) => return iced::clipboard::write(code),
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            window::close_events().map(Message::WindowClosed),
            window::close_requests().map(Message::CloseRequested),
            event::listen_with(|event, _status, window| match event {
                Event::Mouse(_)
                | Event::Keyboard(_)
                | Event::Window(
                    window::Event::Resized(_)
                    | window::Event::Focused
                    | window::Event::Unfocused
                    | window::Event::FileDropped(_),
                ) => Some(Message::Event(window, event)),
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
                from,
            } => {
                let proxy = proxy::Proxy::new(id, title, owner, color, size, from);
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
            let open = |edge| {
                self.state
                    .friend_on(edge)
                    .filter(|f| f.connected && f.door_open)
                    .map(|f| f.name.as_str())
            };
            return proxy.view(open(Edge::Left), open(Edge::Right));
        }
        let mut top = row![header()].align_y(Alignment::Center);
        if !self.has_tray {
            top = top.push(space::horizontal()).push(
                button(text("Quit Pokey").size(13))
                    .padding([6, 12])
                    .style(secondary_button)
                    .on_press(Message::QuitPokey),
            );
        }
        let mut content = column![top, self.row_card()]
            .spacing(16)
            .padding(24)
            .max_width(600);
        if let Some(files) = self.files_card() {
            content = content.push(files);
        }
        content = content.push(self.door_card());
        let pairing_busy = !matches!(self.state.pairing, Pairing::Idle);
        if let Some(edge) = self.adding.or(pairing_busy.then_some(Edge::Right)) {
            content = content.push(self.pairing_card(edge));
        } else if let Some(friend) = self.selected_friend() {
            content = content.push(self.friend_card(friend));
        }
        content = content.push(self.me_card()).push(shortcuts_card());
        scrollable(container(content).center_x(Length::Fill)).into()
    }

    /// Files: a dropped one to send, offers to answer, transfers going,
    /// and what just finished. Nothing to show: no card.
    fn files_card(&self) -> Option<Element<'_, Message>> {
        let files = &self.state.files;
        let anyone = self.state.friends.iter().any(|f| f.connected);
        if !anyone
            && self.dropped.is_none()
            && files.offers.is_empty()
            && files.transfers.is_empty()
            && files.recent.is_empty()
        {
            return None;
        }
        let connected = |edge: Edge| self.state.friend_on(edge).filter(|f| f.connected);
        let mut body = column![section_title("Files")].spacing(12);

        if let Some(path) = &self.dropped {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let size = std::fs::metadata(path)
                .map(|m| format!(" ({})", size_text(m.len())))
                .unwrap_or_default();
            let mut choices = row![].spacing(8);
            for edge in [Edge::Left, Edge::Right] {
                if let Some(friend) = connected(edge) {
                    let label = match edge {
                        Edge::Left => format!("← {}", friend.name),
                        _ => format!("{} →", friend.name),
                    };
                    choices = choices.push(
                        button(text(label).size(14))
                            .padding([8, 14])
                            .style(primary_button)
                            .on_press(Message::SendDropped(edge)),
                    );
                }
            }
            let nobody = connected(Edge::Left).is_none() && connected(Edge::Right).is_none();
            choices = choices.push(
                button(text("Cancel").size(14))
                    .padding([8, 14])
                    .style(secondary_button)
                    .on_press(Message::ForgetDropped),
            );
            let mut ask = column![text(format!("Send {name}{size} to:")).size(15)].spacing(8);
            if nobody {
                ask = ask.push(text("Nobody is connected right now.").size(13).color(MUTED));
            }
            body = body.push(ask.push(choices));
        }

        for offer in &files.offers {
            let who = match &offer.via {
                Some(via) => format!("{}'s file, passed on by {via}", offer.owner.name),
                None => format!("{} sent you a file", offer.owner.name),
            };
            let mut buttons = row![
                button(text("Accept").size(14))
                    .padding([8, 14])
                    .style(primary_button)
                    .on_press(Message::AcceptFile(offer.id)),
                button(text("Decline").size(14))
                    .padding([8, 14])
                    .style(secondary_button)
                    .on_press(Message::DeclineFile(offer.id)),
            ]
            .spacing(8);
            let onward = offer.from.mirror();
            if let Some(next) = connected(onward) {
                let label = match onward {
                    Edge::Left => format!("← Pass to {}", next.name),
                    _ => format!("Pass to {} →", next.name),
                };
                buttons = buttons.push(
                    button(text(label).size(14))
                        .padding([8, 14])
                        .style(secondary_button)
                        .on_press(Message::PassFile {
                            id: offer.id,
                            to: onward,
                        }),
                );
            }
            let mut item = column![
                row![
                    dot(to_iced(offer.owner.color), 10.0),
                    text(who).size(13).color(MUTED)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text(format!("{} ({})", offer.name, size_text(offer.size)))
                    .size(16)
                    .font(BOLD),
            ]
            .spacing(4);
            if let Some(edge) = offer.declined_by
                && let Some(friend) = self.state.friend_on(edge)
            {
                item = item.push(
                    text(format!("{} said no thanks.", friend.name))
                        .size(13)
                        .color(YELLOW),
                );
            }
            body = body.push(item.push(buttons));
        }

        for transfer in &files.transfers {
            let verb = match (transfer.direction, transfer.waiting) {
                (Direction::Sending, true) => "Waiting for a yes",
                (Direction::Sending, false) => "Sending",
                (Direction::Receiving, _) => "Receiving",
                (Direction::Passing, true) => "Passed on, waiting for a yes",
                (Direction::Passing, false) => "Passing on",
            };
            let fraction = if transfer.size == 0 {
                1.0
            } else {
                transfer.done as f32 / transfer.size as f32
            };
            body = body.push(
                column![
                    row![
                        text(format!("{verb}: {}", transfer.name)).size(14),
                        space::horizontal(),
                        text(format!(
                            "{} of {}",
                            size_text(transfer.done),
                            size_text(transfer.size)
                        ))
                        .size(12)
                        .color(MUTED),
                        button(text("Stop").size(12))
                            .padding([4, 10])
                            .style(secondary_button)
                            .on_press(Message::CancelFile(transfer.id)),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    progress_bar(0.0..=1.0, fraction).girth(6),
                ]
                .spacing(6),
            );
        }

        for finished in &files.recent {
            let (label, color) = match &finished.outcome {
                Outcome::Saved(_) => ("Saved", GREEN),
                Outcome::Sent => ("Sent", GREEN),
                Outcome::Declined => ("Declined", YELLOW),
                Outcome::Failed(_) => ("Didn't make it", RED),
            };
            let mut line = row![
                text(label).size(13).color(color),
                text(finished.name.clone()).size(13),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if let Outcome::Failed(why) = &finished.outcome {
                line = line.push(text(format!("({why})")).size(12).color(MUTED));
            }
            if let Outcome::Saved(path) = &finished.outcome {
                line = line.push(space::horizontal()).push(
                    button(text("Show").size(12))
                        .padding([4, 10])
                        .style(secondary_button)
                        .on_press(Message::ShowFile(path.clone())),
                );
            }
            body = body.push(line);
        }
        if self.dropped.is_none() && anyone {
            body = body.push(
                row![
                    button(text("Send a file…").size(14))
                        .padding([8, 14])
                        .style(secondary_button)
                        .on_press(Message::PickFile),
                    text("or drop one on this window").size(12).color(MUTED),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        Some(card(body))
    }

    /// The neighbor whose details show: the one picked, else the first.
    fn selected_friend(&self) -> Option<&FriendState> {
        self.selected
            .and_then(|edge| self.state.friend_on(edge))
            .or_else(|| self.state.friends.first())
    }

    /// Everyone in the row: left neighbor, me, right neighbor. Empty seats
    /// offer to pair someone there.
    fn row_card(&self) -> Element<'_, Message> {
        let selected = self.selected_friend().map(|f| f.edge);
        let me = container(
            column![
                dot(to_iced(self.state.me.color), 30.0),
                text(&self.state.me.name).size(15).font(BOLD),
                text("You").size(12).color(MUTED),
            ]
            .spacing(6)
            .align_x(Alignment::Center),
        )
        .padding([14, 10])
        .width(Length::FillPortion(1))
        .center_x(Length::FillPortion(1))
        .style(|_| container::Style {
            background: Some(BACKGROUND.into()),
            border: Border {
                color: ORANGE,
                width: 2.0,
                radius: 14.0.into(),
            },
            ..Default::default()
        });
        let strip = row![
            self.seat(Edge::Left, selected),
            arrow(self.state.friend_on(Edge::Left)),
            me,
            arrow(self.state.friend_on(Edge::Right)),
            self.seat(Edge::Right, selected),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let mut body = column![section_title("Your row"), strip].spacing(12);
        // Past my neighbors: the rest of the row, end to end.
        let left = self.state.friend_on(Edge::Left);
        let right = self.state.friend_on(Edge::Right);
        let past_left = left.map(|f| f.beyond.as_slice()).unwrap_or_default();
        let past_right = right.map(|f| f.beyond.as_slice()).unwrap_or_default();
        if !past_left.is_empty() || !past_right.is_empty() {
            let chip = |name: String, color: Color, me: bool| -> Element<'_, Message> {
                row![
                    dot(to_iced(color), 8.0),
                    text(name)
                        .size(12)
                        .color(if me { ORANGE } else { TEXT })
                        .font(if me { BOLD } else { Font::DEFAULT }),
                ]
                .spacing(4)
                .align_y(Alignment::Center)
                .into()
            };
            let mut whole = row![text("Whole row:").size(12).color(MUTED)]
                .spacing(8)
                .align_y(Alignment::Center);
            for p in past_left.iter().rev() {
                whole = whole.push(chip(p.name.clone(), p.color, false));
            }
            if let Some(f) = left {
                whole = whole.push(chip(f.name.clone(), f.color, false));
            }
            whole = whole.push(chip("You".into(), self.state.me.color, true));
            if let Some(f) = right {
                whole = whole.push(chip(f.name.clone(), f.color, false));
            }
            for p in past_right {
                whole = whole.push(chip(p.name.clone(), p.color, false));
            }
            body = body.push(
                scrollable(whole).direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(4).scroller_width(4),
                )),
            );
        }
        // Someone paired above or below (from before the row): still shown.
        for friend in self
            .state
            .friends
            .iter()
            .filter(|f| matches!(f.edge, Edge::Top | Edge::Bottom))
        {
            body = body.push(
                button(
                    row![
                        dot(to_iced(friend.color), 12.0),
                        text(format!("{} (sits {})", friend.name, side_name(friend.edge))).size(14),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .style(secondary_button)
                .on_press(Message::SelectSeat(friend.edge)),
            );
        }
        let hint = if self.state.friends.is_empty() {
            "Pair a friend on either side. Your cursor crosses to them over that edge of your screen."
        } else {
            "Click someone to see more. Your cursor crosses to a neighbor over that edge of your screen."
        };
        body = body.push(text(hint).size(12).color(MUTED));
        card(body)
    }

    fn seat(&self, edge: Edge, selected: Option<Edge>) -> Element<'_, Message> {
        let Some(friend) = self.state.friend_on(edge) else {
            let adding = self.adding == Some(edge);
            return button(
                column![
                    text("+")
                        .size(26)
                        .color(if adding { ORANGE } else { MUTED }),
                    text("Add a friend").size(13).color(MUTED),
                    text(side_name(edge)).size(12).color(MUTED),
                ]
                .spacing(4)
                .align_x(Alignment::Center)
                .width(Length::Fill),
            )
            .padding([14, 6])
            .width(Length::FillPortion(1))
            .style(move |theme, status| {
                let mut style = secondary_button(theme, status);
                style.border.color = if adding { ORANGE } else { CARD_BORDER };
                style
            })
            .on_press(Message::AddFriend(edge))
            .into();
        };
        let (status, color) = friend_status(friend);
        let picked = selected == Some(edge);
        button(
            column![
                dot(to_iced(friend.color), 30.0),
                text(&friend.name).size(15).font(BOLD),
                text(status).size(12).color(color),
            ]
            .spacing(6)
            .align_x(Alignment::Center)
            .width(Length::Fill),
        )
        .padding([14, 6])
        .width(Length::FillPortion(1))
        .style(move |theme, status| {
            let mut style = secondary_button(theme, status);
            style.border.color = if picked {
                to_iced(friend.color)
            } else {
                CARD_BORDER
            };
            style.border.width = if picked { 2.0 } else { 1.0 };
            style
        })
        .on_press(Message::SelectSeat(edge))
        .into()
    }

    fn door_card(&self) -> Element<'_, Message> {
        let open = self.state.door_open;
        let who = match self.state.friends.as_slice() {
            [] => "Your friends".to_string(),
            [one] => one.name.clone(),
            [a, b] => format!("{} and {}", a.name, b.name),
            _ => "Your neighbors".to_string(),
        };
        let (title, detail) = if open {
            (
                "Door open",
                format!("{who} can visit your computer and lend you windows."),
            )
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
        if self.state.visitor_here {
            body = body.push(
                text("Someone is on your screen right now. Ctrl+Alt+Q flicks them out.")
                    .size(14)
                    .color(ORANGE),
            );
        }
        if self.state.keep_door_open {
            body = body.push(
                text(format!(
                    "{who} can visit even while you're away from your computer."
                ))
                .size(13)
                .color(YELLOW),
            );
        }
        if self.state.borrowed > 0 {
            body = body.push(
                text(match self.state.borrowed {
                    1 => "1 window is lent to you. Close it to give it back.".to_string(),
                    n => format!("{n} windows are lent to you. Close one to give it back."),
                })
                .size(13)
                .color(MUTED),
            );
        }
        card(body)
    }

    fn friend_card<'a>(&'a self, friend: &'a FriendState) -> Element<'a, Message> {
        let (status, color) = friend_status(friend);
        let side = side_name(friend.edge);
        let detail = if let Some(theirs) = friend.mismatch {
            if theirs < crate::protocol::PROTOCOL_VERSION {
                format!(
                    "{} runs an older Pokey. They need to update: Pokey updates itself within a few hours, or run the install command again.",
                    friend.name
                )
            } else {
                format!(
                    "{} runs a newer Pokey. Yours updates itself soon, or run the install command again.",
                    friend.name
                )
            }
        } else if self.state.flicked {
            "You got flicked out! You can visit again in a few seconds.".to_string()
        } else if friend.connected && friend.door_open {
            format!(
                "Their door is open: push your cursor past the {} edge of your screen to visit.",
                side
            )
        } else if friend.connected {
            "Their door is closed: you can't visit right now.".to_string()
        } else {
            format!("Waiting for {} to start Pokey.", friend.name)
        };
        let mut body = column![
            row![
                dot(to_iced(friend.color), 14.0),
                text(&friend.name).size(22).font(BOLD),
                space().width(Length::Fill),
                pill(status, color),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            text(detail).size(14).color(MUTED),
        ]
        .spacing(12);

        if self.state.lending > 0 {
            body = body.push(
                row![
                    text(match self.state.lending {
                        1 => "1 of your windows is lent out.".to_string(),
                        n => format!("{n} of your windows are lent out."),
                    })
                    .size(14),
                    space().width(Length::Fill),
                    button(text("Bring back").size(13))
                        .style(secondary_button)
                        .on_press(Message::ReturnLent),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        if friend.connected && friend.door_open {
            body = body.push(
                text(format!(
                    "Ctrl+Alt+S lends {} the window you're using (with neighbors on both sides, it goes to the side the window is nearer).",
                    friend.name
                ))
                .size(13)
                .color(MUTED),
            );
        }

        let other = match friend.edge {
            Edge::Left => Edge::Right,
            _ => Edge::Left,
        };
        if self.state.friend_on(other).is_none() {
            body = body.push(
                button(
                    text(format!(
                        "Move {} to your {} side",
                        friend.name,
                        side_name(other)
                    ))
                    .size(13),
                )
                .style(secondary_button)
                .on_press(Message::MoveFriend {
                    from: friend.edge,
                    to: other,
                }),
            );
        }

        let edge = friend.edge;
        body = body.push(
            toggler(friend.blocked)
                .label(format!(
                    "Keep {} out (my door stays closed to them alone)",
                    friend.name
                ))
                .text_size(14)
                .on_toggle(move |blocked| Message::SetBlocked { edge, blocked }),
        );

        let forget: Element<'_, Message> = if self.confirm_forget == Some(friend.edge) {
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
            button(
                text(format!("Forget {}", friend.name))
                    .size(13)
                    .color(MUTED),
            )
            .padding(0)
            .style(button::text)
            .on_press(Message::Forget(friend.edge))
            .into()
        };
        card(body.push(forget))
    }

    /// Pairing someone who will sit behind `edge`.
    fn pairing_card(&self, edge: Edge) -> Element<'_, Message> {
        let cancel = button(text("Cancel").size(14))
            .style(secondary_button)
            .on_press(Message::CancelPairing);
        let title = format!("Add a friend on your {} side", side_name(edge));
        let body = match &self.state.pairing {
            Pairing::Contacting => column![
                section_title_owned(title),
                text("Contacting the pairing server…").size(15),
                cancel,
            ],
            Pairing::Joining => column![
                section_title_owned("Joining…".into()),
                text("Pairing with the code you typed…").size(15),
                cancel,
            ],
            Pairing::ShowingCode(code) => column![
                section_title_owned("Your code".into()),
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
                text("Tell your friend to type this code into their Pokey (\"Add a friend\", then the code box).").size(14),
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
                let replacing = self.state.friend_on(edge).map(|f| f.name.clone());
                let mut body = column![
                    section_title_owned(title),
                    text("One of you gets a code, the other types it in. You only do this once.")
                        .size(14)
                        .color(MUTED),
                    button(text("Get a code").size(15).width(Length::Fill).center())
                        .padding([12, 20])
                        .width(Length::Fill)
                        .style(primary_button)
                        .on_press(Message::GetCode),
                    row![line(), text("or type theirs").size(13).color(MUTED), line()]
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
                    text("With their code, they decide where you sit: you end up on the side they picked.")
                        .size(12)
                        .color(MUTED),
                ];
                if let Some(name) = replacing {
                    body = body.push(
                        text(format!("{name} sits there now and would be replaced."))
                            .size(13)
                            .color(YELLOW),
                    );
                }
                if let Pairing::Failed(error) = &self.state.pairing {
                    body = body.push(text(error).size(13).color(RED));
                }
                body = body.push(
                    button(text("Close").size(13).color(MUTED))
                        .padding(0)
                        .style(button::text)
                        .on_press(Message::CloseAdd),
                );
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
                text("Your cursor and the windows you lend show up in this color on your neighbors' screens.")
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
                text("New versions install in the background and Pokey restarts into them when nothing is going on. Everyone in the row needs the same version (Pokey catches up within minutes when a neighbor is newer).")
                    .size(12)
                    .color(MUTED),
                toggler(self.state.start_at_login)
                    .label("Start Pokey when you log in")
                    .text_size(14)
                    .on_toggle(Message::StartAtLogin),
                text(
                    self.state
                        .start_at_login_note
                        .clone()
                        .unwrap_or_else(|| "It starts in the tray. With Keep door open, your row stays connected without anyone opening Pokey.".into()),
                )
                .size(12)
                .color(MUTED),
            ]
            .spacing(10),
        )
    }
}

/// The Pokey window. Without a tray to come back to, closing it only
/// minimizes it (Pokey must keep running for your neighbors).
fn window_settings(has_tray: bool) -> window::Settings {
    #[allow(unused_mut)]
    let mut settings = window::Settings {
        size: iced::Size::new(480.0, 760.0),
        min_size: Some(iced::Size::new(380.0, 480.0)),
        icon: logo(),
        exit_on_close_request: has_tray,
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
        text("Friends in a row, one shared desktop.")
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

/// What a neighbor is up to, in a word or two, and its color.
fn friend_status(friend: &FriendState) -> (&'static str, iced::Color) {
    if friend.mismatch.is_some() {
        ("Needs update", YELLOW)
    } else if friend.blocked {
        ("Kept out", RED)
    } else if !friend.connected {
        ("Offline", MUTED)
    } else if friend.door_open {
        ("Door open", GREEN)
    } else {
        ("Door closed", MUTED)
    }
}

fn side_name(edge: Edge) -> &'static str {
    match edge {
        Edge::Left => "left",
        Edge::Right => "right",
        Edge::Top => "top",
        Edge::Bottom => "bottom",
    }
}

/// Between seats: whether my cursor can cross that way.
fn arrow<'a>(friend: Option<&FriendState>) -> Element<'a, Message> {
    let open = friend.is_some_and(|f| f.connected && f.door_open);
    text("⇄")
        .size(18)
        .color(if open { GREEN } else { CARD_BORDER })
        .into()
}

fn section_title_owned<'a>(title: String) -> Element<'a, Message> {
    text(title.to_uppercase())
        .size(12)
        .font(BOLD)
        .color(MUTED)
        .into()
}

/// The keys, so nobody has to remember them.
fn shortcuts_card<'a>() -> Element<'a, Message> {
    let key = |keys: &'static str, what: &'static str| {
        row![
            container(text(keys).size(13).font(Font::MONOSPACE))
                .padding([4, 8])
                .width(130)
                .style(|_| container::Style {
                    background: Some(BACKGROUND.into()),
                    border: Border {
                        color: CARD_BORDER,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                }),
            text(what).size(13).color(MUTED),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
    };
    card(
        column![
            section_title("Keys"),
            key(
                "Ctrl+Alt+Q",
                "Come home, or flick a visitor off your screen"
            ),
            key("Ctrl+Alt+S", "Lend the window you're using to a neighbor (on a borrowed one: pass it on down the row)"),
            key(
                "Ctrl+Alt+G",
                "While visiting: pull out the gun (again: put it away)"
            ),
        ]
        .spacing(10),
    )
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

/// Opens the folder holding `path`, with the file picked where the system
/// can.
fn show_in_folder(path: &std::path::Path) {
    #[cfg(windows)]
    let spawned = std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
    #[cfg(not(windows))]
    let spawned = std::process::Command::new("xdg-open")
        .arg(path.parent().unwrap_or(path))
        .spawn();
    if let Err(e) = spawned {
        tracing::warn!("could not open the folder: {e}");
    }
}

/// Shows a desktop notification; false if there is no way to.
fn notify(summary: &str, body: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("notify-send")
            .args(["--app-name=Pokey", "--icon=pokey", summary, body])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (summary, body);
        false
    }
}
