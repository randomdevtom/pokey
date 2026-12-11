//! Keeps one connection to the paired friend alive over iroh.
//!
//! The side with the smaller endpoint id dials (with backoff); the other side
//! only accepts. Both sides reject connections from anyone but the friend.
//! On each connection the dialing side opens one bidirectional stream, both
//! sides send [`Message::Hello`], then door changes flow both ways.

use std::{net::SocketAddr, time::Duration};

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
    config::{Color, Profile},
    protocol::{ALPN, Message, PROTOCOL_VERSION, read_message, write_message},
};

const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Close code sent to peers that are not our friend.
const CLOSE_NOT_PAIRED: u32 = 1;

/// Binds the internet-facing endpoint: n0 relays and address lookup, so the
/// friend can be reached by endpoint id alone.
pub async fn bind_endpoint(secret: SecretKey) -> Result<Endpoint> {
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    Ok(endpoint)
}

/// Binds an endpoint reachable only on this machine (no relays, no lookup),
/// returning it with the address peers should dial.
pub async fn bind_local_endpoint(secret: SecretKey) -> Result<(Endpoint, EndpointAddr)> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .alpns(vec![ALPN.to_vec()])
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
    /// The connection to the friend went away.
    Disconnected,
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
/// closed. `door` is this side's door state, sent to the friend on change.
pub async fn run(
    endpoint: Endpoint,
    me: Profile,
    friend: FriendTarget,
    mut door: watch::Receiver<bool>,
    events: mpsc::Sender<LinkEvent>,
) {
    let (incoming_tx, mut incoming) = mpsc::channel(4);
    let _accept = AbortOnDrop(tokio::spawn(
        accept_loop(endpoint.clone(), Some(friend.id), incoming_tx).in_current_span(),
    ));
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
        backoff = MIN_BACKOFF;

        tokio::select! {
            result = session(&conn, outgoing, &me, &mut door, &events) => match result {
                Ok(()) => info!("friend disconnected"),
                Err(e) => info!("connection to friend ended: {e:#}"),
            },
            Some(newer) = incoming.recv() => {
                debug!("friend reconnected, replacing the old connection");
                next = Some((newer, false));
            }
        }
        conn.close(0u32.into(), b"bye");
        if events.send(LinkEvent::Disconnected).await.is_err() {
            return;
        }
    }
}

/// Accepts and immediately rejects every incoming connection. Used while no
/// friend is paired.
pub async fn reject_strangers(endpoint: Endpoint) {
    let (tx, _rx) = mpsc::channel(1);
    accept_loop(endpoint, None, tx).await;
}

async fn accept_loop(endpoint: Endpoint, friend: Option<EndpointId>, tx: mpsc::Sender<Connection>) {
    while let Some(incoming) = endpoint.accept().await {
        let tx = tx.clone();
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
                if Some(remote) != friend {
                    warn!(%remote, "rejected a connection from someone who is not your friend");
                    conn.close(CLOSE_NOT_PAIRED.into(), b"not paired");
                    return;
                }
                let _ = tx.send(conn).await;
            }
            .in_current_span(),
        );
    }
}

async fn session(
    conn: &Connection,
    outgoing: bool,
    me: &Profile,
    door: &mut watch::Receiver<bool>,
    events: &mpsc::Sender<LinkEvent>,
) -> Result<()> {
    let (mut send, recv) = if outgoing {
        conn.open_bi().await?
    } else {
        conn.accept_bi().await?
    };

    let door_open = *door.borrow_and_update();
    write_message(
        &mut send,
        &Message::Hello {
            version: PROTOCOL_VERSION,
            name: me.name.clone(),
            color: me.color,
            door_open,
        },
    )
    .await?;

    // Reading is not cancel-safe, so it runs in its own task.
    let (msg_tx, mut messages) = mpsc::channel(16);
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
        bail!(
            "friend runs protocol version {version}, this Pokey runs {PROTOCOL_VERSION}: update both"
        );
    }
    info!(friend = %name, door_open, "connected to friend");
    events
        .send(LinkEvent::Connected {
            name,
            color,
            door_open,
        })
        .await?;

    loop {
        tokio::select! {
            changed = door.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let open = *door.borrow_and_update();
                write_message(&mut send, &Message::Door { open }).await?;
            }
            message = messages.recv() => match message {
                None => return Ok(()),
                Some(message) => match message? {
                    Message::Door { open } => events.send(LinkEvent::FriendDoor { open }).await?,
                    other => bail!("unexpected message {other:?}"),
                },
            },
        }
    }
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
