//! Two local endpoints talking through the real link code (no internet).

use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, SecretKey};
use pokey::{
    app::{self, AppState, Command, FileTo, GuestKind, Visiting},
    config::{Color, Config, Edge, Friend, Profile, Store},
    files::Outcome,
    link::{self, Doorman, FriendTarget, LinkEvent, Local, bind_local_endpoint},
    protocol::{ALPN, HomeReason, Input, Message, Peer},
    visit::guest::GuestEvent,
};
use tokio::sync::{mpsc, watch};

const TIMEOUT: Duration = Duration::from_secs(10);

async fn endpoint() -> (Endpoint, EndpointAddr) {
    bind_local_endpoint(SecretKey::generate()).await.unwrap()
}

fn profile(name: &str) -> Profile {
    Profile {
        name: name.into(),
        color: Color::DEFAULT,
    }
}

async fn next(events: &mut mpsc::Receiver<LinkEvent>) -> LinkEvent {
    tokio::time::timeout(TIMEOUT, events.recv())
        .await
        .expect("timed out waiting for a link event")
        .expect("link stopped")
}

fn local(name: &str, door_open: bool) -> Local {
    Local {
        door_open,
        profile: profile(name),
        edge: Edge::Right,
        edge_moves: 0,
        beyond: Vec::new(),
        status: Default::default(),
    }
}

#[tokio::test]
async fn friends_connect_and_share_changes() {
    let (a, a_addr) = endpoint().await;
    let (b, b_addr) = endpoint().await;
    let (local_a, local_a_rx) = watch::channel(local("A", false));
    let (_local_b, local_b_rx) = watch::channel(local("B", true));
    let (a_tx, mut a_events) = mpsc::channel(16);
    let (b_tx, mut b_events) = mpsc::channel(16);

    let target_b = FriendTarget {
        id: b.id(),
        addr: b_addr,
    };
    let target_a = FriendTarget {
        id: a.id(),
        addr: a_addr,
    };
    let (a_out, a_out_rx) = mpsc::channel(16);
    let (_b_out, b_out_rx) = mpsc::channel(16);
    let (doorman_a, _accept_a) = Doorman::spawn(&a);
    let (doorman_b, _accept_b) = Doorman::spawn(&b);
    tokio::spawn(link::run(
        a.clone(),
        doorman_a,
        target_b,
        local_a_rx,
        a_out_rx,
        a_tx,
    ));
    tokio::spawn(link::run(
        b.clone(),
        doorman_b,
        target_a,
        local_b_rx,
        b_out_rx,
        b_tx,
    ));

    assert_eq!(
        next(&mut a_events).await,
        LinkEvent::Connected {
            name: "B".into(),
            color: Color::DEFAULT,
            door_open: true
        }
    );
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::Connected {
            name: "A".into(),
            color: Color::DEFAULT,
            door_open: false
        }
    );
    // Each side's switches come right after.
    for events in [&mut a_events, &mut b_events] {
        assert_eq!(
            next(events).await,
            LinkEvent::FriendStatus(Default::default())
        );
    }

    local_a.send_modify(|l| l.door_open = true);
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::FriendDoor { open: true }
    );

    let pink: Color = "#e93d82".parse().unwrap();
    local_a.send_modify(|l| {
        l.profile = Profile {
            name: "Ana".into(),
            color: pink,
        }
    });
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::FriendProfile {
            name: "Ana".into(),
            color: pink
        }
    );

    // Edge updates that came from the friend (no move) are not echoed back...
    local_a.send_modify(|l| l.edge = Edge::Bottom);
    // ...but a deliberate move is sent.
    local_a.send_modify(|l| {
        l.edge = Edge::Top;
        l.edge_moves += 1;
    });
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::FriendEdge { edge: Edge::Top }
    );

    // Visit messages go through as they are.
    a_out
        .send(Message::Enter {
            along: 0.5,
            side: Edge::Left,
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::Visit(Message::Enter {
            along: 0.5,
            side: Edge::Left
        })
    );
}

#[tokio::test]
async fn strangers_are_rejected() {
    let (a, a_addr) = endpoint().await;
    let (stranger, _) = endpoint().await;
    let friend = SecretKey::generate().public();
    let (_local, local_rx) = watch::channel(local("A", true));
    let (tx, _events) = mpsc::channel(16);
    let (_out, out_rx) = mpsc::channel(16);
    let (doorman, _accept) = Doorman::spawn(&a);
    tokio::spawn(link::run(
        a,
        doorman,
        FriendTarget::by_id(friend),
        local_rx,
        out_rx,
        tx,
    ));

    let conn = tokio::time::timeout(TIMEOUT, stranger.connect(a_addr, ALPN))
        .await
        .expect("connect timed out")
        .expect("handshake itself succeeds");
    let result = tokio::time::timeout(TIMEOUT, conn.accept_bi())
        .await
        .expect("stranger was not disconnected");
    assert!(result.is_err(), "stranger should be disconnected");
}

/// Builds a store paired with `friend`.
fn paired_store(dir: &std::path::Path, me: &str, friend: &Endpoint, config: Config) -> Store {
    let store = Store::at(dir);
    store
        .save_config(&Config {
            me: profile(me),
            friends: vec![Friend {
                id: friend.id(),
                name: "someone".into(),
                color: Color::DEFAULT,
                edge: Some(Edge::Right),
                place: 0,
                blocked: false,
            }],
            // These tests answer each offer themselves.
            files_ask: true,
            ..config
        })
        .unwrap();
    store
}

async fn wait_for(
    state: &mut watch::Receiver<AppState>,
    what: &str,
    check: impl Fn(&AppState) -> bool,
) {
    tokio::time::timeout(TIMEOUT, state.wait_for(|s| check(s)))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap();
}

#[tokio::test]
async fn apps_see_each_others_door_and_remember_it_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let a_store_dir = dir.path().join("a");
    let b_store_dir = dir.path().join("b");
    let a_key = Store::at(&a_store_dir).secret_key().unwrap();
    let b_key = Store::at(&b_store_dir).secret_key().unwrap();
    let (a, a_addr) = bind_local_endpoint(a_key).await.unwrap();
    let (b, b_addr) = bind_local_endpoint(b_key).await.unwrap();

    // Door was left open last time, but "keep door open" is off: starts closed.
    let left_open = Config {
        door_open: true,
        ..Config::default()
    };
    let a_store = paired_store(&a_store_dir, "A", &b, left_open);
    let b_store = paired_store(&b_store_dir, "B", &a, Config::default());

    let (a_cmd, a_cmd_rx) = mpsc::unbounded_channel();
    let (b_cmd, b_cmd_rx) = mpsc::unbounded_channel();
    let (a_state_tx, mut a_state) = watch::channel(AppState::default());
    let (b_state_tx, mut b_state) = watch::channel(AppState::default());
    let a_app = tokio::spawn(app::run(
        a,
        a_store.clone(),
        vec![b_addr],
        Visiting::fake(GuestKind::Off),
        a_cmd_rx,
        a_state_tx,
    ));
    tokio::spawn(app::run(
        b,
        b_store,
        vec![a_addr],
        Visiting::fake(GuestKind::Off),
        b_cmd_rx,
        b_state_tx,
    ));

    wait_for(&mut b_state, "B to connect", |s| {
        s.friends.first().is_some_and(|f| f.connected)
    })
    .await;
    assert!(!a_state.borrow().door_open, "door must start closed");
    assert_eq!(b_state.borrow().friends[0].name, "A");

    a_cmd.send(Command::SetDoor(true)).unwrap();
    wait_for(&mut b_state, "B to see A's door open", |s| {
        s.friends.first().is_some_and(|f| f.door_open)
    })
    .await;

    a_cmd.send(Command::SetKeepDoorOpen(true)).unwrap();
    wait_for(&mut a_state, "keep door open", |s| s.keep_door_open).await;
    let saved = a_store.load_config().unwrap();
    assert!(saved.keep_door_open && saved.door_open && saved.door_on_launch());

    a_cmd
        .send(Command::MoveFriend {
            from: Edge::Right,
            to: Edge::Left,
        })
        .unwrap();
    wait_for(&mut a_state, "A to see B moved", |s| {
        s.friends
            .first()
            .is_some_and(|f| f.edge == Some(Edge::Left))
    })
    .await;
    assert_eq!(
        a_store.load_config().unwrap().friend().unwrap().edge,
        Some(Edge::Left)
    );

    let pink: Color = "#e93d82".parse().unwrap();
    a_cmd
        .send(Command::SetProfile(Profile {
            name: "Ana".into(),
            color: pink,
        }))
        .unwrap();
    wait_for(&mut b_state, "B to see A's new name", |s| {
        s.friends
            .first()
            .is_some_and(|f| f.name == "Ana" && f.color == pink)
    })
    .await;

    b_cmd.send(Command::ForgetFriend(Edge::Right)).unwrap();
    wait_for(&mut b_state, "B to forget A", |s| s.friends.is_empty()).await;
    wait_for(&mut a_state, "A to see B go", |s| {
        s.friends.first().is_some_and(|f| !f.connected)
    })
    .await;

    a_cmd.send(Command::Quit).unwrap();
    tokio::time::timeout(TIMEOUT, a_app)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// Builds a store with these neighbors.
fn row_store(dir: &std::path::Path, me: &str, neighbors: &[(&Endpoint, Edge)]) -> Store {
    let store = Store::at(dir);
    store
        .save_config(&Config {
            me: profile(me),
            friends: neighbors
                .iter()
                .enumerate()
                .map(|(i, (endpoint, edge))| Friend {
                    id: endpoint.id(),
                    name: "someone".into(),
                    color: Color::DEFAULT,
                    edge: Some(*edge),
                    // Further out than everyone before them on that side.
                    place: neighbors[..i].iter().filter(|(_, e)| e == edge).count() as u32,
                    blocked: false,
                })
                .collect(),
            files_ask: true,
            ..Config::default()
        })
        .unwrap();
    store
}

#[tokio::test]
async fn the_middle_of_a_row_is_connected_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let dirs: Vec<_> = ["a", "b", "c"].iter().map(|n| dir.path().join(n)).collect();
    let mut endpoints = Vec::new();
    for d in &dirs {
        endpoints.push(
            bind_local_endpoint(Store::at(d).secret_key().unwrap())
                .await
                .unwrap(),
        );
    }
    let [(a, a_addr), (b, b_addr), (c, c_addr)] = <[_; 3]>::try_from(endpoints).unwrap();
    // A | B | C: B has A on the left and C on the right.
    let stores = [
        row_store(&dirs[0], "A", &[(&b, Edge::Right)]),
        row_store(&dirs[1], "B", &[(&a, Edge::Left), (&c, Edge::Right)]),
        row_store(&dirs[2], "C", &[(&b, Edge::Left)]),
    ];
    let addrs = vec![a_addr, b_addr, c_addr];
    let mut commands = Vec::new();
    let mut states = Vec::new();
    for (endpoint, store) in [a, b, c].into_iter().zip(stores) {
        let (cmd, cmd_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(AppState::default());
        tokio::spawn(app::run(
            endpoint,
            store,
            addrs.clone(),
            Visiting::fake(GuestKind::Off),
            cmd_rx,
            state_tx,
        ));
        commands.push(cmd);
        states.push(state);
    }

    wait_for(&mut states[1], "B to see both neighbors", |s| {
        s.friends.len() == 2 && s.friends.iter().all(|f| f.connected)
    })
    .await;
    assert_eq!(states[1].borrow().friend_on(Edge::Left).unwrap().name, "A");
    assert_eq!(states[1].borrow().friend_on(Edge::Right).unwrap().name, "C");

    // Each side's door reaches B separately.
    commands[2].send(Command::SetDoor(true)).unwrap();
    wait_for(&mut states[1], "B to see C's door open", |s| {
        s.friend_on(Edge::Right).is_some_and(|f| f.door_open)
            && s.friend_on(Edge::Left).is_some_and(|f| !f.door_open)
    })
    .await;

    // B forgets A; C stays.
    commands[1].send(Command::ForgetFriend(Edge::Left)).unwrap();
    wait_for(&mut states[1], "B to keep only C", |s| {
        s.friends.len() == 1 && s.friend_on(Edge::Right).is_some_and(|f| f.connected)
    })
    .await;
    wait_for(&mut states[0], "A to lose B", |s| {
        s.friends.first().is_some_and(|f| !f.connected)
    })
    .await;
    for cmd in &commands {
        let _ = cmd.send(Command::Quit);
    }
}

struct RowApp {
    command: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<AppState>,
}

/// Three apps in a row, A | B | C, all doors open: A's street has B next
/// door on the right and C past B. A's visits are driven by the test, which
/// gets B's and C's peers too.
async fn three_in_a_row(
    dir: &std::path::Path,
) -> (
    [RowApp; 3],
    mpsc::Sender<(Peer, Message)>,
    mpsc::Receiver<(Peer, GuestEvent)>,
    [Peer; 2],
) {
    let dirs: Vec<_> = ["a", "b", "c"].iter().map(|n| dir.join(n)).collect();
    let mut endpoints = Vec::new();
    for d in &dirs {
        endpoints.push(
            bind_local_endpoint(Store::at(d).secret_key().unwrap())
                .await
                .unwrap(),
        );
    }
    let [(a, a_addr), (b, b_addr), (c, c_addr)] = <[_; 3]>::try_from(endpoints).unwrap();
    let peers = [Peer::of(&b.id()), Peer::of(&c.id())];
    let stores = [
        row_store(&dirs[0], "A", &[(&b, Edge::Right), (&c, Edge::Right)]),
        row_store(&dirs[1], "B", &[(&a, Edge::Left), (&c, Edge::Right)]),
        row_store(&dirs[2], "C", &[(&b, Edge::Left), (&a, Edge::Left)]),
    ];
    let addrs = vec![a_addr, b_addr, c_addr];
    let (to_friends_tx, to_friends) = mpsc::channel(64);
    let (from_friends, from_friends_rx) = mpsc::channel(64);
    let mut guests = vec![
        GuestKind::Driven {
            to_friends,
            from_friends,
        },
        GuestKind::Off,
        GuestKind::Off,
    ]
    .into_iter();
    let mut apps = Vec::new();
    for (endpoint, store) in [a, b, c].into_iter().zip(stores) {
        let (command, cmd_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(AppState::default());
        tokio::spawn(app::run(
            endpoint,
            store,
            addrs.clone(),
            Visiting::fake(guests.next().unwrap()),
            cmd_rx,
            state_tx,
        ));
        command.send(Command::SetDoor(true)).unwrap();
        apps.push(RowApp { command, state });
    }
    let mut apps = <[RowApp; 3]>::try_from(apps).ok().unwrap();
    for (app, what) in apps.iter_mut().zip(["A", "B", "C"]) {
        wait_for(
            &mut app.state,
            &format!("{what} to see both doors open"),
            |s| s.friends.len() == 2 && s.friends.iter().all(|f| f.connected && f.door_open),
        )
        .await;
    }
    (apps, to_friends_tx, from_friends_rx, peers)
}

/// The app reads who's visiting to tell the window, while the router of
/// visitors writes it, for every move a visitor makes. Reading it twice at
/// once froze the app for good when a write came in between, and the next
/// crossing then took the mouse and never gave it back.
///
/// Not a `tokio::test`: a frozen app would keep its runtime from ending.
#[test]
fn a_busy_visitor_never_freezes_the_app() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let answered = runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let ([_a, mut b_app, _c], to_friends, mut from_friends, [b, _]) =
            three_in_a_row(dir.path()).await;
        tokio::spawn(async move { while from_friends.recv().await.is_some() {} });
        let enter = Message::Enter {
            along: 0.5,
            side: Edge::Left,
        };
        to_friends.send((b, enter)).await.unwrap();
        to_friends.send(walk(b, 900.0)).await.unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < until {
            for dx in [5.0, -5.0] {
                to_friends.send(walk(b, dx)).await.unwrap();
            }
        }
        b_app.command.send(Command::SetDoor(false)).unwrap();
        tokio::time::timeout(TIMEOUT, b_app.state.wait_for(|s| !s.door_open))
            .await
            .is_ok_and(|state| state.is_ok())
    });
    runtime.shutdown_background();
    assert!(answered, "the app froze while a visitor moved around");
}

async fn next_home(events: &mut mpsc::Receiver<(Peer, GuestEvent)>, from: Peer) -> HomeReason {
    loop {
        match tokio::time::timeout(TIMEOUT, events.recv())
            .await
            .expect("sent home in time")
        {
            Some((peer, GuestEvent::Home(reason))) if peer == from => return reason,
            Some(_) => {}
            None => panic!("guest events closed"),
        }
    }
}

fn walk(to: Peer, dx: f64) -> (Peer, Message) {
    (to, Message::Input(Input::Motion { dx, dy: 0.0 }))
}

#[tokio::test]
async fn a_cursor_walks_down_my_street_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let ([_a, mut b, mut c], to_friends, mut from_friends, [to_b, to_c]) =
        three_in_a_row(dir.path()).await;

    // A crosses onto B's screen, coming in at B's left…
    to_friends
        .send((
            to_b,
            Message::Enter {
                along: 0.5,
                side: Edge::Left,
            },
        ))
        .await
        .unwrap();
    wait_for(&mut b.state, "A on B's screen", |s| s.visitor_here).await;
    // C, next door to B, sees A in B's doorway.
    wait_for(&mut c.state, "C sees someone on B's screen", |s| {
        s.friends.iter().any(|f| f.guest.is_some())
    })
    .await;
    // …and walks out B's far side: B tells A to walk on.
    to_friends.send(walk(to_b, 5000.0)).await.unwrap();
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Some((peer, GuestEvent::Onward { .. })) = from_friends.recv().await
                && peer == to_b
            {
                return;
            }
        }
    })
    .await
    .expect("B says walk on");
    // A's Pokey goes on to C, the next on its street.
    to_friends.send((to_b, Message::Leave)).await.unwrap();
    to_friends
        .send((
            to_c,
            Message::Enter {
                along: 0.5,
                side: Edge::Left,
            },
        ))
        .await
        .unwrap();
    wait_for(&mut c.state, "A on C's screen", |s| s.visitor_here).await;
    wait_for(&mut b.state, "A gone from B's screen", |s| !s.visitor_here).await;

    // C's bubble comes straight to A (B's last ones may still be on their
    // way).
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Some((peer, GuestEvent::Bubble { .. })) = from_friends.recv().await
                && peer == to_c
            {
                return;
            }
        }
    })
    .await
    .expect("a bubble from C");

    // Back out C's left side: home (A's Pokey decides where next).
    to_friends.send(walk(to_c, -5000.0)).await.unwrap();
    assert_eq!(
        next_home(&mut from_friends, to_c).await,
        HomeReason::CrossedBack
    );
    wait_for(&mut c.state, "A gone from C's screen", |s| !s.visitor_here).await;
}

#[tokio::test]
async fn a_door_far_down_the_street_takes_me_straight_in() {
    let dir = tempfile::tempdir().unwrap();
    let ([_a, b, mut c], to_friends, mut from_friends, [_, to_c]) =
        three_in_a_row(dir.path()).await;
    // Straight to C, past B.
    to_friends
        .send((
            to_c,
            Message::Enter {
                along: 0.5,
                side: Edge::Left,
            },
        ))
        .await
        .unwrap();
    wait_for(&mut c.state, "A on C's screen", |s| s.visitor_here).await;
    assert!(!b.state.borrow().visitor_here, "A doesn't pass through B");

    c.command.send(Command::Flick).unwrap();
    assert_eq!(
        next_home(&mut from_friends, to_c).await,
        HomeReason::Flicked
    );
    wait_for(&mut c.state, "A gone from C's screen", |s| !s.visitor_here).await;
}

/// A | B | C, doors open, keeping borrowed windows unseen; each saves
/// files in `dir/<name>-files`.
async fn lending_row(dir: &std::path::Path) -> (RowApp, RowApp, RowApp) {
    let dirs: Vec<_> = ["a", "b", "c"].iter().map(|n| dir.join(n)).collect();
    let mut endpoints = Vec::new();
    for d in &dirs {
        endpoints.push(
            bind_local_endpoint(Store::at(d).secret_key().unwrap())
                .await
                .unwrap(),
        );
    }
    let [(a, a_addr), (b, b_addr), (c, c_addr)] = <[_; 3]>::try_from(endpoints).unwrap();
    let stores = [
        row_store(&dirs[0], "A", &[(&b, Edge::Right)]),
        row_store(&dirs[1], "B", &[(&a, Edge::Left), (&c, Edge::Right)]),
        row_store(&dirs[2], "C", &[(&b, Edge::Left)]),
    ];
    let addrs = vec![a_addr, b_addr, c_addr];
    let mut apps = Vec::new();
    for ((endpoint, store), name) in [a, b, c].into_iter().zip(stores).zip(["a", "b", "c"]) {
        let (command, cmd_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(AppState::default());
        let mut visiting = Visiting::fake(GuestKind::Off);
        visiting.borrowing = app::Borrowing::Keep;
        visiting.files_dir = dir.join(format!("{name}-files"));
        tokio::spawn(app::run(
            endpoint,
            store,
            addrs.clone(),
            visiting,
            cmd_rx,
            state_tx,
        ));
        command.send(Command::SetDoor(true)).unwrap();
        apps.push(RowApp { command, state });
    }
    let [mut a, mut b, c] = <[RowApp; 3]>::try_from(apps).ok().unwrap();
    wait_for(&mut b.state, "B to see both doors open", |s| {
        s.friends.len() == 2 && s.friends.iter().all(|f| f.connected && f.door_open)
    })
    .await;
    wait_for(&mut a.state, "A to see B's door open", |s| {
        s.friends
            .first()
            .is_some_and(|f| f.connected && f.door_open)
    })
    .await;

    (a, b, c)
}

#[tokio::test]
async fn a_lent_window_is_passed_down_the_row_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, mut b, mut c) = lending_row(dir.path()).await;
    a.command.send(Command::Lend(Some(Edge::Right))).unwrap();
    wait_for(&mut b.state, "B to borrow A's window", |s| s.borrowed == 1).await;
    assert_eq!(a.state.borrow().lending, 1);

    // B hands it on to C.
    b.command
        .send(Command::PassBorrowed {
            id: 1,
            to: Edge::Right,
        })
        .unwrap();
    wait_for(&mut c.state, "C to get A's window", |s| s.borrowed == 1).await;
    wait_for(&mut b.state, "B to hold it no more", |s| s.borrowed == 0).await;

    // C gives it back: it comes back to B, not straight home.
    c.command.send(Command::BorrowedClosed { id: 1 }).unwrap();
    wait_for(&mut b.state, "A's window back at B", |s| s.borrowed == 1).await;
    wait_for(&mut c.state, "C without it", |s| s.borrowed == 0).await;
    assert_eq!(a.state.borrow().lending, 1, "still lent");

    // On to C again, then C quits: it comes back to B. B quits: home.
    b.command
        .send(Command::PassBorrowed {
            id: 1,
            to: Edge::Right,
        })
        .unwrap();
    wait_for(&mut c.state, "C to get it again", |s| s.borrowed == 1).await;
    c.command.send(Command::Quit).unwrap();
    wait_for(&mut b.state, "back at B", |s| s.borrowed == 1).await;
    b.command.send(Command::Quit).unwrap();
    wait_for(&mut a.state, "A's window home", |s| s.lending == 0).await;
}

#[tokio::test]
async fn a_passed_window_goes_home_when_its_owner_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut b, mut c) = lending_row(dir.path()).await;
    a.command.send(Command::Lend(Some(Edge::Right))).unwrap();
    wait_for(&mut b.state, "B to borrow A's window", |s| s.borrowed == 1).await;
    b.command
        .send(Command::PassBorrowed {
            id: 1,
            to: Edge::Right,
        })
        .unwrap();
    wait_for(&mut c.state, "C to get A's window", |s| s.borrowed == 1).await;
    a.command.send(Command::Quit).unwrap();
    wait_for(&mut c.state, "C's copy gone", |s| s.borrowed == 0).await;
    assert_eq!(b.state.borrow().borrowed, 0);
}

/// Something big enough to need many chunks, and not all the same byte.
fn some_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

#[tokio::test]
async fn a_file_is_offered_accepted_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut b, _c) = lending_row(dir.path()).await;
    let content = some_bytes(1_300_000);
    let path = dir.path().join("photo.png");
    std::fs::write(&path, &content).unwrap();

    a.command
        .send(Command::SendFile {
            path: path.clone(),
            to: None,
        })
        .unwrap();
    wait_for(&mut b.state, "B to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    let offer = b.state.borrow().files.offers[0].clone();
    assert_eq!(offer.name, "photo.png");
    assert_eq!(offer.size, content.len() as u64);
    assert_eq!(offer.owner.name, "A");
    assert!(
        dir.path().join("b-files").read_dir().is_err(),
        "nothing saved before yes"
    );

    b.command.send(Command::AcceptFile(offer.id)).unwrap();
    wait_for(&mut b.state, "B to save it", |s| {
        matches!(
            s.files.recent.first().map(|f| &f.outcome),
            Some(Outcome::Saved(_))
        )
    })
    .await;
    let saved = dir.path().join("b-files").join("photo.png");
    assert_eq!(std::fs::read(&saved).unwrap(), content);
    let mut a_state = a.state.clone();
    wait_for(&mut a_state, "A to see it sent", |s| {
        s.files.recent.first().map(|f| &f.outcome) == Some(&Outcome::Sent)
    })
    .await;
    // No half-written leftovers.
    let names: Vec<_> = std::fs::read_dir(dir.path().join("b-files"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("photo.png")]);
}

#[tokio::test]
async fn a_file_that_grows_after_the_offer_is_sent_as_offered() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut b, _c) = lending_row(dir.path()).await;
    let content = some_bytes(100_000);
    let path = dir.path().join("pokey.log");
    std::fs::write(&path, &content).unwrap();
    a.command
        .send(Command::SendFile {
            path: path.clone(),
            to: None,
        })
        .unwrap();
    wait_for(&mut b.state, "B to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    // The log keeps growing before B says yes.
    let mut more = content.clone();
    more.extend(some_bytes(50_000));
    std::fs::write(&path, &more).unwrap();

    let offer = b.state.borrow().files.offers[0].clone();
    b.command.send(Command::AcceptFile(offer.id)).unwrap();
    wait_for(&mut b.state, "B to save it", |s| {
        matches!(
            s.files.recent.first().map(|f| &f.outcome),
            Some(Outcome::Saved(_) | Outcome::Failed(_))
        )
    })
    .await;
    let outcome = b.state.borrow().files.recent[0].outcome.clone();
    assert!(matches!(outcome, Outcome::Saved(_)), "{outcome:?}");
    let saved = dir.path().join("b-files").join("pokey.log");
    assert_eq!(std::fs::read(&saved).unwrap(), content);
}

#[tokio::test]
async fn a_file_is_passed_down_the_row_and_comes_back_when_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut b, mut c) = lending_row(dir.path()).await;
    let content = some_bytes(200_000);
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, &content).unwrap();

    a.command
        .send(Command::SendFile {
            path: path.clone(),
            to: Some(FileTo::Side(Edge::Right)),
        })
        .unwrap();
    wait_for(&mut b.state, "B to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    let id = b.state.borrow().files.offers[0].id;

    // B passes it to C; C says no, so it's B's to decide again.
    b.command
        .send(Command::PassFile {
            id,
            to: Edge::Right,
        })
        .unwrap();
    wait_for(&mut c.state, "C to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    let offer = c.state.borrow().files.offers[0].clone();
    assert_eq!(offer.owner.name, "A");
    assert_eq!(offer.via.as_deref(), Some("B"));
    c.command.send(Command::DeclineFile(offer.id)).unwrap();
    wait_for(&mut b.state, "the offer back at B", |s| {
        s.files.offers.len() == 1
            && s.files.offers[0].declined_by.is_some()
            && s.files.offers[0].declined_by == s.friend_on(Edge::Right).map(|f| f.peer)
    })
    .await;

    // B passes it again; this time C takes it.
    let id = b.state.borrow().files.offers[0].id;
    b.command
        .send(Command::PassFile {
            id,
            to: Edge::Right,
        })
        .unwrap();
    wait_for(&mut c.state, "C to get it again", |s| {
        s.files.offers.len() == 1
    })
    .await;
    let id = c.state.borrow().files.offers[0].id;
    c.command.send(Command::AcceptFile(id)).unwrap();
    wait_for(&mut c.state, "C to save it", |s| {
        matches!(
            s.files.recent.first().map(|f| &f.outcome),
            Some(Outcome::Saved(_))
        )
    })
    .await;
    assert_eq!(
        std::fs::read(dir.path().join("c-files").join("notes.txt")).unwrap(),
        content
    );
    assert!(
        dir.path().join("b-files").read_dir().is_err(),
        "B kept nothing"
    );
    wait_for(&mut b.state, "B done passing it", |s| {
        s.files.transfers.is_empty()
            && s.files.recent.first().map(|f| &f.outcome) == Some(&Outcome::Sent)
    })
    .await;
}

#[tokio::test]
async fn a_file_offer_from_a_neighbor_who_leaves_goes_away() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut b, _c) = lending_row(dir.path()).await;
    let path = dir.path().join("x.bin");
    std::fs::write(&path, some_bytes(10)).unwrap();
    a.command
        .send(Command::SendFile {
            path,
            to: Some(FileTo::Side(Edge::Right)),
        })
        .unwrap();
    wait_for(&mut b.state, "B to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    a.command.send(Command::Quit).unwrap();
    wait_for(&mut b.state, "the offer gone", |s| {
        s.files.offers.is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_blocked_neighbor_is_kept_out_but_the_other_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let (mut a, b, c) = lending_row(dir.path()).await;
    // B keeps A out.
    b.command
        .send(Command::SetBlocked {
            edge: Edge::Left,
            blocked: true,
        })
        .unwrap();
    wait_for(&mut a.state, "A to see B's door closed", |s| {
        s.friends
            .first()
            .is_some_and(|f| f.connected && !f.door_open)
    })
    .await;
    // C still sees it open.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(c.state.borrow().friends[0].door_open);
    let mut b_state = b.state.clone();
    assert!(b_state.borrow().friend_on(Edge::Left).unwrap().blocked);

    // A's file offer is turned down without asking B.
    let path = dir.path().join("spam.txt");
    std::fs::write(&path, "spam").unwrap();
    a.command
        .send(Command::SendFile {
            path,
            to: Some(FileTo::Side(Edge::Right)),
        })
        .unwrap();
    wait_for(&mut a.state, "A's offer declined", |s| {
        s.files.recent.first().map(|f| &f.outcome) == Some(&Outcome::Declined)
    })
    .await;
    assert!(b_state.borrow().files.offers.is_empty());

    // And it sticks.
    let config = Store::at(dir.path().join("b")).load_config().unwrap();
    assert!(
        config
            .friends
            .iter()
            .find(|f| f.edge == Some(Edge::Left))
            .unwrap()
            .blocked
    );

    b.command
        .send(Command::SetBlocked {
            edge: Edge::Left,
            blocked: false,
        })
        .unwrap();
    wait_for(&mut a.state, "A to see B's door open again", |s| {
        s.friends.first().is_some_and(|f| f.door_open)
    })
    .await;
    wait_for(&mut b_state, "B unblocked", |s| {
        s.friend_on(Edge::Left).is_some_and(|f| !f.blocked)
    })
    .await;
}

#[tokio::test]
async fn an_empty_file_makes_it_through_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut b, mut c) = lending_row(dir.path()).await;
    let path = dir.path().join("empty");
    std::fs::write(&path, "").unwrap();
    a.command
        .send(Command::SendFile {
            path,
            to: Some(FileTo::Side(Edge::Right)),
        })
        .unwrap();
    wait_for(&mut b.state, "B to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    let id = b.state.borrow().files.offers[0].id;
    b.command
        .send(Command::PassFile {
            id,
            to: Edge::Right,
        })
        .unwrap();
    wait_for(&mut c.state, "C to get the offer", |s| {
        s.files.offers.len() == 1
    })
    .await;
    let id = c.state.borrow().files.offers[0].id;
    c.command.send(Command::AcceptFile(id)).unwrap();
    wait_for(&mut c.state, "C to save it", |s| {
        matches!(
            s.files.recent.first().map(|f| &f.outcome),
            Some(Outcome::Saved(_))
        )
    })
    .await;
    wait_for(&mut b.state, "B done passing it", |s| {
        s.files.transfers.is_empty()
    })
    .await;
    let mut a_state = a.state.clone();
    wait_for(&mut a_state, "A to see it sent", |s| {
        s.files.recent.first().map(|f| &f.outcome) == Some(&Outcome::Sent)
    })
    .await;
    assert_eq!(
        std::fs::read(dir.path().join("c-files").join("empty"))
            .unwrap()
            .len(),
        0
    );
}

/// Four apps in a row, A | B | C | D.
async fn four_in_a_row(dir: &std::path::Path) -> Vec<RowApp> {
    let names = ["A", "B", "C", "D"];
    let mut endpoints = Vec::new();
    for n in names {
        endpoints.push(
            bind_local_endpoint(Store::at(dir.join(n)).secret_key().unwrap())
                .await
                .unwrap(),
        );
    }
    let addrs: Vec<_> = endpoints.iter().map(|(_, addr)| addr.clone()).collect();
    let mut apps = Vec::new();
    for (i, n) in names.iter().enumerate() {
        let mut neighbors = Vec::new();
        if i > 0 {
            neighbors.push((&endpoints[i - 1].0, Edge::Left));
        }
        if i + 1 < names.len() {
            neighbors.push((&endpoints[i + 1].0, Edge::Right));
        }
        let store = row_store(&dir.join(n), n, &neighbors);
        let (command, cmd_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(AppState::default());
        tokio::spawn(app::run(
            endpoints[i].0.clone(),
            store,
            addrs.clone(),
            Visiting::fake(GuestKind::Off),
            cmd_rx,
            state_tx,
        ));
        apps.push(RowApp { command, state });
    }
    apps
}

#[tokio::test]
async fn everyone_sees_the_whole_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut apps = four_in_a_row(dir.path()).await;
    let names = |people: &[pokey::protocol::Person]| -> Vec<String> {
        people.iter().map(|p| p.name.clone()).collect()
    };
    // A sees B, and past B: C, then D.
    wait_for(&mut apps[0].state, "A to see the row", |s| {
        s.friend_on(Edge::Right)
            .is_some_and(|f| names(&f.beyond) == ["C", "D"])
    })
    .await;
    // C sees B with A past them, and D with nobody past.
    wait_for(&mut apps[2].state, "C to see the row", |s| {
        s.friend_on(Edge::Left)
            .is_some_and(|f| names(&f.beyond) == ["A"])
            && s.friend_on(Edge::Right)
                .is_some_and(|f| f.beyond.is_empty())
    })
    .await;
    // D leaves: A no longer sees them.
    apps[3].command.send(Command::Quit).unwrap();
    wait_for(&mut apps[0].state, "A to see D gone", |s| {
        s.friend_on(Edge::Right)
            .is_some_and(|f| names(&f.beyond) == ["C"])
    })
    .await;
}

#[tokio::test]
async fn joining_a_party_with_its_code() {
    let (host, host_addr) = endpoint().await;
    let (guest, _) = endpoint().await;
    let party = pokey::config::Party {
        host: host.id(),
        token: 42,
        battle: false,
        members: vec![pokey::config::Member {
            id: host.id(),
            name: "Host".into(),
            color: Color::DEFAULT,
        }],
    };
    let answering = party.clone();
    let host_side = tokio::spawn(async move {
        let mut answered = 0;
        while answered < 2 {
            let incoming = host.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let knock = pokey::party::Knock::read(conn).await.unwrap();
            let mut party = answering.clone();
            let answer = if knock.token == party.token {
                party.members.push(pokey::config::Member {
                    id: knock.id,
                    name: knock.name.clone(),
                    color: knock.color,
                });
                Ok(party)
            } else {
                Err("That party code is old.".to_string())
            };
            match answer {
                Ok(party) => knock.answer(Ok(&party)).await.unwrap(),
                Err(reason) => knock.answer(Err(reason)).await.unwrap(),
            }
            answered += 1;
        }
    });
    let wrong = pokey::party::join(&guest, host_addr.clone(), 7, &profile("Guest")).await;
    assert!(wrong.unwrap_err().to_string().contains("old"));
    let joined = pokey::party::join(&guest, host_addr, 42, &profile("Guest"))
        .await
        .unwrap();
    assert_eq!(joined.host, party.host);
    assert_eq!(joined.members.len(), 2);
    assert_eq!(joined.members[1].id, guest.id());
    assert_eq!(joined.members[1].name, "Guest");
    host_side.await.unwrap();
}

/// A friend who unpaired us turns every connection away: we hear it once
/// and stop dialing, instead of redialing several times a second forever.
#[tokio::test]
async fn a_friend_who_unpaired_us_is_not_redialed_at_once() {
    let (mut a, mut a_addr) = endpoint().await;
    let (mut b, mut b_addr) = endpoint().await;
    // The smaller id dials: make that `a`.
    if a.id().as_bytes() > b.id().as_bytes() {
        std::mem::swap(&mut a, &mut b);
        std::mem::swap(&mut a_addr, &mut b_addr);
    }
    let _ = a_addr;
    // `b` answers but has nobody paired: it turns `a` away.
    let (_doorman_b, _accept_b) = Doorman::spawn(&b);
    let (_local, local_rx) = watch::channel(local("A", true));
    let (tx, mut events) = mpsc::channel(16);
    let (_out, out_rx) = mpsc::channel(16);
    let (doorman_a, _accept_a) = Doorman::spawn(&a);
    tokio::spawn(link::run(
        a,
        doorman_a,
        FriendTarget {
            id: b.id(),
            addr: b_addr,
        },
        local_rx,
        out_rx,
        tx,
    ));
    let mut unpaired = 0;
    let mut disconnected = 0;
    let watch_for = tokio::time::sleep(Duration::from_secs(4));
    tokio::pin!(watch_for);
    loop {
        tokio::select! {
            _ = &mut watch_for => break,
            event = events.recv() => match event {
                Some(LinkEvent::Unpaired) => unpaired += 1,
                Some(LinkEvent::Disconnected) => disconnected += 1,
                Some(_) => {}
                None => break,
            },
        }
    }
    assert_eq!(unpaired, 1, "told once that the friend turned us away");
    assert_eq!(disconnected, 1, "and not dialed again right away");
}
