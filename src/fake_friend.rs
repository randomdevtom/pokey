//! `pokey --fake-friend`: a simulated friend running in this process.
//!
//! Both sides get a throwaway config directory and a local-only endpoint, and
//! are paired with each other without a code. The fake friend opens its door
//! right away and then toggles it every [`TOGGLE_EVERY`], so the real side
//! sees changes. Past the fake friend sits a fake neighbor of theirs, door
//! always open, so there is a row to walk down.

use std::time::Duration;

use anyhow::Result;
use iroh::{Endpoint, EndpointAddr};
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};
use tracing::{Instrument, info, info_span};

use crate::{
    app::{self, AppState, Command, GuestKind, Visiting},
    config::{Color, Config, Edge, Friend, Profile, Store},
    link::{AbortOnDrop, bind_local_endpoint},
    protocol::{Input, Message, Outbox, Peer, Weapon},
    visit::guest::GuestEvent,
};

const TOGGLE_EVERY: Duration = Duration::from_secs(20);
/// The fake friend lends you its window this long after your door opens,
const FIRST_LEND: Duration = Duration::from_secs(10);
/// and again this long after you give it back.
const LEND_AGAIN: Duration = Duration::from_secs(45);
/// How often the simulated friend visits your screen (while you let them).
const VISIT_EVERY: Duration = Duration::from_secs(15);
/// One visit: walk in, circle, walk back out. 60 frames a second.
const WALK_IN: u32 = 60;
const CIRCLE: u32 = 240;
/// When, on the circle, the fake friend swaps the pistol for the AK.
const AK_FROM: u32 = 150;
const WALK_OUT: u32 = 80;
const FAKE_NAME: &str = "Fake Friend";
const NEIGHBOR_NAME: &str = "Fake Neighbor";
const NEIGHBOR_COLOR: Color = Color {
    r: 0x30,
    g: 0xa4,
    b: 0x6c,
};
const FAKE_COLOR: Color = Color {
    r: 0x3f,
    g: 0xa9,
    b: 0xf5,
};

/// The real side's setup, plus the fake friend running in the background.
pub struct FakeFriend {
    /// Endpoint the real app should use.
    pub endpoint: Endpoint,
    /// Throwaway config for the real app.
    pub store: Store,
    /// Where the real app should dial the fake friend.
    pub friend_addr: EndpointAddr,
    _tasks: Vec<AbortOnDrop<()>>,
    _dir: TempDir,
}

pub async fn start() -> Result<FakeFriend> {
    let dir = tempfile::Builder::new().prefix("pokey-fake-").tempdir()?;
    let real_store = Store::at(dir.path().join("me"));
    let fake_store = Store::at(dir.path().join("fake"));
    let neighbor_store = Store::at(dir.path().join("neighbor"));

    let (real_endpoint, real_addr) = bind_local_endpoint(real_store.secret_key()?).await?;
    let (fake_endpoint, fake_addr) = bind_local_endpoint(fake_store.secret_key()?).await?;
    let (neighbor_endpoint, neighbor_addr) =
        bind_local_endpoint(neighbor_store.secret_key()?).await?;

    real_store.save_config(&Config {
        friends: vec![Friend {
            id: fake_endpoint.id(),
            name: FAKE_NAME.into(),
            color: FAKE_COLOR,
            edge: Some(Edge::Right),
            place: 0,
            blocked: false,
        }],
        ..Config::default()
    })?;
    fake_store.save_config(&Config {
        me: Profile {
            name: FAKE_NAME.into(),
            color: FAKE_COLOR,
        },
        friends: vec![
            Friend {
                id: real_endpoint.id(),
                name: Profile::default().name,
                color: Color::DEFAULT,
                edge: Some(Edge::Left),
                place: 0,
                blocked: false,
            },
            Friend {
                id: neighbor_endpoint.id(),
                name: NEIGHBOR_NAME.into(),
                color: NEIGHBOR_COLOR,
                edge: Some(Edge::Right),
                place: 0,
                blocked: false,
            },
        ],
        ..Config::default()
    })?;
    neighbor_store.save_config(&Config {
        me: Profile {
            name: NEIGHBOR_NAME.into(),
            color: NEIGHBOR_COLOR,
        },
        friends: vec![Friend {
            id: fake_endpoint.id(),
            name: FAKE_NAME.into(),
            color: FAKE_COLOR,
            edge: Some(Edge::Left),
            place: 0,
            blocked: false,
        }],
        door_open: true,
        keep_door_open: true,
        ..Config::default()
    })?;
    let fake_endpoint_for_neighbor = fake_addr.clone();
    let (neighbor_commands, neighbor_commands_rx) = mpsc::unbounded_channel();
    let (neighbor_state, _) = watch::channel(AppState::default());
    let neighbor = tokio::spawn(
        async move {
            let _keep = neighbor_commands;
            if let Err(e) = app::run(
                neighbor_endpoint,
                neighbor_store,
                vec![fake_endpoint_for_neighbor],
                Visiting::fake(GuestKind::Off),
                neighbor_commands_rx,
                neighbor_state,
            )
            .await
            {
                tracing::warn!("fake neighbor stopped: {e:#}");
            }
        }
        .instrument(info_span!("fake-neighbor")),
    );

    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (state_tx, state_rx) = watch::channel(AppState::default());
    let app = tokio::spawn(
        async move {
            if let Err(e) = app::run(
                fake_endpoint,
                fake_store,
                vec![real_addr, neighbor_addr],
                Visiting::fake(GuestKind::Scripted),
                commands_rx,
                state_tx,
            )
            .await
            {
                tracing::error!("fake friend stopped: {e:#}");
            }
        }
        .instrument(info_span!("fake")),
    );
    let script = tokio::spawn(script(commands_tx, state_rx).instrument(info_span!("fake")));

    info!("fake friend started");
    Ok(FakeFriend {
        endpoint: real_endpoint,
        store: real_store,
        friend_addr: fake_addr,
        _tasks: vec![AbortOnDrop(app), AbortOnDrop(script), AbortOnDrop(neighbor)],
        _dir: dir,
    })
}

/// Opens the door, toggles it periodically, lends you a window now and
/// then, and narrates what it sees.
async fn script(commands: mpsc::UnboundedSender<Command>, mut state: watch::Receiver<AppState>) {
    let mut open = true;
    let _ = commands.send(Command::SetDoor(open));
    let mut toggle = tokio::time::interval(TOGGLE_EVERY);
    toggle.tick().await;
    let mut seen_door = None;
    let mut next_lend: Option<tokio::time::Instant> = None;
    let mut was_lending = false;
    let mut offered_file = false;
    let mut accepted = std::collections::HashSet::new();
    loop {
        let lend_at = next_lend;
        tokio::select! {
            _ = toggle.tick() => {
                open = !open;
                info!("fake friend {} their door", if open { "opens" } else { "closes" });
                let _ = commands.send(Command::SetDoor(open));
            }
            () = async { tokio::time::sleep_until(lend_at.expect("armed")).await }, if lend_at.is_some() => {
                next_lend = None;
                info!("fake friend lends you a window");
                let _ = commands.send(Command::Lend(None));
            }
            changed = state.changed() => {
                if changed.is_err() {
                    return;
                }
                let (your_door, lending, offers) = {
                    let now = state.borrow_and_update();
                    let door = now.friends.first().filter(|f| f.connected).map(|f| f.door_open);
                    let offers: Vec<u32> = now.files.offers.iter().map(|o| o.id).collect();
                    (door, now.lending > 0, offers)
                };
                // Files you send are always welcome.
                for id in offers {
                    if accepted.insert(id) {
                        info!("fake friend accepts your file");
                        let _ = commands.send(Command::AcceptFile(id));
                    }
                }
                // Once connected, they send you a little note.
                if your_door.is_some() && !offered_file {
                    offered_file = true;
                    let note = std::env::temp_dir().join("hello-from-fake-friend.txt");
                    if std::fs::write(&note, "Hi! This file came from the fake friend.\n").is_ok() {
                        info!("fake friend offers you a file");
                        let _ = commands.send(Command::SendFile {
                            path: note,
                            to: Some(crate::app::FileTo::Side(Edge::Left)),
                        });
                    }
                }
                let now = tokio::time::Instant::now();
                if was_lending && !lending {
                    next_lend = Some(now + LEND_AGAIN);
                }
                was_lending = lending;
                if your_door == Some(true) && !lending && next_lend.is_none() {
                    next_lend = Some(now + FIRST_LEND);
                }
                if your_door != seen_door {
                    seen_door = your_door;
                    match your_door {
                        Some(open) => info!(
                            target: "fake_friend",
                            "fake friend sees your door {}",
                            if open { "open" } else { "closed" }
                        ),
                        None => info!("fake friend lost the connection"),
                    }
                }
            }
        }
    }
}

/// The simulated friend's visits. While you let them in, every
/// [`VISIT_EVERY`] they cross onto your screen, draw a circle and walk back
/// out over the edge. They never click or type.
pub async fn visit_script(
    mut permit: watch::Receiver<crate::visit::guest::Way>,
    mut events: mpsc::Receiver<(Peer, GuestEvent)>,
    out: Outbox,
    visiting: watch::Sender<Option<Peer>>,
) {
    let mut every = tokio::time::interval(VISIT_EVERY);
    every.tick().await;
    loop {
        tokio::select! {
            changed = permit.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            event = events.recv() => {
                if event.is_none() {
                    return;
                }
            }
            _ = every.tick() => {
                // Their visits are to you (on their left).
                let Some(peer) = permit.borrow().left.first().filter(|(_, open)| *open).map(|(p, _)| *p) else {
                    continue;
                };
                let edge = Edge::Left;
                info!("fake friend visits your screen");
                visiting.send_replace(Some(peer));
                let _ = out.send((peer, Message::Enter { along: 0.4, side: Edge::Right })).await;
                let _ = out.send((peer, Message::View { full: true })).await;
                let (sent_home, frames, shots) = walk(peer, edge, &mut events, &out).await;
                info!(frames, shots, "fake friend saw your screen in their bubble");
                if !sent_home {
                    let _ = out.send((peer, Message::Leave)).await;
                }
                visiting.send_replace(None);
                info!("fake friend went home");
            }
        }
    }
}

/// Walks the visit path, pulling the gun on the way round and firing a few
/// shots; returns whether the owner sent us home on the way, how many bubble
/// frames came and how many shots landed.
async fn walk(
    peer: Peer,
    edge: Edge,
    events: &mut mpsc::Receiver<(Peer, GuestEvent)>,
    out: &Outbox,
) -> (bool, u32, u32) {
    let send = |message| out.send((peer, message));
    const BTN_LEFT: u32 = 0x110;
    let (mut frames, mut shots) = (0, 0);
    // Moving toward `edge` (on my side) goes deeper into your screen.
    let inward = match edge {
        Edge::Left => (-1.0, 0.0),
        Edge::Right => (1.0, 0.0),
        Edge::Top => (0.0, -1.0),
        Edge::Bottom => (0.0, 1.0),
    };
    let mut frame = tokio::time::interval(Duration::from_millis(16));
    // Only the clock moves the walk on: an event handled in between must
    // not use up a step, or that step's action (the gun, a shot) is skipped.
    let mut step = 0;
    while step < WALK_IN + CIRCLE + WALK_OUT {
        tokio::select! {
            _ = frame.tick() => {}
            event = events.recv() => match event {
                Some((_, GuestEvent::Bubble { .. } | GuestEvent::Video { .. })) => {
                    frames += 1;
                    let _ = send(Message::BubbleAck).await;
                    continue;
                }
                Some((_, GuestEvent::Shot)) => {
                    shots += 1;
                    continue;
                }
                Some((_, GuestEvent::Eject | GuestEvent::Gun | GuestEvent::Alive | GuestEvent::Health { .. } | GuestEvent::Down { .. } | GuestEvent::Onward { .. } | GuestEvent::Jump { .. })) => continue,
                Some((_, GuestEvent::Home(_))) | None => return (true, frames, shots),
            },
        }
        // The pistol for a couple of shots, then the AK for a short spray.
        let gun = match step.checked_sub(WALK_IN) {
            Some(0) => Some(Message::Gun {
                weapon: Some(Weapon::Pistol),
            }),
            Some(AK_FROM) => Some(Message::Gun {
                weapon: Some(Weapon::Ak),
            }),
            Some(CIRCLE) => Some(Message::Gun { weapon: None }),
            _ => None,
        };
        if let Some(gun) = gun {
            let _ = send(gun).await;
        }
        // A key, as typing would (Shift: harmless anywhere).
        if step == WALK_IN / 2 {
            for pressed in [true, false] {
                let _ = send(Message::Input(Input::Key { key: 42, pressed })).await;
            }
        }
        if step > WALK_IN && step < WALK_IN + AK_FROM && (step - WALK_IN).is_multiple_of(70) {
            for pressed in [true, false] {
                let _ = send(Message::Input(Input::Button {
                    button: BTN_LEFT,
                    pressed,
                }))
                .await;
            }
        }
        // Holding the AK's trigger about half a second.
        let spray = match step.checked_sub(WALK_IN + AK_FROM) {
            Some(10) => Some(true),
            Some(40) => Some(false),
            _ => None,
        };
        if let Some(pressed) = spray {
            let _ = send(Message::Input(Input::Button {
                button: BTN_LEFT,
                pressed,
            }))
            .await;
        }
        let (dx, dy) = if step < WALK_IN {
            (inward.0 * 6.0, inward.1 * 6.0)
        } else if step < WALK_IN + CIRCLE {
            let turn = std::f64::consts::TAU / CIRCLE as f64;
            let angle = (step - WALK_IN) as f64 * turn;
            (-angle.sin() * 120.0 * turn, angle.cos() * 120.0 * turn)
        } else {
            (-inward.0 * 6.0, -inward.1 * 6.0)
        };
        if send(Message::Input(Input::Motion { dx, dy }))
            .await
            .is_err()
        {
            return (true, frames, shots);
        }
        step += 1;
    }
    (false, frames, shots)
}
