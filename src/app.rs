//! The running app: owns the door, the link to the friend, pairing and the
//! config.
//!
//! UIs (window, tray, console) send [`Command`]s and watch [`AppState`].

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use iroh::{Endpoint, EndpointAddr};
use tokio::sync::{mpsc, watch};
use tracing::{Instrument, debug, info, warn};

use crate::{
    config::{Color, Config, Edge, Friend, Profile, Store},
    desktop::{self, Desktop, FakeDesktop},
    fake_friend,
    lend::{self, Lender, LenderEvent},
    link::{self, AbortOnDrop, FriendTarget, LinkEvent, Local},
    pairing,
    protocol::{Input, Message, PROTOCOL_VERSION},
    visit::{
        Emulator,
        bubble::Streamer,
        guest::{self, Colors, Guest, GuestEvent},
        host::{Host, HostEvent, HostSettings},
        overlay::Overlay,
        screen::{self, FakeScreen, Screen},
    },
};

/// How often the config file is re-read to notice pairing done by another
/// process (`pokey pair` / `pokey join`).
const CONFIG_POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppState {
    pub door_open: bool,
    pub keep_door_open: bool,
    /// New releases install themselves.
    pub auto_update: bool,
    /// A visitor's gun leaves holes and goes bang on my screen.
    pub effects: bool,
    pub me: Profile,
    pub friend: Option<FriendState>,
    pub pairing: Pairing,
    /// My cursor is on my friend's screen.
    pub visiting: bool,
    /// My friend's cursor is on my screen.
    pub visitor_here: bool,
    /// My friend flicked me out; I can't visit for a few seconds.
    pub flicked: bool,
    /// How many of my windows are on my friend's screen.
    pub lending: usize,
    /// How many of my friend's windows are on mine.
    pub borrowed: usize,
}

/// How this app visits and hosts.
pub struct Visiting {
    pub desktop: Arc<dyn Desktop>,
    pub emulator: Emulator,
    /// Draw the visitor's cursor (and my bubble) on this screen.
    pub overlay: bool,
    pub guest: GuestKind,
    /// What visitors see in their bubble.
    pub screen: ScreenKind,
    /// Whether I can lend my windows, and where they wait while away.
    pub lending: LendingKind,
    /// What happens to windows my friend lends me.
    pub borrowing: Borrowing,
}

pub enum LendingKind {
    /// Park real windows (Hyprland).
    Native,
    /// One imaginary window (the simulated friend).
    Fake,
    Off,
}

pub enum Borrowing {
    /// Shown in proxy windows by the Pokey window.
    Proxies(mpsc::UnboundedSender<ProxyEvent>),
    /// Nowhere to show them (no window): they are sent straight back.
    Refuse,
    /// The simulated friend: keeps them a few seconds, then sends them back.
    Fake,
}

/// Core → Pokey window: what to do with my friend's lent windows.
#[derive(Debug, Clone)]
pub enum ProxyEvent {
    Open {
        id: u32,
        title: String,
        size: (u32, u32),
        owner: String,
        color: Color,
    },
    Frame {
        id: u32,
        jpeg: Arc<Vec<u8>>,
    },
    Close {
        id: u32,
    },
}

pub enum ScreenKind {
    /// This computer's screen.
    Native,
    /// A made-up picture (the simulated friend).
    Fake,
    /// No bubble.
    Off,
}

pub enum GuestKind {
    /// Capture the real mouse and keyboard at the edge.
    Capture,
    /// The simulated friend's scripted visits.
    Scripted,
    /// Never visit.
    Off,
}

impl Visiting {
    /// This computer's real desktop, input and overlay.
    pub fn native() -> Result<Visiting> {
        Ok(Visiting {
            desktop: desktop::native()?,
            emulator: Emulator::native(),
            overlay: true,
            guest: GuestKind::Capture,
            screen: ScreenKind::Native,
            lending: LendingKind::Native,
            borrowing: Borrowing::Refuse,
        })
    }

    /// This computer's desktop if cursor sharing works here, otherwise one
    /// that turns visitors away and never visits.
    pub fn native_or_unsupported() -> Visiting {
        Visiting::native().unwrap_or_else(|e| {
            warn!("cursor sharing is unavailable: {e:#}");
            Visiting {
                desktop: Arc::new(desktop::Unsupported(format!("{e:#}"))),
                emulator: Emulator::Fake,
                overlay: false,
                guest: GuestKind::Off,
                screen: ScreenKind::Off,
                lending: LendingKind::Off,
                borrowing: Borrowing::Refuse,
            }
        })
    }

    /// An imaginary desktop that only logs (tests and the simulated friend).
    pub fn fake(guest: GuestKind) -> Visiting {
        Visiting {
            desktop: Arc::new(FakeDesktop::default()),
            emulator: Emulator::Fake,
            overlay: false,
            guest,
            screen: ScreenKind::Fake,
            lending: LendingKind::Fake,
            borrowing: Borrowing::Fake,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FriendState {
    pub name: String,
    pub color: Color,
    /// The edge of my desktop that leads to the friend.
    pub edge: Edge,
    pub connected: bool,
    pub door_open: bool,
    /// Their protocol version, when it isn't mine: one of us must update.
    pub mismatch: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Pairing {
    #[default]
    Idle,
    /// Asking the pairing server for a code.
    Contacting,
    /// Showing this code until the friend types it in.
    ShowingCode(String),
    /// Joining with a code the friend gave.
    Joining,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    SetDoor(bool),
    SetKeepDoorOpen(bool),
    SetProfile(Profile),
    /// Moves the edge that leads to the friend (mirrored on their side).
    SetEdge(Edge),
    /// Gets a code to give the friend; `edge` is where they will sit.
    StartPairing {
        edge: Edge,
    },
    /// Pairs with a code the friend gave.
    JoinPairing {
        code: String,
    },
    CancelPairing,
    ForgetFriend,
    /// The eject key at home: flick the visitor off my screen.
    Flick,
    /// Lend the focused window to my friend (Ctrl+Alt+S).
    Lend,
    /// Bring every lent window home.
    ReturnLent,
    /// Install new releases automatically, or not.
    SetAutoUpdate(bool),
    /// "Allow effects": gun shots on my screen.
    SetEffects(bool),
    /// Pokey window → core: input on a proxy of my friend's window; `at` is
    /// the pointer as a fraction of the window.
    BorrowedInput {
        id: u32,
        at: (f64, f64),
        input: Input,
    },
    /// A proxy's picture area has this size now.
    BorrowedResize {
        id: u32,
        size: (u32, u32),
    },
    /// A proxy showed a frame; send the next.
    BorrowedFrameShown {
        id: u32,
    },
    /// A proxy was closed: give the window back.
    BorrowedClosed {
        id: u32,
    },
    Quit,
}

enum PairingEvent {
    Code(String),
    Done(Result<Friend>),
}

/// Runs until [`Command::Quit`] or until every command sender is dropped.
///
/// `friend_addr` overrides how the friend is dialed (used by fake-friend
/// mode); normally the friend is found by endpoint id.
pub async fn run(
    endpoint: Endpoint,
    store: Store,
    friend_addr: Option<EndpointAddr>,
    visiting: Visiting,
    mut commands: mpsc::UnboundedReceiver<Command>,
    state: watch::Sender<AppState>,
) -> Result<()> {
    let mut config = store.load_config()?;
    let mut pairing = Pairing::Idle;
    let mut pairing_task: Option<AbortOnDrop<()>> = None;
    let (pairing_tx, mut pairing_events) = mpsc::unbounded_channel();
    let (local, _) = watch::channel(Local {
        door_open: config.door_on_launch(),
        profile: config.me.clone(),
        edge: config.friend().map(|f| f.edge).unwrap_or_default(),
        edge_moves: 0,
    });
    let mut friend = friend_state(&config);
    let (mut _link, mut events, mut link_out) =
        start_link(&endpoint, &config, friend_addr.as_ref(), &local);

    // Visiting: the host shows a visitor on my screen, the guest takes my
    // cursor to my friend's. Both talk to the friend through `out`.
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(1024);
    let (host_tx, host_rx) = mpsc::channel::<HostEvent>(1024);
    let (guest_tx, guest_rx) = mpsc::channel::<GuestEvent>(8);
    let (colors, colors_rx) = watch::channel(colors_for(&config, &friend));
    let (host_settings, host_settings_rx) = watch::channel(host_settings_for(
        &config,
        &friend,
        local.borrow().door_open,
    ));
    let (permit, permit_rx) = watch::channel::<Option<Edge>>(None);
    let (visitor_here_tx, mut visitor_here) = watch::channel(false);
    let (visiting_tx, mut visiting_now) = watch::channel(false);
    let (flicked_tx, mut flicked) = watch::channel(false);
    let overlay = if visiting.overlay {
        Overlay::spawn()
            .inspect_err(|e| warn!("cannot draw your friend's cursor: {e:#}"))
            .ok()
    } else {
        None
    };
    let streamer = match visiting.screen {
        ScreenKind::Native => Some(Streamer::spawn(screen::native, out_tx.clone())),
        ScreenKind::Fake => Some(Streamer::spawn(
            || Ok(Box::new(FakeScreen) as Box<dyn Screen>),
            out_tx.clone(),
        )),
        ScreenKind::Off => None,
    };
    let host = Host::new(
        visiting.desktop.clone(),
        visiting.emulator,
        overlay.clone(),
        host_settings_rx,
        out_tx.clone(),
        visitor_here_tx,
        streamer,
    );
    let host_task = tokio::spawn(host.run(host_rx).in_current_span());

    // Lending: my windows on my friend's screen.
    let (lender_tx, lender_rx) = mpsc::channel::<LenderEvent>(256);
    let (lending_tx, mut lending_now) = watch::channel(0usize);
    let parking: Option<LendingParts> = match visiting.lending {
        LendingKind::Native => match lend::native_parking() {
            Ok(parking) => Some((parking, Emulator::native(), screen::native)),
            Err(e) => {
                info!("lending windows is unavailable: {e:#}");
                None
            }
        },
        LendingKind::Fake => Some((
            Box::new(lend::FakeParking::default()),
            Emulator::Fake,
            fake_screen,
        )),
        LendingKind::Off => None,
    };
    let lender_task = parking.map(|(parking, emulator, screen)| {
        let lender = Lender::new(
            parking,
            visiting.desktop.clone(),
            emulator,
            screen,
            out_tx.clone(),
            lending_tx,
        );
        tokio::spawn(lender.run(lender_rx).in_current_span())
    });
    let mut borrowed = Borrowed::new(visiting.borrowing, out_tx.clone());
    let (guest_done_tx, guest_done) = tokio::sync::oneshot::channel::<()>();
    match visiting.guest {
        GuestKind::Capture => {
            // Cursor capture is not `Send`: it gets a thread of its own.
            let guest = Guest {
                desktop: visiting.desktop.clone(),
                overlay,
                colors: colors_rx,
                out: out_tx.clone(),
                visiting: visiting_tx,
                flicked: flicked_tx,
            };
            let span = tracing::Span::current();
            std::thread::Builder::new()
                .name("pokey-capture".into())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    match runtime {
                        Ok(runtime) => runtime
                            .block_on(guest::run(guest, permit_rx, guest_rx).instrument(span)),
                        Err(e) => warn!("cannot start cursor capture: {e}"),
                    }
                    let _ = guest_done_tx.send(());
                })?;
        }
        GuestKind::Scripted => {
            let script =
                fake_friend::visit_script(permit_rx, guest_rx, out_tx.clone(), visiting_tx);
            tokio::spawn(
                async move {
                    script.await;
                    let _ = guest_done_tx.send(());
                }
                .in_current_span(),
            );
        }
        GuestKind::Off => drop((permit_rx, guest_rx, visiting_tx, flicked_tx, guest_done_tx)),
    }
    let mut poll = tokio::time::interval(CONFIG_POLL);
    poll.tick().await;

    info!(
        door_open = local.borrow().door_open,
        paired = config.friend().is_some(),
        "pokey is running"
    );

    loop {
        let door_open = local.borrow().door_open;
        let can_visit = friend
            .as_ref()
            .filter(|f| f.connected && f.door_open)
            .map(|f| f.edge);
        permit.send_if_modified(|p| replace(p, can_visit));
        let settings = host_settings_for(&config, &friend, door_open);
        host_settings.send_if_modified(|s| replace(s, settings));
        colors.send_if_modified(|c| replace(c, colors_for(&config, &friend)));
        state.send_replace(AppState {
            door_open,
            keep_door_open: config.keep_door_open,
            auto_update: !config.auto_update_off,
            effects: !config.effects_off,
            me: config.me.clone(),
            friend: friend.clone(),
            pairing: pairing.clone(),
            visiting: *visiting_now.borrow(),
            visitor_here: *visitor_here.borrow(),
            flicked: *flicked.borrow(),
            lending: *lending_now.borrow(),
            borrowed: borrowed.count(),
        });

        tokio::select! {
            command = commands.recv() => match command {
                None | Some(Command::Quit) => break,
                Some(Command::SetDoor(open)) => {
                    if !open {
                        borrowed.give_all_back().await;
                    }
                    local.send_modify(|l| l.door_open = open);
                    info!("door {}", if open { "opened" } else { "closed" });
                    save(&store, &mut config, |c| c.door_open = open);
                }
                Some(Command::SetKeepDoorOpen(keep)) => {
                    let open = local.borrow().door_open;
                    save(&store, &mut config, |c| {
                        c.keep_door_open = keep;
                        c.door_open = open;
                    });
                }
                Some(Command::SetAutoUpdate(on)) => {
                    save(&store, &mut config, |c| c.auto_update_off = !on);
                }
                Some(Command::SetEffects(on)) => {
                    save(&store, &mut config, |c| c.effects_off = !on);
                }
                Some(Command::SetProfile(profile)) => {
                    local.send_modify(|l| l.profile = profile.clone());
                    save(&store, &mut config, |c| c.me = profile.clone());
                }
                Some(Command::SetEdge(edge)) => {
                    if config.friend().is_some() {
                        local.send_modify(|l| {
                            l.edge = edge;
                            l.edge_moves += 1;
                        });
                        save(&store, &mut config, |c| set_friend_edge(c, edge));
                        friend = friend_state(&config).map(|f| keep_live(f, friend.as_ref()));
                    }
                }
                Some(Command::StartPairing { edge }) => {
                    pairing = Pairing::Contacting;
                    pairing_task = Some(spawn_pairing(&endpoint, &config.me, PairWith::Host(edge), &pairing_tx));
                }
                Some(Command::JoinPairing { code }) => {
                    pairing = Pairing::Joining;
                    pairing_task = Some(spawn_pairing(&endpoint, &config.me, PairWith::Code(code), &pairing_tx));
                }
                Some(Command::CancelPairing) => {
                    pairing_task = None;
                    pairing = Pairing::Idle;
                }
                Some(Command::Flick) => {
                    let _ = host_tx.send(HostEvent::Flick).await;
                }
                Some(Command::Lend) => {
                    let allowed = friend.as_ref().is_some_and(|f| f.connected && f.door_open);
                    if !allowed {
                        info!("your friend's door is closed: nothing to lend to");
                    } else if lender_task.is_none() {
                        info!("lending windows is not supported here yet");
                    } else {
                        let _ = lender_tx.send(LenderEvent::LendFocused).await;
                    }
                }
                Some(Command::ReturnLent) => {
                    let _ = lender_tx.send(LenderEvent::ReturnAll).await;
                }
                Some(Command::BorrowedInput { id, at, input }) => {
                    let _ = out_tx.try_send(Message::LendInput { id, at, input });
                }
                Some(Command::BorrowedResize { id, size }) => {
                    let _ = out_tx.try_send(Message::LendResize { id, size });
                }
                Some(Command::BorrowedFrameShown { id }) => {
                    let _ = out_tx.try_send(Message::LendFrameAck { id });
                }
                Some(Command::BorrowedClosed { id }) => borrowed.give_back(id).await,
                Some(Command::ForgetFriend) => {
                    info!("forgetting friend");
                    save(&store, &mut config, Config::forget_friend);
                    friend = friend_state(&config);
                    (_link, events, link_out) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
                }
            },
            Some(event) = pairing_events.recv() => match event {
                PairingEvent::Code(code) => {
                    if pairing_task.is_some() {
                        pairing = Pairing::ShowingCode(code);
                    }
                }
                PairingEvent::Done(Ok(new_friend)) => {
                    info!(friend = %new_friend.name, "paired");
                    pairing_task = None;
                    pairing = Pairing::Idle;
                    let edge = new_friend.edge;
                    save(&store, &mut config, |c| c.set_friend(new_friend.clone()));
                    local.send_modify(|l| l.edge = edge);
                    friend = friend_state(&config);
                    (_link, events, link_out) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
                }
                PairingEvent::Done(Err(e)) => {
                    warn!("pairing failed: {e:#}");
                    pairing_task = None;
                    pairing = Pairing::Failed(format!("{e:#}"));
                }
            },
            Some(message) = out_rx.recv() => {
                // Dropped when disconnected or congested: input is live, not queued.
                let _ = link_out.try_send(message);
            }
            Ok(()) = visitor_here.changed() => {}
            Ok(()) = visiting_now.changed() => {}
            Ok(()) = flicked.changed() => {}
            Ok(()) = lending_now.changed() => {}
            () = borrowed.tick() => {}
            Some(event) = events.recv() => {
                match &event {
                    LinkEvent::Visit(Message::SendHome { reason }) => {
                        let _ = guest_tx.send(GuestEvent::Home(*reason)).await;
                    }
                    LinkEvent::Visit(Message::Shot) => {
                        let _ = guest_tx.try_send(GuestEvent::Shot);
                    }
                    LinkEvent::Visit(Message::Bubble { along, cursor, jpeg }) => {
                        // Dropped when the visitor's side is busy: the next
                        // frame is newer anyway.
                        let _ = guest_tx.try_send(GuestEvent::Bubble {
                            along: *along,
                            cursor: *cursor,
                            jpeg: jpeg.clone(),
                        });
                    }
                    LinkEvent::Visit(
                        message @ (Message::LendInput { .. }
                        | Message::LendResize { .. }
                        | Message::LendFrameAck { .. }
                        | Message::LendReturn { .. }),
                    ) => {
                        let _ = lender_tx.send(LenderEvent::FromFriend(message.clone())).await;
                    }
                    LinkEvent::Visit(
                        message @ (Message::Lend { .. }
                        | Message::LendFrame { .. }
                        | Message::LendEnded { .. }),
                    ) => {
                        let door_open = local.borrow().door_open;
                        let owner = friend.as_ref().map(|f| (f.name.clone(), f.color));
                        borrowed.on_message(message.clone(), door_open, owner).await;
                    }
                    LinkEvent::FriendDoor { open: false } => {
                        let _ = lender_tx.send(LenderEvent::ReturnAll).await;
                    }
                    LinkEvent::Visit(message) => {
                        let _ = host_tx.send(HostEvent::Message(message.clone())).await;
                    }
                    LinkEvent::Disconnected => {
                        let _ = host_tx.send(HostEvent::Disconnected).await;
                        let _ = lender_tx.send(LenderEvent::Disconnected).await;
                        borrowed.clear();
                    }
                    _ => {}
                }
                if let Some(live) = friend.as_mut() {
                    match event {
                        LinkEvent::Visit(_) => {}
                        LinkEvent::VersionMismatch { theirs } => {
                            warn!(theirs, ours = PROTOCOL_VERSION, "your friend runs another version of Pokey");
                            live.mismatch = Some(theirs);
                        }
                        LinkEvent::Connected { name, color, door_open } => {
                            live.connected = true;
                            live.mismatch = None;
                            live.door_open = door_open;
                            save_friend_profile(&store, &mut config, live, name, color);
                        }
                        LinkEvent::FriendDoor { open } => {
                            info!("{}'s door {}", live.name, if open { "opened" } else { "closed" });
                            live.door_open = open;
                        }
                        LinkEvent::FriendProfile { name, color } => {
                            save_friend_profile(&store, &mut config, live, name, color);
                        }
                        LinkEvent::FriendEdge { edge } => {
                            let mine = edge.mirror();
                            info!("{} moved the border: they now sit on your {mine} side", live.name);
                            live.edge = mine;
                            local.send_modify(|l| l.edge = mine);
                            save(&store, &mut config, |c| set_friend_edge(c, mine));
                        }
                        LinkEvent::Disconnected => {
                            live.connected = false;
                            live.door_open = false;
                        }
                    }
                }
            }
            _ = poll.tick() => {
                match store.load_config() {
                    Ok(on_disk) if on_disk.friends != config.friends || on_disk.me != config.me => {
                        info!("pairing changed on disk, reconnecting");
                        config.friends = on_disk.friends;
                        config.me = on_disk.me;
                        local.send_modify(|l| {
                            l.profile = config.me.clone();
                            l.edge = config.friend().map(|f| f.edge).unwrap_or_default();
                        });
                        friend = friend_state(&config);
                        (_link, events, link_out) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
                    }
                    Ok(_) => {}
                    Err(e) => warn!("could not re-read config: {e:#}"),
                }
            }
        }
    }

    // Closing the channels lets the guest give the cursor back and the host
    // release anything the visitor holds.
    drop((permit, host_tx, guest_tx, host_settings, colors, lender_tx));
    let stop = async {
        let _ = host_task.await;
        let _ = guest_done.await;
        if let Some(lender) = lender_task {
            let _ = lender.await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(2), stop)
        .await
        .is_err()
    {
        warn!("visiting did not stop in time");
    }
    Ok(())
}

fn colors_for(config: &Config, friend: &Option<FriendState>) -> Colors {
    Colors {
        me: config.me.color,
        friend: friend.as_ref().map(|f| f.color).unwrap_or_default(),
    }
}

/// Windows my friend lent me.
struct Borrowed {
    kind: Borrowing,
    out: mpsc::Sender<Message>,
    /// Id and, for the fake friend, when to give it back.
    windows: Vec<(u32, Option<tokio::time::Instant>)>,
}

impl Borrowed {
    fn new(kind: Borrowing, out: mpsc::Sender<Message>) -> Self {
        Borrowed {
            kind,
            out,
            windows: Vec::new(),
        }
    }

    fn count(&self) -> usize {
        self.windows.len()
    }

    fn has(&self, id: u32) -> bool {
        self.windows.iter().any(|(w, _)| *w == id)
    }

    /// Forgets the window and closes its proxy.
    fn forget(&mut self, id: u32) {
        self.windows.retain(|(w, _)| *w != id);
        if let Borrowing::Proxies(proxies) = &self.kind {
            let _ = proxies.send(ProxyEvent::Close { id });
        }
    }

    /// Gives the window back to my friend.
    async fn give_back(&mut self, id: u32) {
        if self.has(id) {
            self.forget(id);
            let _ = self.out.send(Message::LendReturn { id }).await;
        }
    }

    /// My door closed: borrowing needs it open.
    async fn give_all_back(&mut self) {
        let ids: Vec<u32> = self.windows.iter().map(|(id, _)| *id).collect();
        for id in ids {
            info!("door closed: giving your friend's window back");
            self.give_back(id).await;
        }
    }

    /// The connection went away: the windows went home on their own.
    fn clear(&mut self) {
        let ids: Vec<u32> = self.windows.iter().map(|(id, _)| *id).collect();
        for id in ids {
            self.forget(id);
        }
    }

    async fn on_message(
        &mut self,
        message: Message,
        door_open: bool,
        owner: Option<(String, Color)>,
    ) {
        match message {
            Message::Lend { id, title, size } => {
                if !door_open {
                    info!(%title, "your door is closed: sending your friend's window back");
                    let _ = self.out.send(Message::LendReturn { id }).await;
                    return;
                }
                match &self.kind {
                    Borrowing::Fake => {
                        info!(%title, "fake friend borrows your window for 8 s");
                        let back = tokio::time::Instant::now() + Duration::from_secs(8);
                        self.windows.push((id, Some(back)));
                    }
                    Borrowing::Refuse => {
                        info!(%title, "your friend lent you a window, but there's no Pokey window to show it in: sending it back");
                        let _ = self.out.send(Message::LendReturn { id }).await;
                    }
                    Borrowing::Proxies(proxies) => {
                        let (owner, color) =
                            owner.unwrap_or_else(|| ("Your friend".into(), Color::DEFAULT));
                        info!(%title, "your friend lent you a window");
                        let opened = proxies.send(ProxyEvent::Open {
                            id,
                            title,
                            size,
                            owner,
                            color,
                        });
                        if opened.is_ok() {
                            self.windows.push((id, None));
                        } else {
                            let _ = self.out.send(Message::LendReturn { id }).await;
                        }
                    }
                }
            }
            Message::LendFrame { id, jpeg } if self.has(id) => match &self.kind {
                Borrowing::Proxies(proxies) => {
                    let _ = proxies.send(ProxyEvent::Frame {
                        id,
                        jpeg: Arc::new(jpeg),
                    });
                }
                _ => {
                    debug!(id, bytes = jpeg.len(), "lent window frame");
                    let _ = self.out.send(Message::LendFrameAck { id }).await;
                }
            },
            Message::LendEnded { id } if self.has(id) => {
                info!("your friend's window went home");
                self.forget(id);
            }
            _ => {}
        }
    }

    /// Resolves when a borrowed window is due back (the fake friend's).
    async fn tick(&mut self) {
        let next = self.windows.iter().filter_map(|(_, back)| *back).min();
        match next {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
        let now = tokio::time::Instant::now();
        let due: Vec<u32> = self
            .windows
            .iter()
            .filter(|(_, back)| back.is_some_and(|b| b <= now))
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            info!("giving a borrowed window back");
            self.give_back(id).await;
        }
    }
}

/// Where lent windows wait, how input reaches them, how they are captured.
type LendingParts = (
    Box<dyn lend::Parking>,
    Emulator,
    fn() -> Result<Box<dyn Screen>>,
);

fn fake_screen() -> Result<Box<dyn Screen>> {
    Ok(Box::new(FakeScreen))
}

fn replace<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

fn host_settings_for(
    config: &Config,
    friend: &Option<FriendState>,
    door_open: bool,
) -> HostSettings {
    HostSettings {
        door_open,
        edge: friend.as_ref().map(|f| f.edge).unwrap_or_default(),
        friend_name: friend.as_ref().map_or_else(
            || config.friend().map(|f| f.name.clone()).unwrap_or_default(),
            |f| f.name.clone(),
        ),
        friend_color: friend.as_ref().map(|f| f.color).unwrap_or_default(),
        effects: !config.effects_off,
    }
}

enum PairWith {
    Host(Edge),
    Code(String),
}

fn spawn_pairing(
    endpoint: &Endpoint,
    me: &Profile,
    with: PairWith,
    events: &mpsc::UnboundedSender<PairingEvent>,
) -> AbortOnDrop<()> {
    let me = me.clone();
    let my_id = endpoint.id();
    let events = events.clone();
    AbortOnDrop(tokio::spawn(
        async move {
            let result = match with {
                PairWith::Host(edge) => {
                    let code_events = events.clone();
                    pairing::host(&me, my_id, edge, move |code| {
                        let _ = code_events.send(PairingEvent::Code(code.to_string()));
                    })
                    .await
                }
                PairWith::Code(code) => pairing::join(&code, &me, my_id).await,
            };
            let _ = events.send(PairingEvent::Done(result));
        }
        .in_current_span(),
    ))
}

/// Applies `change` to the config on disk and in memory. A failed save is
/// logged, not fatal: the app keeps running with the in-memory value.
fn save(store: &Store, config: &mut Config, change: impl Fn(&mut Config)) {
    change(config);
    if let Err(e) = store.update(&change) {
        warn!("could not save settings: {e:#}");
    }
}

fn set_friend_edge(config: &mut Config, edge: Edge) {
    if let Some(friend) = config.friends.first_mut() {
        friend.edge = edge;
    }
}

fn save_friend_profile(
    store: &Store,
    config: &mut Config,
    live: &mut FriendState,
    name: String,
    color: Color,
) {
    if live.name == name && live.color == color {
        return;
    }
    live.name = name.clone();
    live.color = color;
    save(store, config, |c| {
        if let Some(friend) = c.friends.first_mut() {
            friend.name = name.clone();
            friend.color = color;
        }
    });
}

fn friend_state(config: &Config) -> Option<FriendState> {
    config.friend().map(|f| FriendState {
        name: f.name.clone(),
        color: f.color,
        edge: f.edge,
        connected: false,
        door_open: false,
        mismatch: None,
    })
}

/// Keeps the connection status of `previous` on a freshly built state.
fn keep_live(mut fresh: FriendState, previous: Option<&FriendState>) -> FriendState {
    if let Some(previous) = previous {
        fresh.connected = previous.connected;
        fresh.door_open = previous.door_open;
        fresh.mismatch = previous.mismatch;
    }
    fresh
}

fn start_link(
    endpoint: &Endpoint,
    config: &Config,
    friend_addr: Option<&EndpointAddr>,
    local: &watch::Sender<Local>,
) -> (
    AbortOnDrop<()>,
    mpsc::Receiver<LinkEvent>,
    mpsc::Sender<Message>,
) {
    let (tx, rx) = mpsc::channel(256);
    let (out_tx, out_rx) = mpsc::channel(1024);
    let task = match config.friend() {
        Some(friend) => {
            let target = match friend_addr {
                Some(addr) if addr.id == friend.id => FriendTarget {
                    id: friend.id,
                    addr: addr.clone(),
                },
                _ => FriendTarget::by_id(friend.id),
            };
            tokio::spawn(
                link::run(endpoint.clone(), target, local.subscribe(), out_rx, tx)
                    .in_current_span(),
            )
        }
        None => tokio::spawn(link::reject_strangers(endpoint.clone()).in_current_span()),
    };
    (AbortOnDrop(task), rx, out_tx)
}
