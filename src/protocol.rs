//! Messages exchanged between two paired Pokey instances.
//!
//! Each message is a `u32` big-endian length followed by a postcard payload,
//! sent on one bidirectional QUIC stream per connection.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::config::{Color, Edge, Profile};

/// iroh ALPN for the Pokey link protocol.
pub const ALPN: &[u8] = b"pokey/0";

/// iroh ALPN for joining a party with its code: one [`Message::JoinParty`]
/// and its answer, then the connection closes.
pub const PARTY_ALPN: &[u8] = b"pokey/party/0";

/// Bumped on incompatible changes to [`Message`].
pub const PROTOCOL_VERSION: u16 = 13;

/// Upper bound on one frame, to reject garbage before allocating.
const MAX_FRAME: u32 = 4 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// First message on every connection, from both sides.
    Hello {
        version: u16,
        name: String,
        color: Color,
        door_open: bool,
    },
    /// The sender opened or closed their door.
    Door { open: bool },
    /// The sender changed their name or color.
    Profile { name: String, color: Color },
    /// The sender moved the shared border: `edge` is the edge of the
    /// sender's desktop that leads to the receiver.
    Edge { edge: Edge },
    /// The sender's switches that matter to the receiver; sent after hello
    /// and whenever they change.
    Status(Status),

    // Visiting. The visitor is the side whose cursor crossed over; the owner
    // is the side whose screen it is on.
    /// Visitor → owner: my cursor came onto your screen at `side`, at
    /// fraction `along` (0..1) of it: the side that faces me on my street
    /// (where I sit on yours doesn't matter).
    Enter { along: f64, side: Edge },
    /// Owner → visitor: your pointer went past my edge opposite the one you
    /// came in by, at `along`: walk on to the next friend on your street.
    Onward { along: f64 },
    /// Visitor → owner: send me your whole screen, big enough to fill mine
    /// (`full`), or small for the bubble.
    View { full: bool },
    /// Visitor → owner: input to apply on your computer.
    Input(Input),
    /// Visitor → owner: I went home (eject key).
    Leave,
    /// Visitor → owner: lend me the window under my pointer (Ctrl+Alt+S
    /// while visiting).
    Steal,
    /// Owner → visitor: go home.
    SendHome { reason: HomeReason },
    /// Owner → visitor: what the screen looks like around the visitor's
    /// cursor. `along` is how far along the entry edge the visitor is (0..1);
    /// `cursor` is where in the frame (0..1 each way).
    Bubble {
        along: f64,
        cursor: (f32, f32),
        jpeg: Vec<u8>,
        /// In battle: where the owner's own pointer is in the frame (0..1
        /// each way when it's in it), so the visitor can aim at it.
        owner: Option<(f32, f32)>,
    },
    /// Owner → visitor, for the full-screen view: the next frame of my
    /// screen as H.264 video (empty: the same picture, only the arrows
    /// moved). Acknowledged with [`Message::BubbleAck`] like a bubble.
    Video {
        along: f64,
        cursor: (f32, f32),
        /// The part of my screen the frame shows, in my pixels: how far my
        /// visitor's own moves take their pointer across it.
        size: (f32, f32),
        owner: Option<(f32, f32)>,
        data: Vec<u8>,
    },
    /// Visitor → owner: the video broke here; send a fresh picture.
    Keyframe,
    /// Visitor → owner: got a bubble frame, send the next.
    BubbleAck,
    /// Owner → friend: this window is now lent to you.
    Lend {
        id: u32,
        title: String,
        size: (u32, u32),
        /// Whose window it really is, when it is being passed on down the
        /// row (none: the sender's own).
        by: Option<Profile>,
    },
    /// Owner → friend: the next H.264 frame of a lent window's video
    /// (every one in order: each builds on the ones before).
    LendFrame { id: u32, video: Vec<u8> },
    /// Friend → owner: got a frame of a lent window, send the next.
    LendFrameAck { id: u32 },
    /// Friend → owner: input on a lent window; `at` is the pointer, as a
    /// fraction of the window's width and height.
    LendInput {
        id: u32,
        at: (f64, f64),
        input: Input,
    },
    /// Friend → owner: the lent window's proxy has this size now.
    LendResize { id: u32, size: (u32, u32) },
    /// Friend → owner: give the window back (the proxy was closed).
    LendReturn { id: u32 },
    /// Owner → friend: the window is home; close its proxy.
    LendEnded { id: u32 },
    /// Visitor → owner: my cursor is this gun now (`None`: an arrow again).
    Gun { weapon: Option<Weapon> },
    /// Owner → visitor: your shot landed (play the bang too).
    Shot,
    /// Owner → visitor, in battle: both pointers' health, out of
    /// [`FULL_HEALTH`], whenever either changes.
    Health { owner: u8, visitor: u8 },
    /// Owner → visitor, in battle: a pointer was knocked out: the owner's
    /// (`owner`, the visitor got them) or the visitor's.
    Down { owner: bool },
    /// Sender → receiver: may I send you this file? `by` is whose it really
    /// is, when it is being passed on down the row.
    FileOffer {
        id: u32,
        name: String,
        size: u64,
        by: Option<Profile>,
    },
    /// Receiver → sender: yes (send it) or no.
    FileAnswer { id: u32, accept: bool },
    /// Sender → receiver: the next piece of the file.
    FileChunk { id: u32, data: Vec<u8> },
    /// Receiver → sender: this many bytes are safely written (or passed on).
    FileAck { id: u32, received: u64 },
    /// Sender → receiver: that was all of it.
    FileDone { id: u32 },
    /// Sender → receiver: I gave up sending it.
    FileCancel { id: u32 },
    /// Receiver → sender: stop sending it.
    FileStop { id: u32 },
    /// Send me the end of your log (`pokey logs`).
    LogRequest,
    /// The end of my log, as asked.
    Log { text: String },
    /// The people past me in the row, on my side away from you, nearest
    /// first (so you can show the whole row).
    Beyond { people: Vec<Person> },
    /// The sender stopped sitting next to the receiver (they're only on
    /// each other's friends list now).
    Unseated,

    // Parties.
    /// Joiner → host, on a [`PARTY_ALPN`] connection: let me in.
    JoinParty {
        token: u64,
        name: String,
        color: Color,
    },
    /// Host → joiner on that connection: no.
    PartyRefused { reason: String },
    /// Host → every member, whenever it changes (and to the joiner on the
    /// join connection): who's in the party, in circle order.
    Party(PartyInfo),
    /// Member → host: I'm leaving.
    LeaveParty,
    /// Host → member: the party is over for you (it ended, or you were
    /// taken out).
    PartyOver,
    /// Owner → visitor, twice a second: I'm still here. A visitor who
    /// stops hearing it gives their cursor back.
    Ping,
}

/// A party as the host sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartyInfo {
    pub host: [u8; 32],
    pub token: u64,
    /// The host's battle mode switch: it counts for everyone.
    pub battle: bool,
    pub members: Vec<PartyMember>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartyMember {
    pub id: [u8; 32],
    pub name: String,
    pub color: Color,
}

/// A friend's party, as they tell their friends (who can join it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyAd {
    pub token: u64,
    /// How many are in it.
    pub members: u8,
}

/// A pointer's health in battle, full.
pub const FULL_HEALTH: u8 = 100;

/// The sender's switches that matter to the receiver.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Status {
    /// Battle mode is on. It counts between two neighbors only when both
    /// have it on.
    pub battle: bool,
    /// The party I host, for my friends to join.
    pub party: Option<PartyAd>,
    /// Who's on my screen right now.
    pub guest: Option<Guest>,
}

/// Someone visiting a screen, for the street to show in that doorway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    pub name: String,
    pub color: Color,
}

/// Someone in the row, as a neighbor describes them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Person {
    /// Their computer's id: spots a row that loops back on itself.
    pub id: [u8; 32],
    pub name: String,
    pub color: Color,
    /// Their door is open.
    pub open: bool,
    /// Who's on their screen.
    pub guest: Option<Guest>,
}

/// Input forwarded from the visitor. Keys and buttons are Linux evdev codes
/// on every platform.
/// What the visitor's gun is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Weapon {
    /// One shot a click.
    Pistol,
    /// Fires while the button is held.
    Ak,
    /// Six pellets a click, spread wide.
    Shotgun,
    /// One heavy round, then a second to work the bolt.
    Sniper,
}

impl Weapon {
    /// Every gun, in the order the gun key goes through them.
    pub const ALL: [Weapon; 4] = [Weapon::Pistol, Weapon::Ak, Weapon::Shotgun, Weapon::Sniper];

    /// What the gun key gives next, going through the guns I picked in the
    /// gun shop, then no gun.
    pub fn next(gun: Option<Weapon>) -> Option<Weapon> {
        let shop = shop();
        let start = match gun {
            None => 0,
            Some(current) => Weapon::ALL
                .iter()
                .position(|w| *w == current)
                .map_or(0, |i| i + 1),
        };
        Weapon::ALL[start.min(Weapon::ALL.len())..]
            .iter()
            .copied()
            .find(|w| shop.contains(w))
    }

    pub fn name(self) -> &'static str {
        match self {
            Weapon::Pistol => "pistol",
            Weapon::Ak => "AK-47",
            Weapon::Shotgun => "shotgun",
            Weapon::Sniper => "sniper rifle",
        }
    }

    /// How much health one round (or pellet) takes off a pointer it hits,
    /// in battle.
    pub fn damage(self) -> u8 {
        match self {
            Weapon::Pistol => 20,
            Weapon::Ak => 10,
            Weapon::Shotgun => 9,
            Weapon::Sniper => 60,
        }
    }

    /// Rounds landing from one pull of the trigger.
    pub fn pellets(self) -> u32 {
        match self {
            Weapon::Shotgun => 6,
            _ => 1,
        }
    }

    /// The shortest time between two shots (the AK fires on its own while
    /// held).
    pub fn reload(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Weapon::Pistol | Weapon::Ak => 0,
            Weapon::Shotgun => 450,
            Weapon::Sniper => 1100,
        })
    }

    /// Shots that shake the whole screen hard.
    pub fn heavy(self) -> bool {
        self != Weapon::Ak
    }
}

static SHOP: std::sync::RwLock<Vec<Weapon>> = std::sync::RwLock::new(Vec::new());

/// The guns picked in the gun shop (all of them until it's set).
pub fn shop() -> Vec<Weapon> {
    let picked = SHOP.read().map(|s| s.clone()).unwrap_or_default();
    if picked.is_empty() {
        Weapon::ALL.to_vec()
    } else {
        picked
    }
}

/// Sets the gun shop's picks (from the config).
pub fn set_shop(guns: &[Weapon]) {
    if let Ok(mut shop) = SHOP.write() {
        *shop = guns.to_vec();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Input {
    Motion {
        dx: f64,
        dy: f64,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    /// Smooth scrolling (touchpads); `axis` 0 is vertical, 1 horizontal.
    Scroll {
        axis: u8,
        value: f64,
    },
    /// Wheel scrolling; 120 is one notch.
    ScrollDiscrete {
        axis: u8,
        value: i32,
    },
    Key {
        key: u32,
        pressed: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HomeReason {
    /// The visitor's cursor crossed back over the edge.
    CrossedBack,
    /// The owner closed their door.
    DoorClosed,
    /// The owner flicked the visitor out.
    Flicked,
    /// Someone else is visiting that screen right now.
    Busy,
    /// In battle, the owner knocked the visitor's pointer out.
    KnockedOut,
}

/// One of my friends' links, as the visiting code knows them: messages go
/// to a peer, whichever side of my screen (if any) they sit on. Made from
/// the friend's endpoint id, so it stays the same across reconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Peer(pub u64);

impl Peer {
    pub fn of(id: &iroh::EndpointId) -> Peer {
        let bytes = id.as_bytes();
        Peer(u64::from_be_bytes(bytes[..8].try_into().expect("32 bytes")))
    }
}

impl std::fmt::Display for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "peer {:x}", self.0 >> 40)
    }
}

/// Where messages for my friends go: each with the peer it's for.
pub type Outbox = tokio::sync::mpsc::Sender<(Peer, Message)>;

pub async fn write_message<W: AsyncWrite + Unpin>(writer: &mut W, message: &Message) -> Result<()> {
    let payload = postcard::to_stdvec(message)?;
    let len = u32::try_from(payload.len()).context("message too large")?;
    if len > MAX_FRAME {
        bail!("message too large: {len} bytes");
    }
    writer.write_u32(len).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads the next message, or `None` if the peer finished the stream cleanly.
///
/// Not cancel-safe: do not use it directly as a `select!` branch.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Message>> {
    let len = match reader.read_u32().await {
        Ok(len) => len,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if len > MAX_FRAME {
        bail!("frame too large: {len} bytes");
    }
    let mut payload = vec![0; len as usize];
    reader.read_exact(&mut payload).await?;
    Ok(Some(tidy(postcard::from_bytes(&payload)?)))
}

/// Names and titles as they will be shown (see [`crate::config::tidy_name`]):
/// whatever a neighbor sends, nothing reaches the screen unchecked.
fn tidy(message: Message) -> Message {
    use crate::config::{tidy_name, tidy_text};
    let profile = |by: Option<Profile>| {
        by.map(|p| Profile {
            name: tidy_name(&p.name),
            color: p.color,
        })
    };
    let guest = |guest: Option<Guest>| {
        guest.map(|g| Guest {
            name: tidy_name(&g.name),
            color: g.color,
        })
    };
    let number = |n: f64| if n.is_finite() { n } else { 0.0 };
    let finite = |input: Input| match input {
        Input::Motion { dx, dy } => Input::Motion {
            dx: number(dx),
            dy: number(dy),
        },
        Input::Scroll { axis, value } => Input::Scroll {
            axis,
            value: number(value),
        },
        other => other,
    };
    match message {
        Message::Hello {
            version,
            name,
            color,
            door_open,
        } => Message::Hello {
            version,
            name: tidy_name(&name),
            color,
            door_open,
        },
        Message::Profile { name, color } => Message::Profile {
            name: tidy_name(&name),
            color,
        },
        Message::Lend {
            id,
            title,
            size,
            by,
        } => Message::Lend {
            id,
            title: tidy_text(&title, 200),
            size,
            by: profile(by),
        },
        Message::FileOffer { id, name, size, by } => Message::FileOffer {
            id,
            name,
            size,
            by: profile(by),
        },
        Message::Beyond { people } => Message::Beyond {
            people: people
                .into_iter()
                .take(16)
                .map(|p| Person {
                    name: tidy_name(&p.name),
                    guest: guest(p.guest),
                    ..p
                })
                .collect(),
        },
        Message::Status(status) => Message::Status(Status {
            guest: guest(status.guest),
            ..status
        }),
        // No number at all would send the pointer who knows where.
        Message::Input(input) => Message::Input(finite(input)),
        Message::LendInput { id, at, input } => Message::LendInput {
            id,
            at: (number(at.0), number(at.1)),
            input: finite(input),
        },
        Message::Enter { along, side } => Message::Enter {
            along: number(along),
            side,
        },
        Message::Onward { along } => Message::Onward {
            along: number(along),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_a_neighbor_sends_is_tidied_on_arrival() {
        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        let person = |n: usize| Person {
            id: [n as u8; 32],
            name: format!("Person {n}\u{7}"),
            color: Color::DEFAULT,
            open: false,
            guest: Some(Guest {
                name: "\u{1b}Guest\n".into(),
                color: Color::DEFAULT,
            }),
        };
        write_message(
            &mut a,
            &Message::Input(Input::Motion {
                dx: f64::NAN,
                dy: 3.0,
            }),
        )
        .await
        .unwrap();
        let moved = read_message(&mut b).await.unwrap();
        assert!(
            matches!(
                moved,
                Some(Message::Input(Input::Motion { dx: 0.0, dy: 3.0 }))
            ),
            "{moved:?}"
        );
        write_message(
            &mut a,
            &Message::Beyond {
                people: (0..100).map(person).collect(),
            },
        )
        .await
        .unwrap();
        write_message(
            &mut a,
            &Message::Lend {
                id: 1,
                title: format!("{}\n", "t".repeat(5000)),
                size: (10, 10),
                by: Some(Profile {
                    name: "x".repeat(500),
                    color: Color::DEFAULT,
                }),
            },
        )
        .await
        .unwrap();
        let Some(Message::Beyond { people }) = read_message(&mut b).await.unwrap() else {
            panic!("expected the row");
        };
        assert_eq!(people.len(), 16);
        assert_eq!(people[3].name, "Person 3");
        assert_eq!(people[3].guest.as_ref().unwrap().name, "Guest");
        let Some(Message::Lend { title, by, .. }) = read_message(&mut b).await.unwrap() else {
            panic!("expected a lent window");
        };
        assert_eq!(title.chars().count(), 200);
        assert_eq!(by.unwrap().name.chars().count(), crate::config::MAX_NAME);
    }

    #[tokio::test]
    async fn messages_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let messages = [
            Message::Hello {
                version: PROTOCOL_VERSION,
                name: "Alex".into(),
                color: Color::DEFAULT,
                door_open: false,
            },
            Message::Door { open: true },
            Message::Profile {
                name: "Alex".into(),
                color: Color::DEFAULT,
            },
            Message::Edge { edge: Edge::Top },
            Message::Enter {
                along: 0.25,
                side: Edge::Left,
            },
            Message::Onward { along: 0.5 },
            Message::View { full: true },
            Message::Input(Input::Motion { dx: 1.5, dy: -2.0 }),
            Message::Input(Input::Key {
                key: 16,
                pressed: true,
            }),
            Message::Leave,
            Message::SendHome {
                reason: HomeReason::Flicked,
            },
            Message::Lend {
                id: 3,
                title: "Notes".into(),
                size: (800, 600),
                by: None,
            },
            Message::Lend {
                id: 4,
                title: "Notes".into(),
                size: (800, 600),
                by: Some(Profile {
                    name: "Sam".into(),
                    color: Color::DEFAULT,
                }),
            },
            Message::LendFrame {
                id: 3,
                video: vec![1, 2, 3],
            },
            Message::LendFrameAck { id: 3 },
            Message::LendInput {
                id: 3,
                at: (10.5, 20.0),
                input: Input::Key {
                    key: 30,
                    pressed: true,
                },
            },
            Message::LendResize {
                id: 3,
                size: (640, 480),
            },
            Message::LendReturn { id: 3 },
            Message::LendEnded { id: 3 },
            Message::Gun {
                weapon: Some(Weapon::Ak),
            },
            Message::Gun { weapon: None },
            Message::Shot,
            Message::FileOffer {
                id: 2,
                name: "photo.png".into(),
                size: 2_000_000,
                by: None,
            },
            Message::FileAnswer {
                id: 2,
                accept: true,
            },
            Message::FileChunk {
                id: 2,
                data: vec![1, 2, 3],
            },
            Message::FileAck { id: 2, received: 3 },
            Message::FileDone { id: 2 },
            Message::FileCancel { id: 2 },
            Message::FileStop { id: 2 },
            Message::LogRequest,
            Message::Log {
                text: "INFO door opened\n".into(),
            },
            Message::Beyond {
                people: vec![Person {
                    id: [7; 32],
                    name: "Lee".into(),
                    color: Color::DEFAULT,
                    open: true,
                    guest: None,
                }],
            },
            Message::Bubble {
                along: 0.25,
                cursor: (0.5, 0.4),
                jpeg: vec![0xff, 0xd8, 0xff, 0xd9],
                owner: Some((0.1, 0.9)),
            },
            Message::BubbleAck,
            Message::Status(Status {
                battle: true,
                party: None,
                guest: Some(Guest {
                    name: "Sam".into(),
                    color: Color::DEFAULT,
                }),
            }),
            Message::Health {
                owner: 40,
                visitor: 100,
            },
            Message::Down { owner: false },
        ];
        for m in &messages {
            write_message(&mut a, m).await.unwrap();
        }
        drop(a);
        for m in &messages {
            assert_eq!(read_message(&mut b).await.unwrap().as_ref(), Some(m));
        }
        assert_eq!(read_message(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_u32(MAX_FRAME + 1).await.unwrap();
        assert!(read_message(&mut b).await.is_err());
    }
}

#[cfg(test)]
mod gun_tests {
    use super::*;

    #[test]
    fn the_gun_key_goes_through_the_shop_then_puts_it_away() {
        // The default shop: every gun, in order.
        let mut seen = Vec::new();
        let mut gun = Weapon::next(None);
        while let Some(weapon) = gun {
            seen.push(weapon);
            gun = Weapon::next(gun);
        }
        assert_eq!(seen, Weapon::ALL.to_vec());
        assert_eq!(Weapon::Shotgun.pellets(), 6);
        assert!(Weapon::Sniper.damage() > Weapon::Pistol.damage());
    }
}
