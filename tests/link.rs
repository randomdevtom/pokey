//! Two local endpoints talking through the real link code (no internet).

use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, SecretKey};
use pokey::{
    app::{self, AppState, Command},
    config::{Color, Config, Edge, Friend, Profile, Store},
    link::{self, FriendTarget, LinkEvent, bind_local_endpoint},
    protocol::ALPN,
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

#[tokio::test]
async fn friends_connect_and_share_door_changes() {
    let (a, a_addr) = endpoint().await;
    let (b, b_addr) = endpoint().await;
    let (door_a, door_a_rx) = watch::channel(false);
    let (_door_b, door_b_rx) = watch::channel(true);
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
    tokio::spawn(link::run(
        a.clone(),
        profile("A"),
        target_b,
        door_a_rx,
        a_tx,
    ));
    tokio::spawn(link::run(
        b.clone(),
        profile("B"),
        target_a,
        door_b_rx,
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

    door_a.send_replace(true);
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::FriendDoor { open: true }
    );
    door_a.send_replace(false);
    assert_eq!(
        next(&mut b_events).await,
        LinkEvent::FriendDoor { open: false }
    );
}

#[tokio::test]
async fn strangers_are_rejected() {
    let (a, a_addr) = endpoint().await;
    let (stranger, _) = endpoint().await;
    let friend = SecretKey::generate().public();
    let (_door, door_rx) = watch::channel(true);
    let (tx, _events) = mpsc::channel(16);
    tokio::spawn(link::run(
        a,
        profile("A"),
        FriendTarget::by_id(friend),
        door_rx,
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
                edge: Edge::Right,
            }],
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
        Some(b_addr),
        a_cmd_rx,
        a_state_tx,
    ));
    tokio::spawn(app::run(b, b_store, Some(a_addr), b_cmd_rx, b_state_tx));

    wait_for(&mut b_state, "B to connect", |s| {
        s.friend.as_ref().is_some_and(|f| f.connected)
    })
    .await;
    assert!(!a_state.borrow().door_open, "door must start closed");
    assert_eq!(b_state.borrow().friend.as_ref().unwrap().name, "A");

    a_cmd.send(Command::SetDoor(true)).unwrap();
    wait_for(&mut b_state, "B to see A's door open", |s| {
        s.friend.as_ref().is_some_and(|f| f.door_open)
    })
    .await;

    a_cmd.send(Command::SetKeepDoorOpen(true)).unwrap();
    wait_for(&mut a_state, "keep door open", |s| s.keep_door_open).await;
    let saved = a_store.load_config().unwrap();
    assert!(saved.keep_door_open && saved.door_open && saved.door_on_launch());

    b_cmd.send(Command::ForgetFriend).unwrap();
    wait_for(&mut b_state, "B to forget A", |s| s.friend.is_none()).await;
    wait_for(&mut a_state, "A to see B go", |s| {
        s.friend.as_ref().is_some_and(|f| !f.connected)
    })
    .await;

    a_cmd.send(Command::Quit).unwrap();
    tokio::time::timeout(TIMEOUT, a_app)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
