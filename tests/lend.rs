//! The owner's side of lending, with imaginary windows.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use pokey::{
    config::Edge,
    desktop::FakeDesktop,
    lend::{FakeParking, Lender, LenderEvent},
    protocol::{Input, Message, Peer},
    visit::{
        Emulator,
        screen::{FakeScreen, Screen},
    },
};
/// The friend next door on my left, and on my right.
const LEFT: Peer = Peer(1);
const RIGHT: Peer = Peer(2);

use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

fn fake_screen() -> Result<Box<dyn Screen>> {
    Ok(Box::new(FakeScreen))
}

struct Harness {
    events: mpsc::Sender<LenderEvent>,
    out: mpsc::Receiver<(Peer, Message)>,
    lending: watch::Receiver<usize>,
}

fn lender() -> Harness {
    let (out_tx, out) = mpsc::channel(64);
    let (lending_tx, lending) = watch::channel(0);
    let (events, events_rx) = mpsc::channel(64);
    let lender = Lender::new(
        Box::new(FakeParking::default()),
        Arc::new(FakeDesktop::default()),
        Emulator::Fake,
        fake_screen,
        out_tx,
        lending_tx,
    );
    tokio::spawn(lender.run(events_rx));
    Harness {
        events,
        out,
        lending,
    }
}

impl Harness {
    /// The next message that isn't a frame, acknowledging frames on the way.
    async fn next(&mut self) -> Message {
        loop {
            let (to, message) = timeout(Duration::from_secs(3), self.out.recv())
                .await
                .expect("a message in time")
                .expect("lender running");
            assert_eq!(to, RIGHT, "everything goes to the friend it was lent to");
            match message {
                Message::LendFrame { id, .. } => {
                    self.events
                        .send(LenderEvent::FromFriend(RIGHT, Message::LendFrameAck { id }))
                        .await
                        .unwrap();
                }
                other => return other,
            }
        }
    }

    async fn frame(&mut self) -> u32 {
        loop {
            match timeout(Duration::from_secs(3), self.out.recv()).await {
                Ok(Some((_, Message::LendFrame { id, video }))) => {
                    // The first frame of the video is a whole picture of
                    // the window (the fake one is 640x420).
                    let mut decoder = pokey::visit::video::VideoDecoder::new().unwrap();
                    let picture = decoder
                        .decode(&video)
                        .expect("real video")
                        .expect("a whole picture");
                    assert_eq!((picture.width, picture.height), (640, 420));
                    return id;
                }
                Ok(Some(_)) => {}
                _ => panic!("no frame"),
            }
        }
    }
}

#[tokio::test]
async fn lent_window_streams_and_comes_home_when_asked() {
    let mut h = lender();
    h.events
        .send(LenderEvent::LendFocused(vec![(Edge::Right, RIGHT)]))
        .await
        .unwrap();
    let Message::Lend {
        id, title, size, ..
    } = h.next().await
    else {
        panic!("expected Lend");
    };
    assert_eq!(title, "Fake friend's notes");
    assert_eq!(size, (640, 420));
    assert_eq!(h.frame().await, id);
    assert_eq!(*h.lending.borrow(), 1);

    // Input and resizes from the friend are taken without complaint.
    for message in [
        Message::LendInput {
            id,
            at: (0.5, 0.5),
            input: Input::Button {
                button: 0x110,
                pressed: true,
            },
        },
        Message::LendInput {
            id,
            at: (0.5, 0.5),
            input: Input::Button {
                button: 0x110,
                pressed: false,
            },
        },
        Message::LendResize {
            id,
            size: (800, 500),
        },
    ] {
        h.events
            .send(LenderEvent::FromFriend(RIGHT, message))
            .await
            .unwrap();
    }

    // The owner brings it back: the friend hears it ended.
    h.events.send(LenderEvent::ReturnAll).await.unwrap();
    assert!(matches!(h.next().await, Message::LendEnded { id: ended } if ended == id));
    assert_eq!(*h.lending.borrow(), 0);
}

#[tokio::test]
async fn friend_giving_it_back_needs_no_reply() {
    let mut h = lender();
    h.events
        .send(LenderEvent::LendFocused(vec![(Edge::Right, RIGHT)]))
        .await
        .unwrap();
    let Message::Lend { id, .. } = h.next().await else {
        panic!("expected Lend");
    };
    h.events
        .send(LenderEvent::FromFriend(RIGHT, Message::LendReturn { id }))
        .await
        .unwrap();
    let mut lending = h.lending.clone();
    timeout(Duration::from_secs(2), lending.wait_for(|n| *n == 0))
        .await
        .expect("returned in time")
        .unwrap();
    // Lending the same window again works.
    h.events
        .send(LenderEvent::LendFocused(vec![(Edge::Right, RIGHT)]))
        .await
        .unwrap();
    assert!(matches!(h.next().await, Message::Lend { .. }));
}

#[tokio::test]
async fn a_window_goes_to_the_nearer_side_and_only_that_side_controls_it() {
    let mut h = lender();
    // The fake window sits left of center on the fake 1920-wide desktop.
    h.events
        .send(LenderEvent::LendFocused(vec![
            (Edge::Left, LEFT),
            (Edge::Right, RIGHT),
        ]))
        .await
        .unwrap();
    let (to, message) = timeout(Duration::from_secs(3), h.out.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(to, LEFT);
    let Message::Lend { id, .. } = message else {
        panic!("expected Lend, got {message:?}");
    };
    // The neighbor on the right can't give it back: it isn't theirs.
    h.events
        .send(LenderEvent::FromFriend(RIGHT, Message::LendReturn { id }))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*h.lending.borrow(), 1, "still lent");
    // The right neighbor going away doesn't bring it home either.
    h.events.send(LenderEvent::ReturnFrom(RIGHT)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*h.lending.borrow(), 1, "still lent");
    // The left one leaving does.
    h.events.send(LenderEvent::ReturnFrom(LEFT)).await.unwrap();
    timeout(Duration::from_secs(2), h.lending.wait_for(|n| *n == 0))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_visitor_takes_the_window_under_their_pointer() {
    let mut h = lender();
    h.events
        .send(LenderEvent::LendAt {
            at: (300.0, 300.0),
            to: RIGHT,
        })
        .await
        .unwrap();
    let Message::Lend { id, .. } = h.next().await else {
        panic!("expected the window to be lent");
    };
    assert!(id > 0);
    timeout(Duration::from_secs(3), h.lending.wait_for(|n| *n == 1))
        .await
        .unwrap()
        .unwrap();
}
