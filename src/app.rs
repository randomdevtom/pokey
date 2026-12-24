//! The running app: owns the door, the links to my neighbors in the row,
//! pairing and the config.
//!
//! UIs (window, tray, console) send [`Command`]s and watch [`AppState`].

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use iroh::{Endpoint, EndpointAddr, EndpointId};
use tokio::sync::{mpsc, watch};
use tracing::{Instrument, debug, info, warn};

use crate::{
    config::{Color, Config, Edge, Friend, Profile, Store},
    desktop::{self, Desktop, FakeDesktop},
    fake_friend,
    files::{self, Files, FilesEvent, FilesState},
    lend::{self, Lender, LenderEvent},
    link::{self, AbortOnDrop, Doorman, FriendTarget, LinkEvent, Local},
    pairing,
    protocol::{Input, Message, Outbox, PROTOCOL_VERSION, PartyAd, Peer, Person, Status},
    visit::{
        Emulator,
        bubble::Streamer,
        guest::{self, Colors, Guest, GuestEvent},
        host::{Host, HostEvent, HostSettings, HostWatches, Visitor},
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
    /// Visitors can take my windows.
    pub steal: bool,
    /// Files from friends come straight into the temporary folder.
    pub auto_files: bool,
    /// Visiting shows the neighbor's whole screen over mine.
    pub whole_screen: bool,
    /// The Pokey window in dark colors.
    pub dark: bool,
    /// My battle mode switch.
    pub battle: bool,
    /// The guns picked in the gun shop.
    pub guns: Vec<crate::protocol::Weapon>,
    /// The party I'm in.
    pub party: Option<PartyView>,
    /// How joining a party went, while it's going or when it failed.
    pub party_note: Option<String>,
    /// Pokey starts (hidden) when I log in.
    pub start_at_login: bool,
    /// Why starting at login may not work here, or why turning it on
    /// failed.
    pub start_at_login_note: Option<String>,
    pub me: Profile,
    /// My neighbors in the row, ordered by edge (left first).
    pub friends: Vec<FriendState>,
    pub pairing: Pairing,
    /// My cursor is on a neighbor's screen.
    pub visiting: bool,
    /// A neighbor's cursor is on my screen.
    pub visitor_here: bool,
    /// Who's on my screen.
    pub visitor: Option<crate::protocol::Guest>,
    /// A neighbor flicked me out; I can't visit them for a few seconds.
    pub flicked: bool,
    /// How many of my windows are on my neighbors' screens.
    pub lending: usize,
    /// How many of my neighbors' windows are on mine.
    pub borrowed: usize,
    /// Windows and visitors going through me, from one neighbor to the
    /// other.
    pub passing: usize,
    /// Files offered to me, on their way, and just done.
    pub files: FilesState,
    /// What doesn't work right now, in plain words.
    pub problems: crate::problems::Problems,
}

impl AppState {
    /// The neighbor behind that edge of my desktop.
    pub fn friend_on(&self, edge: Edge) -> Option<&FriendState> {
        self.friends.iter().find(|f| f.edge == Some(edge))
    }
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
    /// Where files I accept are saved.
    pub files_dir: PathBuf,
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
    /// Keeps them, unseen, until told otherwise (tests).
    Keep,
}

/// Core → Pokey window: what to do with my friend's lent windows.
#[derive(Debug, Clone)]
pub enum ProxyEvent {
    Open {
        id: u32,
        title: String,
        size: (u32, u32),
        /// Whose it is, as shown ("Sam", or "Sam via Kim").
        owner: String,
        color: Color,
        /// The edge leading to whoever lent it to me.
        from: Peer,
    },
    /// The next frame of its video.
    Frame {
        id: u32,
        video: Arc<Vec<u8>>,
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
    /// Visits driven from outside (tests): messages to send to neighbors
    /// go in, what they send the visitor comes out.
    Driven {
        to_friends: mpsc::Receiver<(Peer, Message)>,
        from_friends: mpsc::Sender<(Peer, GuestEvent)>,
    },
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
            files_dir: files::downloads_dir(),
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
                files_dir: files::downloads_dir(),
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
            files_dir: std::env::temp_dir().join("pokey-fake-files"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FriendState {
    /// Their computer's id.
    pub id: [u8; 32],
    pub name: String,
    pub color: Color,
    /// The edge of my desktop that leads to them, when they sit next to me
    /// (by my choice, or in a party).
    pub edge: Option<Edge>,
    /// On my friends list (not only in my party).
    pub friend: bool,
    /// The party they host, which I can join.
    pub party_ad: Option<PartyAd>,
    /// Who's on their screen.
    pub guest: Option<crate::protocol::Guest>,
    pub connected: bool,
    pub door_open: bool,
    /// Their protocol version, when it isn't mine: one of us must update.
    pub mismatch: Option<u16>,
    /// Kept out: my door stays closed to them alone.
    pub blocked: bool,
    /// Who sits past them in the row, nearest first.
    pub beyond: Vec<Person>,
    /// How many doors from me on their side of my street (0: next door).
    pub place: u32,
    /// Who they are to the visiting code.
    pub peer: Peer,
    /// Their battle mode switch.
    pub battle: bool,
}

/// The party I'm in, for the window.
#[derive(Debug, Clone, PartialEq)]
pub struct PartyView {
    /// It's mine: I can reorder and remove people.
    pub hosting: bool,
    pub host_name: String,
    /// The short code: anyone with it can join while the host is online.
    pub code: String,
    /// The host's battle switch, which counts for everyone.
    pub battle: bool,
    /// Everyone, me too, in circle order.
    pub members: Vec<PartyMemberView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartyMemberView {
    pub id: [u8; 32],
    pub name: String,
    pub color: Color,
    pub me: bool,
    pub connected: bool,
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
    /// Takes my pointer across that edge to the neighbor there, as if I'd
    /// slid it over.
    GoIn(Edge),
    /// Takes my pointer straight onto that friend's screen, wherever they
    /// are on my street (a door was clicked).
    Visit([u8; 32]),
    /// Puts a friend on my street, `index` doors out on `side` (`None`:
    /// takes them off it).
    Place {
        id: [u8; 32],
        side: Option<Edge>,
        index: usize,
    },
    SetKeepDoorOpen(bool),
    SetProfile(Profile),
    /// Moves the neighbor behind `from` to the `to` edge (mirrored on their
    /// side). Refused when someone already sits there.
    MoveFriend {
        from: Edge,
        to: Edge,
    },
    /// Gets a code to give a friend; `edge` is where they will sit (`None`:
    /// on my friends list only).
    StartPairing {
        edge: Option<Edge>,
    },
    /// Seats a friend on that side of me, or takes them off it.
    SetSeat {
        id: [u8; 32],
        seat: Option<Edge>,
    },
    /// Unpairs a friend.
    ForgetById([u8; 32]),
    /// Keep a friend out (or let them back in).
    BlockById {
        id: [u8; 32],
        blocked: bool,
    },
    /// Starts a party with me as its host.
    StartParty,
    /// Joins a friend's party (from their ad).
    JoinParty {
        host: [u8; 32],
        token: u64,
    },
    /// Joins a party with its code: the long one, or a short invite.
    JoinPartyCode(String),
    /// Makes a short code that lets one person into my party.
    LeaveParty,
    /// Host: moves someone one place on in the circle (or back).
    PartyMove {
        id: [u8; 32],
        later: bool,
    },
    /// Host: takes someone out of the party.
    PartyRemove([u8; 32]),
    /// Pairs with a code the friend gave.
    JoinPairing {
        code: String,
    },
    CancelPairing,
    /// Unpairs the neighbor behind that edge.
    ForgetFriend(Edge),
    /// The eject key at home: flick the visitor off my screen.
    Flick,
    /// Lend the focused window (Ctrl+Alt+S): to the neighbor behind that
    /// edge, or with `None` to the nearest neighbor whose door is open.
    Lend(Option<Edge>),
    /// Bring every lent window home.
    ReturnLent,
    /// Install new releases automatically, or not.
    SetAutoUpdate(bool),
    SetStartAtLogin(bool),
    /// "Allow effects": gun shots on my screen.
    SetEffects(bool),
    /// Files from friends come straight into the temporary folder.
    SetAutoFiles(bool),
    /// Visitors can take my windows.
    SetSteal(bool),
    /// Battle mode on or off.
    SetBattle(bool),
    /// The guns the gun key goes through.
    SetGuns(Vec<crate::protocol::Weapon>),
    /// The gun key (`Ctrl+Alt+G`) at home.
    Gun,
    /// My left button while my gun is out (`pokey trigger down|up`).
    Trigger(bool),
    /// "Show their whole screen when I visit".
    SetWholeScreen(bool),
    SetDark(bool),
    /// Ask every connected neighbor for their log (`pokey logs`).
    FetchLogs,
    /// Pokey window → core: input on a proxy of a neighbor's window; `at` is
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
    /// Hand a neighbor's window on to the neighbor behind `to` (toward
    /// whoever lent it: give it back).
    PassBorrowed {
        id: u32,
        to: Edge,
    },
    /// A proxy window gained or lost focus (Ctrl+Alt+S passes the focused
    /// one on).
    BorrowedFocus {
        id: u32,
        focused: bool,
    },
    /// Keep the neighbor behind `edge` out (or let them back in).
    SetBlocked {
        edge: Edge,
        blocked: bool,
    },
    /// Offer a file to that friend (or, with `None`, the only one).
    SendFile {
        path: PathBuf,
        to: Option<FileTo>,
    },
    AcceptFile(u32),
    DeclineFile(u32),
    /// Hand an offered file on down the row.
    PassFile {
        id: u32,
        to: Edge,
    },
    CancelFile(u32),
    Quit,
}

/// Who a file goes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FileTo {
    /// The friend next door on that side.
    Side(Edge),
    Friend([u8; 32]),
}

/// How a typed-in short party code is going.
enum InviteEvent {
    /// It turned into the long party code (or it failed).
    Redeemed(Result<String>),
}

enum PairingEvent {
    Code(String),
    Done(Result<Friend>),
}

/// A paired friend sitting behind one edge of my desktop, and the link to
/// them.
struct Neighbor {
    id: EndpointId,
    /// Its peer, as the visiting code knows it.
    peer: Peer,
    /// Which link this is: events from an older one are ignored.
    generation: u64,
    state: FriendState,
    /// What the link tells them about me.
    local: watch::Sender<Local>,
    /// Messages to them.
    out: mpsc::Sender<Message>,
    _link: AbortOnDrop<()>,
}

impl Neighbor {
    fn peer(&self) -> Peer {
        self.peer
    }
}

/// Shows who turned us away (unpaired us), or nothing.
fn report_unpaired(names: &std::collections::BTreeSet<String>) {
    use crate::problems::{Area, clear, set};
    if names.is_empty() {
        return clear(Area::Friends);
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    set(
        Area::Friends,
        format!(
            "{} no longer has you as a friend. Pair again to visit, or remove them here.",
            names.join(", ")
        ),
    );
}

/// Each neighbor's queue of messages to them, by peer: what the postman
/// delivers to.
type Mailboxes = Arc<std::sync::Mutex<Vec<(Peer, mpsc::Sender<Message>)>>>;

fn mailboxes_of(neighbors: &[Neighbor]) -> Vec<(Peer, mpsc::Sender<Message>)> {
    neighbors
        .iter()
        .map(|n| (n.peer(), n.out.clone()))
        .collect()
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hands what the host, the guest, files and lending say to each neighbor's
/// link, on a task of its own. They wait for room in `out`; were it emptied
/// by the main loop, a main loop waiting on one of them (a full host queue)
/// would wait forever, and both computers froze mid-battle. Dropped when a
/// link is congested or gone: input is live, not queued. When `stop` fires,
/// what's left is delivered and the postman ends.
async fn postman(
    mailboxes: Mailboxes,
    mut out: mpsc::Receiver<(Peer, Message)>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) {
    let deliver = |to: Peer, message: Message| {
        if let Some((_, mailbox)) = lock(&mailboxes).iter().find(|(peer, _)| *peer == to) {
            let _ = mailbox.try_send(message);
        }
    };
    loop {
        tokio::select! {
            next = out.recv() => match next {
                Some((to, message)) => deliver(to, message),
                None => return,
            },
            _ = &mut stop => {
                while let Ok((to, message)) = out.try_recv() {
                    deliver(to, message);
                }
                return;
            }
        }
    }
}

/// Starts links to neighbors; their events arrive tagged with the friend's
/// id and the link's generation.
struct Links {
    endpoint: Endpoint,
    doorman: Doorman,
    _doorman_task: AbortOnDrop<()>,
    /// Overrides how friends are dialed (fake-friend mode, tests).
    friend_addrs: Vec<EndpointAddr>,
    events: mpsc::Sender<(EndpointId, u64, LinkEvent)>,
    next_generation: u64,
}

impl Links {
    fn start(&mut self, friend: &Friend, door_open: bool, profile: &Profile) -> Neighbor {
        let generation = self.next_generation;
        self.next_generation += 1;
        let (local, local_rx) = watch::channel(Local {
            door_open: door_open && !friend.blocked,
            profile: profile.clone(),
            edge: friend.edge.unwrap_or_default(),
            edge_moves: 0,
            beyond: Vec::new(),
            status: Status::default(),
        });
        let (out, out_rx) = mpsc::channel(1024);
        let (tx, mut rx) = mpsc::channel(256);
        let target = match self.friend_addrs.iter().find(|a| a.id == friend.id) {
            Some(addr) => FriendTarget {
                id: friend.id,
                addr: addr.clone(),
            },
            None => FriendTarget::by_id(friend.id),
        };
        let run = link::run(
            self.endpoint.clone(),
            self.doorman.clone(),
            target,
            local_rx,
            out_rx,
            tx,
        );
        let events = self.events.clone();
        let id = friend.id;
        let forward = async move {
            while let Some(event) = rx.recv().await {
                if events.send((id, generation, event)).await.is_err() {
                    return;
                }
            }
        };
        let task = tokio::spawn(
            async move {
                tokio::join!(run, forward);
            }
            .in_current_span(),
        );
        Neighbor {
            id: friend.id,
            peer: Peer::of(&friend.id),
            generation,
            state: friend_state(friend),
            local,
            out,
            _link: AbortOnDrop(task),
        }
    }
}

/// The parts that act for every neighbor at once; told when a neighbor
/// leaves an edge so nothing of theirs lingers there.
struct Parts {
    host: mpsc::Sender<HostEvent>,
    lender: mpsc::Sender<LenderEvent>,
    files: mpsc::Sender<FilesEvent>,
}

impl Parts {
    async fn neighbor_gone(&self, edge: Peer, borrowed: &mut Borrowed) {
        let _ = self.host.send(HostEvent::Disconnected(edge)).await;
        let _ = self.lender.send(LenderEvent::ReturnFrom(edge)).await;
        let _ = self.files.send(FilesEvent::Gone(edge)).await;
        borrowed.clear(Some(edge)).await;
    }
}

/// Runs until [`Command::Quit`] or until every command sender is dropped.
///
/// `friend_addrs` override how those friends are dialed (fake-friend mode,
/// tests); normally friends are found by endpoint id.
pub async fn run(
    endpoint: Endpoint,
    store: Store,
    friend_addrs: Vec<EndpointAddr>,
    visiting: Visiting,
    mut commands: mpsc::UnboundedReceiver<Command>,
    state: watch::Sender<AppState>,
) -> Result<()> {
    let mut config = store.load_config()?;
    crate::protocol::set_shop(&config.guns);
    let mut pairing = Pairing::Idle;
    let mut pairing_task: Option<AbortOnDrop<()>> = None;
    let (pairing_tx, mut pairing_events) = mpsc::unbounded_channel();
    let mut door_open = config.door_on_launch();
    // Asked of the system once (on Windows it runs reg.exe), then kept.
    crate::autostart::repair();
    let mut start_at_login = crate::autostart::enabled();
    let mut start_at_login_note = crate::autostart::note().map(str::to_string);
    let (doorman, doorman_task) = Doorman::spawn(&endpoint);
    let (link_tx, mut link_events) = mpsc::channel(512);
    let mut links = Links {
        endpoint: endpoint.clone(),
        doorman,
        _doorman_task: doorman_task,
        friend_addrs,
        events: link_tx,
        next_generation: 0,
    };
    let my_id = endpoint.id();
    let mut neighbors: Vec<Neighbor> = peers(&config, my_id)
        .iter()
        .map(|(f, friend)| {
            let mut n = links.start(f, door_open, &config.me);
            n.state.friend = *friend;
            n
        })
        .collect();
    let mut party_joins = links.doorman.party_joins();
    let (knock_tx, mut knocks) = mpsc::channel::<crate::party::Knock>(8);
    let (joined_tx, mut joined) = mpsc::unbounded_channel::<Result<crate::config::Party>>();
    let mut party_note: Option<String> = None;
    let mut _party_join: Option<AbortOnDrop<()>> = None;
    // Short invite codes: made for one person, or typed in to join.
    let (invite_tx, mut invites) = mpsc::unbounded_channel::<InviteEvent>();
    let mut _invite_task: Option<AbortOnDrop<()>> = None;
    // While I host a party: its short code, handed out to whoever types it.
    let mut party_door: Option<(String, AbortOnDrop<()>)> = None;

    // Visiting: the host shows a visitor on my screen, the guest takes my
    // cursor to a neighbor's. Both talk to neighbors through `out`.
    let (out_tx, out_rx) = mpsc::channel::<(Peer, Message)>(1024);
    let mailboxes: Mailboxes = Arc::new(std::sync::Mutex::new(mailboxes_of(&neighbors)));
    let (stop_postman, postman_stopped) = tokio::sync::oneshot::channel();
    let postman_task =
        tokio::spawn(postman(mailboxes.clone(), out_rx, postman_stopped).in_current_span());
    let (host_tx, host_rx) = mpsc::channel::<HostEvent>(1024);
    let (guest_tx, guest_rx) = mpsc::channel::<(Peer, GuestEvent)>(64);
    let (colors, colors_rx) = watch::channel(colors_for(&config, &neighbors));
    let (host_settings, host_settings_rx) =
        watch::channel(host_settings_for(&config, &neighbors, door_open));
    let (permit, permit_rx) = watch::channel::<crate::visit::guest::Way>(Default::default());
    let (visitor_here_tx, mut visitor_here) =
        watch::channel::<Option<crate::visit::host::Visitor>>(None);
    let (visiting_tx, mut visiting_now) = watch::channel::<Option<Peer>>(None);
    let (flicked_tx, mut flicked) = watch::channel(false);
    let (whole_screen_tx, whole_screen_rx) = watch::channel(!config.whole_screen_off);
    let mut problems = crate::problems::subscribe();
    let overlay = if visiting.overlay {
        Overlay::spawn()
            .inspect_err(|e| {
                warn!("cannot draw your friend's cursor: {e:#}");
                crate::problems::set(
                    crate::problems::Area::Overlay,
                    format!("Pokey can't draw on your screen, so you won't see visitors or their screen: {e:#}"),
                );
            })
            .ok()
    } else {
        None
    };
    let screen_kind = visiting.screen;
    let streamer = || match screen_kind {
        ScreenKind::Native => Some(Streamer::spawn(screen::native, out_tx.clone())),
        ScreenKind::Fake => Some(Streamer::spawn(
            || Ok(Box::new(FakeScreen) as Box<dyn Screen>),
            out_tx.clone(),
        )),
        ScreenKind::Off => None,
    };
    let (steals_tx, mut steals) = mpsc::unbounded_channel::<(Peer, (f64, f64))>();
    // "Go in": my pointer is pushed across the edge for me.
    let go_in_desktop = visiting.desktop.clone();
    let go_in_native = matches!(visiting.emulator, Emulator::Native { .. });
    // One host per visitor on my screen at once, each drawing its own
    // pointer and gun, behind one router.
    let mut hosts = Vec::new();
    let mut host_tasks = Vec::new();
    let mut first_emulator = Some(visiting.emulator);
    for slot in 0..crate::visit::overlay::VISITORS {
        let (tx, rx) = mpsc::channel::<HostEvent>(1024);
        let (here_tx, here_rx) = watch::channel::<Option<crate::visit::host::Visitor>>(None);
        // The first host has the emulator made for this app (a test's
        // imaginary one); the others make their own of the same kind.
        let emulator = match first_emulator.take() {
            Some(emulator) => emulator,
            None if go_in_native => Emulator::native(),
            None => Emulator::Fake,
        };
        let host = Host::new(
            visiting.desktop.clone(),
            emulator,
            overlay.as_ref().map(|o| o.for_visitor(slot)),
            host_settings_rx.clone(),
            out_tx.clone(),
            HostWatches {
                visitor_here: here_tx,
                steals: steals_tx.clone(),
            },
            streamer(),
        );
        host_tasks.push(tokio::spawn(host.run(rx).in_current_span()));
        hosts.push((tx, here_rx));
    }
    let host_task = tokio::spawn(
        crate::visit::host::route(hosts, visitor_here_tx, out_tx.clone(), host_rx)
            .in_current_span(),
    );

    // Lending: my windows on my neighbors' screens.
    let (lender_tx, lender_rx) = mpsc::channel::<LenderEvent>(256);
    let (lending_tx, mut lending_now) = watch::channel(0usize);
    let parking: Option<LendingParts> = match visiting.lending {
        LendingKind::Native => {
            match lend::native_parking(Some(store.dir().join(lend::PARKED_FILE))) {
                Ok(parking) => Some((parking, Emulator::native(), lend::native_screen)),
                Err(e) => {
                    info!("lending windows is unavailable: {e:#}");
                    None
                }
            }
        }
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
    // Files: offered, accepted, passed on.
    let (files_tx, files_rx) = mpsc::channel::<FilesEvent>(256);
    let (files_state_tx, mut files_state) = watch::channel(FilesState::default());
    let (file_neighbors, file_neighbors_rx) = watch::channel(Vec::<(Peer, Profile)>::new());
    let (auto_files, auto_files_rx) = watch::channel(!config.files_ask);
    let files_task = tokio::spawn(
        Files::new(
            out_tx.clone(),
            visiting.files_dir.clone(),
            files_state_tx,
            file_neighbors_rx,
        )
        .taking_right_away(auto_files_rx)
        .run(files_rx)
        .in_current_span(),
    );
    let parts = Parts {
        host: host_tx.clone(),
        lender: lender_tx.clone(),
        files: files_tx.clone(),
    };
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
                whole_screen: whole_screen_rx,
            };
            let span = tracing::Span::current();
            std::thread::Builder::new()
                .name("pokey-capture".into())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    // The macOS capture spawns local tasks: it needs a
                    // LocalSet around it, or it panics on start.
                    let (mut permit_rx, mut guest_rx) = (permit_rx, guest_rx);
                    // If the capture code panics, start it again instead of
                    // leaving crossing broken until Pokey restarts.
                    let guarded = async {
                        loop {
                            let run = std::panic::AssertUnwindSafe(guest::run(
                                &guest,
                                &mut permit_rx,
                                &mut guest_rx,
                            ));
                            match futures::FutureExt::catch_unwind(run).await {
                                Ok(()) => break,
                                Err(_) => {
                                    tracing::error!("cursor capture crashed; starting it again");
                                    guest.set_visiting(None);
                                    crate::problems::set(
                                        crate::problems::Area::Crossing,
                                        "Pokey's cursor capture crashed and is starting again.",
                                    );
                                    tokio::time::sleep(Duration::from_secs(5)).await;
                                }
                            }
                        }
                    };
                    match runtime {
                        Ok(runtime) => tokio::task::LocalSet::new()
                            .block_on(&runtime, guarded.instrument(span)),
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
        GuestKind::Driven {
            mut to_friends,
            from_friends,
        } => {
            drop((permit_rx, visiting_tx, flicked_tx, guest_done_tx));
            let out = out_tx.clone();
            tokio::spawn(async move {
                while let Some(message) = to_friends.recv().await {
                    if out.send(message).await.is_err() {
                        return;
                    }
                }
            });
            let mut guest_rx = guest_rx;
            tokio::spawn(async move {
                while let Some(event) = guest_rx.recv().await {
                    if from_friends.send(event).await.is_err() {
                        return;
                    }
                }
            });
        }
    }
    let mut poll = tokio::time::interval(CONFIG_POLL);
    poll.tick().await;

    info!(door_open, friends = neighbors.len(), "pokey is running");
    // The open edges the lender last heard of.
    let mut lend_open: Vec<(Edge, Peer)> = Vec::new();
    // Friends whose Pokey turned us away (they unpaired), by name.
    let mut unpaired = std::collections::BTreeSet::<String>::new();

    let resting = crate::watchdog::MAIN_LOOP.rest_at_end();
    loop {
        crate::watchdog::MAIN_LOOP.beat();
        // The postman delivers to the neighbors as they are now.
        *lock(&mailboxes) = mailboxes_of(&neighbors);
        let hosting = config
            .party
            .as_ref()
            .filter(|p| p.host == my_id)
            .map(|p| (p.short_code(), p.code()));
        if hosting.as_ref().map(|(short, _)| short) != party_door.as_ref().map(|(short, _)| short) {
            party_door = hosting.map(|(short, long)| {
                info!(code = %short, "handing out the party code");
                let task =
                    tokio::spawn(pairing::host_party_code(short.clone(), long).in_current_span());
                (short, AbortOnDrop(task))
            });
        }
        neighbors.sort_by_key(|n| (n.state.edge.map(|e| e == Edge::Right), n.state.place));
        let circle: Option<Vec<Peer>> = config
            .party
            .as_ref()
            .filter(|p| p.members.len() >= 3)
            .map(|p| p.circle(my_id).iter().map(Peer::of).collect());
        let street = way_for(&neighbors, circle.as_deref());
        // The friends next door, connected with their door open: a window
        // dragged against that edge goes to them.
        let open_edges: Vec<(Edge, Peer)> =
            [(Edge::Left, &street.left), (Edge::Right, &street.right)]
                .into_iter()
                .filter_map(|(edge, side)| {
                    side.first()
                        .filter(|(_, open)| *open)
                        .map(|(p, _)| (edge, *p))
                })
                .collect();
        permit.send_if_modified(|p| replace(p, street));
        if replace(&mut lend_open, open_edges.clone()) && lender_task.is_some() {
            let _ = lender_tx.try_send(LenderEvent::Open(open_edges.clone()));
        }
        let mut settings = host_settings_for(&config, &neighbors, door_open);
        settings.away_at = *visiting_now.borrow();
        host_settings.send_if_modified(|s| replace(s, settings));
        colors.send_if_modified(|c| replace(c, colors_for(&config, &neighbors)));
        whole_screen_tx.send_if_modified(|w| replace(w, !config.whole_screen_off));
        // Each `borrow()` holds a read lock until its statement ends, so
        // these are read one statement at a time. Read inside the big one
        // below, `visitor_here` was locked twice at once: a write waiting
        // in between froze this loop for good, still holding
        // `visiting_now`, and the next crossing hung with the mouse taken.
        let is_visiting = visiting_now.borrow().is_some();
        let visitor = visitor_here
            .borrow()
            .as_ref()
            .map(|v| crate::protocol::Guest {
                name: v.name.clone(),
                color: v.color,
            });
        let is_flicked = *flicked.borrow();
        let lending = *lending_now.borrow();
        let files_now = files_state.borrow().clone();
        let problems_now = problems.borrow_and_update().clone();
        state.send_replace(AppState {
            door_open,
            keep_door_open: config.keep_door_open,
            auto_update: !config.auto_update_off,
            effects: !config.effects_off,
            steal: !config.steal_off,
            auto_files: !config.files_ask,
            whole_screen: !config.whole_screen_off,
            dark: config.dark,
            battle: config.battle,
            guns: crate::protocol::shop(),
            party: party_view(&config, &neighbors, my_id),
            party_note: party_note.clone(),
            start_at_login,
            start_at_login_note: start_at_login_note.clone(),
            me: config.me.clone(),
            friends: neighbors.iter().map(|n| n.state.clone()).collect(),
            pairing: pairing.clone(),
            visiting: is_visiting,
            visitor_here: visitor.is_some(),
            visitor: visitor.clone(),
            flicked: is_flicked,
            lending,
            borrowed: borrowed.count(),
            passing: borrowed.passed.len(),
            files: files_now,
            problems: problems_now,
        });
        // Each neighbor hears who sits past me on the other side, and my
        // switches.
        let my_bytes = *my_id.as_bytes();
        let hosting = config.party.as_ref().filter(|p| p.host == my_id);
        let status = Status {
            battle: effective_battle(&config),
            party: hosting.map(|p| PartyAd {
                token: p.token,
                members: p.members.len().min(255) as u8,
            }),
            guest: visitor,
        };
        for n in &neighbors {
            let beyond = row_beyond(&neighbors, n, my_bytes);
            n.local.send_if_modified(|l| {
                let changed = l.beyond != beyond || l.status != status;
                l.beyond = beyond;
                l.status = status.clone();
                changed
            });
        }
        file_neighbors.send_if_modified(|n| {
            replace(
                n,
                neighbors
                    .iter()
                    .map(|n| {
                        (
                            n.peer(),
                            Profile {
                                name: n.state.name.clone(),
                                color: n.state.color,
                            },
                        )
                    })
                    .collect(),
            )
        });

        tokio::select! {
            command = commands.recv() => match command {
                None | Some(Command::Quit) => break,
                Some(Command::SetDoor(open)) => {
                    if !open {
                        borrowed.give_all_back().await;
                    }
                    door_open = open;
                    for n in &neighbors {
                        n.local.send_modify(|l| l.door_open = open && !n.state.blocked);
                    }
                    info!("door {}", if open { "opened" } else { "closed" });
                    save(&store, &mut config, |c| c.door_open = open);
                }
                Some(Command::SetKeepDoorOpen(keep)) => {
                    save(&store, &mut config, |c| {
                        c.keep_door_open = keep;
                        c.door_open = door_open;
                    });
                }
                Some(Command::SetAutoUpdate(on)) => {
                    save(&store, &mut config, |c| c.auto_update_off = !on);
                }
                Some(Command::SetStartAtLogin(on)) => match crate::autostart::set(on) {
                    Ok(()) => {
                        info!(on, "start at login");
                        start_at_login = on;
                        start_at_login_note = crate::autostart::note().map(str::to_string);
                    }
                    Err(e) => {
                        warn!("cannot change starting at login: {e:#}");
                        start_at_login_note = Some(format!("{e:#}"));
                    }
                },
                Some(Command::SetEffects(on)) => {
                    save(&store, &mut config, |c| c.effects_off = !on);
                }
                Some(Command::SetSteal(on)) => {
                    save(&store, &mut config, |c| c.steal_off = !on);
                }
                Some(Command::SetAutoFiles(on)) => {
                    save(&store, &mut config, |c| c.files_ask = !on);
                    auto_files.send_replace(on);
                }
                Some(Command::SetGuns(guns)) => {
                    let guns: Vec<_> = crate::protocol::Weapon::ALL.into_iter().filter(|w| guns.contains(w)).collect();
                    if guns.is_empty() {
                        info!("keep at least one gun");
                    } else {
                        info!(?guns, "gun shop");
                        crate::protocol::set_shop(&guns);
                        save(&store, &mut config, |c| c.guns = guns.clone());
                    }
                }
                Some(Command::SetBattle(on)) => {
                    info!("battle mode {}", if on { "on" } else { "off" });
                    save(&store, &mut config, |c| {
                        c.battle = on;
                        if let Some(p) = c.party.as_mut().filter(|p| p.host == my_id) {
                            p.battle = on;
                        }
                    });
                    broadcast_party(&config, &neighbors, my_id);
                }
                Some(Command::FetchLogs) => {
                    for n in neighbors.iter().filter(|n| n.state.connected) {
                        info!("asking {} for their log", n.state.name);
                        let _ = n.out.try_send(Message::LogRequest);
                    }
                }
                Some(Command::SetWholeScreen(on)) => {
                    save(&store, &mut config, |c| c.whole_screen_off = !on);
                }
                Some(Command::SetDark(on)) => {
                    save(&store, &mut config, |c| c.dark = on);
                }
                Some(Command::SetProfile(profile)) => {
                    let profile = Profile {
                        name: crate::config::tidy_name(&profile.name),
                        color: profile.color,
                    };
                    for n in &neighbors {
                        n.local.send_modify(|l| l.profile = profile.clone());
                    }
                    save(&store, &mut config, |c| {
                        c.me = profile.clone();
                        if let Some(p) = c.party.as_mut()
                            && let Some(m) = p.members.iter_mut().find(|m| m.id == my_id)
                        {
                            m.name = profile.name.clone();
                            m.color = profile.color;
                        }
                    });
                    broadcast_party(&config, &neighbors, my_id);
                }
                Some(Command::MoveFriend { .. }) if in_party(&config) => {
                    info!("in a party, the host decides who sits where");
                }
                Some(Command::MoveFriend { from, to }) => {
                    let to = crate::config::street_side(to);
                    if let Some(id) = neighbors.iter().find(|n| n.state.edge == Some(from)).map(|n| n.id) {
                        save(&store, &mut config, |c| c.place(id, Some(to), 0));
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::Place { .. }) if in_party(&config) => {
                    info!("in a party, the host decides who sits where");
                }
                Some(Command::Place { id, side, index }) => {
                    if let Some(id) = neighbors.iter().find(|n| *n.id.as_bytes() == id).map(|n| n.id) {
                        save(&store, &mut config, |c| c.place(id, side, index));
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::StartPairing { edge }) => {
                    pairing = Pairing::Contacting;
                    pairing_task = Some(spawn_pairing(&endpoint, &config, PairWith::Host(edge), &pairing_tx));
                }
                Some(Command::JoinPairing { code }) => {
                    pairing = Pairing::Joining;
                    pairing_task = Some(spawn_pairing(&endpoint, &config, PairWith::Code(code), &pairing_tx));
                }
                Some(Command::CancelPairing) => {
                    pairing_task = None;
                    pairing = Pairing::Idle;
                }
                // The eject key: home if I'm out visiting (the capture
                // usually catches it first; this is when it didn't), else
                // flick my visitor out.
                Some(Command::Flick) if visiting_now.borrow().is_some() => {
                    let _ = guest_tx.send((Peer::default(), GuestEvent::Eject)).await;
                }
                Some(Command::Flick) => {
                    let _ = host_tx.send(HostEvent::Flick).await;
                }
                // The gun key, caught by the system: next gun where I am.
                Some(Command::Gun) if visiting_now.borrow().is_some() => {
                    let _ = guest_tx.send((Peer::default(), GuestEvent::Gun)).await;
                }
                Some(Command::Gun) => {
                    let _ = host_tx.send(HostEvent::Gun).await;
                }
                Some(Command::Trigger(pressed)) => {
                    let _ = host_tx.send(HostEvent::Trigger(pressed)).await;
                }
                Some(Command::Lend(to)) if borrowed.pass_focused(to, &open_edges).await => {}
                Some(Command::Lend(to)) => {
                    let candidates: Vec<(Edge, Peer)> = match to {
                        Some(edge) => open_edges.iter().copied().filter(|(e, _)| *e == edge).collect(),
                        None => open_edges.clone(),
                    };
                    if candidates.is_empty() {
                        let why = why_no_lend(neighbors.iter().map(|n| &n.state), to);
                        info!("nothing to lend to: {why}");
                        crate::problems::set_briefly(crate::problems::Area::Lending, why);
                    } else if lender_task.is_none() {
                        info!("lending windows is not supported here yet");
                        crate::problems::set_briefly(
                            crate::problems::Area::Lending,
                            "Lending windows doesn't work on this desktop yet.",
                        );
                    } else {
                        crate::problems::clear(crate::problems::Area::Lending);
                        let _ = lender_tx.send(LenderEvent::LendFocused(candidates)).await;
                    }
                }
                Some(Command::ReturnLent) => {
                    let _ = lender_tx.send(LenderEvent::ReturnAll).await;
                }
                Some(Command::BorrowedInput { id, at, input }) => {
                    if let Some((edge, id)) = borrowed.remote(id) {
                        let _ = out_tx.try_send((edge, Message::LendInput { id, at, input }));
                    }
                }
                Some(Command::BorrowedResize { id, size }) => {
                    if let Some((edge, id)) = borrowed.remote(id) {
                        let _ = out_tx.try_send((edge, Message::LendResize { id, size }));
                    }
                }
                Some(Command::BorrowedFrameShown { id }) => {
                    if let Some((edge, id)) = borrowed.remote(id) {
                        let _ = out_tx.try_send((edge, Message::LendFrameAck { id }));
                    }
                }
                Some(Command::BorrowedClosed { id }) => borrowed.give_back(id).await,
                Some(Command::PassBorrowed { id, to }) => {
                    if let Some((_, peer)) = open_edges.iter().find(|(e, _)| *e == to) {
                        let open: Vec<Peer> = open_edges.iter().map(|(_, p)| *p).collect();
                        borrowed.pass_on(id, *peer, &open).await;
                    }
                }
                Some(Command::SendFile { path, to }) => {
                    let connected: Vec<&Neighbor> = neighbors.iter().filter(|n| n.state.connected).collect();
                    let to = match to {
                        Some(FileTo::Side(edge)) => connected.iter().find(|n| n.state.edge == Some(edge)).map(|n| n.peer()),
                        Some(FileTo::Friend(id)) => connected.iter().find(|n| *n.id.as_bytes() == id).map(|n| n.peer()),
                        None if connected.len() == 1 => Some(connected[0].peer()),
                        None => None,
                    };
                    match to {
                        Some(to) => {
                            let _ = files_tx.send(FilesEvent::Send { path, to }).await;
                        }
                        None => info!("send a file to whom? Say which side (nobody connected there, or more than one neighbor)"),
                    }
                }
                Some(command @ (Command::GoIn(_) | Command::Visit(_))) => {
                    let target = match command {
                        Command::GoIn(edge) => neighbors.iter().find(|n| n.state.edge == Some(edge)),
                        Command::Visit(id) => neighbors.iter().find(|n| *n.id.as_bytes() == id),
                        _ => None,
                    };
                    // Off the street: they're reached through my right edge.
                    let edge = target.and_then(|n| n.state.edge).unwrap_or(Edge::Right);
                    if visiting_now.borrow().is_some() {
                        info!("you're visiting already");
                    } else if !target.is_some_and(|n| n.state.connected) {
                        info!(%edge, "nobody to visit there right now");
                        crate::problems::set(crate::problems::Area::Crossing, "They aren't connected right now.");
                    } else if !target.is_some_and(|n| n.state.door_open) {
                        info!(%edge, "their door is closed");
                        crate::problems::set(crate::problems::Area::Crossing, "Their door is closed: they open it to let you in.");
                    } else if target.is_some_and(|n| n.state.mismatch.is_some()) {
                        crate::problems::set(crate::problems::Area::Crossing, "One of you needs to update Pokey first.");
                    } else if go_in_native {
                        let peer = target.map(Neighbor::peer).unwrap_or_default();
                        let _ = guest_tx.send((peer, GuestEvent::Jump { side: edge })).await;
                        let desktop = go_in_desktop.clone();
                        let crossed = visiting_now.clone();
                        tokio::spawn(async move {
                            match crate::visit::go_in(desktop.as_ref(), edge, &crossed).await {
                                Ok(()) => crate::problems::clear(crate::problems::Area::Crossing),
                                Err(e) => {
                                    warn!("couldn't take your pointer across: {e:#}");
                                    crate::problems::set(crate::problems::Area::Crossing, format!("Couldn't go in: {e:#}"));
                                }
                            }
                        });
                    } else {
                        info!(%edge, "going in (simulated)");
                    }
                }
                Some(Command::SetBlocked { edge, blocked }) => {
                    if let Some(id) = neighbors.iter().find(|n| n.state.edge == Some(edge)).map(|n| n.id) {
                        save(&store, &mut config, |c| {
                            if let Some(f) = c.friends.iter_mut().find(|f| f.id == id) {
                                f.blocked = blocked;
                            }
                        });
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                        info!(%edge, blocked, "block switch");
                    }
                }
                Some(Command::AcceptFile(id)) => {
                    let _ = files_tx.send(FilesEvent::Accept(id)).await;
                }
                Some(Command::DeclineFile(id)) => {
                    let _ = files_tx.send(FilesEvent::Decline(id)).await;
                }
                Some(Command::PassFile { id, to }) => {
                    if let Some(to) = neighbors.iter().find(|n| n.state.edge == Some(to)).map(Neighbor::peer) {
                        let _ = files_tx.send(FilesEvent::PassOn { id, to }).await;
                    }
                }
                Some(Command::CancelFile(id)) => {
                    let _ = files_tx.send(FilesEvent::Cancel(id)).await;
                }
                Some(Command::BorrowedFocus { id, focused }) => {
                    if focused {
                        borrowed.focused = Some(id);
                    } else if borrowed.focused == Some(id) {
                        borrowed.focused = None;
                    }
                }
                Some(Command::SetSeat { id, seat }) => {
                    let Some(n) = neighbors.iter().find(|n| *n.id.as_bytes() == id && n.state.friend) else {
                        continue;
                    };
                    let id = n.id;
                    if in_party(&config) {
                        info!("in a party, the host decides who sits where");
                    } else {
                        info!(friend = %n.state.name, ?seat, "seat");
                        // Next door on that side; the others move one out.
                        save(&store, &mut config, |c| c.place(id, seat, 0));
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::ForgetById(id)) => {
                    if let Some(n) = neighbors.iter().find(|n| *n.id.as_bytes() == id && n.state.friend) {
                        info!(friend = %n.state.name, "forgetting friend");
                        let id = n.id;
                        save(&store, &mut config, |c| c.forget_friend(id));
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::BlockById { id, blocked }) => {
                    if let Some(id) = neighbors.iter().find(|n| *n.id.as_bytes() == id && n.state.friend).map(|n| n.id) {
                        save(&store, &mut config, |c| {
                            if let Some(f) = c.friends.iter_mut().find(|f| f.id == id) {
                                f.blocked = blocked;
                            }
                        });
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::StartParty) => {
                    if config.party.is_some() {
                        info!("you're in a party already: leave it first");
                    } else {
                        let party = crate::config::Party {
                            host: my_id,
                            token: crate::party::new_token(),
                            battle: config.battle,
                            members: vec![crate::config::Member {
                                id: my_id,
                                name: config.me.name.clone(),
                                color: config.me.color,
                            }],
                        };
                        info!(code = %party.code(), "started a party");
                        party_note = None;
                        save(&store, &mut config, |c| c.party = Some(party.clone()));
                    }
                }
                Some(Command::JoinParty { .. } | Command::JoinPartyCode(_)) if in_party(&config) => {
                    party_note = Some("Leave your party first.".into());
                }
                Some(Command::JoinParty { host, token }) => {
                    match EndpointId::from_bytes(&host) {
                        Ok(host) => {
                            party_note = Some("Joining…".into());
                            _party_join = Some(spawn_party_join(&endpoint, &links, host, token, &config.me, &joined_tx));
                        }
                        Err(e) => warn!("bad party host: {e}"),
                    }
                }
                Some(Command::JoinPartyCode(code)) if pairing::is_short_code(&code) => {
                    party_note = Some("Looking up that code…".into());
                    let events = invite_tx.clone();
                    _invite_task = Some(AbortOnDrop(tokio::spawn(async move {
                        let _ = events.send(InviteEvent::Redeemed(pairing::redeem(&code).await));
                    }.in_current_span())));
                }
                Some(Command::JoinPartyCode(code)) => match crate::config::parse_party_code(&code) {
                    Ok((host, _)) if host == my_id => {
                        party_note = Some("That's your own party.".into());
                    }
                    Ok((host, token)) => {
                        party_note = Some("Joining…".into());
                        _party_join = Some(spawn_party_join(&endpoint, &links, host, token, &config.me, &joined_tx));
                    }
                    Err(e) => party_note = Some(format!("{e:#}")),
                },
                Some(Command::LeaveParty) => {
                    if let Some(party) = config.party.clone() {
                        if party.host == my_id {
                            info!("ending your party");
                            for n in &neighbors {
                                if party.members.iter().any(|m| m.id == n.id) {
                                    let _ = n.out.try_send(Message::PartyOver);
                                }
                            }
                        } else {
                            info!("leaving the party");
                            if let Some(n) = neighbors.iter().find(|n| n.id == party.host) {
                                let _ = n.out.try_send(Message::LeaveParty);
                            }
                        }
                        // Let the goodbyes go out before the links close.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        party_note = None;
                        save(&store, &mut config, |c| c.party = None);
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::PartyMove { id, later }) => {
                    if let Some(party) = config.party.as_ref().filter(|p| p.host == my_id)
                        && let Some(i) = party.members.iter().position(|m| *m.id.as_bytes() == id)
                    {
                        let n = party.members.len();
                        let j = if later { (i + 1) % n } else { (i + n - 1) % n };
                        save(&store, &mut config, |c| {
                            if let Some(p) = c.party.as_mut() {
                                p.members.swap(i, j);
                            }
                        });
                        broadcast_party(&config, &neighbors, my_id);
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::PartyRemove(id)) => {
                    if config.party.as_ref().is_some_and(|p| p.host == my_id) && id != *my_id.as_bytes() {
                        if let Some(n) = neighbors.iter().find(|n| *n.id.as_bytes() == id) {
                            info!("taking {} out of your party", n.state.name);
                            let _ = n.out.try_send(Message::PartyOver);
                        }
                        save(&store, &mut config, |c| {
                            if let Some(p) = c.party.as_mut() {
                                p.members.retain(|m| *m.id.as_bytes() != id);
                            }
                        });
                        broadcast_party(&config, &neighbors, my_id);
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                }
                Some(Command::ForgetFriend(edge)) => {
                    if let Some(n) = neighbors.iter().find(|n| n.state.edge == Some(edge)) {
                        info!(friend = %n.state.name, "forgetting friend");
                        let id = n.id;
                        parts.neighbor_gone(n.peer(), &mut borrowed).await;
                        neighbors.retain(|n| n.id != id);
                        save(&store, &mut config, |c| c.forget_friend(id));
                    }
                }
            },
            Some(event) = pairing_events.recv() => match event {
                PairingEvent::Code(code) => {
                    if pairing_task.is_some() {
                        pairing = Pairing::ShowingCode(code);
                    }
                }
                PairingEvent::Done(Ok(new_friend)) => {
                    info!(friend = %new_friend.name, edge = ?new_friend.edge, "paired");
                    pairing_task = None;
                    pairing = Pairing::Idle;
                    save(&store, &mut config, |c| c.set_friend(new_friend.clone()));
                    sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                }
                PairingEvent::Done(Err(e)) => {
                    warn!("pairing failed: {e:#}");
                    pairing_task = None;
                    pairing = Pairing::Failed(format!("{e:#}"));
                }
            },
            Ok(()) = visitor_here.changed() => {}
            Ok(()) = visiting_now.changed() => {
                if visiting_now.borrow().is_some() {
                    let _ = host_tx.send(HostEvent::GunAway).await;
                }
            }
            Some((to, at)) = steals.recv() => {
                if lender_task.is_none() {
                    info!("a visitor wants one of your windows, but lending windows doesn't work here yet");
                } else {
                    let _ = lender_tx.send(LenderEvent::LendAt { at, to }).await;
                }
            }
            Ok(()) = flicked.changed() => {}
            Ok(()) = problems.changed() => {}
            Ok(()) = lending_now.changed() => {}
            Ok(()) = files_state.changed() => {}
            () = borrowed.tick() => {}
            Some(conn) = party_joins.recv() => {
                // Read who's knocking off the main loop: they may be slow.
                let knock_tx = knock_tx.clone();
                tokio::spawn(
                    async move {
                        match crate::party::Knock::read(conn).await {
                            Ok(knock) => {
                                let _ = knock_tx.send(knock).await;
                            }
                            Err(e) => debug!("a party knock went wrong: {e:#}"),
                        }
                    }
                    .in_current_span(),
                );
            }
            Some(knock) = knocks.recv() => {
                let answer = match config.party.as_ref() {
                    Some(party) if party.host == my_id && party.token == knock.token => {
                        if config.friends.iter().any(|f| f.id == knock.id && f.blocked) {
                            Err("The host keeps you out.".to_string())
                        } else if party.members.len() >= crate::config::MAX_PARTY
                            && !party.members.iter().any(|m| m.id == knock.id)
                        {
                            Err("The party is full.".to_string())
                        } else {
                            Ok(())
                        }
                    }
                    Some(party) if party.host == my_id => Err("That party code is old: ask for the new one.".to_string()),
                    _ => Err("That party is over.".to_string()),
                };
                match answer {
                    Ok(()) => {
                        info!(name = %knock.name, "someone joined your party");
                        let (id, name, color) = (knock.id, knock.name.clone(), knock.color);
                        save(&store, &mut config, |c| {
                            if let Some(p) = c.party.as_mut() {
                                match p.members.iter_mut().find(|m| m.id == id) {
                                    Some(m) => {
                                        m.name = name.clone();
                                        m.color = color;
                                    }
                                    None => p.members.push(crate::config::Member { id, name: name.clone(), color }),
                                }
                            }
                        });
                        party_note = None;
                        let party = config.party.clone().expect("hosting");
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                        broadcast_party(&config, &neighbors, my_id);
                        tokio::spawn(
                            async move {
                                if let Err(e) = knock.answer(Ok(&party)).await {
                                    debug!("couldn't answer the joiner: {e:#}");
                                }
                            }
                            .in_current_span(),
                        );
                    }
                    Err(reason) => {
                        info!(%reason, "turned someone away from the party");
                        tokio::spawn(
                            async move {
                                let _ = knock.answer(Err(reason)).await;
                            }
                            .in_current_span(),
                        );
                    }
                }
            }
            Some(event) = invites.recv() => match event {
                InviteEvent::Redeemed(Ok(code)) => {
                    _invite_task = None;
                    match crate::config::parse_party_code(&code) {
                        Ok((host, _)) if host == my_id => {
                            party_note = Some("That's your own party.".into());
                        }
                        Ok((host, token)) => {
                            party_note = Some("Joining…".into());
                            _party_join = Some(spawn_party_join(&endpoint, &links, host, token, &config.me, &joined_tx));
                        }
                        Err(e) => party_note = Some(format!("{e:#}")),
                    }
                }
                InviteEvent::Redeemed(Err(e)) => {
                    _invite_task = None;
                    party_note = Some(format!("{e:#}"));
                }
            },
            Some(result) = joined.recv() => {
                _party_join = None;
                match result {
                    Ok(party) if party.members.iter().any(|m| m.id == my_id) => {
                        info!(members = party.members.len(), "you're in the party");
                        party_note = None;
                        save(&store, &mut config, |c| c.party = Some(party.clone()));
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                    Ok(_) => party_note = Some("The host didn't put you in the party.".into()),
                    Err(e) => {
                        info!("couldn't join the party: {e:#}");
                        party_note = Some(format!("Couldn't join: {e:#}"));
                    }
                }
            }
            Some((id, generation, event)) = link_events.recv() => {
                if !neighbors.iter().any(|n| n.id == id && n.generation == generation) {
                    continue;
                }
                // Party and seat news, from anyone I'm linked to.
                if let LinkEvent::Visit(
                    message @ (Message::Party(_)
                    | Message::PartyOver
                    | Message::LeaveParty
                    | Message::Unseated),
                ) = &event
                {
                    let host = config.party.as_ref().map(|p| p.host);
                    match message {
                        Message::Party(info) if host == Some(id) => match crate::party::from_wire(info) {
                            Ok(party) if party.members.iter().any(|m| m.id == my_id) => {
                                if config.party.as_ref() != Some(&party) {
                                    info!(members = party.members.len(), "the party changed");
                                    save(&store, &mut config, |c| c.party = Some(party.clone()));
                                    sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                                }
                            }
                            Ok(_) => {
                                info!("you're no longer in the party");
                                party_note = Some("You were taken out of the party.".into());
                                save(&store, &mut config, |c| c.party = None);
                                sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                            }
                            Err(e) => warn!("a bad party list: {e:#}"),
                        },
                        Message::PartyOver if host == Some(id) => {
                            info!("the party is over");
                            party_note = Some("The party ended.".into());
                            save(&store, &mut config, |c| c.party = None);
                            sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                        }
                        Message::LeaveParty if host == Some(my_id) => {
                            info!("someone left your party");
                            save(&store, &mut config, |c| {
                                if let Some(p) = c.party.as_mut() {
                                    p.members.retain(|m| m.id != id);
                                }
                            });
                            broadcast_party(&config, &neighbors, my_id);
                            sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                        }
                        other => debug!(?other, "party news from someone it isn't for"),
                    }
                    continue;
                }
                let Some(n) = neighbors
                    .iter_mut()
                    .find(|n| n.id == id && n.generation == generation)
                else {
                    continue;
                };
                {
                let edge = n.peer();
                match &event {
                    LinkEvent::Visit(Message::Onward { along }) => {
                        let _ = guest_tx.try_send((edge, GuestEvent::Onward { along: *along }));
                    }
                    LinkEvent::Visit(Message::SendHome { reason }) => {
                        let _ = guest_tx.send((edge, GuestEvent::Home(*reason))).await;
                    }
                    LinkEvent::Visit(Message::Shot) => {
                        let _ = guest_tx.try_send((edge, GuestEvent::Shot));
                    }
                    LinkEvent::Visit(Message::Ping) => {
                        let _ = guest_tx.try_send((edge, GuestEvent::Alive));
                    }
                    LinkEvent::Visit(Message::Health { owner, visitor }) => {
                        let _ = guest_tx
                            .try_send((edge, GuestEvent::Health { owner: *owner, visitor: *visitor }));
                    }
                    LinkEvent::Visit(Message::Down { owner }) => {
                        let _ = guest_tx.try_send((edge, GuestEvent::Down { owner: *owner }));
                    }
                    LinkEvent::Visit(Message::Bubble { along, cursor, jpeg, owner }) => {
                        // Dropped when the visitor's side is busy: the next
                        // frame is newer anyway.
                        let _ = guest_tx.try_send((
                            edge,
                            GuestEvent::Bubble {
                                along: *along,
                                cursor: *cursor,
                                jpeg: jpeg.clone(),
                                owner: *owner,
                            },
                        ));
                    }
                    LinkEvent::Visit(Message::Video { along, cursor, size, owner, data }) => {
                        // Never waited on: a visitor's side that falls
                        // behind must not stall Pokey (that froze the
                        // cursor). A dropped frame breaks the video, so a
                        // fresh picture is asked for.
                        let sent = guest_tx.try_send((
                            edge,
                            GuestEvent::Video {
                                along: *along,
                                cursor: *cursor,
                                size: *size,
                                owner: *owner,
                                data: data.clone(),
                            },
                        ));
                        if sent.is_err() {
                            let _ = n.out.try_send(Message::Keyframe);
                        }
                    }
                    LinkEvent::Visit(
                        message @ (Message::LendInput { id, .. }
                        | Message::LendResize { id, .. }
                        | Message::LendFrameAck { id }
                        | Message::LendReturn { id }),
                    ) => {
                        if id & PASSED != 0 {
                            borrowed.on_reply(edge, message.clone()).await;
                        } else {
                            let _ = lender_tx.send(LenderEvent::FromFriend(edge, message.clone())).await;
                        }
                    }
                    LinkEvent::Visit(
                        message @ (Message::Lend { .. }
                        | Message::LendFrame { .. }
                        | Message::LendEnded { .. }),
                    ) => {
                        let owner = (n.state.name.clone(), n.state.color);
                        let open = door_open && !n.state.blocked;
                        borrowed.on_message(edge, message.clone(), open, owner).await;
                    }
                    LinkEvent::Visit(Message::FileOffer { id, name, .. }) if n.state.blocked => {
                        info!(%name, "{} is blocked: their file is declined", n.state.name);
                        let _ = n.out.try_send(Message::FileAnswer { id: *id, accept: false });
                    }
                    LinkEvent::Visit(
                        message @ (Message::FileOffer { .. }
                        | Message::FileAnswer { .. }
                        | Message::FileChunk { .. }
                        | Message::FileAck { .. }
                        | Message::FileDone { .. }
                        | Message::FileCancel { .. }
                        | Message::FileStop { .. }),
                    ) => {
                        let _ = files_tx.send(FilesEvent::FromFriend(edge, message.clone())).await;
                    }
                    LinkEvent::Visit(Message::LogRequest) => {
                        info!("{} asked for this computer's log", n.state.name);
                        let text = crate::logs::own_log()
                            .map(|path| crate::logs::tail(&path))
                            .unwrap_or_default();
                        let _ = n.out.try_send(Message::Log { text });
                    }
                    LinkEvent::Visit(Message::Log { text }) => {
                        let saved = crate::logs::neighbors_dir()
                            .ok_or_else(|| anyhow::anyhow!("no settings folder"))
                            .and_then(|dir| crate::logs::save(&dir, &n.state.name, text));
                        match saved {
                            Ok(path) => info!("saved {}'s log to {}", n.state.name, path.display()),
                            Err(e) => warn!("could not save {}'s log: {e:#}", n.state.name),
                        }
                    }
                    LinkEvent::FriendDoor { open: false } => {
                        let _ = lender_tx.send(LenderEvent::ReturnFrom(edge)).await;
                    }
                    LinkEvent::Visit(message) => {
                        // Never waited on: a host that falls behind (slow
                        // input emulation) must not stall everything else.
                        if host_tx.try_send(HostEvent::Message(edge, message.clone())).is_err() {
                            debug!("the host is behind, dropped {message:?}");
                        }
                    }
                    LinkEvent::Disconnected => {
                        let _ = host_tx.send(HostEvent::Disconnected(edge)).await;
                        let _ = lender_tx.send(LenderEvent::ReturnFrom(edge)).await;
                        let _ = files_tx.send(FilesEvent::Gone(edge)).await;
                        borrowed.clear(Some(edge)).await;
                    }
                    _ => {}
                }
                }
                let live = &mut n.state;
                match event {
                    LinkEvent::Visit(_) => {}
                    LinkEvent::VersionMismatch { theirs } => {
                        warn!(theirs, ours = PROTOCOL_VERSION, "{} runs another version of Pokey", live.name);
                        live.mismatch = Some(theirs);
                    }
                    LinkEvent::Unpaired => {
                        unpaired.insert(live.name.clone());
                        report_unpaired(&unpaired);
                    }
                    LinkEvent::Connected { name, color, door_open } => {
                        // Someone in my party: they hear how it stands.
                        if let Some(party) = config.party.as_ref().filter(|p| p.host == my_id)
                            && party.members.iter().any(|m| m.id == id)
                        {
                            let _ = n.out.try_send(Message::Party(crate::party::to_wire(party)));
                        }
                        if unpaired.remove(&live.name) {
                            report_unpaired(&unpaired);
                        }
                        live.connected = true;
                        live.mismatch = None;
                        live.door_open = door_open;
                        save_friend_profile(&store, &mut config, id, live, name, color);
                    }
                    LinkEvent::FriendDoor { open } => {
                        info!("{}'s door {}", live.name, if open { "opened" } else { "closed" });
                        live.door_open = open;
                    }
                    LinkEvent::FriendBeyond { people } => {
                        live.beyond = people;
                        live.beyond.truncate(MAX_BEYOND);
                    }
                    LinkEvent::FriendStatus(status) => {
                        live.party_ad = status.party;
                        live.guest = status.guest.clone();
                        if live.battle != status.battle {
                            info!(
                                "{} turned battle mode {}",
                                live.name,
                                if status.battle { "on" } else { "off" }
                            );
                        }
                        live.battle = status.battle;
                    }
                    LinkEvent::FriendProfile { name, color } => {
                        save_friend_profile(&store, &mut config, id, live, name, color);
                    }
                    // Where I sit on their street is theirs to decide; mine
                    // stays as I set it.
                    LinkEvent::FriendEdge { .. } => {}
                    LinkEvent::Disconnected => {
                        live.connected = false;
                        live.door_open = false;
                        live.beyond.clear();
                        live.battle = false;
                        live.guest = None;
                        live.party_ad = None;
                    }
                }
            }
            _ = poll.tick() => {
                match store.load_config() {
                    Ok(on_disk) if on_disk.friends != config.friends || on_disk.me != config.me => {
                        info!("pairing changed on disk, reconnecting");
                        config.friends = on_disk.friends;
                        config.me = on_disk.me;
                        for n in &neighbors {
                            n.local.send_modify(|l| l.profile = config.me.clone());
                        }
                        sync_neighbors(&mut neighbors, &config, &mut links, door_open, &parts, &mut borrowed).await;
                    }
                    Ok(_) => {}
                    Err(e) => warn!("could not re-read config: {e:#}"),
                }
            }
        }
    }

    drop(resting);

    // Neighbors' windows go back (or on home, if I was passing them).
    borrowed.give_all_back().await;
    // Closing the channels lets the guest give the cursor back, the host
    // release anything the visitor holds, and my lent windows come home.
    drop((
        permit,
        host_tx,
        guest_tx,
        host_settings,
        colors,
        lender_tx,
        files_tx,
        parts,
    ));
    let stop = async {
        let _ = host_task.await;
        for task in host_tasks {
            let _ = task.await;
        }
        let _ = files_task.await;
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
    // What they said on the way out goes to the neighbors; then each link
    // says goodbye.
    *lock(&mailboxes) = mailboxes_of(&neighbors);
    let _ = stop_postman.send(());
    let _ = tokio::time::timeout(Duration::from_millis(500), postman_task).await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    let mut links = Vec::new();
    for Neighbor { local, _link, .. } in neighbors {
        drop(local);
        links.push(_link);
    }
    for link in &mut links {
        let _ = tokio::time::timeout_at(deadline, &mut link.0).await;
    }
    Ok(())
}

/// Everyone I keep a link to: my friends, and the people in my party. Each
/// with where they sit: in a party (of two or more) the circle decides;
/// otherwise the side I gave the friend.
fn peers(config: &Config, me: EndpointId) -> Vec<(Friend, bool)> {
    let party_seats = config
        .party
        .as_ref()
        .filter(|p| p.members.len() >= 2)
        .map(|p| p.seats(me));
    let seat = |id: EndpointId, own: (Option<Edge>, u32)| match &party_seats {
        Some(seats) => seats
            .iter()
            .find(|(s, _, _)| *s == id)
            .map_or((None, 0), |(_, e, p)| (Some(*e), *p)),
        None => own,
    };
    let mut peers: Vec<(Friend, bool)> = config
        .friends
        .iter()
        .map(|f| {
            (
                Friend {
                    edge: seat(f.id, (f.edge, f.place)).0,
                    place: seat(f.id, (f.edge, f.place)).1,
                    ..f.clone()
                },
                true,
            )
        })
        .collect();
    if let Some(party) = &config.party {
        for m in &party.members {
            if m.id == me || peers.iter().any(|(f, _)| f.id == m.id) {
                continue;
            }
            peers.push((
                Friend {
                    id: m.id,
                    name: m.name.clone(),
                    color: m.color,
                    edge: seat(m.id, (None, 0)).0,
                    place: seat(m.id, (None, 0)).1,
                    blocked: false,
                },
                false,
            ));
        }
    }
    peers
}

/// Makes `neighbors` match [`peers`]: links to new people start, links to
/// people who are gone stop, and anyone who moved keeps their link at the
/// new seat.
async fn sync_neighbors(
    neighbors: &mut Vec<Neighbor>,
    config: &Config,
    links: &mut Links,
    door_open: bool,
    parts: &Parts,
    borrowed: &mut Borrowed,
) {
    let peers = peers(config, links.endpoint.id());
    let mut gone = Vec::new();
    neighbors.retain(|n| {
        let keep = peers.iter().any(|(f, _)| f.id == n.id);
        if !keep {
            gone.push(n.peer());
        }
        keep
    });
    for (peer, friend) in &peers {
        match neighbors.iter_mut().find(|n| n.id == peer.id) {
            Some(n) => {
                n.state.place = peer.place;
                if n.state.edge != peer.edge {
                    n.state.edge = peer.edge;
                    n.local.send_modify(|l| {
                        l.edge = peer.edge.unwrap_or_default();
                        l.edge_moves += 1;
                    });
                }
                n.state.friend = *friend;
                n.state.name = peer.name.clone();
                n.state.color = peer.color;
                if n.state.blocked != peer.blocked {
                    n.state.blocked = peer.blocked;
                    n.local
                        .send_modify(|l| l.door_open = door_open && !peer.blocked);
                    if peer.blocked {
                        borrowed.give_back_from(n.peer).await;
                    }
                }
            }
            None => {
                let mut n = links.start(peer, door_open, &config.me);
                n.state.friend = *friend;
                neighbors.push(n);
            }
        }
    }
    for edge in gone {
        parts.neighbor_gone(edge, borrowed).await;
    }
}

/// The party as the window shows it.
fn party_view(config: &Config, neighbors: &[Neighbor], me: EndpointId) -> Option<PartyView> {
    let party = config.party.as_ref()?;
    let host_name = party
        .members
        .iter()
        .find(|m| m.id == party.host)
        .map(|m| m.name.clone())
        .unwrap_or_default();
    Some(PartyView {
        hosting: party.host == me,
        host_name,
        code: party.short_code(),
        battle: party.battle,
        members: party
            .members
            .iter()
            .map(|m| PartyMemberView {
                id: *m.id.as_bytes(),
                name: if m.id == me {
                    config.me.name.clone()
                } else {
                    m.name.clone()
                },
                color: m.color,
                me: m.id == me,
                connected: m.id == me
                    || neighbors.iter().any(|n| n.id == m.id && n.state.connected),
            })
            .collect(),
    })
}

/// Host: tells everyone in my party how it stands now.
fn broadcast_party(config: &Config, neighbors: &[Neighbor], me: EndpointId) {
    let Some(party) = config.party.as_ref().filter(|p| p.host == me) else {
        return;
    };
    let info = crate::party::to_wire(party);
    for n in neighbors {
        if party.members.iter().any(|m| m.id == n.id) {
            let _ = n.out.try_send(Message::Party(info.clone()));
        }
    }
}

/// How far past my neighbors the row is shown (as far as the protocol
/// carries it).
const MAX_BEYOND: usize = 16;

/// Who sits past me, seen from `to`: my neighbor on the other side and
/// whoever sits past them, nearest first, stopping where the row loops
/// back to `to` or me.
fn row_beyond(neighbors: &[Neighbor], to: &Neighbor, me: [u8; 32]) -> Vec<Person> {
    let Some(seat) = to.state.edge else {
        return Vec::new();
    };
    let Some(other) = neighbors
        .iter()
        .find(|n| n.state.edge == Some(seat.mirror()) && n.state.connected)
    else {
        return Vec::new();
    };
    let stop = |id: &[u8; 32]| *id == *to.id.as_bytes() || *id == me;
    if stop(other.id.as_bytes()) {
        return Vec::new();
    }
    let mut people = vec![Person {
        id: *other.id.as_bytes(),
        name: other.state.name.clone(),
        color: other.state.color,
        open: other.state.door_open,
        guest: other.state.guest.clone(),
    }];
    people.extend(
        other
            .state
            .beyond
            .iter()
            .take_while(|p| !stop(&p.id))
            .cloned(),
    );
    people.truncate(MAX_BEYOND);
    people
}

/// I'm in a party with someone else: the circle decides who sits where.
fn in_party(config: &Config) -> bool {
    config.party.as_ref().is_some_and(|p| p.members.len() >= 2)
}

/// Starts asking `host` to let me into their party; the answer goes to
/// `joined`.
fn spawn_party_join(
    endpoint: &Endpoint,
    links: &Links,
    host: EndpointId,
    token: u64,
    me: &Profile,
    joined: &mpsc::UnboundedSender<Result<crate::config::Party>>,
) -> AbortOnDrop<()> {
    let endpoint = endpoint.clone();
    let addr: EndpointAddr = links
        .friend_addrs
        .iter()
        .find(|a| a.id == host)
        .cloned()
        .unwrap_or_else(|| host.into());
    let me = me.clone();
    let joined = joined.clone();
    AbortOnDrop(tokio::spawn(
        async move {
            let _ = joined.send(crate::party::join(&endpoint, addr, token, &me).await);
        }
        .in_current_span(),
    ))
}

/// My battle switch, or in a party the host's (it counts for everyone).
fn effective_battle(config: &Config) -> bool {
    match config.party.as_ref().filter(|p| p.members.len() >= 2) {
        Some(party) => party.battle,
        None => config.battle,
    }
}

fn colors_for(config: &Config, neighbors: &[Neighbor]) -> Colors {
    let mut colors = Colors {
        me: config.me.color,
        ..Colors::default()
    };
    colors.neighbors = neighbors
        .iter()
        .map(|n| (n.peer(), n.state.color))
        .collect();
    colors
}

/// One of a neighbor's windows, lent to me.
struct BorrowedWindow {
    /// The id the Pokey window knows it by.
    local: u32,
    /// Who lent it.
    from: Peer,
    /// Its id on their side.
    remote: u32,
    title: String,
    size: (u32, u32),
    /// Whose window it really is (maybe further down the row).
    owner: Profile,
    /// For the fake friend: when to give it back.
    back: Option<tokio::time::Instant>,
}

/// A neighbor's window I handed on to my other neighbor: I pass its frames
/// along, and their input back.
struct PassedWindow {
    window: BorrowedWindow,
    /// Who has it now.
    to: Peer,
    /// Its id between me and them.
    id: u32,
}

/// Ids of windows I pass on have this bit set, so they can't be mistaken
/// for my own lent windows.
const PASSED: u32 = 1 << 31;

/// Windows my neighbors lent me.
struct Borrowed {
    kind: Borrowing,
    out: Outbox,
    windows: Vec<BorrowedWindow>,
    passed: Vec<PassedWindow>,
    next_local: u32,
    /// The proxy window with focus, if any.
    focused: Option<u32>,
}

impl Borrowed {
    fn new(kind: Borrowing, out: Outbox) -> Self {
        Borrowed {
            kind,
            out,
            windows: Vec::new(),
            passed: Vec::new(),
            next_local: 1,
            focused: None,
        }
    }

    fn count(&self) -> usize {
        self.windows.len()
    }

    /// Who lent the window the Pokey window knows as `local`, and its id
    /// there.
    fn remote(&self, local: u32) -> Option<(Peer, u32)> {
        self.windows
            .iter()
            .find(|w| w.local == local)
            .map(|w| (w.from, w.remote))
    }

    fn local(&self, from: Peer, remote: u32) -> Option<u32> {
        self.windows
            .iter()
            .find(|w| w.from == from && w.remote == remote)
            .map(|w| w.local)
    }

    /// Forgets the window and closes its proxy.
    fn forget(&mut self, local: u32) -> Option<BorrowedWindow> {
        let index = self.windows.iter().position(|w| w.local == local)?;
        if let Borrowing::Proxies(proxies) = &self.kind {
            let _ = proxies.send(ProxyEvent::Close { id: local });
        }
        if self.focused == Some(local) {
            self.focused = None;
        }
        Some(self.windows.remove(index))
    }

    /// Gives the window back to whoever lent it.
    async fn give_back(&mut self, local: u32) {
        if let Some(window) = self.forget(local) {
            let _ = self
                .out
                .send((window.from, Message::LendReturn { id: window.remote }))
                .await;
        }
    }

    /// Hands the window on to the neighbor behind `to`: back to whoever
    /// lent it, or on down the row.
    async fn pass_on(&mut self, local: u32, to: Peer, open: &[Peer]) {
        let Some(window) = self.windows.iter().find(|w| w.local == local) else {
            return;
        };
        if to == window.from {
            return self.give_back(local).await;
        }
        if !open.contains(&to) {
            return info!(%to, "nobody with an open door on that side to pass it to");
        }
        let window = self.forget(local).expect("found above");
        let id = local | PASSED;
        info!(title = %window.title, %to, "passing {}'s window on", window.owner.name);
        let _ = self
            .out
            .send((
                to,
                Message::Lend {
                    id,
                    title: window.title.clone(),
                    size: window.size,
                    by: Some(window.owner.clone()),
                },
            ))
            .await;
        self.passed.push(PassedWindow { window, to, id });
    }

    /// Ctrl+Alt+S on one of my proxies: pass it on, away from whoever lent
    /// it (or toward `edge`), or give it back at the end of the row. False
    /// when no proxy has focus.
    async fn pass_focused(&mut self, edge: Option<Edge>, open: &[(Edge, Peer)]) -> bool {
        let Some(local) = self.focused else {
            return false;
        };
        let Some(window) = self.windows.iter().find(|w| w.local == local) else {
            self.focused = None;
            return false;
        };
        // On down the row, away from whoever lent it; with nobody there,
        // back.
        let to = match edge {
            Some(edge) => match open.iter().find(|(e, _)| *e == edge) {
                Some((_, peer)) => *peer,
                None => return true,
            },
            None => open
                .iter()
                .map(|(_, p)| *p)
                .find(|p| *p != window.from)
                .unwrap_or(window.from),
        };
        let open: Vec<Peer> = open.iter().map(|(_, p)| *p).collect();
        self.pass_on(local, to, &open).await;
        true
    }

    /// Opens a proxy for a window that came back to me.
    fn open_proxy(&mut self, window: &BorrowedWindow, via: Option<&str>) -> bool {
        let Borrowing::Proxies(proxies) = &self.kind else {
            return true;
        };
        let owner = match via {
            Some(via) => format!("{} via {via}", window.owner.name),
            None => window.owner.name.clone(),
        };
        proxies
            .send(ProxyEvent::Open {
                id: window.local,
                title: window.title.clone(),
                size: window.size,
                owner,
                color: window.owner.color,
                from: window.from,
            })
            .is_ok()
    }

    /// Gives back everything the neighbor behind `from` lent me.
    async fn give_back_from(&mut self, from: Peer) {
        let ids: Vec<u32> = self
            .windows
            .iter()
            .filter(|w| w.from == from)
            .map(|w| w.local)
            .collect();
        for id in ids {
            self.give_back(id).await;
        }
    }

    /// My door closed: borrowing needs it open.
    async fn give_all_back(&mut self) {
        let ids: Vec<u32> = self.windows.iter().map(|w| w.local).collect();
        for id in ids {
            info!("door closed: giving a neighbor's window back");
            self.give_back(id).await;
        }
        for passed in std::mem::take(&mut self.passed) {
            self.end_passed(passed).await;
        }
    }

    /// Stops passing a window: it goes home, and the one holding it hears
    /// it's gone.
    async fn end_passed(&mut self, passed: PassedWindow) {
        let PassedWindow { window, to, id } = passed;
        let _ = self.out.send((to, Message::LendEnded { id })).await;
        let _ = self
            .out
            .send((window.from, Message::LendReturn { id: window.remote }))
            .await;
    }

    /// A neighbor went away (or all did): their windows went home on their
    /// own, and windows passed to them come back.
    async fn clear(&mut self, from: Option<Peer>) {
        let ids: Vec<u32> = self
            .windows
            .iter()
            .filter(|w| from.is_none_or(|edge| w.from == edge))
            .map(|w| w.local)
            .collect();
        for id in ids {
            self.forget(id);
        }
        let mut kept = Vec::new();
        for passed in std::mem::take(&mut self.passed) {
            match from {
                None => {}
                Some(edge) if passed.window.from == edge => {
                    let _ = self
                        .out
                        .send((passed.to, Message::LendEnded { id: passed.id }))
                        .await;
                }
                Some(edge) if passed.to == edge => {
                    let _ = self
                        .out
                        .send((
                            passed.window.from,
                            Message::LendReturn {
                                id: passed.window.remote,
                            },
                        ))
                        .await;
                }
                Some(_) => kept.push(passed),
            }
        }
        self.passed = kept;
    }

    /// From the neighbor holding a window I passed on: input, resizes and
    /// acks go back toward its owner; a return puts it back on my screen.
    async fn on_reply(&mut self, from: Peer, message: Message) {
        let id = match &message {
            Message::LendInput { id, .. }
            | Message::LendResize { id, .. }
            | Message::LendFrameAck { id }
            | Message::LendReturn { id } => *id,
            _ => return,
        };
        let Some(index) = self.passed.iter().position(|p| p.to == from && p.id == id) else {
            return debug!(id, "not a window I passed there");
        };
        let passed = &mut self.passed[index];
        let (back, remote) = (passed.window.from, passed.window.remote);
        let forward = match message {
            Message::LendInput { at, input, .. } => Message::LendInput {
                id: remote,
                at,
                input,
            },
            Message::LendResize { size, .. } => {
                passed.window.size = size;
                Message::LendResize { id: remote, size }
            }
            Message::LendFrameAck { .. } => Message::LendFrameAck { id: remote },
            Message::LendReturn { .. } => {
                let PassedWindow { window, .. } = self.passed.remove(index);
                info!(title = %window.title, "{}'s window came back to me", window.owner.name);
                if self.open_proxy(&window, None) {
                    self.windows.push(window);
                } else {
                    let _ = self
                        .out
                        .send((back, Message::LendReturn { id: remote }))
                        .await;
                }
                return;
            }
            _ => return,
        };
        let _ = self.out.send((back, forward)).await;
    }

    async fn on_message(
        &mut self,
        from: Peer,
        message: Message,
        door_open: bool,
        (neighbor, color): (String, Color),
    ) {
        // Frames and endings of windows I passed on go on to whoever has
        // them now.
        if let Message::LendFrame { id, .. } | Message::LendEnded { id } = &message
            && let Some(index) = self
                .passed
                .iter()
                .position(|p| p.window.from == from && p.window.remote == *id)
        {
            let passed = &self.passed[index];
            let (to, id) = (passed.to, passed.id);
            let forward = match message {
                Message::LendFrame { video, .. } => Message::LendFrame { id, video },
                _ => {
                    self.passed.remove(index);
                    Message::LendEnded { id }
                }
            };
            let _ = self.out.send((to, forward)).await;
            return;
        }
        match message {
            Message::Lend {
                id,
                title,
                size,
                by,
            } => {
                let refuse = (from, Message::LendReturn { id });
                let via = by.is_some().then(|| neighbor.clone());
                let owner = by.unwrap_or(Profile {
                    name: neighbor,
                    color,
                });
                if !door_open {
                    info!(%title, "your door is closed: sending {}'s window back", owner.name);
                    let _ = self.out.send(refuse).await;
                    return;
                }
                let window = BorrowedWindow {
                    local: self.next_local,
                    from,
                    remote: id,
                    title,
                    size,
                    owner,
                    back: None,
                };
                self.next_local += 1;
                match &self.kind {
                    Borrowing::Fake => {
                        info!(title = %window.title, "fake friend borrows your window for 8 s");
                        let back = tokio::time::Instant::now() + Duration::from_secs(8);
                        self.windows.push(BorrowedWindow {
                            back: Some(back),
                            ..window
                        });
                    }
                    Borrowing::Refuse => {
                        info!(title = %window.title, "{} lent you a window, but there's no Pokey window to show it in: sending it back", window.owner.name);
                        let _ = self.out.send(refuse).await;
                    }
                    Borrowing::Keep => self.windows.push(window),
                    Borrowing::Proxies(_) => {
                        info!(title = %window.title, "{} lent you a window", window.owner.name);
                        if self.open_proxy(&window, via.as_deref()) {
                            self.windows.push(window);
                        } else {
                            let _ = self.out.send(refuse).await;
                        }
                    }
                }
            }
            Message::LendFrame { id, video } => {
                let Some(local) = self.local(from, id) else {
                    return;
                };
                match &self.kind {
                    Borrowing::Proxies(proxies) => {
                        let _ = proxies.send(ProxyEvent::Frame {
                            id: local,
                            video: Arc::new(video),
                        });
                    }
                    _ => {
                        debug!(id, bytes = video.len(), "lent window frame");
                        let _ = self.out.send((from, Message::LendFrameAck { id })).await;
                    }
                }
            }
            Message::LendEnded { id } => {
                if let Some(local) = self.local(from, id)
                    && let Some(window) = self.forget(local)
                {
                    info!("{}'s window went home", window.owner.name);
                }
            }
            _ => {}
        }
    }

    /// Resolves when a borrowed window is due back (the fake friend's).
    async fn tick(&mut self) {
        let next = self.windows.iter().filter_map(|w| w.back).min();
        match next {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
        let now = tokio::time::Instant::now();
        let due: Vec<u32> = self
            .windows
            .iter()
            .filter(|w| w.back.is_some_and(|b| b <= now))
            .map(|w| w.local)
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

fn host_settings_for(config: &Config, neighbors: &[Neighbor], door_open: bool) -> HostSettings {
    HostSettings {
        door_open,
        effects: !config.effects_off,
        steal: !config.steal_off,
        me: config.me.color,
        away_at: None,
        battle: neighbors
            .iter()
            .filter(|n| effective_battle(config) && n.state.connected && n.state.battle)
            .map(Neighbor::peer)
            .collect(),
        blocked: neighbors
            .iter()
            .filter(|n| n.state.blocked)
            .map(Neighbor::peer)
            .collect(),
        neighbors: neighbors
            .iter()
            .map(|n| {
                (
                    n.peer(),
                    Visitor {
                        name: n.state.name.clone(),
                        color: n.state.color,
                    },
                )
            })
            .collect(),
    }
}

/// Why no friend can take a window lent toward `to` (either side when
/// `None`), in words for the window.
fn why_no_lend<'a>(friends: impl Iterator<Item = &'a FriendState>, to: Option<Edge>) -> String {
    let next_door: Vec<&FriendState> = friends
        .filter(|s| s.place == 0 && s.edge.is_some_and(|e| to.is_none_or(|to| e == to)))
        .collect();
    if next_door.is_empty() {
        return match to {
            Some(edge) => {
                format!("Nobody sits next to you on the {edge}: put a friend there on your street.")
            }
            None => "Nobody sits next to you on your street: put a friend there first.".into(),
        };
    }
    let says: Vec<String> = next_door
        .iter()
        .map(|s| {
            if !s.connected {
                format!("{} isn't connected right now.", s.name)
            } else if s.mismatch.is_some() {
                format!("You or {} needs to update Pokey first.", s.name)
            } else if s.blocked {
                format!("You've kept {} out.", s.name)
            } else {
                format!("{}'s door is closed: they open it to take windows.", s.name)
            }
        })
        .collect();
    says.join(" ")
}

/// My street for the visiting side: who is on each side in order, and
/// whether I may go in to each now. In a party, walking goes all the way
/// round the circle either way.
fn way_for(neighbors: &[Neighbor], circle: Option<&[Peer]>) -> crate::visit::guest::Way {
    if let Some(circle) = circle {
        let open = |peer: &Peer| {
            (
                *peer,
                neighbors
                    .iter()
                    .find(|n| n.peer == *peer)
                    .is_some_and(can_visit),
            )
        };
        return crate::visit::guest::Way {
            right: circle.iter().map(open).collect(),
            left: circle.iter().rev().map(open).collect(),
        };
    }
    let side = |edge: Edge| {
        let mut row: Vec<&Neighbor> = neighbors
            .iter()
            .filter(|n| n.state.edge == Some(edge))
            .collect();
        row.sort_by_key(|n| n.state.place);
        row.iter().map(|n| (n.peer(), can_visit(n))).collect()
    };
    crate::visit::guest::Way {
        left: side(Edge::Left),
        right: side(Edge::Right),
    }
}

/// I may go in to them: connected, door open, on the same protocol.
fn can_visit(n: &Neighbor) -> bool {
    n.state.connected && n.state.door_open && n.state.mismatch.is_none()
}

enum PairWith {
    Host(Option<Edge>),
    Code(String),
}

fn spawn_pairing(
    endpoint: &Endpoint,
    config: &Config,
    with: PairWith,
    events: &mpsc::UnboundedSender<PairingEvent>,
) -> AbortOnDrop<()> {
    let me = config.me.clone();
    let seated = seated(config);
    let my_id = endpoint.id();
    let events = events.clone();
    AbortOnDrop(tokio::spawn(
        async move {
            let result = match with {
                PairWith::Host(edge) => {
                    let code_events = events.clone();
                    pairing::host(&me, my_id, edge, &seated, move |code| {
                        let _ = code_events.send(PairingEvent::Code(code.to_string()));
                    })
                    .await
                }
                PairWith::Code(code) => pairing::join(&code, &me, my_id, &seated).await,
            };
            let _ = events.send(PairingEvent::Done(result));
        }
        .in_current_span(),
    ))
}

/// Who already sits where, for pairing.
pub fn seated(config: &Config) -> Vec<pairing::Seated> {
    config
        .friends
        .iter()
        .filter_map(|f| {
            Some(pairing::Seated {
                edge: f.edge?,
                id: f.id,
                name: f.name.clone(),
            })
        })
        .collect()
}

/// Applies `change` to the config on disk and in memory. A failed save is
/// logged, not fatal: the app keeps running with the in-memory value.
fn save(store: &Store, config: &mut Config, change: impl Fn(&mut Config)) {
    change(config);
    if let Err(e) = store.update(&change) {
        warn!("could not save settings: {e:#}");
    }
}

fn save_friend_profile(
    store: &Store,
    config: &mut Config,
    id: EndpointId,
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
        if let Some(friend) = c.friends.iter_mut().find(|f| f.id == id) {
            friend.name = name.clone();
            friend.color = color;
        }
    });
}

fn friend_state(friend: &Friend) -> FriendState {
    FriendState {
        id: *friend.id.as_bytes(),
        name: friend.name.clone(),
        color: friend.color,
        edge: friend.edge,
        friend: true,
        guest: None,
        party_ad: None,
        connected: false,
        door_open: false,
        mismatch: None,
        blocked: friend.blocked,
        beyond: Vec::new(),
        battle: false,
        place: friend.place,
        peer: Peer::of(&friend.id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The postman keeps delivering while nobody else reads `out` (the main
    /// loop stuck waiting on a full host queue), so whoever waits for room
    /// in `out` is never stuck behind it.
    #[tokio::test]
    async fn the_postman_delivers_on_its_own_and_empties_out_on_stop() {
        let (a, b) = (Peer(1), Peer(2));
        let (to_a, mut at_a) = mpsc::channel(4);
        let mailboxes: Mailboxes = Arc::new(std::sync::Mutex::new(vec![(a, to_a)]));
        let (out, out_rx) = mpsc::channel(2);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(postman(mailboxes.clone(), out_rx, stopped));
        // Far more than `out` holds: each send waits for the postman only.
        for _ in 0..50 {
            tokio::time::timeout(Duration::from_secs(1), out.send((a, Message::Ping)))
                .await
                .expect("the postman keeps out moving")
                .unwrap();
            // A full mailbox drops (live input isn't queued) rather than blocks.
            let _ = at_a.try_recv();
        }
        // Unknown peers' messages are dropped, not misdelivered.
        out.send((b, Message::Ping)).await.unwrap();
        // A neighbor added later is delivered to.
        let (to_b, mut at_b) = mpsc::channel(4);
        lock(&mailboxes).push((b, to_b));
        out.send((b, Message::Leave)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), at_b.recv())
            .await
            .expect("delivered to the new neighbor");
        // On stop, what's waiting still goes out.
        while at_a.try_recv().is_ok() {}
        out.try_send((a, Message::Leave)).unwrap();
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("the postman stops")
            .unwrap();
        let mut last = None;
        while let Ok(message) = at_a.try_recv() {
            last = Some(message);
        }
        assert!(matches!(last, Some(Message::Leave)));
    }

    fn friend(name: &str, edge: Option<Edge>, place: u32) -> FriendState {
        FriendState {
            id: [0; 32],
            name: name.into(),
            color: Color::DEFAULT,
            edge,
            friend: true,
            party_ad: None,
            guest: None,
            connected: true,
            door_open: true,
            mismatch: None,
            blocked: false,
            beyond: Vec::new(),
            place,
            peer: Peer::default(),
            battle: false,
        }
    }

    #[test]
    fn a_lend_that_cannot_happen_says_why() {
        let mut lucas = friend("Lucas", Some(Edge::Right), 0);
        lucas.connected = false;
        let far = friend("Kim", Some(Edge::Right), 1);
        assert_eq!(
            why_no_lend([&lucas, &far].into_iter(), None),
            "Lucas isn't connected right now."
        );
        lucas.connected = true;
        lucas.door_open = false;
        assert_eq!(
            why_no_lend([&lucas].into_iter(), Some(Edge::Right)),
            "Lucas's door is closed: they open it to take windows."
        );
        assert_eq!(
            why_no_lend([&lucas].into_iter(), Some(Edge::Left)),
            "Nobody sits next to you on the left: put a friend there on your street."
        );
        assert_eq!(
            why_no_lend(std::iter::empty(), None),
            "Nobody sits next to you on your street: put a friend there first."
        );
    }
}
