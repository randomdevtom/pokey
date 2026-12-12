//! The owner's side of a visit, on an imaginary desktop.

use std::{sync::Arc, time::Duration};

use pokey::{
    config::{Color, Edge},
    desktop::{Desktop, FakeDesktop},
    protocol::{HomeReason, Input, Message},
    visit::{
        Emulator,
        host::{Host, HostEvent, HostSettings, Visitor},
    },
};
use tokio::sync::{mpsc, watch};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Harness {
    events: mpsc::Sender<HostEvent>,
    out: mpsc::Receiver<(Edge, Message)>,
    settings: watch::Sender<HostSettings>,
    here: watch::Receiver<bool>,
    desktop: Arc<FakeDesktop>,
}

fn host(door_open: bool) -> Harness {
    let desktop = Arc::new(FakeDesktop::default());
    let (settings, settings_rx) = watch::channel(HostSettings {
        door_open,
        effects: true,
        neighbors: vec![(
            Edge::Right,
            Visitor {
                name: "Alex".into(),
                color: Color::DEFAULT,
            },
        )],
    });
    let (out_tx, out) = mpsc::channel(64);
    let (here_tx, here) = watch::channel(false);
    let (events, events_rx) = mpsc::channel(64);
    let host = Host::new(
        desktop.clone(),
        Emulator::Fake,
        None,
        settings_rx,
        out_tx,
        here_tx,
        None,
    );
    tokio::spawn(host.run(events_rx));
    Harness {
        events,
        out,
        settings,
        here,
        desktop,
    }
}

impl Harness {
    async fn send(&self, message: Message) {
        self.events
            .send(HostEvent::Message(Edge::Right, message))
            .await
            .unwrap();
    }

    async fn motion(&self, dx: f64, dy: f64) {
        self.send(Message::Input(Input::Motion { dx, dy })).await;
    }

    async fn button(&self, pressed: bool) {
        self.send(Message::Input(Input::Button {
            button: 0x110,
            pressed,
        }))
        .await;
    }

    async fn sent_home(&mut self) -> HomeReason {
        match tokio::time::timeout(TIMEOUT, self.out.recv()).await {
            Ok(Some((Edge::Right, Message::SendHome { reason }))) => reason,
            other => panic!("expected SendHome, got {other:?}"),
        }
    }

    async fn wait_here(&mut self, here: bool) {
        tokio::time::timeout(TIMEOUT, self.here.wait_for(|h| *h == here))
            .await
            .expect("visitor state did not change")
            .unwrap();
    }
}

#[tokio::test]
async fn closed_door_sends_visitor_home() {
    let mut h = host(false);
    h.send(Message::Enter { along: 0.5 }).await;
    assert_eq!(h.sent_home().await, HomeReason::DoorClosed);
    assert!(!*h.here.borrow());
}

#[tokio::test]
async fn crossing_back_over_the_edge_sends_visitor_home() {
    let mut h = host(true);
    h.send(Message::Enter { along: 0.5 }).await;
    h.wait_here(true).await;
    // Entered at the right edge: moving left stays, moving right goes home.
    h.motion(-100.0, 0.0).await;
    h.motion(150.0, 0.0).await;
    assert_eq!(h.sent_home().await, HomeReason::CrossedBack);
    h.wait_here(false).await;
}

#[tokio::test]
async fn closing_the_door_sends_visitor_home() {
    let mut h = host(true);
    h.send(Message::Enter { along: 0.5 }).await;
    h.wait_here(true).await;
    h.settings.send_modify(|s| s.door_open = false);
    assert_eq!(h.sent_home().await, HomeReason::DoorClosed);
    h.wait_here(false).await;
}

#[tokio::test]
async fn a_click_borrows_the_pointer_and_gives_it_back() {
    let mut h = host(true);
    h.desktop.warp(100.0, 100.0).unwrap();
    h.send(Message::Enter { along: 0.5 }).await;
    h.wait_here(true).await;
    h.motion(-500.0, 0.0).await;

    h.button(true).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    h.motion(-10.0, 0.0).await;
    // While held, the real pointer is with the visitor (right edge - 2 - 510).
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (x, _) = h.desktop.cursor().unwrap();
    assert!((x - (1920.0 - 2.0 - 510.0)).abs() < 1.0, "pointer at {x}");

    h.button(false).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.desktop.cursor().unwrap(),
        (100.0, 100.0),
        "pointer returned to owner"
    );

    h.send(Message::Leave).await;
    h.wait_here(false).await;
    assert!(h.out.try_recv().is_err(), "leaving needs no reply");
}

#[tokio::test]
async fn a_flicked_visitor_cannot_come_straight_back() {
    let mut h = host(true);
    h.send(Message::Enter { along: 0.5 }).await;
    h.wait_here(true).await;
    h.events.send(HostEvent::Flick).await.unwrap();
    assert_eq!(h.sent_home().await, HomeReason::Flicked);
    h.wait_here(false).await;

    h.send(Message::Enter { along: 0.5 }).await;
    assert_eq!(
        h.sent_home().await,
        HomeReason::Flicked,
        "still cooling down"
    );
    assert!(!*h.here.borrow());
}

#[tokio::test]
async fn a_gun_shoots_instead_of_clicking() {
    let mut h = host(true);
    h.desktop.warp(100.0, 100.0).unwrap();
    h.send(Message::Enter { along: 0.5 }).await;
    h.wait_here(true).await;
    h.motion(-500.0, 0.0).await;
    h.send(Message::Gun { on: true }).await;

    h.button(true).await;
    h.button(false).await;
    match tokio::time::timeout(TIMEOUT, h.out.recv()).await {
        Ok(Some((Edge::Right, Message::Shot))) => {}
        other => panic!("expected Shot, got {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.desktop.cursor().unwrap(),
        (100.0, 100.0),
        "a shot doesn't take the owner's pointer"
    );

    // With effects off, shots do nothing at all.
    h.settings.send_modify(|s| s.effects = false);
    h.button(true).await;
    h.button(false).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(h.out.try_recv().is_err(), "no shot without effects");
    assert_eq!(h.desktop.cursor().unwrap(), (100.0, 100.0));

    // Gun away: clicks are clicks again.
    h.send(Message::Gun { on: false }).await;
    h.button(true).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_ne!(
        h.desktop.cursor().unwrap(),
        (100.0, 100.0),
        "a click borrows the pointer"
    );
    h.button(false).await;
}

#[tokio::test]
async fn one_visitor_at_a_time() {
    let mut h = host(true);
    h.settings.send_modify(|s| {
        s.neighbors.push((
            Edge::Left,
            Visitor {
                name: "Sam".into(),
                color: Color::DEFAULT,
            },
        ))
    });
    h.send(Message::Enter { along: 0.5 }).await;
    h.wait_here(true).await;

    // Sam, on my left, can't come in while Alex is here.
    h.events
        .send(HostEvent::Message(
            Edge::Left,
            Message::Enter { along: 0.5 },
        ))
        .await
        .unwrap();
    match tokio::time::timeout(TIMEOUT, h.out.recv()).await {
        Ok(Some((Edge::Left, Message::SendHome { reason }))) => {
            assert_eq!(reason, HomeReason::Busy)
        }
        other => panic!("expected Sam sent home busy, got {other:?}"),
    }
    // Sam's input doesn't move Alex.
    h.events
        .send(HostEvent::Message(
            Edge::Left,
            Message::Input(Input::Motion {
                dx: 5000.0,
                dy: 0.0,
            }),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(*h.here.borrow(), "Alex still visiting");

    // Sam disconnecting doesn't end Alex's visit either.
    h.events
        .send(HostEvent::Disconnected(Edge::Left))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(*h.here.borrow(), "Alex still visiting");

    h.send(Message::Leave).await;
    h.wait_here(false).await;
    // Now Sam can come in, entering at the left edge.
    h.events
        .send(HostEvent::Message(
            Edge::Left,
            Message::Enter { along: 0.5 },
        ))
        .await
        .unwrap();
    h.wait_here(true).await;
}
