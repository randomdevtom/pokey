//! The Pokey window, built with iced.
//!
//! Runs as an iced *daemon*: closing the window keeps Pokey running in the
//! tray, which can open it again. Without a tray, closing it minimizes it.
//!
//! The look: the row is a street of front doors at night (see [`street`]).
//! Warm porch light only shows where someone can come in: an open door, a
//! path I can cross, a pairing code. Everything else stays quiet.

mod proxy;
mod street;

use std::{collections::HashMap, sync::Mutex};

use iced::{
    Alignment, Border, Element, Event, Font, Length, Subscription, Task, Theme, event,
    font::Weight,
    futures::{StreamExt, stream},
    theme::Palette,
    widget::{
        button, canvas, column, container, mouse_area, opaque, progress_bar, row, scrollable,
        space, stack, text, text_input, toggler,
    },
    window,
};
use tokio::sync::{mpsc, watch};

use crate::{
    app::{AppState, Command, FileTo, FriendState, Pairing, ProxyEvent},
    config::{Color, Edge, Profile},
    files::{Direction, Outcome, size_text},
    permissions::{self, Permission},
};

/// The keys, as this system's keyboard labels them.
#[cfg(target_os = "macos")]
const KEYS: [&str; 3] = ["Ctrl+Option+Q", "Ctrl+Option+S", "Ctrl+Option+G"];
#[cfg(not(target_os = "macos"))]
const KEYS: [&str; 3] = ["Ctrl+Alt+Q", "Ctrl+Alt+S", "Ctrl+Alt+G"];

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
    .font(include_bytes!("../../assets/fonts/RecursiveSansCslSt-Regular.ttf").as_slice())
    .font(include_bytes!("../../assets/fonts/RecursiveSansCslSt-Bold.ttf").as_slice())
    .font(include_bytes!("../../assets/fonts/RecursiveMonoCslSt-Regular.ttf").as_slice())
    .default_font(SANS)
    .theme(|ui: &Ui, _| {
        DARK.store(ui.state.dark, std::sync::atomic::Ordering::Relaxed);
        theme()
    })
    .subscription(Ui::subscription)
    .run()
}

// Doodled on paper: ink lines, colors printed a little off their outlines.
// In dark mode the paper is night blue and the ink is chalk.
static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn dark() -> bool {
    DARK.load(std::sync::atomic::Ordering::Relaxed)
}

/// Ink that stays dark: text on bright fills (orange, porch yellow).
const INK: iced::Color = rgb(0x22, 0x22, 0x3b);

/// The paper.
fn background() -> iced::Color {
    if dark() {
        rgb(0x1c, 0x1b, 0x29)
    } else {
        rgb(0xff, 0xff, 0xff)
    }
}
/// Paper again: panels and inputs are just outlines on it.
fn card() -> iced::Color {
    background()
}
/// Ink: every outline and line.
fn card_border() -> iced::Color {
    if dark() { rgb(0xee, 0xea, 0xf6) } else { INK }
}
fn text_color() -> iced::Color {
    card_border()
}
fn muted() -> iced::Color {
    if dark() {
        rgb(0xa8, 0xa4, 0xbf)
    } else {
        rgb(0x5c, 0x5a, 0x72)
    }
}
/// Pokey's own color: the main button.
const ORANGE: iced::Color = rgb(0xff, 0x6b, 0x1a);
/// Porch light: only where someone can come in.
const PORCH: iced::Color = rgb(0xff, 0xd2, 0x3f);
const GREEN: iced::Color = rgb(0x30, 0xa4, 0x6c);
const YELLOW: iced::Color = rgb(0xff, 0xc9, 0x28);
const RED: iced::Color = rgb(0xe5, 0x48, 0x4d);
/// Warnings and errors written on paper (the bright ones don't read there).
fn amber_ink() -> iced::Color {
    if dark() {
        rgb(0xff, 0xd2, 0x3f)
    } else {
        rgb(0x8f, 0x5a, 0x00)
    }
}
fn red_ink() -> iced::Color {
    if dark() {
        rgb(0xff, 0x8a, 0x8f)
    } else {
        rgb(0xb8, 0x23, 0x2c)
    }
}
/// Outline width for everything that's a sticker.
const OUTLINE: f32 = 2.5;

/// A color printed off its outline: a hard, unblurred offset fill.
fn misprint(color: iced::Color, by: f32) -> iced::Shadow {
    iced::Shadow {
        color,
        offset: iced::Vector::new(by, by * 0.8),
        blur_radius: 0.0,
    }
}

/// The hard, unblurred shadow a doodle casts: a faint wash of ink.
fn drop_shadow(depth: f32) -> iced::Shadow {
    misprint(
        iced::Color {
            a: 0.12,
            ..card_border()
        },
        depth,
    )
}

/// Uneven corners, as if drawn by hand.
fn hand(r: f32) -> iced::border::Radius {
    iced::border::Radius {
        top_left: r * 1.3,
        top_right: r * 0.35,
        bottom_right: r * 1.15,
        bottom_left: r * 0.45,
    }
}

/// Recursive, in its casual voice (OFL, assets/fonts).
const SANS: Font = Font::with_name("Recursive Sans Casual Static");
const BOLD: Font = Font {
    weight: Weight::Bold,
    ..SANS
};
/// For keys and pairing codes.
const MONO: Font = Font::with_name("Recursive Mono Casual Static");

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
            background: background(),
            text: text_color(),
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
    /// Tries left at making the tray icon: at login the taskbar may not be
    /// there yet.
    #[cfg(any(windows, target_os = "macos"))]
    tray_tries: u32,
    /// The name field, saved on Enter or with the Save button.
    name: String,
    /// The "enter their code" field.
    code: String,
    /// The "party code" field.
    party_code: String,
    /// The empty seat being filled: shows the pairing card for that side.
    adding: Option<Edge>,
    /// Pairing a friend from the Friends tab, onto the list only.
    adding_friend: bool,
    /// The friend whose details show.
    selected: Option<[u8; 32]>,
    /// The "+" at that end of the street has its menu open.
    street_menu: Option<Edge>,
    /// The neighbor's details are open over the window.
    sheet: bool,
    tab: Tab,
    /// Asking "forget them?" about that friend.
    confirm_forget: Option<[u8; 32]>,
    /// Proxy windows of my friend's lent windows.
    proxies: HashMap<window::Id, proxy::Proxy>,
    /// Lent window id to its proxy window.
    proxy_windows: HashMap<u32, window::Id>,
    /// A file dropped on the window, waiting for "send it to whom?".
    dropped: Option<std::path::PathBuf>,
    /// What macOS hasn't let Pokey do yet (always empty elsewhere).
    missing: Vec<Permission>,
    /// The tray icon (Windows) or menu bar icon (macOS).
    #[cfg(any(windows, target_os = "macos"))]
    systray: Option<crate::systray::SysTray>,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
enum Message {
    State(AppState),
    /// Make the tray icon (Windows, macOS).
    MakeTray,
    /// Look for clicks on the tray icon.
    TrayTick,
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
    Battle(bool),
    Steal(bool),
    AutoFiles(bool),
    Gun(crate::protocol::Weapon, bool),
    WholeScreen(bool),
    Dark(bool),
    NameChanged(String),
    SaveName,
    ColorPicked(Color),
    /// Shows that friend's details.
    SelectFriend([u8; 32]),
    /// Takes my pointer straight onto that friend's screen.
    Visit([u8; 32]),
    /// A friend's door on the street was clicked: in if I can, else their
    /// details.
    DoorClicked([u8; 32]),
    /// A door was dragged along the street to there.
    MoveDoor {
        id: [u8; 32],
        side: Edge,
        index: usize,
    },
    /// The "+" at that end of the street.
    StreetAdd(Edge),
    CloseStreetMenu,
    /// Puts a friend on the street (or takes them off, with `None`).
    PlaceFriend {
        id: [u8; 32],
        side: Option<Edge>,
        index: usize,
    },
    PartyCodeChanged(String),
    Party(Command),
    AddFriend(Edge),
    CloseAdd,
    /// Pair a friend without a seat (Friends tab).
    AddUnseated,
    Tab(Tab),
    CloseSheet,
    GetCode,
    CodeChanged(String),
    Join,
    CancelPairing,
    Forget([u8; 32]),
    ConfirmForget(bool),
    CopyCode(String),
    /// A proxy's bar: hand the window on (or back).
    PassBorrowed {
        id: u32,
        to: Edge,
    },
    SendDropped([u8; 32]),
    ForgetDropped,
    /// Closing the window without a tray: minimize instead.
    CloseRequested(window::Id),
    QuitPokey,
    PickFile,
    Picked(Option<std::path::PathBuf>),
    SetBlocked {
        id: [u8; 32],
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
    /// "Send Sam a file…": pick one for that neighbor.
    PickFileFor([u8; 32]),
    PickedFor([u8; 32], Option<std::path::PathBuf>),
    OpenPermission(Permission),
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
            #[cfg(any(windows, target_os = "macos"))]
            systray: None,
            #[cfg(any(windows, target_os = "macos"))]
            tray_tries: 30,
            code: String::new(),
            party_code: String::new(),
            adding: None,
            adding_friend: false,
            selected: None,
            sheet: false,
            // POKEY_TAB picks the first tab (for screenshots of the window).
            tab: match std::env::var("POKEY_TAB").as_deref() {
                Ok("friends") => Tab::Friends,
                Ok("files") => Tab::Files,
                Ok("settings") => Tab::Settings,
                _ => Tab::Row,
            },
            confirm_forget: None,
            street_menu: None,
            proxies: HashMap::new(),
            proxy_windows: HashMap::new(),
            dropped: None,
            missing: {
                permissions::ask();
                permissions::missing()
            },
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
        // The tray icon once the event loop runs (macOS wants it then).
        tasks.push(Task::done(Message::MakeTray));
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
            Message::MakeTray => {
                #[cfg(any(windows, target_os = "macos"))]
                match crate::systray::SysTray::new(&self.state) {
                    Ok(tray) => {
                        self.systray = Some(tray);
                        self.has_tray = true;
                    }
                    Err(e) if self.tray_tries > 0 => {
                        self.tray_tries -= 1;
                        tracing::debug!("no tray icon yet ({e:#}): trying again");
                        return Task::perform(
                            tokio::time::sleep(std::time::Duration::from_secs(2)),
                            |_| Message::MakeTray,
                        );
                    }
                    Err(e) => {
                        tracing::warn!("no tray icon: {e:#}");
                        // Started hidden, Pokey would be nowhere to see.
                        if self.window.is_none() {
                            return Task::done(Message::OpenWindow);
                        }
                    }
                }
            }
            Message::TrayTick =>
            {
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(tray) = &self.systray {
                    let mut tasks = Vec::new();
                    for click in tray.clicks(&self.state) {
                        match click {
                            crate::systray::Click::Open => {
                                tasks.push(Task::done(Message::OpenWindow))
                            }
                            crate::systray::Click::Command(command) => self.send(command),
                        }
                    }
                    return Task::batch(tasks);
                }
            }
            Message::State(state) => {
                #[cfg(any(windows, target_os = "macos"))]
                if let Some(tray) = self.systray.as_mut() {
                    tray.update(&state);
                }
                if state.me.name != self.state.me.name {
                    self.name = state.me.name.clone();
                }
                // A pairing finished: show who joined, close the pairing card.
                let new_friend = state
                    .friends
                    .iter()
                    .find(|f| !self.state.friends.iter().any(|old| old.id == f.id))
                    .filter(|f| f.edge.is_some())
                    .map(|f| f.id);
                let paired = matches!(
                    self.state.pairing,
                    Pairing::ShowingCode(_) | Pairing::Joining | Pairing::Contacting
                ) && state.pairing == Pairing::Idle;
                if paired || new_friend.is_some() && self.adding.is_some() {
                    self.adding = None;
                    self.adding_friend = false;
                    self.code.clear();
                    if new_friend.is_some() {
                        self.selected = new_friend;
                    }
                }
                if self
                    .confirm_forget
                    .is_some_and(|id| !state.friends.iter().any(|f| f.id == id))
                {
                    self.confirm_forget = None;
                }
                // A lend that didn't happen: the lend key works with the
                // window closed, so say so where it's seen.
                let lending = crate::problems::Area::Lending;
                if let Some(why) = state.problems.get(&lending)
                    && self.state.problems.get(&lending) != Some(why)
                {
                    notify(lending.title(), why);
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
            Message::SendDropped(id) => {
                if let Some(path) = self.dropped.take() {
                    self.send(Command::SendFile {
                        path,
                        to: Some(FileTo::Friend(id)),
                    });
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
            Message::PickFileFor(id) => {
                let name = self
                    .state
                    .friends
                    .iter()
                    .find(|f| f.id == id)
                    .map(|f| f.name.clone())
                    .unwrap_or_default();
                return Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_title(format!("Send {name} a file"))
                            .pick_file()
                            .await
                            .map(|file| file.path().to_path_buf())
                    },
                    move |path| Message::PickedFor(id, path),
                );
            }
            Message::PickedFor(id, Some(path)) => {
                self.send(Command::SendFile {
                    path,
                    to: Some(FileTo::Friend(id)),
                });
            }
            Message::PickedFor(_, None) => {}
            Message::OpenPermission(permission) => permission.open_settings(),
            Message::SetBlocked { id, blocked } => self.send(Command::BlockById { id, blocked }),
            Message::AcceptFile(id) => self.send(Command::AcceptFile(id)),
            Message::DeclineFile(id) => self.send(Command::DeclineFile(id)),
            Message::PassFile { id, to } => self.send(Command::PassFile { id, to }),
            Message::CancelFile(id) => self.send(Command::CancelFile(id)),
            Message::ShowFile(path) => show_in_folder(&path),
            Message::Event(window, Event::Window(window::Event::FileDropped(path)))
                if Some(window) == self.window =>
            {
                // With one friend to send to, it just goes.
                let mut online = self
                    .state
                    .friends
                    .iter()
                    .filter(|f| f.connected && !f.blocked);
                if let (Some(only), None) = (online.next(), online.next()) {
                    let id = only.id;
                    self.tab = Tab::Files;
                    self.send(Command::SendFile {
                        path,
                        to: Some(FileTo::Friend(id)),
                    });
                    return Task::none();
                }
                self.tab = Tab::Row;
                self.sheet = false;
                self.dropped = Some(path);
            }
            Message::Event(window, event) => {
                // Back from System Settings: see what was allowed.
                if Some(window) == self.window
                    && !self.missing.is_empty()
                    && matches!(event, Event::Window(window::Event::Focused))
                {
                    self.missing = permissions::missing();
                }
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
            Message::Steal(on) => self.send(Command::SetSteal(on)),
            Message::AutoFiles(on) => self.send(Command::SetAutoFiles(on)),
            Message::Battle(on) => self.send(Command::SetBattle(on)),
            Message::Gun(weapon, on) => {
                let mut guns = self.state.guns.clone();
                guns.retain(|w| *w != weapon);
                if on {
                    guns.push(weapon);
                }
                self.send(Command::SetGuns(guns));
            }
            Message::WholeScreen(on) => self.send(Command::SetWholeScreen(on)),
            Message::Dark(on) => self.send(Command::SetDark(on)),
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
            Message::SelectFriend(id) => {
                self.selected = Some(id);
                self.adding = None;
                self.street_menu = None;
                self.sheet = true;
                self.confirm_forget = None;
            }
            Message::DoorClicked(id) => {
                let can_visit = self.state.friends.iter().any(|f| {
                    f.id == id && f.connected && f.door_open && f.mismatch.is_none() && !f.blocked
                });
                self.selected = Some(id);
                self.street_menu = None;
                if can_visit && !self.state.visiting {
                    self.send(Command::Visit(id));
                } else {
                    self.adding = None;
                    self.sheet = true;
                    self.confirm_forget = None;
                }
            }
            Message::Visit(id) => {
                self.sheet = false;
                self.send(Command::Visit(id));
            }
            Message::MoveDoor { id, side, index } => self.send(Command::Place {
                id,
                side: Some(side),
                index,
            }),
            Message::StreetAdd(edge) => {
                self.street_menu = if self.street_menu == Some(edge) {
                    None
                } else {
                    Some(edge)
                };
                self.adding = None;
                self.confirm_forget = None;
            }
            Message::CloseStreetMenu => self.street_menu = None,
            Message::PlaceFriend { id, side, index } => {
                self.street_menu = None;
                self.send(Command::Place { id, side, index });
            }
            Message::CloseSheet => {
                self.sheet = false;
                self.confirm_forget = None;
            }
            Message::Tab(tab) => {
                self.tab = tab;
                self.sheet = false;
            }
            Message::AddFriend(edge) => {
                self.adding = Some(edge);
                self.street_menu = None;
                self.confirm_forget = None;
            }
            Message::CloseAdd => {
                self.adding = None;
                self.adding_friend = false;
            }
            Message::AddUnseated => {
                self.adding_friend = true;
                self.confirm_forget = None;
            }
            Message::GetCode => self.send(Command::StartPairing {
                edge: if self.adding_friend {
                    None
                } else {
                    self.adding_seat()
                },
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
            Message::PartyCodeChanged(code) => self.party_code = code,
            Message::Party(command) => {
                if matches!(command, Command::JoinPartyCode(_)) {
                    self.party_code.clear();
                }
                self.send(command);
            }
            Message::Forget(id) => self.confirm_forget = Some(id),
            Message::ReturnLent => self.send(Command::ReturnLent),
            Message::ConfirmForget(yes) => {
                if let (true, Some(id)) = (yes, self.confirm_forget) {
                    self.send(Command::ForgetById(id));
                }
                self.confirm_forget = None;
            }
            Message::CopyCode(code) => return iced::clipboard::write(code),
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            if cfg!(any(windows, target_os = "macos")) {
                iced::time::every(std::time::Duration::from_millis(250)).map(|_| Message::TrayTick)
            } else {
                Subscription::none()
            },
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
            ProxyEvent::Frame { id, video } => {
                if let Some(proxy) = self
                    .proxy_windows
                    .get(&id)
                    .and_then(|window| self.proxies.get_mut(window))
                {
                    proxy.show(&video);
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
                    .map(|f| (f.peer, f.name.as_str()))
            };
            return proxy.view(open(Edge::Left), open(Edge::Right));
        }
        let mut top = row![text("Pokey").size(30).font(BOLD), space::horizontal()]
            .align_y(Alignment::Center)
            .spacing(10);
        if !self.has_tray {
            top = top.push(
                button(text("Quit").size(13))
                    .padding([6, 12])
                    .style(secondary_button)
                    .on_press(Message::QuitPokey),
            );
        }
        let busy = self.state.files.transfers.len();
        let header = column![top, tabs(self.tab, busy)]
            .spacing(14)
            .padding(iced::Padding {
                top: 18.0,
                right: 24.0,
                bottom: 0.0,
                left: 24.0,
            })
            .max_width(560);

        let mut content = column![]
            .spacing(18)
            .padding([18, 24])
            .width(Length::Fill)
            .max_width(560);
        match self.tab {
            Tab::Row => {
                content = content.push(self.street_panel());
                for notice in self.notices() {
                    content = content.push(notice);
                }
                let pairing_busy = !matches!(self.state.pairing, Pairing::Idle);
                if !self.adding_friend
                    && let Some(edge) = self.adding_seat().or(pairing_busy.then_some(Edge::Right))
                {
                    content = content.push(self.pairing_panel(Some(edge)));
                }
            }
            Tab::Friends => {
                content = content.push(self.party_section());
                if self.adding_friend {
                    content = content.push(self.pairing_panel(None));
                }
                content = content.push(self.friends_list());
            }
            Tab::Files => {
                content = content.push(self.files_tab());
            }
            Tab::Settings => {
                content = content
                    .push(self.you_section())
                    .push(self.gun_shop())
                    .push(section(keys_section()));
            }
        }
        let base = column![
            container(header).center_x(Length::Fill),
            scrollable(container(content).center_x(Length::Fill))
                .height(Length::Fill)
                .style(scroll_style),
        ];
        let friend = if self.sheet && self.tab == Tab::Row {
            self.selected
                .and_then(|id| self.state.friends.iter().find(|f| f.id == id))
        } else {
            None
        };
        let Some(friend) = friend else {
            return base.into();
        };
        // The neighbor's details, over a dimmed window; a click outside closes them.
        let backdrop = mouse_area(
            container(space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(|_| container::Style {
                    background: Some(
                        iced::Color {
                            a: 0.45,
                            ..card_border()
                        }
                        .into(),
                    ),
                    ..Default::default()
                }),
        )
        .on_press(Message::CloseSheet);
        let sheet = container(opaque(
            container(
                column![
                    row![
                        space::horizontal(),
                        button(text("Close").size(13))
                            .padding([6, 12])
                            .style(secondary_button)
                            .on_press(Message::CloseSheet),
                    ],
                    self.neighbor_section(friend),
                ]
                .spacing(4),
            )
            .padding([16, 20])
            .max_width(560)
            .style(|_| container::Style {
                background: Some(card().into()),
                border: Border {
                    color: card_border(),
                    width: OUTLINE,
                    radius: iced::border::Radius {
                        top_left: 20.0,
                        top_right: 20.0,
                        bottom_right: 0.0,
                        bottom_left: 0.0,
                    },
                },
                ..Default::default()
            }),
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_bottom(Length::Fill)
        .center_x(Length::Fill);
        stack![base, opaque(backdrop), sheet].into()
    }

    /// Sending, what's on its way, and what came lately.
    fn files_tab(&self) -> Element<'_, Message> {
        if let Some(files) = self.files_section() {
            return files;
        }
        column![
            heading("Files"),
            text("Nothing on its way. When a neighbor is connected, you can send them a file from here, or drop one on this window.")
                .size(14)
                .color(muted()),
        ]
        .spacing(12)
        .into()
    }

    /// The street, my door's state and the button that changes it.
    fn street_panel(&self) -> Element<'_, Message> {
        let selected = if self.adding_seat().is_some() {
            None
        } else {
            self.selected_friend().map(|f| f.id)
        };
        let side = |edge: Edge| {
            let mut row: Vec<&FriendState> = self
                .state
                .friends
                .iter()
                .filter(|f| f.edge == Some(edge))
                .collect();
            row.sort_by_key(|f| f.place);
            row.into_iter().map(neighbor_door).collect::<Vec<_>>()
        };
        let street = canvas(street::Street {
            left: side(Edge::Left),
            me: street::Door {
                id: [0; 32],
                name: self.state.me.name.clone(),
                color: to_iced(self.state.me.color),
                open: self.state.door_open,
                online: true,
                boarded: false,
                status: "you".into(),
                status_color: muted(),
                guest: self.state.visitor.as_ref().map(guest_of),
                cross: false,
            },
            right: side(Edge::Right),
            visitor: self.state.visitor_here,
            selected,
            adding: self.street_menu.or(self.adding),
            fixed: self
                .state
                .party
                .as_ref()
                .is_some_and(|p| p.members.len() >= 2),
        })
        .width(Length::Fill)
        .height(street::HEIGHT);

        let open = self.state.door_open;
        let who = match self.state.friends.as_slice() {
            [] => "Your neighbors".to_string(),
            [one] => one.name.clone(),
            [a, b] => format!("{} and {}", a.name, b.name),
            _ => "Your neighbors".to_string(),
        };
        let (title, detail) = if open {
            (
                "Your door is open",
                format!("{who} can visit and lend you windows."),
            )
        } else {
            ("Your door is closed", "Nobody can come in.".to_string())
        };
        let toggle = button(
            text(if open {
                "Close your door"
            } else {
                "Open your door"
            })
            .size(16)
            .font(BOLD)
            .width(Length::Fill)
            .center(),
        )
        .padding([12, 20])
        .width(Length::Fill)
        // With nobody next door yet, pairing is the thing to do first.
        .style(if open || self.state.friends.is_empty() {
            secondary_button
        } else {
            primary_button
        })
        .on_press(Message::ToggleDoor);

        let mut body = column![
            street,
            text("Click a door to go in. Right-click it for more; drag it to move it.")
                .size(12)
                .color(muted())
        ]
        .spacing(14);
        if let Some(edge) = self.street_menu {
            body = body.push(self.street_menu(edge));
        }
        body = body
            .push(
                column![
                    text(title).size(20).font(BOLD),
                    text(detail).size(14).color(muted())
                ]
                .spacing(2),
            )
            .push(toggle)
            .push(
                toggler(self.state.keep_door_open)
                    .style(switch_style)
                    .label("Keep it as I leave it when Pokey restarts")
                    .text_size(13)
                    .on_toggle(Message::KeepDoorOpen),
            );

        if self.state.keep_door_open && open {
            body = body.push(
                text(format!("{who} can visit even while you're away."))
                    .size(13)
                    .color(amber_ink()),
            );
        }
        if self.state.visitor_here {
            body = body.push(
                text(format!(
                    "Someone is on your screen right now. {} flicks them out.",
                    KEYS[0]
                ))
                .size(14)
                .color(red_ink()),
            );
        }
        if self.state.borrowed > 0 {
            body = body.push(
                text(match self.state.borrowed {
                    1 => "1 window is lent to you. Close it to give it back.".to_string(),
                    n => format!("{n} windows are lent to you. Close one to give it back."),
                })
                .size(13)
                .color(muted()),
            );
        }
        if self.state.friends.is_empty() {
            body = body.push(
                text("Nobody lives on your street yet. Pair a friend below, or click a + to add a door at that end.")
                    .size(13)
                    .color(muted()),
            );
        }
        panel(body)
    }

    /// The "+" at one end of the street: friends who aren't on it yet, and
    /// pairing someone new.
    fn street_menu(&self, edge: Edge) -> Element<'_, Message> {
        let end = self
            .state
            .friends
            .iter()
            .filter(|f| f.edge == Some(edge))
            .count();
        let mut list = column![
            row![
                text(format!("Add a friend on the {}", side_name(edge)))
                    .size(15)
                    .font(BOLD),
                space::horizontal(),
                button(text("Close").size(12))
                    .padding([4, 10])
                    .style(secondary_button)
                    .on_press(Message::CloseStreetMenu),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(8);
        let off: Vec<&FriendState> = self
            .state
            .friends
            .iter()
            .filter(|f| f.friend && f.edge.is_none())
            .collect();
        if off.is_empty() {
            list = list.push(
                text("Everyone you've paired is on your street already.")
                    .size(13)
                    .color(muted()),
            );
        }
        for friend in off {
            let (status, _) = friend_status(friend);
            list = list.push(
                button(
                    row![
                        dot(to_iced(friend.color), 12.0),
                        text(friend.name.clone()).size(14),
                        space::horizontal(),
                        text(status).size(12).color(muted()),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([8, 12])
                .style(secondary_button)
                .on_press(Message::PlaceFriend {
                    id: friend.id,
                    side: Some(edge),
                    index: end,
                }),
            );
        }
        list = list.push(
            button(text("Pair someone new…").size(14))
                .padding([8, 12])
                .style(primary_button)
                .on_press(Message::AddFriend(edge)),
        );
        panel(list)
    }

    /// What needs an answer now: permissions, a dropped file, file offers,
    /// a flick.
    fn notices(&self) -> Vec<Element<'_, Message>> {
        let mut notices = Vec::new();

        if !self.missing.is_empty() {
            let mut ask = column![
                text("Pokey needs your OK").size(16).font(BOLD),
                text("Allow Pokey in System Settings, Privacy & Security:")
                    .size(13)
                    .color(muted()),
            ]
            .spacing(10);
            for &permission in &self.missing {
                ask = ask.push(
                    row![
                        column![
                            text(permission.name()).size(14),
                            text(permission.why()).size(12).color(muted()),
                        ]
                        .spacing(2),
                        space::horizontal(),
                        button(text("Open").size(13))
                            .padding([6, 12])
                            .style(secondary_button)
                            .on_press(Message::OpenPermission(permission)),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            ask = ask.push(
                text("If Pokey still can't after you allow it, quit and open it again.")
                    .size(12)
                    .color(muted()),
            );
            notices.push(notice(ask));
        }
        for (area, why) in &self.state.problems {
            notices.push(notice(
                column![
                    text(area.title()).size(16).font(BOLD).color(red_ink()),
                    text(why.as_str()).size(13),
                ]
                .spacing(6),
            ));
        }
        let connected = |edge: Edge| self.state.friend_on(edge).filter(|f| f.connected);

        if let Some(path) = &self.dropped {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let size = std::fs::metadata(path)
                .map(|m| format!(" ({})", size_text(m.len())))
                .unwrap_or_default();
            // Everyone connected, my street in order (left far to near,
            // then right near to far), then the rest.
            let mut online: Vec<&FriendState> = self
                .state
                .friends
                .iter()
                .filter(|f| f.connected && !f.blocked)
                .collect();
            online.sort_by_key(|f| match f.edge {
                Some(Edge::Left) => -1 - i64::from(f.place),
                Some(_) => 1 + i64::from(f.place),
                None => i64::MAX,
            });
            let anyone = !online.is_empty();
            let mut choices = iced::widget::Row::new().spacing(8);
            for friend in online {
                choices = choices.push(
                    button(
                        row![
                            dot(to_iced(friend.color), 10.0),
                            text(format!("To {}", friend.name)).size(14)
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .padding([8, 14])
                    .style(primary_button)
                    .on_press(Message::SendDropped(friend.id)),
                );
            }
            choices = choices.push(
                button(text("Cancel").size(14))
                    .padding([8, 14])
                    .style(secondary_button)
                    .on_press(Message::ForgetDropped),
            );
            let mut ask =
                column![text(format!("Send {name}{size}")).size(16).font(BOLD)].spacing(10);
            if !anyone {
                ask = ask.push(
                    text("Nobody is connected right now.")
                        .size(13)
                        .color(muted()),
                );
            }
            notices.push(notice(ask.push(choices.wrap())));
        }

        for offer in &self.state.files.offers {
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
            let from_side = self
                .state
                .friends
                .iter()
                .find(|f| f.peer == offer.from)
                .and_then(|f| f.edge);
            if let Some(onward) = from_side.map(Edge::mirror)
                && let Some(next) = connected(onward)
            {
                buttons = buttons.push(
                    button(text(format!("Pass to {}", next.name)).size(14))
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
                    text(who).size(13).color(muted())
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text(format!("{} ({})", offer.name, size_text(offer.size)))
                    .size(16)
                    .font(BOLD),
            ]
            .spacing(6);
            if let Some(peer) = offer.declined_by
                && let Some(friend) = self.state.friends.iter().find(|f| f.peer == peer)
            {
                item = item.push(
                    text(format!("{} said no thanks.", friend.name))
                        .size(13)
                        .color(amber_ink()),
                );
            }
            notices.push(notice(item.push(buttons).spacing(10)));
        }

        if self.state.flicked {
            notices.push(notice(
                text("You got flicked out! You can visit again in a few seconds.").size(14),
            ));
        }
        notices
    }

    /// Files on their way and just finished, and sending one.
    fn files_section(&self) -> Option<Element<'_, Message>> {
        let files = &self.state.files;
        let anyone = self.state.friends.iter().any(|f| f.connected);
        if !anyone && files.transfers.is_empty() && files.recent.is_empty() {
            return None;
        }
        let mut body = column![heading("Files")].spacing(12);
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
                        .color(muted()),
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
                line = line.push(text(format!("({why})")).size(12).color(muted()));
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
                    text("or drop one on this window").size(12).color(muted()),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        Some(body.into())
    }

    /// The empty seat being paired into. With nobody next door yet, the
    /// pairing form shows straight away, for the right side.
    fn adding_seat(&self) -> Option<Edge> {
        self.adding.or(self
            .state
            .friends
            .iter()
            .all(|f| f.edge.is_none())
            .then_some(Edge::Right))
    }

    /// The friend whose details show: the one picked, else the first.
    fn selected_friend(&self) -> Option<&FriendState> {
        self.selected
            .and_then(|id| self.state.friends.iter().find(|f| f.id == id))
            .or_else(|| self.state.friends.iter().find(|f| f.edge.is_some()))
    }

    fn neighbor_section<'a>(&'a self, friend: &'a FriendState) -> Element<'a, Message> {
        let id = friend.id;
        let (status, color) = friend_status(friend);
        let where_ = match friend.edge {
            Some(edge) if friend.place == 0 => format!("next door on your {}", side_name(edge)),
            Some(edge) => format!("{} doors out on your {}", friend.place + 1, side_name(edge)),
            None => "off your street".to_string(),
        };
        let detail = if let Some(theirs) = friend.mismatch {
            if theirs < crate::protocol::PROTOCOL_VERSION {
                format!(
                    "{} runs an older Pokey. Theirs updates itself within a few hours, or they can run the install command again.",
                    friend.name
                )
            } else {
                format!(
                    "{} runs a newer Pokey. Yours updates itself within minutes.",
                    friend.name
                )
            }
        } else if friend.connected && friend.door_open {
            format!(
                "Their door is open ({where_}). Click their door, or the button below, to go in."
            )
        } else if friend.connected {
            "Their door is closed, so you can't visit right now.".to_string()
        } else {
            format!("Waiting for {} to start Pokey.", friend.name)
        };
        let mut body = column![
            row![
                dot(to_iced(friend.color), 12.0),
                text(&friend.name).size(20).font(BOLD),
                space::horizontal(),
                pill(status, color),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            text(detail).size(14).color(muted()),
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
                    space::horizontal(),
                    button(text("Bring it back").size(13))
                        .padding([6, 12])
                        .style(secondary_button)
                        .on_press(Message::ReturnLent),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }

        let mut actions = row![].spacing(8);
        if friend.connected && friend.door_open && !friend.blocked {
            actions = actions.push(
                button(text(format!("Go to {}'s screen", friend.name)).size(13))
                    .padding([7, 12])
                    .style(primary_button)
                    .on_press(Message::Visit(id)),
            );
        }
        if friend.connected {
            actions = actions.push(
                button(text(format!("Send {} a file…", friend.name)).size(13))
                    .padding([7, 12])
                    .style(secondary_button)
                    .on_press(Message::PickFileFor(id)),
            );
        }
        let in_party = self
            .state
            .party
            .as_ref()
            .is_some_and(|p| p.members.len() >= 2);
        if !in_party && friend.friend {
            actions = actions.push(match friend.edge {
                Some(_) => button(text("Take off the street").size(13))
                    .padding([7, 12])
                    .style(secondary_button)
                    .on_press(Message::PlaceFriend {
                        id,
                        side: None,
                        index: 0,
                    }),
                None => button(text("Put next door").size(13))
                    .padding([7, 12])
                    .style(secondary_button)
                    .on_press(Message::PlaceFriend {
                        id,
                        side: Some(Edge::Right),
                        index: 0,
                    }),
            });
        }
        body = body.push(actions);

        body = body.push(setting(
            toggler(friend.blocked)
                .style(switch_style)
                .label(format!("Keep {} out", friend.name))
                .text_size(14)
                .on_toggle(move |blocked| Message::SetBlocked { id, blocked }),
            "Your door stays closed to them alone; their door on the street is boarded up.",
        ));

        let forget: Element<'_, Message> = if self.confirm_forget == Some(id) {
            column![
                text(format!(
                    "Forget {}? You'll need a new code to pair again.",
                    friend.name
                ))
                .size(13)
                .color(muted()),
                row![
                    button(text("Forget").size(14))
                        .padding([7, 12])
                        .style(danger_button)
                        .on_press(Message::ConfirmForget(true)),
                    button(text("Keep").size(14))
                        .padding([7, 12])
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
                    .color(muted()),
            )
            .padding(0)
            .style(button::text)
            .on_press(Message::Forget(id))
            .into()
        };
        body.push(forget).into()
    }

    /// The Friends tab's top: my party, or starting and joining one.
    fn party_section(&self) -> Element<'_, Message> {
        let mut body = column![heading("Party")].spacing(12);
        if let Some(note) = &self.state.party_note {
            body = body.push(text(note.clone()).size(13).color(muted()));
        }
        let party = self
            .state
            .party
            .as_ref()
            .filter(|p| p.members.len() >= 2 || p.hosting);
        let Some(party) = party else {
            body = body.push(
                text("A party puts everyone on one street that goes round in a circle, friends of friends too. Start one and share its code, or type in a friend's.")
                    .size(13)
                    .color(muted()),
            );
            body = body.push(
                button(text("Start a party").size(14))
                    .padding([8, 14])
                    .style(primary_button)
                    .on_press(Message::Party(Command::StartParty)),
            );
            let code = self.party_code.trim().to_string();
            body = body.push(
                row![
                    text_input("Party code, like 4821-otter-mango", &self.party_code)
                        .on_input(Message::PartyCodeChanged)
                        .on_submit(Message::Party(Command::JoinPartyCode(code.clone())))
                        .padding(8)
                        .size(14),
                    button(text("Join").size(14))
                        .padding([8, 14])
                        .style(secondary_button)
                        .on_press_maybe(
                            (!code.is_empty())
                                .then_some(Message::Party(Command::JoinPartyCode(code))),
                        ),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            return section(body);
        };

        body = body.push(
            text(if party.hosting {
                "Your party. Anyone with this code can join while your Pokey is on.".to_string()
            } else {
                format!(
                    "{}'s party. Share the code to bring more people (it works while {} is online).",
                    party.host_name, party.host_name
                )
            })
            .size(13)
            .color(muted()),
        );
        body = body.push(
            row![
                text(party.code.clone()).size(22).font(MONO),
                space::horizontal(),
                button(text("Copy").size(13))
                    .padding([6, 12])
                    .style(secondary_button)
                    .on_press(Message::CopyCode(party.code.clone())),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
        let count = party.members.len();
        for (i, member) in party.members.iter().enumerate() {
            let status = if member.me {
                "you"
            } else if member.connected {
                "here"
            } else {
                "away"
            };
            let mut line = row![
                dot(to_iced(member.color), 12.0),
                text(member.name.clone()).size(14),
                text(status).size(12).color(muted()),
                space::horizontal(),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if party.hosting && count > 1 {
                let id = member.id;
                line = line
                    .push(
                        button(text("↑").size(13))
                            .padding([4, 8])
                            .style(secondary_button)
                            .on_press_maybe((i > 0).then_some(Message::Party(
                                Command::PartyMove { id, later: false },
                            ))),
                    )
                    .push(
                        button(text("↓").size(13))
                            .padding([4, 8])
                            .style(secondary_button)
                            .on_press_maybe(
                                (i + 1 < count).then_some(Message::Party(Command::PartyMove {
                                    id,
                                    later: true,
                                })),
                            ),
                    );
                if !member.me {
                    line = line.push(
                        button(text("Remove").size(12))
                            .padding([4, 8])
                            .style(danger_button)
                            .on_press(Message::Party(Command::PartyRemove(id))),
                    );
                }
            }
            body = body.push(line);
        }
        if count > 1 {
            body = body.push(
                text("Your right side leads to the next one down the list; the last one wraps round to the first.")
                    .size(12)
                    .color(muted()),
            );
        }
        body = body.push(
            button(
                text(if party.hosting {
                    "End the party"
                } else {
                    "Leave the party"
                })
                .size(13),
            )
            .padding([7, 12])
            .style(danger_button)
            .on_press(Message::Party(Command::LeaveParty)),
        );
        section(body)
    }

    /// Everyone I've paired with: where they sit, and their parties.
    fn friends_list(&self) -> Element<'_, Message> {
        let mut body = column![
            row![
                heading("Friends"),
                space::horizontal(),
                button(text("Add a friend").size(13))
                    .padding([6, 12])
                    .style(primary_button)
                    .on_press_maybe((!self.adding_friend).then_some(Message::AddUnseated)),
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(12);
        let friends: Vec<&FriendState> = self.state.friends.iter().filter(|f| f.friend).collect();
        if friends.is_empty() {
            body = body.push(
                text("No friends yet. Click Add a friend, or an empty seat on the Row tab.")
                    .size(13)
                    .color(muted()),
            );
        }
        let in_party = self
            .state
            .party
            .as_ref()
            .is_some_and(|p| p.members.len() >= 2);
        for friend in friends {
            let (status, _) = friend_status(friend);
            let id = friend.id;
            let mut card = column![
                row![
                    dot(to_iced(friend.color), 12.0),
                    text(friend.name.clone()).size(15).font(BOLD),
                    text(status).size(12).color(muted()),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(8);
            if !in_party {
                let mut seats = row![text("On my street:").size(13).color(muted())]
                    .spacing(6)
                    .align_y(Alignment::Center);
                let options = [
                    (None, "no"),
                    (Some(Edge::Left), "on the left"),
                    (Some(Edge::Right), "on the right"),
                ];
                for (seat, label) in options {
                    let here = friend.edge == seat;
                    let free = true;
                    seats = seats.push(
                        button(text(label).size(12))
                            .padding([4, 8])
                            .style(if here {
                                primary_button
                            } else {
                                secondary_button
                            })
                            .on_press_maybe(
                                (!here && free)
                                    .then_some(Message::Party(Command::SetSeat { id, seat })),
                            ),
                    );
                }
                card = card.push(seats);
            }
            let mut actions = row![].spacing(8);
            if friend.connected && friend.door_open && !friend.blocked {
                actions = actions.push(
                    button(text("Go to their screen").size(13))
                        .padding([6, 12])
                        .style(primary_button)
                        .on_press(Message::Visit(id)),
                );
            }
            if let Some(ad) = friend
                .party_ad
                .as_ref()
                .filter(|_| !in_party && friend.connected)
            {
                actions = actions.push(
                    button(text(format!("Join their party ({})", ad.members)).size(13))
                        .padding([6, 12])
                        .style(secondary_button)
                        .on_press(Message::Party(Command::JoinParty {
                            host: id,
                            token: ad.token,
                        })),
                );
            }
            actions = actions.push(
                button(text(if friend.blocked { "Let in" } else { "Keep out" }).size(13))
                    .padding([6, 12])
                    .style(secondary_button)
                    .on_press(Message::Party(Command::BlockById {
                        id,
                        blocked: !friend.blocked,
                    })),
            );
            actions = actions.push(
                button(text("Forget").size(13))
                    .padding([6, 12])
                    .style(danger_button)
                    .on_press(Message::Party(Command::ForgetById(id))),
            );
            card = card.push(actions);
            body = body.push(card);
        }
        section(body)
    }

    /// Pairing someone who will sit behind `edge`.
    fn pairing_panel(&self, edge: Option<Edge>) -> Element<'_, Message> {
        let cancel = button(text("Cancel").size(14))
            .padding([8, 14])
            .style(secondary_button)
            .on_press(Message::CancelPairing);
        let title = match edge {
            Some(edge) => format!("Add someone on your {} side", side_name(edge)),
            None => "Add a friend".to_string(),
        };
        let body = match &self.state.pairing {
            Pairing::Contacting => column![
                heading(title),
                text("Contacting the pairing server…").size(15),
                cancel,
            ],
            Pairing::Joining => column![
                heading("Joining"),
                text("Pairing with the code you typed…").size(15),
                cancel,
            ],
            Pairing::ShowingCode(code) => column![
                heading("Your code"),
                container(text(code).size(30).font(MONO).color(text_color()))
                    .padding(18)
                    .center_x(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(background().into()),
                        border: Border {
                            color: iced::Color { a: 0.5, ..PORCH },
                            width: 1.5,
                            radius: hand(14.0),
                        },
                        ..Default::default()
                    }),
                text("Read it to your friend: they click a dashed doorway in their Pokey and type it in.")
                    .size(14),
                text("Waiting for your friend…").size(13).color(muted()),
                row![
                    button(text("Copy code").size(14))
                        .padding([8, 14])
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
                    heading(title),
                    text("One of you gets a code, the other types it in. You only do this once.")
                        .size(14)
                        .color(muted()),
                    button(text("Get a code").size(15).font(BOLD).width(Length::Fill).center())
                        .padding([12, 20])
                        .width(Length::Fill)
                        .style(primary_button)
                        .on_press(Message::GetCode),
                    row![line(), text("or type theirs").size(13).color(muted()), line()]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    row![
                        text_input("Their code, like 7-guitar-ocean", &self.code)
                            .on_input(Message::CodeChanged)
                            .on_submit(Message::Join)
                            .padding(10)
                            .size(15)
                            .font(MONO)
                            .style(input_style),
                        join,
                    ]
                    .spacing(8),
                    text("With their code, they decide where you sit: you end up on the side they picked.")
                        .size(12)
                        .color(muted()),
                ];
                if let Some(name) = edge
                    .and_then(|edge| self.state.friend_on(edge))
                    .map(|f| f.name.clone())
                {
                    body = body.push(
                        text(format!("{name} sits there now: move or forget them first."))
                            .size(13)
                            .color(amber_ink()),
                    );
                }
                if let Pairing::Failed(error) = &self.state.pairing {
                    body = body.push(text(error).size(13).color(red_ink()));
                }
                if self.state.friends.is_empty() && edge.is_some() {
                    body
                } else {
                    body.push(
                        button(text("Close").size(13).color(muted()))
                            .padding(0)
                            .style(button::text)
                            .on_press(Message::CloseAdd),
                    )
                }
            }
        };
        panel(body.spacing(12))
    }

    /// The gun shop: which guns the gun key goes through.
    fn gun_shop(&self) -> Element<'_, Message> {
        use crate::protocol::Weapon;
        let mut body = column![
            heading("Gun shop"),
            text(format!(
                "{} goes through the guns you pick, then puts the gun away.",
                KEYS[2]
            ))
            .size(13)
            .color(muted()),
        ]
        .spacing(12);
        for weapon in Weapon::ALL {
            let what = match weapon {
                Weapon::Pistol => "One shot a click. 20 damage.",
                Weapon::Ak => "Hold to spray, 10 a second, climbing. 10 damage a round.",
                Weapon::Shotgun => "Six pellets a click, spread wide. 9 damage a pellet.",
                Weapon::Sniper => "One heavy round, then a second to work the bolt. 60 damage.",
            };
            let picked = self.state.guns.contains(&weapon);
            let last = picked && self.state.guns.len() == 1;
            let mut switch = toggler(picked)
                .style(switch_style)
                .label(capitalized(weapon.name()))
                .text_size(14);
            if !last {
                switch = switch.on_toggle(move |on| Message::Gun(weapon, on));
            }
            body = body.push(setting(switch, what));
        }
        section(body)
    }

    fn you_section(&self) -> Element<'_, Message> {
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
        let login_note = self
            .state
            .start_at_login_note
            .clone()
            .unwrap_or_else(|| "It starts hidden in the tray.".into());
        column![
            heading("You"),
            name_row,
            swatches,
            text("Your door, your cursor and the windows you lend wear this color on your neighbors' screens.")
                .size(12)
                .color(muted()),
            space().height(4),
            setting(
                toggler(self.state.dark)
                    .style(switch_style)
                    .label("Dark mode")
                    .text_size(14)
                    .on_toggle(Message::Dark),
                "Night-blue paper and chalk instead of white paper and ink.",
            ),
            setting(
                toggler(self.state.whole_screen)
                    .style(switch_style)
                    .label("Show their whole screen when I visit")
                    .text_size(14)
                    .on_toggle(Message::WholeScreen),
                "Off: their screen shows small, in a bubble at the edge.",
            ),
            setting(
                toggler(self.state.effects)
                    .style(switch_style)
                    .label("Allow effects")
                    .text_size(14)
                    .on_toggle(Message::Effects),
                format!("A visitor's gun ({}) shoots holes in your screen, with a bang.", KEYS[2]),
            ),
            setting(
                toggler(self.state.auto_files)
                    .style(switch_style)
                    .label("Take files right away")
                    .text_size(14)
                    .on_toggle(Message::AutoFiles),
                format!(
                    "Files from friends go straight into {} (emptied when the computer restarts). Off: you accept each one, into Downloads.",
                    crate::files::temp_dir().display()
                ),
            ),
            setting(
                toggler(self.state.steal)
                    .style(switch_style)
                    .label("Visitors can take windows")
                    .text_size(14)
                    .on_toggle(Message::Steal),
                format!(
                    "A visitor presses {} on one of your windows and it's lent to them. Close it there or press Bring back to have it home.",
                    KEYS[1]
                ),
            ),
            setting(
                toggler(self.state.battle)
                    .style(switch_style)
                    .label("Battle mode")
                    .text_size(14)
                    .on_toggle(Message::Battle),
                format!(
                    "With a friend who has it on too, you can shoot each other: a visitor's \
                     gunman and the owner's pointer have 100 health, and at zero they're out \
                     for 5 s. No flicking in battle. {} pulls a gun, at home or visiting.",
                    KEYS[2]
                ),
            ),
            setting(
                toggler(self.state.auto_update)
                    .style(switch_style)
                    .label(format!("Update automatically (Pokey {})", crate::update::CURRENT))
                    .text_size(14)
                    .on_toggle(Message::AutoUpdate),
                "New versions install when you're not using Pokey. You and your friends need the same version to connect.",
            ),
            setting(
                toggler(self.state.start_at_login)
                    .style(switch_style)
                    .label("Start Pokey when you log in")
                    .text_size(14)
                    .on_toggle(Message::StartAtLogin),
                login_note,
            ),
        ]
        .spacing(12)
        .into()
    }
}

/// The Pokey window. Without a tray to come back to, closing it only
/// minimizes it (Pokey must keep running for your neighbors).
fn window_settings(has_tray: bool) -> window::Settings {
    #[allow(unused_mut)]
    let mut settings = window::Settings {
        size: iced::Size::new(480.0, 680.0),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Row,
    Friends,
    Files,
    Settings,
}

/// Row, Files, Settings: the selected one raised.
fn tabs<'a>(current: Tab, busy: usize) -> Element<'a, Message> {
    let tab = |tab: Tab, label: String| {
        let selected = tab == current;
        button(
            text(label)
                .size(14)
                .font(if selected { BOLD } else { SANS })
                .width(Length::Fill)
                .center(),
        )
        .padding([8, 12])
        .width(Length::Fill)
        .style(move |_, status| {
            if selected {
                return button::Style {
                    background: Some(PORCH.into()),
                    text_color: INK,
                    border: Border {
                        color: card_border(),
                        width: 2.0,
                        radius: hand(9.0),
                    },
                    ..Default::default()
                };
            }
            button::Style {
                background: Some(
                    if matches!(status, button::Status::Hovered) {
                        iced::Color {
                            a: 0.12,
                            ..card_border()
                        }
                    } else {
                        iced::Color::TRANSPARENT
                    }
                    .into(),
                ),
                text_color: muted(),
                border: Border {
                    radius: hand(9.0),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(Message::Tab(tab))
    };
    let files = match busy {
        0 => "Files".to_string(),
        n => format!("Files ({n})"),
    };
    container(
        row![
            tab(Tab::Row, "Street".into()),
            tab(Tab::Friends, "Friends".into()),
            tab(Tab::Files, files),
            tab(Tab::Settings, "Settings".into()),
        ]
        .spacing(4),
    )
    .padding(4)
    .style(|_| container::Style {
        background: Some(card().into()),
        border: Border {
            color: card_border(),
            width: OUTLINE,
            radius: hand(13.0),
        },
        shadow: drop_shadow(4.0),
        ..Default::default()
    })
    .into()
}

/// The one raised surface: the street, and the pairing form.
fn panel<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding([16, 20])
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(card().into()),
            border: Border {
                color: card_border(),
                width: OUTLINE,
                radius: hand(18.0),
            },
            shadow: drop_shadow(5.0),
            ..Default::default()
        })
        .into()
}

/// Something waiting for an answer, lit like a porch.
fn notice<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding([14, 16])
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(card().into()),
            border: Border {
                color: card_border(),
                width: OUTLINE,
                radius: hand(14.0),
            },
            shadow: misprint(PORCH, 6.0),
            ..Default::default()
        })
        .into()
}

/// The quiet parts below the street: a line, then the content.
fn section<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    column![line(), content.into()].spacing(18).into()
}

fn heading<'a>(title: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    text(title).size(17).font(BOLD).into()
}

/// A switch and one line saying what it does.
fn setting<'a>(
    switch: impl Into<Element<'a, Message>>,
    what: impl text::IntoFragment<'a>,
) -> Element<'a, Message> {
    column![
        switch.into(),
        container(text(what).size(12).color(muted())).padding(iced::Padding {
            left: 40.0,
            ..Default::default()
        }),
    ]
    .spacing(2)
    .into()
}

/// A neighbor's door on the street.
fn neighbor_door(friend: &FriendState) -> street::Door {
    let (status, color) = friend_status(friend);
    street::Door {
        id: friend.id,
        cross: friend.connected && friend.door_open && friend.mismatch.is_none() && !friend.blocked,
        name: friend.name.clone(),
        color: to_iced(friend.color),
        open: friend.connected && friend.door_open,
        online: friend.connected,
        boarded: friend.blocked,
        status: status.to_lowercase(),
        status_color: color,
        guest: friend
            .guest
            .as_ref()
            .filter(|_| friend.connected)
            .map(guest_of),
    }
}

/// Someone on a screen, as the street shows them.
fn guest_of(guest: &crate::protocol::Guest) -> (String, iced::Color) {
    (guest.name.clone(), to_iced(guest.color))
}

/// What a neighbor is up to, in a word or two, and its color.
fn friend_status(friend: &FriendState) -> (&'static str, iced::Color) {
    if friend.mismatch.is_some() {
        ("Needs update", YELLOW)
    } else if friend.blocked {
        ("Kept out", RED)
    } else if !friend.connected {
        ("Offline", muted())
    } else if friend.door_open {
        ("Door open", PORCH)
    } else {
        ("Door closed", muted())
    }
}

/// "sniper rifle" → "Sniper rifle".
fn capitalized(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn side_name(edge: Edge) -> &'static str {
    match edge {
        Edge::Left => "left",
        Edge::Right => "right",
        Edge::Top => "top",
        Edge::Bottom => "bottom",
    }
}

/// The keys, so nobody has to remember them.
fn keys_section<'a>() -> Element<'a, Message> {
    let key = |keys: &'static str, what: &'static str| {
        row![
            container(text(keys).size(13).font(MONO))
                .padding([4, 8])
                .width(if cfg!(target_os = "macos") { 136 } else { 116 })
                .style(|_| container::Style {
                    background: Some(card().into()),
                    border: Border {
                        color: card_border(),
                        width: 2.0,
                        radius: hand(7.0),
                    },
                    shadow: drop_shadow(3.0),
                    ..Default::default()
                }),
            text(what).size(13).color(muted()),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
    };
    column![
        heading("Keys"),
        key(KEYS[0], "Come home, or flick a visitor off your screen"),
        key(
            KEYS[1],
            "Lend the window you're using to a neighbor, or pass a borrowed one on"
        ),
        key(
            KEYS[2],
            "While visiting: pistol, then AK-47, then put it away"
        ),
    ]
    .spacing(10)
    .into()
}

fn dot<'a>(color: iced::Color, size: f32) -> Element<'a, Message> {
    container(space())
        .width(size)
        .height(size)
        .style(move |_| container::Style {
            background: Some(color.into()),
            border: Border {
                color: card_border(),
                width: 1.5,
                radius: (size / 2.0).into(),
            },
            ..Default::default()
        })
        .into()
}

fn pill<'a>(label: &'a str, color: iced::Color) -> Element<'a, Message> {
    container(text(label).size(12).font(BOLD).color(text_color()))
        .padding([3, 10])
        .style(move |_| container::Style {
            background: Some(iced::Color { a: 0.45, ..color }.into()),
            border: Border {
                color: card_border(),
                width: 2.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn line<'a>() -> Element<'a, Message> {
    container(space())
        .width(Length::Fill)
        .height(2)
        .style(|_| container::Style {
            background: Some(
                iced::Color {
                    a: 0.18,
                    ..card_border()
                }
                .into(),
            ),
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
                color: card_border(),
                width: if selected { 3.5 } else { 2.0 },
                radius: 14.0.into(),
            },
            shadow: drop_shadow(if selected { 4.0 } else { 0.0 }),
            ..Default::default()
        })
        .on_press(Message::ColorPicked(color))
        .into()
}

/// A sticker button: flat color, ink outline, a hard shadow it sinks
/// into when pressed.
fn sticker(fill: iced::Color, status: button::Status) -> button::Style {
    let (face, by) = match status {
        button::Status::Hovered => (mix(fill, background(), 0.55), 7.0),
        button::Status::Pressed => (fill, 1.0),
        button::Status::Disabled => (card(), 0.0),
        button::Status::Active => (card(), 5.0),
    };
    button::Style {
        background: Some(face.into()),
        text_color: match status {
            button::Status::Disabled => muted(),
            button::Status::Pressed => INK,
            _ => text_color(),
        },
        border: Border {
            color: card_border(),
            width: OUTLINE,
            radius: hand(12.0),
        },
        shadow: misprint(fill, by),
        snap: true,
    }
}

fn mix(a: iced::Color, b: iced::Color, t: f32) -> iced::Color {
    iced::Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a,
    }
}

fn primary_button(_: &Theme, status: button::Status) -> button::Style {
    sticker(ORANGE, status)
}

fn secondary_button(_: &Theme, status: button::Status) -> button::Style {
    sticker(rgb(0xe4, 0xe2, 0xee), status)
}

fn danger_button(_: &Theme, status: button::Status) -> button::Style {
    sticker(RED, status)
}

/// A thin ink scrollbar on no rail.
fn scroll_style(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let base = scrollable::default(theme, status);
    let hovered = !matches!(status, scrollable::Status::Active { .. });
    let rail = scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: iced::Color {
                a: if hovered { 0.75 } else { 0.4 },
                ..card_border()
            }
            .into(),
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
        },
    };
    scrollable::Style {
        vertical_rail: rail,
        horizontal_rail: rail,
        ..base
    }
}

/// Switches: an ink-outlined track, orange when on.
fn switch_style(_: &Theme, status: toggler::Status) -> toggler::Style {
    let (on, hovered) = match status {
        toggler::Status::Active { is_toggled } => (is_toggled, false),
        toggler::Status::Hovered { is_toggled } => (is_toggled, true),
        toggler::Status::Disabled { is_toggled } => (is_toggled, false),
    };
    let track = if on { ORANGE } else { card() };
    toggler::Style {
        background: (if hovered {
            mix(track, iced::Color::WHITE, 0.2)
        } else {
            track
        })
        .into(),
        background_border_width: 2.0,
        background_border_color: card_border(),
        foreground: (if on { card() } else { card_border() }).into(),
        foreground_border_width: if on { 2.0 } else { 0.0 },
        foreground_border_color: card_border(),
        text_color: Some(text_color()),
        border_radius: None,
        padding_ratio: 0.12,
    }
}

fn input_style(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let base = text_input::default(theme, status);
    text_input::Style {
        background: card().into(),
        border: Border {
            color: card_border(),
            width: match status {
                text_input::Status::Focused { .. } => 3.5,
                _ => OUTLINE,
            },
            radius: hand(12.0),
        },
        placeholder: muted(),
        value: text_color(),
        selection: PORCH,
        ..base
    }
}

/// Opens the folder holding `path`, with the file picked where the system
/// can.
fn show_in_folder(path: &std::path::Path) {
    #[cfg(windows)]
    let started =
        start(std::process::Command::new("explorer").arg(format!("/select,{}", path.display())));
    #[cfg(target_os = "macos")]
    let started = start(std::process::Command::new("open").arg("-R").arg(path));
    #[cfg(not(any(windows, target_os = "macos")))]
    let started = start(std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)));
    if let Err(e) = started {
        tracing::warn!("could not open the folder: {e}");
    }
}

/// Starts a program and doesn't wait for it, but does take note when it
/// ends: otherwise each one stays in the process list until Pokey quits.
fn start(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Shows a desktop notification; false if there is no way to.
fn notify(summary: &str, body: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        // The texts hold a friend's name: never options.
        start(
            std::process::Command::new("notify-send")
                .args(["--app-name=Pokey", "--icon=pokey", "--", summary, body])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .is_ok()
    }
    #[cfg(target_os = "macos")]
    {
        // AppleScript strings: quotes and backslashes escaped.
        let quote = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "display notification \"{}\" with title \"Pokey\" subtitle \"{}\"",
            quote(body),
            quote(summary)
        );
        start(
            std::process::Command::new("osascript")
                .args(["-e", &script])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .is_ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (summary, body);
        false
    }
}
