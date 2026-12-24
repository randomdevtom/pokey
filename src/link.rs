//! Keeps one connection to each paired friend alive over iroh.
//!
//! The side with the smaller endpoint id dials (with backoff); the other side
//! only accepts. The [`Doorman`] takes every incoming connection and hands it
//! to that friend's link, rejecting anyone who isn't a friend.
//! On each connection the dialing side opens one bidirectional stream, both
//! sides send [`Message::Hello`], then door changes flow both ways.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey,
    endpoint::{Connection, presets},
};
use tokio::{
    io::AsyncRead,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tracing::{Instrument, debug, info, warn};

use crate::{
    config::{Color, Edge, Profile},
    protocol::{
        ALPN, Message, PARTY_ALPN, PROTOCOL_VERSION, Person, Status, read_message, write_message,
    },
};

const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A connection that lasted this long was a working one: the next failure
/// starts the waits from [`MIN_BACKOFF`] again. Shorter ones (refused right
/// after the handshake, another Pokey version) keep backing off, so a friend
/// who turns us away isn't redialed several times a second forever.
const STABLE: Duration = Duration::from_secs(10);
/// A friend who doesn't have us as a friend any more is tried again this
/// rarely (they may pair again; then they dial us and we answer at once).
const UNPAIRED_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long quitting waits for a friend to hear goodbye.
const GOODBYE: Duration = Duration::from_secs(1);

/// Close code sent to peers that are not our friend.
const CLOSE_NOT_PAIRED: u32 = 1;

/// Binds the internet-facing endpoint: n0 relays and address lookup, so the
/// friend can be reached by endpoint id alone.
pub async fn bind_endpoint(secret: SecretKey) -> Result<Endpoint> {
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret)
        .alpns(vec![ALPN.to_vec(), PARTY_ALPN.to_vec()])
        .bind()
        .await?;
    Ok(endpoint)
}

/// Binds an endpoint reachable only on this machine (no relays, no lookup),
/// returning it with the address peers should dial.
pub async fn bind_local_endpoint(secret: SecretKey) -> Result<(Endpoint, EndpointAddr)> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .alpns(vec![ALPN.to_vec(), PARTY_ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await?;
    let port = endpoint
        .bound_sockets()
        .into_iter()
        .find(SocketAddr::is_ipv4)
        .context("endpoint has no IPv4 socket")?
        .port();
    let addr =
        EndpointAddr::new(endpoint.id()).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));
    Ok((endpoint, addr))
}

/// Takes incoming connections and hands each to its friend's link.
#[derive(Clone, Default)]
pub struct Doorman {
    links: Arc<Mutex<HashMap<EndpointId, mpsc::Sender<Connection>>>>,
    /// Where party join connections go (from anyone: the code decides).
    party: Arc<Mutex<Option<mpsc::Sender<Connection>>>>,
}

impl Doorman {
    /// Starts accepting on `endpoint`; stops when the handle is dropped.
    pub fn spawn(endpoint: &Endpoint) -> (Doorman, AbortOnDrop<()>) {
        let doorman = Doorman::default();
        let task = tokio::spawn(accept_loop(endpoint.clone(), doorman.clone()).in_current_span());
        (doorman, AbortOnDrop(task))
    }

    /// Connections from `friend` go to the returned receiver until the
    /// ticket is dropped.
    fn expect(&self, friend: EndpointId) -> (Ticket, mpsc::Receiver<Connection>) {
        let (tx, rx) = mpsc::channel(4);
        self.links
            .lock()
            .expect("doorman lock")
            .insert(friend, tx.clone());
        let ticket = Ticket {
            doorman: self.clone(),
            friend,
            tx,
        };
        (ticket, rx)
    }

    /// Party join connections go to the returned receiver from now on.
    pub fn party_joins(&self) -> mpsc::Receiver<Connection> {
        let (tx, rx) = mpsc::channel(8);
        *self.party.lock().expect("doorman lock") = Some(tx);
        rx
    }

    fn link_for(&self, friend: EndpointId) -> Option<mpsc::Sender<Connection>> {
        self.links
            .lock()
            .expect("doorman lock")
            .get(&friend)
            .cloned()
    }
}

/// A link's place with the [`Doorman`]; leaving it is dropping it.
struct Ticket {
    doorman: Doorman,
    friend: EndpointId,
    tx: mpsc::Sender<Connection>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut links = self.doorman.links.lock().expect("doorman lock");
        // A newer link for the same friend may have taken the place already.
        if links
            .get(&self.friend)
            .is_some_and(|tx| tx.same_channel(&self.tx))
        {
            links.remove(&self.friend);
        }
    }
}

/// Who to keep connected to, and how to reach them.
#[derive(Debug, Clone)]
pub struct FriendTarget {
    pub id: EndpointId,
    /// Usually just the id (resolved through address lookup).
    pub addr: EndpointAddr,
}

impl FriendTarget {
    pub fn by_id(id: EndpointId) -> Self {
        FriendTarget {
            id,
            addr: id.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LinkEvent {
    /// A connection to the friend is up and both sides said hello.
    Connected {
        name: String,
        color: Color,
        door_open: bool,
    },
    /// The friend opened or closed their door.
    FriendDoor { open: bool },
    /// The friend changed their name or color.
    FriendProfile { name: String, color: Color },
    /// The friend moved the shared border: `edge` is the edge of *their*
    /// desktop that leads to me.
    FriendEdge { edge: Edge },
    /// Who sits past the friend, nearest first.
    FriendBeyond { people: Vec<Person> },
    /// The friend's switches (battle mode).
    FriendStatus(Status),
    /// A visiting message from the friend (see [`Message::Enter`] and on).
    Visit(Message),
    /// The connection to the friend went away.
    Disconnected,
    /// The friend's Pokey speaks another protocol version: one of us must
    /// update.
    VersionMismatch { theirs: u16 },
    /// The friend's Pokey turned us away: we aren't their friend any more.
    Unpaired,
}

/// Whether the friend closed `conn` saying we aren't paired.
fn closed_as_not_paired(conn: &Connection) -> bool {
    matches!(
        conn.close_reason(),
        Some(iroh::endpoint::ConnectionError::ApplicationClosed(close))
            if close.error_code == iroh::endpoint::VarInt::from_u32(CLOSE_NOT_PAIRED)
    )
}

/// What this side tells the friend, kept current by the app.
#[derive(Debug, Clone, PartialEq)]
pub struct Local {
    pub door_open: bool,
    pub profile: Profile,
    /// The edge of my desktop that leads to the friend.
    pub edge: Edge,
    /// Bumped when the user moves the edge, so only deliberate moves are
    /// sent (not updates that came from the friend).
    pub edge_moves: u64,
    /// The people past me, away from this friend.
    pub beyond: Vec<Person>,
    /// My switches that matter to the friend.
    pub status: Status,
}

/// Aborts the task when dropped.
#[derive(Debug)]
pub struct AbortOnDrop<T>(pub JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Keeps a connection to `friend` alive until aborted or until `events` is
/// closed. Changes to `local` and messages from `outgoing` are sent to the
/// friend; messages queued while disconnected are dropped.
pub async fn run(
    endpoint: Endpoint,
    doorman: Doorman,
    friend: FriendTarget,
    mut local: watch::Receiver<Local>,
    mut out_queue: mpsc::Receiver<Message>,
    events: mpsc::Sender<LinkEvent>,
) {
    let (_ticket, mut incoming) = doorman.expect(friend.id);
    let dialer = endpoint.id().as_bytes() < friend.id.as_bytes();
    let mut backoff = MIN_BACKOFF;
    let mut next: Option<(Connection, bool)> = None;

    loop {
        let (conn, outgoing) = match next.take() {
            Some(next) => next,
            None if dialer => {
                tokio::select! {
                    result = endpoint.connect(friend.addr.clone(), ALPN) => match result {
                        Ok(conn) => (conn, true),
                        Err(e) => {
                            debug!("could not reach friend: {e}");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                Some(conn) = incoming.recv() => next = Some((conn, false)),
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    },
                    Some(conn) = incoming.recv() => (conn, false),
                }
            }
            None => match incoming.recv().await {
                Some(conn) => (conn, false),
                None => return,
            },
        };
        let started = tokio::time::Instant::now();

        tokio::select! {
            result = session(&conn, outgoing, &mut local, &mut out_queue, &events) => match result {
                Ok(()) => info!("friend disconnected"),
                Err(e) => info!("connection to friend ended: {e:#}"),
            },
            Some(newer) = incoming.recv() => {
                debug!("friend reconnected, replacing the old connection");
                next = Some((newer, false));
            }
        }
        let unpaired = closed_as_not_paired(&conn);
        conn.close(0u32.into(), b"bye");
        if unpaired {
            warn!("friend turned us away: they don't have us as a friend any more");
            if events.send(LinkEvent::Unpaired).await.is_err() {
                return;
            }
        }
        if events.send(LinkEvent::Disconnected).await.is_err() || local.has_changed().is_err() {
            return;
        }
        // Wait before dialing again unless that was a working connection.
        // A friend dialing us meanwhile is answered at once.
        if next.is_some() || !dialer {
            continue;
        }
        let wait = if unpaired {
            UNPAIRED_WAIT
        } else if started.elapsed() >= STABLE {
            backoff = MIN_BACKOFF;
            continue;
        } else {
            backoff
        };
        backoff = (backoff * 2).min(MAX_BACKOFF);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            Some(conn) = incoming.recv() => next = Some((conn, false)),
        }
    }
}

async fn accept_loop(endpoint: Endpoint, doorman: Doorman) {
    while let Some(incoming) = endpoint.accept().await {
        let doorman = doorman.clone();
        tokio::spawn(
            async move {
                let conn = match incoming.await {
                    Ok(conn) => conn,
                    Err(e) => {
                        debug!("incoming connection failed: {e}");
                        return;
                    }
                };
                let remote = conn.remote_id();
                if conn.alpn() == PARTY_ALPN {
                    let party = doorman.party.lock().expect("doorman lock").clone();
                    match party {
                        Some(party) => {
                            let _ = party.send(conn).await;
                        }
                        None => conn.close(CLOSE_NOT_PAIRED.into(), b"no party here"),
                    }
                    return;
                }
                let Some(link) = doorman.link_for(remote) else {
                    warn!(%remote, "rejected a connection from someone who is not your friend");
                    conn.close(CLOSE_NOT_PAIRED.into(), b"not paired");
                    return;
                };
                let _ = link.send(conn).await;
            }
            .in_current_span(),
        );
    }
}

async fn session(
    conn: &Connection,
    outgoing: bool,
    local: &mut watch::Receiver<Local>,
    out_queue: &mut mpsc::Receiver<Message>,
    events: &mpsc::Sender<LinkEvent>,
) -> Result<()> {
    // Stale input from before this connection must not replay.
    while out_queue.try_recv().is_ok() {}

    let (mut send, recv) = if outgoing {
        conn.open_bi().await?
    } else {
        conn.accept_bi().await?
    };

    let mut sent = local.borrow_and_update().clone();
    write_message(
        &mut send,
        &Message::Hello {
            version: PROTOCOL_VERSION,
            name: sent.profile.name.clone(),
            color: sent.profile.color,
            door_open: sent.door_open,
        },
    )
    .await?;

    // Reading is not cancel-safe, so it runs in its own task.
    let (msg_tx, mut messages) = mpsc::channel(16);
    let _media_reader = AbortOnDrop(tokio::spawn({
        let (conn, tx) = (conn.clone(), msg_tx.clone());
        async move {
            if let Ok(recv) = conn.accept_uni().await {
                read_loop(recv, tx).await;
            }
        }
        .in_current_span()
    }));
    let _reader = AbortOnDrop(tokio::spawn(read_loop(recv, msg_tx).in_current_span()));

    let hello = messages
        .recv()
        .await
        .context("friend closed the connection before saying hello")??;
    let Message::Hello {
        version,
        name,
        color,
        door_open,
    } = hello
    else {
        bail!("expected hello, got {hello:?}");
    };
    if version != PROTOCOL_VERSION {
        let _ = events
            .send(LinkEvent::VersionMismatch { theirs: version })
            .await;
        bail!(
            "friend runs protocol version {version}, this Pokey runs {PROTOCOL_VERSION}: update both"
        );
    }
    info!(friend = %name, door_open, "connected to friend");
    if !sent.beyond.is_empty() {
        write_message(
            &mut send,
            &Message::Beyond {
                people: sent.beyond.clone(),
            },
        )
        .await?;
    }
    write_message(&mut send, &Message::Status(sent.status.clone())).await?;
    // Pictures and files go on a stream of their own, below this one: a
    // frame of a screen mustn't hold up the clicks and moves behind it.
    // With room for several files' worth of chunks (each file has 32 on the
    // way at most): waiting for room here would hold up the clicks too.
    let (media_tx, mut media_rx) = mpsc::channel::<Message>(1024);
    let _media_writer = AbortOnDrop(tokio::spawn({
        let conn = conn.clone();
        async move {
            let mut stream = conn.open_uni().await?;
            let _ = stream.set_priority(-1);
            while let Some(message) = media_rx.recv().await {
                write_message(&mut stream, &message).await?;
            }
            anyhow::Ok(())
        }
        .in_current_span()
    }));
    events
        .send(LinkEvent::Connected {
            name,
            color,
            door_open,
        })
        .await?;

    loop {
        tokio::select! {
            changed = local.changed() => {
                if changed.is_err() {
                    // Quitting: send what's left, then say goodbye so my
                    // friend knows right away (not after a timeout).
                    while let Ok(message) = out_queue.try_recv() {
                        if !is_media(&message) {
                            write_message(&mut send, &message).await?;
                        }
                    }
                    let _ = send.finish();
                    let _ = tokio::time::timeout(GOODBYE, conn.closed()).await;
                    return Ok(());
                }
                let now = local.borrow_and_update().clone();
                if now.door_open != sent.door_open {
                    write_message(&mut send, &Message::Door { open: now.door_open }).await?;
                }
                if now.profile != sent.profile {
                    let Profile { name, color } = now.profile.clone();
                    write_message(&mut send, &Message::Profile { name, color }).await?;
                }
                if now.edge_moves != sent.edge_moves {
                    write_message(&mut send, &Message::Edge { edge: now.edge }).await?;
                }
                if now.beyond != sent.beyond {
                    write_message(&mut send, &Message::Beyond { people: now.beyond.clone() }).await?;
                }
                if now.status != sent.status {
                    write_message(&mut send, &Message::Status(now.status.clone())).await?;
                }
                sent = now;
            }
            Some(message) = out_queue.recv() => {
                if is_media(&message) {
                    media_tx
                        .send(message)
                        .await
                        .map_err(|_| anyhow::anyhow!("the picture stream to my friend broke"))?;
                } else {
                    write_message(&mut send, &message).await?;
                }
            }
            message = messages.recv() => match message {
                None => return Ok(()),
                Some(message) => {
                    let event = match message? {
                        Message::Door { open } => LinkEvent::FriendDoor { open },
                        Message::Profile { name, color } => LinkEvent::FriendProfile { name, color },
                        Message::Edge { edge } => LinkEvent::FriendEdge { edge },
                        Message::Beyond { people } => LinkEvent::FriendBeyond { people },
                        Message::Status(status) => LinkEvent::FriendStatus(status),
                        hello @ Message::Hello { .. } => bail!("unexpected {hello:?}"),
                        visit => LinkEvent::Visit(visit),
                    };
                    events.send(event).await?;
                }
            },
        }
    }
}

/// Messages that go on the picture stream: the big ones, and those that
/// must stay in order with them (a lent window's start and end around its
/// frames, a file's offer and end around its chunks).
fn is_media(message: &Message) -> bool {
    matches!(
        message,
        Message::Bubble { .. }
            | Message::Video { .. }
            | Message::Lend { .. }
            | Message::LendFrame { .. }
            | Message::LendEnded { .. }
            | Message::FileOffer { .. }
            | Message::FileChunk { .. }
            | Message::FileDone { .. }
            | Message::FileCancel { .. }
            | Message::Log { .. }
    )
}

async fn read_loop<R: AsyncRead + Unpin>(mut recv: R, tx: mpsc::Sender<Result<Message>>) {
    loop {
        match read_message(&mut recv).await {
            Ok(Some(message)) => {
                if tx.send(Ok(message)).await.is_err() {
                    return;
                }
            }
            Ok(None) => return,
            Err(e) => {
                let _ = tx.send(Err(e)).await;
                return;
            }
        }
    }
}
