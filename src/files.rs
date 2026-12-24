//! Sending files to neighbors, and passing them on down the row.
//!
//! A file is offered first; nothing moves until the receiver accepts. It
//! then travels as chunks over the link, at most [`WINDOW`] bytes ahead of
//! what the receiver has written, so input and pictures still get through.
//! A file can be passed on instead of accepted: I forward the offer, and
//! then the chunks, to my other neighbor.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
};
use tracing::{Instrument, debug, info, warn};

use crate::{
    config::Profile,
    link::AbortOnDrop,
    protocol::{Message, Outbox, Peer},
};

/// Bytes per chunk: small enough that a chunk never holds up input long.
pub const CHUNK: usize = 16 * 1024;
/// How far the sender may run ahead of the receiver.
const WINDOW: u64 = 32 * CHUNK as u64;
/// Finished transfers kept on show.
const RECENT: usize = 5;

/// A file someone wants to give me.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub id: u32,
    /// The edge leading to whoever offered it.
    pub from: Peer,
    pub name: String,
    pub size: u64,
    /// Whose file it is.
    pub owner: Profile,
    /// The neighbor passing it on, when it isn't the owner.
    pub via: Option<String>,
    /// Someone further down the row turned it down.
    pub declined_by: Option<Peer>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Direction {
    Sending,
    Receiving,
    /// Going through me, from one neighbor to the other.
    Passing,
}

/// A file on its way.
#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub id: u32,
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub direction: Direction,
    /// Waiting for the receiver to say yes.
    pub waiting: bool,
}

/// How a transfer ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Received, saved here.
    Saved(PathBuf),
    Sent,
    Declined,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub name: String,
    pub outcome: Outcome,
}

/// What the Pokey window shows about files.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FilesState {
    pub offers: Vec<Offer>,
    pub transfers: Vec<Transfer>,
    /// Newest first.
    pub recent: Vec<Finished>,
}

#[derive(Debug)]
pub enum FilesEvent {
    Send {
        path: PathBuf,
        to: Peer,
    },
    Accept(u32),
    Decline(u32),
    PassOn {
        id: u32,
        to: Peer,
    },
    Cancel(u32),
    FromFriend(Peer, Message),
    /// That neighbor went away (or closed their door).
    Gone(Peer),
}

/// What my own tasks tell the files loop.
enum Progress {
    Sent { id: u32, bytes: u64 },
    SendFailed { id: u32, error: String },
    Written { id: u32, bytes: u64 },
    Saved { id: u32, path: PathBuf },
    SaveFailed { id: u32, error: String },
}

/// A file coming in from a neighbor, by their id for it.
enum Incoming {
    /// Waiting for me to answer the offer.
    Offered { local: u32 },
    /// Being written to disk.
    Writing {
        local: u32,
        chunks: mpsc::Sender<Chunk>,
        _task: AbortOnDrop<()>,
    },
    /// Being passed on to `to`, as `id` there.
    Passing { to: Peer, id: u32 },
}

enum Chunk {
    Data(Vec<u8>),
    Done,
}

/// A file going out to a neighbor, by my id for it.
enum Outgoing {
    /// One of mine. `acked` lets its task run ahead.
    Own {
        to: Peer,
        path: PathBuf,
        /// The size offered: exactly this much is sent.
        size: u64,
        acked: watch::Sender<u64>,
        task: Option<AbortOnDrop<()>>,
    },
    /// Passed on: `from` offered it to me as `remote`.
    Relay { to: Peer, from: Peer, remote: u32 },
}

pub struct Files {
    out: Outbox,
    /// Where accepted files go.
    dir: PathBuf,
    state: watch::Sender<FilesState>,
    incoming: HashMap<(Peer, u32), Incoming>,
    outgoing: HashMap<u32, Outgoing>,
    /// Offers I'm considering, with who's behind them.
    offers: Vec<Offer>,
    /// Offers I passed on and nobody accepted yet, by their id there: they
    /// come back to me if refused.
    offers_passed: Vec<Offer>,
    next_id: u32,
    progress_tx: mpsc::UnboundedSender<Progress>,
    progress: mpsc::UnboundedReceiver<Progress>,
    /// Who sits where, for names in the window.
    neighbors: watch::Receiver<Vec<(Peer, Profile)>>,
    /// Files offered come straight into [`temp_dir`], without asking.
    auto: Option<watch::Receiver<bool>>,
}

impl Files {
    pub fn new(
        out: Outbox,
        dir: PathBuf,
        state: watch::Sender<FilesState>,
        neighbors: watch::Receiver<Vec<(Peer, Profile)>>,
    ) -> Self {
        let (progress_tx, progress) = mpsc::unbounded_channel();
        Files {
            out,
            dir,
            state,
            incoming: HashMap::new(),
            outgoing: HashMap::new(),
            offers: Vec::new(),
            offers_passed: Vec::new(),
            next_id: 1,
            progress_tx,
            progress,
            neighbors,
            auto: None,
        }
    }

    /// Takes offered files at once into [`temp_dir`] while `auto` is on.
    pub fn taking_right_away(mut self, auto: watch::Receiver<bool>) -> Self {
        self.auto = Some(auto);
        self
    }

    pub async fn run(mut self, mut events: mpsc::Receiver<FilesEvent>) {
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None => break,
                    Some(event) => self.on_event(event).await,
                },
                Some(progress) = self.progress.recv() => self.on_progress(progress).await,
            }
        }
        // Quitting: tell everyone involved.
        let peers: Vec<Peer> = self.neighbors.borrow().iter().map(|(p, _)| *p).collect();
        for peer in peers {
            self.gone(peer, true).await;
        }
    }

    fn id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn neighbor(&self, edge: Peer) -> Profile {
        self.neighbors
            .borrow()
            .iter()
            .find(|(e, _)| *e == edge)
            .map(|(_, p)| p.clone())
            .unwrap_or(Profile {
                name: "your neighbor".into(),
                color: Default::default(),
            })
    }

    async fn send(&self, to: Peer, message: Message) {
        let _ = self.out.send((to, message)).await;
    }

    fn publish(&self, change: impl FnOnce(&mut FilesState)) {
        self.state.send_modify(change);
    }

    fn finish(&self, id: u32, name: String, outcome: Outcome) {
        self.publish(|s| {
            s.transfers.retain(|t| t.id != id);
            s.recent.insert(0, Finished { name, outcome });
            s.recent.truncate(RECENT);
        });
    }

    fn publish_offers(&self) {
        let offers = self.offers.clone();
        self.publish(|s| s.offers = offers);
    }

    fn transfer_name(&self, id: u32) -> String {
        self.state
            .borrow()
            .transfers
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.name.clone())
            .unwrap_or_default()
    }

    async fn on_event(&mut self, event: FilesEvent) {
        match event {
            FilesEvent::Send { path, to } => {
                if let Err(e) = self.offer(&path, to).await {
                    warn!("could not send {}: {e:#}", path.display());
                    let name = file_name(&path);
                    self.publish(|s| {
                        s.recent.insert(
                            0,
                            Finished {
                                name,
                                outcome: Outcome::Failed(format!("{e:#}")),
                            },
                        );
                        s.recent.truncate(RECENT);
                    });
                }
            }
            FilesEvent::Accept(local) => self.accept(local).await,
            FilesEvent::Decline(local) => self.decline(local).await,
            FilesEvent::PassOn { id, to } => self.pass_on(id, to).await,
            FilesEvent::Cancel(id) => self.cancel(id).await,
            FilesEvent::FromFriend(from, message) => self.on_message(from, message).await,
            FilesEvent::Gone(edge) => self.gone(edge, false).await,
        }
    }

    /// Offers one of my files to the neighbor behind `to`.
    async fn offer(&mut self, path: &Path, to: Peer) -> Result<()> {
        let meta = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("cannot read {}", path.display()))?;
        anyhow::ensure!(meta.is_file(), "{} is not a file", path.display());
        let name = file_name(path);
        let id = self.id();
        info!(%name, size = meta.len(), %to, "offering a file");
        self.send(
            to,
            Message::FileOffer {
                id,
                name: name.clone(),
                size: meta.len(),
                by: None,
            },
        )
        .await;
        let (acked, _) = watch::channel(0);
        self.outgoing.insert(
            id,
            Outgoing::Own {
                to,
                path: path.to_path_buf(),
                size: meta.len(),
                acked,
                task: None,
            },
        );
        self.publish(|s| {
            s.transfers.push(Transfer {
                id,
                name,
                size: meta.len(),
                done: 0,
                direction: Direction::Sending,
                waiting: true,
            })
        });
        Ok(())
    }

    async fn accept(&mut self, local: u32) {
        let dir = self.dir.clone();
        self.accept_into(local, dir).await;
    }

    async fn accept_into(&mut self, local: u32, dir: PathBuf) {
        let Some(index) = self.offers.iter().position(|o| o.id == local) else {
            return;
        };
        let offer = self.offers.remove(index);
        self.publish_offers();
        let Some(remote) = self.remote_of(local) else {
            return;
        };
        let (chunks, chunks_rx) = mpsc::channel(64);
        let task = tokio::spawn(
            write_file(
                dir,
                (offer.name.clone(), offer.size),
                local,
                (offer.from, remote),
                chunks_rx,
                self.out.clone(),
                self.progress_tx.clone(),
            )
            .in_current_span(),
        );
        self.incoming.insert(
            (offer.from, remote),
            Incoming::Writing {
                local,
                chunks,
                _task: AbortOnDrop(task),
            },
        );
        info!(name = %offer.name, "accepted a file from {}", offer.owner.name);
        self.publish(|s| {
            s.transfers.push(Transfer {
                id: local,
                name: offer.name,
                size: offer.size,
                done: 0,
                direction: Direction::Receiving,
                waiting: false,
            })
        });
        self.send(
            offer.from,
            Message::FileAnswer {
                id: remote,
                accept: true,
            },
        )
        .await;
    }

    async fn decline(&mut self, local: u32) {
        let Some(index) = self.offers.iter().position(|o| o.id == local) else {
            return;
        };
        let offer = self.offers.remove(index);
        self.publish_offers();
        if let Some(remote) = self.remote_of(local) {
            self.incoming.remove(&(offer.from, remote));
            self.send(
                offer.from,
                Message::FileAnswer {
                    id: remote,
                    accept: false,
                },
            )
            .await;
        }
    }

    /// The offer `local` came to me as this id.
    fn remote_of(&self, local: u32) -> Option<u32> {
        self.incoming.iter().find_map(|((_, remote), incoming)| {
            matches!(incoming, Incoming::Offered { local: l } if *l == local).then_some(*remote)
        })
    }

    /// Hands an offer on to the neighbor behind `to`.
    async fn pass_on(&mut self, local: u32, to: Peer) {
        let Some(index) = self.offers.iter().position(|o| o.id == local) else {
            return;
        };
        if self.offers[index].from == to {
            return self.decline(local).await;
        }
        let offer = self.offers.remove(index);
        self.publish_offers();
        let Some(remote) = self.remote_of(local) else {
            return;
        };
        let id = self.id();
        info!(name = %offer.name, %to, "passing {}'s file on", offer.owner.name);
        self.send(
            to,
            Message::FileOffer {
                id,
                name: offer.name.clone(),
                size: offer.size,
                by: Some(offer.owner.clone()),
            },
        )
        .await;
        self.incoming
            .insert((offer.from, remote), Incoming::Passing { to, id });
        self.outgoing.insert(
            id,
            Outgoing::Relay {
                to,
                from: offer.from,
                remote,
            },
        );
        // Kept so it can come back to me if they say no.
        self.offers_passed.push(Offer {
            id,
            ..offer.clone()
        });
        self.publish(|s| {
            s.transfers.push(Transfer {
                id,
                name: offer.name,
                size: offer.size,
                done: 0,
                direction: Direction::Passing,
                waiting: true,
            })
        });
    }

    /// Stops a transfer of mine (or one I'm passing on or receiving).
    async fn cancel(&mut self, id: u32) {
        if let Some(outgoing) = self.outgoing.remove(&id) {
            let name = self.transfer_name(id);
            match outgoing {
                Outgoing::Own { to, .. } => self.send(to, Message::FileCancel { id }).await,
                Outgoing::Relay { to, from, remote } => {
                    self.send(to, Message::FileCancel { id }).await;
                    self.send(from, Message::FileStop { id: remote }).await;
                    self.incoming.remove(&(from, remote));
                    self.offers_passed.retain(|o| o.id != id);
                }
            }
            self.finish(id, name, Outcome::Failed("cancelled".into()));
            return;
        }
        let key = self.incoming.iter().find_map(|(key, incoming)| {
            matches!(incoming, Incoming::Writing { local, .. } if *local == id).then_some(*key)
        });
        if let Some((from, remote)) = key {
            self.incoming.remove(&(from, remote));
            self.send(from, Message::FileStop { id: remote }).await;
            let name = self.transfer_name(id);
            self.finish(id, name, Outcome::Failed("cancelled".into()));
        }
    }

    async fn on_message(&mut self, from: Peer, message: Message) {
        match message {
            // As the receiver (or the one passing it on).
            Message::FileOffer { id, name, size, by } => {
                let local = self.id();
                let neighbor = self.neighbor(from);
                let via = by.is_some().then(|| neighbor.name.clone());
                let owner = by.unwrap_or(neighbor);
                let name = safe_name(&name);
                info!(%name, size, "{} offers you a file", owner.name);
                self.incoming
                    .insert((from, id), Incoming::Offered { local });
                self.offers.push(Offer {
                    id: local,
                    from,
                    name,
                    size,
                    owner,
                    via,
                    declined_by: None,
                });
                if self.auto.as_ref().is_some_and(|a| *a.borrow()) {
                    self.accept_into(local, temp_dir()).await;
                } else {
                    self.publish_offers();
                }
            }
            Message::FileChunk { id, data } => match self.incoming.get(&(from, id)) {
                Some(Incoming::Writing { chunks, .. }) => {
                    let _ = chunks.send(Chunk::Data(data)).await;
                }
                Some(Incoming::Passing { to, id, .. }) => {
                    let (to, id) = (*to, *id);
                    let bytes = data.len() as u64;
                    self.send(to, Message::FileChunk { id, data }).await;
                    self.publish(|s| {
                        if let Some(t) = s.transfers.iter_mut().find(|t| t.id == id) {
                            t.done += bytes;
                        }
                    });
                }
                _ => debug!(id, "chunk of a file I'm not taking"),
            },
            Message::FileDone { id } => match self.incoming.get(&(from, id)) {
                Some(Incoming::Writing { chunks, .. }) => {
                    let _ = chunks.send(Chunk::Done).await;
                }
                Some(Incoming::Passing { to, id: there, .. }) => {
                    let (to, there) = (*to, *there);
                    self.send(to, Message::FileDone { id: there }).await;
                }
                _ => {}
            },
            Message::FileCancel { id } => match self.incoming.remove(&(from, id)) {
                Some(Incoming::Offered { local }) => {
                    self.offers.retain(|o| o.id != local);
                    self.publish_offers();
                }
                Some(Incoming::Writing { local, .. }) => {
                    let name = self.transfer_name(local);
                    self.finish(local, name, Outcome::Failed("the sender stopped".into()));
                }
                Some(Incoming::Passing { to, id: there, .. }) => {
                    self.outgoing.remove(&there);
                    self.offers_passed.retain(|o| o.id != there);
                    self.send(to, Message::FileCancel { id: there }).await;
                    let name = self.transfer_name(there);
                    self.finish(there, name, Outcome::Failed("the sender stopped".into()));
                }
                None => {}
            },
            // As the sender (or the one passing it on).
            Message::FileAnswer { id, accept } => self.on_answer(from, id, accept).await,
            Message::FileAck { id, received } => match self.outgoing.get(&id) {
                Some(Outgoing::Own { to, acked, .. }) if *to == from => {
                    acked.send_replace(received);
                }
                Some(Outgoing::Relay {
                    to,
                    from: back,
                    remote,
                }) if *to == from => {
                    let (back, remote) = (*back, *remote);
                    self.send(
                        back,
                        Message::FileAck {
                            id: remote,
                            received,
                        },
                    )
                    .await;
                    let size = self
                        .state
                        .borrow()
                        .transfers
                        .iter()
                        .find(|t| t.id == id)
                        .map(|t| t.size);
                    if size.is_some_and(|size| received >= size) {
                        // It's on their disk: my part is done.
                        self.outgoing.remove(&id);
                        self.incoming.remove(&(back, remote));
                        let name = self.transfer_name(id);
                        self.finish(id, name, Outcome::Sent);
                    }
                }
                _ => {}
            },
            Message::FileStop { id } => {
                let to_matches = match self.outgoing.get(&id) {
                    Some(Outgoing::Own { to, .. } | Outgoing::Relay { to, .. }) => *to == from,
                    None => false,
                };
                if !to_matches {
                    return;
                }
                let name = self.transfer_name(id);
                if let Some(Outgoing::Relay {
                    from: back, remote, ..
                }) = self.outgoing.remove(&id)
                {
                    self.incoming.remove(&(back, remote));
                    self.offers_passed.retain(|o| o.id != id);
                    self.send(back, Message::FileStop { id: remote }).await;
                }
                self.finish(id, name, Outcome::Failed("they stopped it".into()));
            }
            _ => {}
        }
    }

    async fn on_answer(&mut self, from: Peer, id: u32, accept: bool) {
        match self.outgoing.get_mut(&id) {
            Some(Outgoing::Own {
                to,
                path,
                size,
                acked,
                task,
            }) if *to == from => {
                if !accept {
                    let name = self.transfer_name(id);
                    info!(%name, "they said no thanks");
                    self.outgoing.remove(&id);
                    self.finish(id, name, Outcome::Declined);
                    return;
                }
                info!("they accepted: sending");
                *task = Some(AbortOnDrop(tokio::spawn(
                    send_file(
                        id,
                        *to,
                        (path.clone(), *size),
                        acked.subscribe(),
                        self.out.clone(),
                        self.progress_tx.clone(),
                    )
                    .in_current_span(),
                )));
                self.publish(|s| {
                    if let Some(t) = s.transfers.iter_mut().find(|t| t.id == id) {
                        t.waiting = false;
                    }
                });
            }
            Some(Outgoing::Relay {
                to,
                from: back,
                remote,
            }) if *to == from => {
                let (back, remote) = (*back, *remote);
                if accept {
                    self.offers_passed.retain(|o| o.id != id);
                    self.send(back, Message::FileAnswer { id: remote, accept })
                        .await;
                    self.publish(|s| {
                        if let Some(t) = s.transfers.iter_mut().find(|t| t.id == id) {
                            t.waiting = false;
                        }
                    });
                    return;
                }
                // They said no: the offer comes back to me.
                self.outgoing.remove(&id);
                self.publish(|s| s.transfers.retain(|t| t.id != id));
                let Some(index) = self.offers_passed.iter().position(|o| o.id == id) else {
                    return;
                };
                let mut offer = self.offers_passed.remove(index);
                info!(name = %offer.name, "they said no: the file is back with you");
                let local = self.id();
                offer.id = local;
                offer.declined_by = Some(from);
                self.incoming
                    .insert((back, remote), Incoming::Offered { local });
                self.offers.push(offer);
                self.publish_offers();
            }
            _ => {}
        }
    }

    async fn on_progress(&mut self, progress: Progress) {
        match progress {
            Progress::Sent { id, bytes } => {
                let done =
                    self.state.borrow().transfers.iter().any(|t| {
                        t.id == id && t.direction == Direction::Sending && bytes >= t.size
                    });
                self.publish(|s| {
                    if let Some(t) = s.transfers.iter_mut().find(|t| t.id == id) {
                        t.done = bytes;
                    }
                });
                if done && let Some(Outgoing::Own { .. }) = self.outgoing.get(&id) {
                    // Everything is acknowledged: written on their side.
                    self.outgoing.remove(&id);
                    let name = self.transfer_name(id);
                    info!(%name, "file sent");
                    self.finish(id, name, Outcome::Sent);
                }
            }
            Progress::SendFailed { id, error } => {
                if let Some(Outgoing::Own { to, .. }) = self.outgoing.remove(&id) {
                    self.send(to, Message::FileCancel { id }).await;
                }
                let name = self.transfer_name(id);
                warn!(%name, "sending failed: {error}");
                self.finish(id, name, Outcome::Failed(error));
            }
            Progress::Written { id, bytes } => self.publish(|s| {
                if let Some(t) = s.transfers.iter_mut().find(|t| t.id == id) {
                    t.done = bytes;
                }
            }),
            Progress::Saved { id, path } => {
                self.incoming
                    .retain(|_, i| !matches!(i, Incoming::Writing { local, .. } if *local == id));
                let name = self.transfer_name(id);
                info!(%name, path = %path.display(), "file saved");
                self.finish(id, name, Outcome::Saved(path));
            }
            Progress::SaveFailed { id, error } => {
                let key = self.incoming.iter().find_map(|(key, i)| {
                    matches!(i, Incoming::Writing { local, .. } if *local == id).then_some(*key)
                });
                if let Some((from, remote)) = key {
                    self.incoming.remove(&(from, remote));
                    self.send(from, Message::FileStop { id: remote }).await;
                }
                let name = self.transfer_name(id);
                warn!(%name, "saving failed: {error}");
                self.finish(id, name, Outcome::Failed(error));
            }
        }
    }

    /// A neighbor went away: everything with them stops. `quitting`: I'm
    /// the one going, so I tell everyone.
    async fn gone(&mut self, edge: Peer, quitting: bool) {
        let keys: Vec<(Peer, u32)> = self
            .incoming
            .keys()
            .filter(|(from, _)| *from == edge)
            .copied()
            .collect();
        for key in keys {
            match self.incoming.remove(&key) {
                Some(Incoming::Offered { local }) => {
                    self.offers.retain(|o| o.id != local);
                    if quitting {
                        self.send(
                            key.0,
                            Message::FileAnswer {
                                id: key.1,
                                accept: false,
                            },
                        )
                        .await;
                    }
                }
                Some(Incoming::Writing { local, .. }) => {
                    if quitting {
                        self.send(key.0, Message::FileStop { id: key.1 }).await;
                    }
                    let name = self.transfer_name(local);
                    self.finish(local, name, Outcome::Failed("disconnected".into()));
                }
                Some(Incoming::Passing { to, id, .. }) => {
                    self.outgoing.remove(&id);
                    self.offers_passed.retain(|o| o.id != id);
                    self.send(to, Message::FileCancel { id }).await;
                    let name = self.transfer_name(id);
                    self.finish(id, name, Outcome::Failed("disconnected".into()));
                }
                None => {}
            }
        }
        let ids: Vec<u32> = self
            .outgoing
            .iter()
            .filter(|(_, o)| matches!(o, Outgoing::Own { to, .. } | Outgoing::Relay { to, .. } if *to == edge))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let name = self.transfer_name(id);
            match self.outgoing.remove(&id) {
                Some(Outgoing::Own { to, .. }) if quitting => {
                    self.send(to, Message::FileCancel { id }).await;
                }
                Some(Outgoing::Relay { to, from, remote }) => {
                    if quitting {
                        self.send(to, Message::FileCancel { id }).await;
                    }
                    self.incoming.remove(&(from, remote));
                    self.offers_passed.retain(|o| o.id != id);
                    self.send(from, Message::FileStop { id: remote }).await;
                }
                _ => {}
            }
            self.finish(id, name, Outcome::Failed("disconnected".into()));
        }
        self.publish_offers();
    }
}

/// Reads one of my files and sends it, staying within [`WINDOW`] of what
/// the receiver acknowledged.
async fn send_file(
    id: u32,
    to: Peer,
    (path, size): (PathBuf, u64),
    mut acked: watch::Receiver<u64>,
    out: Outbox,
    progress: mpsc::UnboundedSender<Progress>,
) {
    let result: Result<()> = async {
        let mut file = tokio::fs::File::open(&path)
            .await
            .with_context(|| format!("cannot open {}", path.display()))?;
        let mut sent = 0u64;
        let mut buf = vec![0u8; CHUNK];
        loop {
            while sent.saturating_sub(*acked.borrow_and_update()) >= WINDOW {
                acked.changed().await.context("stopped")?;
                let _ = progress.send(Progress::Sent {
                    id,
                    bytes: *acked.borrow(),
                });
            }
            // The size offered, no more: a file that grows meanwhile (a
            // log) is sent as it was.
            let left = (size - sent).min(CHUNK as u64) as usize;
            if left == 0 {
                break;
            }
            let n = file.read(&mut buf[..left]).await?;
            anyhow::ensure!(n > 0, "{} got shorter while sending", path.display());
            sent += n as u64;
            out.send((
                to,
                Message::FileChunk {
                    id,
                    data: buf[..n].to_vec(),
                },
            ))
            .await
            .context("disconnected")?;
        }
        out.send((to, Message::FileDone { id }))
            .await
            .context("disconnected")?;
        // Wait for the last acknowledgement: then it's on their disk.
        while *acked.borrow_and_update() < sent {
            acked.changed().await.context("stopped")?;
            let _ = progress.send(Progress::Sent {
                id,
                bytes: *acked.borrow(),
            });
        }
        let _ = progress.send(Progress::Sent { id, bytes: sent });
        Ok(())
    }
    .await;
    if let Err(e) = result {
        let _ = progress.send(Progress::SendFailed {
            id,
            error: format!("{e:#}"),
        });
    }
}

/// A file on its way in. Removed when dropped (cancelled, too), unless it
/// got its real name by then.
struct PartFile(PathBuf);

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes a file coming in, acknowledging as it goes, then gives it its
/// real name.
async fn write_file(
    dir: PathBuf,
    (name, size): (String, u64),
    local: u32,
    (from, remote): (Peer, u32),
    mut chunks: mpsc::Receiver<Chunk>,
    out: Outbox,
    progress: mpsc::UnboundedSender<Progress>,
) {
    // Two friends may send a file of the same name at once: `local` tells
    // them apart.
    let part = PartFile(dir.join(format!(".{name}.{local}.pokey-part")));
    let part = &part.0;
    let result: Result<PathBuf> = async {
        tokio::fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let mut file = tokio::fs::File::create(part)
            .await
            .with_context(|| format!("cannot write {}", part.display()))?;
        let mut received = 0u64;
        loop {
            match chunks.recv().await {
                Some(Chunk::Data(data)) => {
                    received += data.len() as u64;
                    // More than they offered: stop before it fills the disk.
                    anyhow::ensure!(
                        received <= size,
                        "they sent more than the {size} bytes offered"
                    );
                    file.write_all(&data).await?;
                    let _ = out
                        .send((
                            from,
                            Message::FileAck {
                                id: remote,
                                received,
                            },
                        ))
                        .await;
                    let _ = progress.send(Progress::Written {
                        id: local,
                        bytes: received,
                    });
                }
                Some(Chunk::Done) => break,
                None => anyhow::bail!("stopped"),
            }
        }
        anyhow::ensure!(received == size, "only {received} of {size} bytes arrived");
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        // One at a time: two files of the same name that finish together
        // would both find it free, and the second would replace the first.
        static NAMING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let naming = NAMING.lock().await;
        let path = free_path(&dir, &name);
        tokio::fs::rename(part, &path).await?;
        drop(naming);
        // Once more, for empty files (which had no chunks to acknowledge).
        let _ = out
            .send((
                from,
                Message::FileAck {
                    id: remote,
                    received,
                },
            ))
            .await;
        Ok(path)
    }
    .await;
    let _ = progress.send(match result {
        Ok(path) => Progress::Saved { id: local, path },
        Err(e) => Progress::SaveFailed {
            id: local,
            error: format!("{e:#}"),
        },
    });
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into())
}

/// A name from a neighbor made safe to save: no folders, no hidden or
/// reserved names, nothing a file system would refuse.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ']);
    let mut cleaned: String = cleaned.chars().take(120).collect();
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        cleaned.insert(0, '_');
    }
    if cleaned.is_empty() {
        "file".into()
    } else {
        cleaned
    }
}

/// `dir/name`, or `dir/name (2)` and so on if that is taken.
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("some name is free")
}

/// Where files taken right away go: `pokey` in the system's temporary
/// folder (`/tmp/pokey` on Linux, `%TEMP%\pokey` on Windows).
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("pokey")
}

/// Where accepted files go: `Downloads/Pokey` (or `POKEY_FILES_DIR`).
pub fn downloads_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("POKEY_FILES_DIR") {
        return dir.into();
    }
    directories::UserDirs::new()
        .and_then(|d| d.download_dir().map(Path::to_path_buf))
        .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().join("Downloads")))
        .unwrap_or_else(std::env::temp_dir)
        .join("Pokey")
}

/// Human file sizes: "2.1 MB".
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_neighbors_cannot_escape_the_folder() {
        assert_eq!(safe_name("photo.png"), "photo.png");
        assert_eq!(safe_name("../../.bashrc"), "_.._.bashrc");
        assert_eq!(safe_name("..\\..\\boot.ini"), "_.._boot.ini");
        assert_eq!(safe_name("/etc/passwd"), "_etc_passwd");
        assert_eq!(safe_name(".hidden"), "hidden");
        assert_eq!(safe_name("..."), "file");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name("a\nb"), "a_b");
        assert_eq!(safe_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_name("com1"), "_com1");
        assert_eq!(safe_name("report. "), "report");
        assert_eq!(safe_name(&"x".repeat(500)).len(), 120);
    }

    #[test]
    fn taken_names_get_a_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        std::fs::write(dir.path().join("a (2).txt"), "").unwrap();
        assert_eq!(free_path(dir.path(), "a.txt"), dir.path().join("a (3).txt"));
        assert_eq!(free_path(dir.path(), "b"), dir.path().join("b"));
    }

    #[tokio::test]
    async fn two_files_of_one_name_at_once_stay_apart() {
        let dir = tempfile::tempdir().unwrap();
        let (out, _sent) = mpsc::channel(64);
        let (progress, mut told) = mpsc::unbounded_channel();
        let mut chunks = Vec::new();
        for local in [1u32, 2] {
            let (tx, rx) = mpsc::channel(8);
            chunks.push(tx);
            tokio::spawn(write_file(
                dir.path().into(),
                ("photo.png".into(), 6),
                local,
                (Peer(local.into()), 1),
                rx,
                out.clone(),
                progress.clone(),
            ));
        }
        // Both at the same time, half and half.
        for _ in 0..2 {
            for (tx, byte) in chunks.iter().zip(*b"ab") {
                tx.send(Chunk::Data(vec![byte; 3])).await.unwrap();
                // Written before the other one's turn.
                while !matches!(told.recv().await, Some(Progress::Written { .. })) {}
            }
        }
        for tx in &chunks {
            tx.send(Chunk::Done).await.unwrap();
        }
        let mut saved = Vec::new();
        while saved.len() < 2 {
            match told.recv().await.unwrap() {
                Progress::Saved { id, path } => saved.push((id, std::fs::read(path).unwrap())),
                Progress::SaveFailed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
        saved.sort();
        assert_eq!(saved, [(1, b"aaaaaa".to_vec()), (2, b"bbbbbb".to_vec())]);
    }

    #[tokio::test]
    async fn files_of_one_name_finishing_together_are_all_kept() {
        const FILES: u32 = 32;
        let dir = tempfile::tempdir().unwrap();
        let (out, _sent) = mpsc::channel(256);
        let (progress, mut told) = mpsc::unbounded_channel();
        let mut chunks = Vec::new();
        for local in 0..FILES {
            let (tx, rx) = mpsc::channel(8);
            tx.send(Chunk::Data(vec![local as u8])).await.unwrap();
            chunks.push(tx);
            tokio::spawn(write_file(
                dir.path().into(),
                ("photo.png".into(), 1),
                local,
                (Peer(local.into()), 1),
                rx,
                out.clone(),
                progress.clone(),
            ));
        }
        for tx in &chunks {
            tx.send(Chunk::Done).await.unwrap();
        }
        let mut saved = Vec::new();
        while saved.len() < FILES as usize {
            match told.recv().await.unwrap() {
                Progress::Saved { id, path } => saved.push((id, path)),
                Progress::SaveFailed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
        for (id, path) in saved {
            assert_eq!(std::fs::read(&path).unwrap(), [id as u8], "{path:?}");
        }
    }

    #[tokio::test]
    async fn a_cancelled_file_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let (out, _sent) = mpsc::channel(64);
        let (progress, mut told) = mpsc::unbounded_channel();
        let (tx, rx) = mpsc::channel(8);
        let writing = tokio::spawn(write_file(
            dir.path().into(),
            ("photo.png".into(), 6),
            1,
            (Peer(1), 1),
            rx,
            out,
            progress,
        ));
        tx.send(Chunk::Data(vec![0; 3])).await.unwrap();
        assert!(matches!(told.recv().await, Some(Progress::Written { .. })));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        writing.abort();
        assert!(writing.await.unwrap_err().is_cancelled());
        // Windows only lets go of the file once its last write is over.
        #[cfg(not(windows))]
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_sender_cannot_send_more_than_it_offered() {
        let dir = tempfile::tempdir().unwrap();
        let (out, mut sent) = mpsc::channel(64);
        let (state, mut state_rx) = watch::channel(FilesState::default());
        let (_neighbors, neighbors_rx) = watch::channel(Vec::new());
        let (events, events_rx) = mpsc::channel(64);
        tokio::spawn(Files::new(out, dir.path().into(), state, neighbors_rx).run(events_rx));
        let from = |m| FilesEvent::FromFriend(Peer(1), m);
        events
            .send(from(Message::FileOffer {
                id: 9,
                name: "small.txt".into(),
                size: 10,
                by: None,
            }))
            .await
            .unwrap();
        let offer = state_rx
            .wait_for(|s| !s.offers.is_empty())
            .await
            .unwrap()
            .offers[0]
            .id;
        events.send(FilesEvent::Accept(offer)).await.unwrap();
        events
            .send(from(Message::FileChunk {
                id: 9,
                data: vec![0; 4096],
            }))
            .await
            .unwrap();
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let Some((Peer(1), Message::FileStop { id: 9 })) = sent.recv().await {
                    return;
                }
            }
        })
        .await;
        assert!(stopped.is_ok(), "the sender is told to stop");
        let state = state_rx
            .wait_for(|s| !s.recent.is_empty())
            .await
            .unwrap()
            .clone();
        assert!(
            matches!(&state.recent[0].outcome, Outcome::Failed(why) if why.contains("more than"))
        );
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(left.is_empty(), "nothing kept, not even the part file");
    }

    #[tokio::test]
    async fn taking_files_right_away_answers_without_asking() {
        let (out, mut sent) = mpsc::channel(64);
        let (state, state_rx) = watch::channel(FilesState::default());
        let (_neighbors, neighbors_rx) = watch::channel(Vec::new());
        let (_auto, auto_rx) = watch::channel(true);
        let (events, events_rx) = mpsc::channel(64);
        let dir = tempfile::tempdir().unwrap();
        tokio::spawn(
            Files::new(out, dir.path().into(), state, neighbors_rx)
                .taking_right_away(auto_rx)
                .run(events_rx),
        );
        events
            .send(FilesEvent::FromFriend(
                Peer(1),
                Message::FileOffer {
                    id: 4,
                    name: "notes.txt".into(),
                    size: 0,
                    by: None,
                },
            ))
            .await
            .unwrap();
        let answered = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let Some((Peer(1), Message::FileAnswer { id: 4, accept })) = sent.recv().await {
                    return accept;
                }
            }
        })
        .await;
        assert_eq!(answered.ok(), Some(true));
        assert!(
            state_rx.borrow().offers.is_empty(),
            "nothing to answer in the window"
        );
    }

    #[test]
    fn sizes_read_like_people_say_them() {
        assert_eq!(size_text(12), "12 bytes");
        assert_eq!(size_text(2_100_000), "2.1 MB");
        assert_eq!(size_text(340_000), "340 KB");
    }
}
