//! The owner's side of a visit, on an imaginary desktop.

use std::{sync::Arc, time::Duration};

use pokey::{
    config::{Color, Edge},
    desktop::{Desktop, FakeDesktop},
    protocol::{HomeReason, Input, Message, Peer, Weapon},
    visit::{
        Emulator,
        host::{Host, HostEvent, HostSettings, HostWatches, Visitor},
    },
};
use tokio::sync::{mpsc, watch};

const TIMEOUT: Duration = Duration::from_secs(5);
/// The visitor, on my right.
const ALEX: Peer = Peer(2);
/// Another friend, on my left.
const SAM: Peer = Peer(1);

struct Harness {
    events: mpsc::Sender<HostEvent>,
    out: mpsc::Receiver<(Peer, Message)>,
    settings: watch::Sender<HostSettings>,
    here: watch::Receiver<Option<pokey::visit::host::Visitor>>,
    steals: mpsc::UnboundedReceiver<(Peer, (f64, f64))>,
    desktop: Arc<FakeDesktop>,
}

fn host(door_open: bool) -> Harness {
    let desktop = Arc::new(FakeDesktop::default());
    let (settings, settings_rx) = watch::channel(HostSettings {
        door_open,
        effects: true,
        steal: true,
        neighbors: vec![(
            ALEX,
            Visitor {
                name: "Alex".into(),
                color: Color::DEFAULT,
            },
        )],
        blocked: Vec::new(),
        battle: Vec::new(),
        me: Color::DEFAULT,
        away_at: None,
    });
    let (out_tx, out) = mpsc::channel(64);
    let (here_tx, here) = watch::channel(None);
    let (events, events_rx) = mpsc::channel(64);
    let (steals_tx, steals) = mpsc::unbounded_channel();
    let host = Host::new(
        desktop.clone(),
        Emulator::Fake,
        None,
        settings_rx,
        out_tx,
        HostWatches {
            visitor_here: here_tx,
            steals: steals_tx,
        },
        None,
    );
    tokio::spawn(host.run(events_rx));
    Harness {
        events,
        out,
        settings,
        here,
        desktop,
        steals,
    }
}

impl Harness {
    async fn send(&self, message: Message) {
        self.events
            .send(HostEvent::Message(ALEX, message))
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
        loop {
            match tokio::time::timeout(TIMEOUT, self.out.recv()).await {
                Ok(Some((ALEX, Message::SendHome { reason }))) => return reason,
                Ok(Some((ALEX, Message::Ping))) => {}
                other => panic!("expected SendHome, got {other:?}"),
            }
        }
    }

    async fn wait_here(&mut self, here: bool) {
        tokio::time::timeout(TIMEOUT, self.here.wait_for(|h| h.is_some() == here))
            .await
            .expect("visitor state did not change")
            .unwrap();
    }
}

#[tokio::test]
async fn closed_door_sends_visitor_home() {
    let mut h = host(false);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    assert_eq!(h.sent_home().await, HomeReason::DoorClosed);
    assert!(!h.here.borrow().is_some());
}

#[tokio::test]
async fn crossing_back_over_the_edge_sends_visitor_home() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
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
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.settings.send_modify(|s| s.door_open = false);
    assert_eq!(h.sent_home().await, HomeReason::DoorClosed);
    h.wait_here(false).await;
}

#[tokio::test]
async fn a_click_borrows_the_pointer_and_gives_it_back() {
    let mut h = host(true);
    h.desktop.warp(100.0, 100.0).unwrap();
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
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
    assert!(only_pings(&mut h), "leaving needs no reply");
}

#[tokio::test]
async fn a_flicked_visitor_cannot_come_straight_back() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.events.send(HostEvent::Flick).await.unwrap();
    assert_eq!(h.sent_home().await, HomeReason::Flicked);
    h.wait_here(false).await;

    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    assert_eq!(
        h.sent_home().await,
        HomeReason::Flicked,
        "still cooling down"
    );
    assert!(!h.here.borrow().is_some());
}

#[tokio::test]
async fn a_gun_shoots_instead_of_clicking() {
    let mut h = host(true);
    h.desktop.warp(100.0, 100.0).unwrap();
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.motion(-500.0, 0.0).await;
    h.send(Message::Gun {
        weapon: Some(Weapon::Pistol),
    })
    .await;

    h.button(true).await;
    h.button(false).await;
    next(&mut h, |m| matches!(m, Message::Shot).then_some(())).await;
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
    assert!(only_pings(&mut h), "no shot without effects");
    assert_eq!(h.desktop.cursor().unwrap(), (100.0, 100.0));

    // Gun away: clicks are clicks again.
    h.send(Message::Gun { weapon: None }).await;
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
async fn the_ak_fires_while_the_button_is_held() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.motion(-500.0, 0.0).await;
    h.send(Message::Gun {
        weapon: Some(Weapon::Ak),
    })
    .await;

    h.button(true).await;
    tokio::time::sleep(Duration::from_millis(450)).await;
    h.button(false).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut shots = 0;
    while let Ok((_, message)) = h.out.try_recv() {
        if message == Message::Shot {
            shots += 1;
        }
    }
    assert!((4..=6).contains(&shots), "about ten a second: {shots}");

    // Let go: it stops.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(only_pings(&mut h), "no shots after the release");

    // A held trigger stops by itself once the magazine is empty.
    h.button(true).await;
    tokio::time::sleep(Duration::from_millis(3600)).await;
    let mut shots = 0;
    while let Ok((_, message)) = h.out.try_recv() {
        if message == Message::Shot {
            shots += 1;
        }
    }
    assert_eq!(shots, 30, "one magazine");
    h.button(false).await;
}

#[tokio::test]
async fn one_visitor_at_a_time() {
    let mut h = host(true);
    h.settings.send_modify(|s| {
        s.neighbors.push((
            SAM,
            Visitor {
                name: "Sam".into(),
                color: Color::DEFAULT,
            },
        ))
    });
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;

    // Sam, on my left, can't come in while Alex is here.
    h.events
        .send(HostEvent::Message(
            SAM,
            Message::Enter {
                along: 0.5,
                side: Edge::Left,
            },
        ))
        .await
        .unwrap();
    loop {
        match tokio::time::timeout(TIMEOUT, h.out.recv()).await {
            Ok(Some((SAM, Message::SendHome { reason }))) => {
                assert_eq!(reason, HomeReason::Busy);
                break;
            }
            Ok(Some((ALEX, Message::Ping))) => {}
            other => panic!("expected Sam sent home busy, got {other:?}"),
        }
    }
    // Sam's input doesn't move Alex.
    h.events
        .send(HostEvent::Message(
            SAM,
            Message::Input(Input::Motion {
                dx: 5000.0,
                dy: 0.0,
            }),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(h.here.borrow().is_some(), "Alex still visiting");

    // Sam disconnecting doesn't end Alex's visit either.
    h.events.send(HostEvent::Disconnected(SAM)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(h.here.borrow().is_some(), "Alex still visiting");

    h.send(Message::Leave).await;
    h.wait_here(false).await;
    // Now Sam can come in, entering at the left edge.
    h.events
        .send(HostEvent::Message(
            SAM,
            Message::Enter {
                along: 0.5,
                side: Edge::Left,
            },
        ))
        .await
        .unwrap();
    h.wait_here(true).await;
}

impl Harness {
    #[allow(dead_code)]
    async fn reply(&mut self) -> (Peer, Message) {
        tokio::time::timeout(TIMEOUT, self.out.recv())
            .await
            .expect("a message in time")
            .expect("host running")
    }
}

#[tokio::test]
async fn walking_out_the_far_side_tells_the_visitor_to_walk_on() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    // Alex came in at my right: past my left side, their Pokey walks on.
    h.motion(-5000.0, 0.0).await;
    let along = next(&mut h, |m| match m {
        Message::Onward { along } => Some(*along),
        _ => None,
    })
    .await;
    assert!((0.0..=1.0).contains(&along));
    // They stay here until their Pokey says otherwise.
    assert!(h.here.borrow().is_some());
    h.send(Message::Leave).await;
    h.wait_here(false).await;
}

#[tokio::test]
async fn a_visitor_comes_in_on_the_side_they_say() {
    let mut h = host(true);
    // Alex sits on my right, but their street has me to their right: they
    // come in at my left.
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Left,
    })
    .await;
    h.wait_here(true).await;
    // Moving left from my left edge goes back home.
    h.motion(-5000.0, 0.0).await;
    assert_eq!(h.sent_home().await, HomeReason::CrossedBack);
}

#[tokio::test]
async fn a_blocked_neighbor_is_turned_away_and_sent_home() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.settings.send_modify(|s| s.blocked.push(ALEX));
    assert_eq!(h.sent_home().await, HomeReason::DoorClosed);
    h.wait_here(false).await;
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    assert_eq!(h.sent_home().await, HomeReason::DoorClosed);
}

/// The next message to the visitor that `pick` takes, skipping others.
async fn next<T>(h: &mut Harness, pick: impl Fn(&Message) -> Option<T>) -> T {
    loop {
        match tokio::time::timeout(TIMEOUT, h.out.recv()).await {
            Ok(Some((ALEX, message))) => {
                if let Some(found) = pick(&message) {
                    return found;
                }
            }
            other => panic!("expected another message, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn in_battle_the_visitor_shoots_my_pointer_and_cannot_be_flicked() {
    let mut h = host(true);
    h.settings.send_modify(|s| s.battle = vec![ALEX]);
    // My pointer, where the visitor will be.
    h.desktop.warp(1420.0, 540.0).unwrap();
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    let start = next(&mut h, |m| match m {
        Message::Health { owner, visitor } => Some((*owner, *visitor)),
        _ => None,
    })
    .await;
    assert_eq!(start, (100, 100), "both start at full health");

    h.motion(-500.0, 0.0).await;
    h.send(Message::Gun {
        weapon: Some(Weapon::Pistol),
    })
    .await;
    // No flicking in battle.
    h.events.send(HostEvent::Flick).await.unwrap();
    for shot in 1..=5u8 {
        h.button(true).await;
        h.button(false).await;
        let health = next(&mut h, |m| match m {
            Message::Health { owner, .. } => Some(*owner),
            Message::SendHome { reason } => panic!("sent home: {reason:?}"),
            _ => None,
        })
        .await;
        assert_eq!(health, 100 - 20 * shot, "a pistol round takes 20");
    }
    next(&mut h, |m| match m {
        Message::Down { owner: true } => Some(()),
        Message::Health { .. } | Message::Shot => None,
        other => panic!("expected Down, got {other:?}"),
    })
    .await;
    assert!(h.here.borrow().is_some(), "the visitor stays");

    // Knocked out: more shots don't count.
    h.button(true).await;
    h.button(false).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    while let Ok((_, message)) = h.out.try_recv() {
        assert!(
            !matches!(message, Message::Health { .. }),
            "no damage while knocked out: {message:?}"
        );
    }
}

#[tokio::test]
async fn a_miss_does_no_damage() {
    let mut h = host(true);
    h.settings.send_modify(|s| s.battle = vec![ALEX]);
    h.desktop.warp(100.0, 100.0).unwrap();
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.motion(-500.0, 0.0).await;
    h.send(Message::Gun {
        weapon: Some(Weapon::Pistol),
    })
    .await;
    h.button(true).await;
    h.button(false).await;
    next(&mut h, |m| match m {
        Message::Shot => Some(()),
        Message::Health { owner, .. } => {
            assert_eq!(*owner, 100, "missed");
            None
        }
        _ => None,
    })
    .await;
}

#[tokio::test]
async fn a_neighbor_whose_screen_i_am_on_can_visit_me_too() {
    // (They get no pictures of my screen meanwhile: it shows theirs.)
    let mut h = host(true);
    h.settings.send_modify(|s| s.away_at = Some(ALEX));
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
}

#[tokio::test]
async fn a_visitor_asks_for_the_window_under_their_pointer() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    h.send(Message::Steal).await;
    let (from, _) = tokio::time::timeout(Duration::from_secs(3), h.steals.recv())
        .await
        .expect("asked in time")
        .expect("host running");
    assert_eq!(from, ALEX);
    // Not when the owner says no.
    h.settings.send_modify(|s| s.steal = false);
    h.send(Message::Steal).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), h.steals.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn who_is_on_my_screen_is_known() {
    let mut h = host(true);
    h.send(Message::Enter {
        along: 0.5,
        side: Edge::Right,
    })
    .await;
    h.wait_here(true).await;
    assert_eq!(
        h.here.borrow().as_ref().map(|v| v.name.clone()),
        Some("Alex".into())
    );
}

/// Nothing waiting for the visitor but the host's "still here" pings.
fn only_pings(h: &mut Harness) -> bool {
    while let Ok((_, message)) = h.out.try_recv() {
        if !matches!(message, Message::Ping) {
            return false;
        }
    }
    true
}

#[tokio::test]
async fn two_friends_visit_at_once_each_with_their_own_host() {
    let enter = || Message::Enter {
        along: 0.5,
        side: Edge::Right,
    };
    let mut hosts = Vec::new();
    let mut inboxes = Vec::new();
    let mut heres = Vec::new();
    for _ in 0..2 {
        let (tx, rx) = mpsc::channel(16);
        let (here_tx, here_rx) = watch::channel(None::<Visitor>);
        hosts.push((tx, here_rx));
        inboxes.push(rx);
        heres.push(here_tx);
    }
    let (here, mut first) = watch::channel(None);
    let (out, mut sent) = mpsc::channel(16);
    let (events, events_rx) = mpsc::channel(16);
    tokio::spawn(pokey::visit::host::route(hosts, here, out, events_rx));
    let next = async |inbox: &mut mpsc::Receiver<HostEvent>| match tokio::time::timeout(
        TIMEOUT,
        inbox.recv(),
    )
    .await
    {
        Ok(Some(HostEvent::Message(from, _))) => from,
        other => panic!("expected a message, got {other:?}"),
    };

    events
        .send(HostEvent::Message(ALEX, enter()))
        .await
        .unwrap();
    assert_eq!(next(&mut inboxes[0]).await, ALEX);
    heres[0].send_replace(Some(Visitor::default()));
    events.send(HostEvent::Message(SAM, enter())).await.unwrap();
    assert_eq!(next(&mut inboxes[1]).await, SAM, "Sam gets the other host");
    heres[1].send_replace(Some(Visitor::default()));
    // Each one's moves reach their own host.
    events
        .send(HostEvent::Message(ALEX, Message::Leave))
        .await
        .unwrap();
    assert_eq!(next(&mut inboxes[0]).await, ALEX);
    events
        .send(HostEvent::Message(SAM, Message::Leave))
        .await
        .unwrap();
    assert_eq!(next(&mut inboxes[1]).await, SAM);
    tokio::time::timeout(TIMEOUT, first.wait_for(Option::is_some))
        .await
        .expect("someone is visiting")
        .unwrap();
    // A third finds my screen full.
    events
        .send(HostEvent::Message(Peer(3), enter()))
        .await
        .unwrap();
    match tokio::time::timeout(TIMEOUT, sent.recv()).await {
        Ok(Some((Peer(3), Message::SendHome { reason }))) => assert_eq!(reason, HomeReason::Busy),
        other => panic!("expected the third sent home, got {other:?}"),
    }
}
