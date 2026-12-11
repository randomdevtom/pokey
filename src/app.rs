//! The running app: owns the door, the link to the friend, pairing and the
//! config.
//!
//! UIs (window, tray, console) send [`Command`]s and watch [`AppState`].

use std::time::Duration;

use anyhow::Result;
use iroh::{Endpoint, EndpointAddr};
use tokio::sync::{mpsc, watch};
use tracing::{Instrument, info, warn};

use crate::{
    config::{Color, Config, Edge, Friend, Profile, Store},
    link::{self, AbortOnDrop, FriendTarget, LinkEvent, Local},
    pairing,
};

/// How often the config file is re-read to notice pairing done by another
/// process (`pokey pair` / `pokey join`).
const CONFIG_POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppState {
    pub door_open: bool,
    pub keep_door_open: bool,
    pub me: Profile,
    pub friend: Option<FriendState>,
    pub pairing: Pairing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FriendState {
    pub name: String,
    pub color: Color,
    /// The edge of my desktop that leads to the friend.
    pub edge: Edge,
    pub connected: bool,
    pub door_open: bool,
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
    let (mut _link, mut events) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
    let mut poll = tokio::time::interval(CONFIG_POLL);
    poll.tick().await;

    info!(
        door_open = local.borrow().door_open,
        paired = config.friend().is_some(),
        "pokey is running"
    );

    loop {
        state.send_replace(AppState {
            door_open: local.borrow().door_open,
            keep_door_open: config.keep_door_open,
            me: config.me.clone(),
            friend: friend.clone(),
            pairing: pairing.clone(),
        });

        tokio::select! {
            command = commands.recv() => match command {
                None | Some(Command::Quit) => break,
                Some(Command::SetDoor(open)) => {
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
                Some(Command::ForgetFriend) => {
                    info!("forgetting friend");
                    save(&store, &mut config, Config::forget_friend);
                    friend = friend_state(&config);
                    (_link, events) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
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
                    (_link, events) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
                }
                PairingEvent::Done(Err(e)) => {
                    warn!("pairing failed: {e:#}");
                    pairing_task = None;
                    pairing = Pairing::Failed(format!("{e:#}"));
                }
            },
            Some(event) = events.recv() => {
                if let Some(live) = friend.as_mut() {
                    match event {
                        LinkEvent::Connected { name, color, door_open } => {
                            live.connected = true;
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
                        (_link, events) = start_link(&endpoint, &config, friend_addr.as_ref(), &local);
                    }
                    Ok(_) => {}
                    Err(e) => warn!("could not re-read config: {e:#}"),
                }
            }
        }
    }
    Ok(())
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
    })
}

/// Keeps the connection status of `previous` on a freshly built state.
fn keep_live(mut fresh: FriendState, previous: Option<&FriendState>) -> FriendState {
    if let Some(previous) = previous {
        fresh.connected = previous.connected;
        fresh.door_open = previous.door_open;
    }
    fresh
}

fn start_link(
    endpoint: &Endpoint,
    config: &Config,
    friend_addr: Option<&EndpointAddr>,
    local: &watch::Sender<Local>,
) -> (AbortOnDrop<()>, mpsc::Receiver<LinkEvent>) {
    let (tx, rx) = mpsc::channel(16);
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
                link::run(endpoint.clone(), target, local.subscribe(), tx).in_current_span(),
            )
        }
        None => tokio::spawn(link::reject_strangers(endpoint.clone()).in_current_span()),
    };
    (AbortOnDrop(task), rx)
}
