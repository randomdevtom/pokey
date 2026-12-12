//! The owner's side of lending, with imaginary windows.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use pokey::{
    desktop::FakeDesktop,
    lend::{FakeParking, Lender, LenderEvent},
    protocol::{Input, Message},
    visit::{
        Emulator,
        screen::{FakeScreen, Screen},
    },
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

fn fake_screen() -> Result<Box<dyn Screen>> {
    Ok(Box::new(FakeScreen))
}

struct Harness {
    events: mpsc::Sender<LenderEvent>,
    out: mpsc::Receiver<Message>,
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
            let message = timeout(Duration::from_secs(3), self.out.recv())
                .await
                .expect("a message in time")
                .expect("lender running");
            match message {
                Message::LendFrame { id, .. } => {
                    self.events
                        .send(LenderEvent::FromFriend(Message::LendFrameAck { id }))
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
                Ok(Some(Message::LendFrame { id, jpeg })) => {
                    assert!(!jpeg.is_empty());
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
    h.events.send(LenderEvent::LendFocused).await.unwrap();
    let Message::Lend { id, title, size } = h.next().await else {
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
            .send(LenderEvent::FromFriend(message))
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
    h.events.send(LenderEvent::LendFocused).await.unwrap();
    let Message::Lend { id, .. } = h.next().await else {
        panic!("expected Lend");
    };
    h.events
        .send(LenderEvent::FromFriend(Message::LendReturn { id }))
        .await
        .unwrap();
    let mut lending = h.lending.clone();
    timeout(Duration::from_secs(2), lending.wait_for(|n| *n == 0))
        .await
        .expect("returned in time")
        .unwrap();
    // Lending the same window again works.
    h.events.send(LenderEvent::LendFocused).await.unwrap();
    assert!(matches!(h.next().await, Message::Lend { .. }));
}
