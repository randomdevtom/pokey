//! The running app: owns the door, the link to the friend and the config.
//!
//! UIs (tray, console) send [`Command`]s and watch [`AppState`].

use std::time::Duration;

use anyhow::Result;
use iroh::{Endpoint, EndpointAddr};
use tokio::sync::{mpsc, watch};
use tracing::{Instrument, info, warn};

use crate::{
    config::{Config, Store},
    link::{self, AbortOnDrop, FriendTarget, LinkEvent},
};

/// How often the config file is re-read to notice pairing done by another
/// process (`pokey pair` / `pokey join`).
const CONFIG_POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppState {
    pub door_open: bool,
    pub keep_door_open: bool,
    pub friend: Option<FriendState>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FriendState {
    pub name: String,
    pub connected: bool,
    pub door_open: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    SetDoor(bool),
    SetKeepDoorOpen(bool),
    ForgetFriend,
    Quit,
}

/// Runs until [`Command::Quit`] or until every command sender is dropped.
///
/// `friend_addr` overrides how the friend is dialed (used by fake-friend
/// mode); normally the friend is found by endpoint id.
pub async fn run(
    endpoint: Endpoint,
    store: Store,
    friend_addr: Option<EndpointAddr>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    state: watch::Sender<AppState>,
) -> Result<()> {
    let mut config = store.load_config()?;
    let (door, _) = watch::channel(config.door_on_launch());
    let mut friend = friend_state(&config);
    let (mut _link, mut events) = start_link(&endpoint, &config, friend_addr.as_ref(), &door);
    let mut poll = tokio::time::interval(CONFIG_POLL);
    poll.tick().await;

    info!(
        door_open = *door.borrow(),
        paired = config.friend().is_some(),
        "pokey is running"
    );

    loop {
        state.send_replace(AppState {
            door_open: *door.borrow(),
            keep_door_open: config.keep_door_open,
            friend: friend.clone(),
        });

        tokio::select! {
            command = commands.recv() => match command {
                None | Some(Command::Quit) => break,
                Some(Command::SetDoor(open)) => {
                    door.send_replace(open);
                    info!("door {}", if open { "opened" } else { "closed" });
                    save(&store, &mut config, |c| c.door_open = open);
                }
                Some(Command::SetKeepDoorOpen(keep)) => {
                    let open = *door.borrow();
                    save(&store, &mut config, |c| {
                        c.keep_door_open = keep;
                        c.door_open = open;
                    });
                }
                Some(Command::ForgetFriend) => {
                    info!("forgetting friend");
                    save(&store, &mut config, Config::forget_friend);
                    friend = friend_state(&config);
                    (_link, events) = start_link(&endpoint, &config, friend_addr.as_ref(), &door);
                }
            },
            Some(event) = events.recv() => {
                if let Some(friend) = friend.as_mut() {
                    match event {
                        LinkEvent::Connected { name, door_open, .. } => {
                            friend.name = name;
                            friend.connected = true;
                            friend.door_open = door_open;
                        }
                        LinkEvent::FriendDoor { open } => {
                            info!("{}'s door {}", friend.name, if open { "opened" } else { "closed" });
                            friend.door_open = open;
                        }
                        LinkEvent::Disconnected => {
                            friend.connected = false;
                            friend.door_open = false;
                        }
                    }
                }
            }
            _ = poll.tick() => {
                match store.load_config() {
                    Ok(on_disk) if on_disk.friends != config.friends || on_disk.me != config.me => {
                        info!("pairing changed, reconnecting");
                        config.friends = on_disk.friends;
                        config.me = on_disk.me;
                        friend = friend_state(&config);
                        (_link, events) = start_link(&endpoint, &config, friend_addr.as_ref(), &door);
                    }
                    Ok(_) => {}
                    Err(e) => warn!("could not re-read config: {e:#}"),
                }
            }
        }
    }
    Ok(())
}

/// Applies `change` to the config on disk and in memory. A failed save is
/// logged, not fatal: the app keeps running with the in-memory value.
fn save(store: &Store, config: &mut Config, change: impl Fn(&mut Config)) {
    change(config);
    if let Err(e) = store.update(&change) {
        warn!("could not save settings: {e:#}");
    }
}

fn friend_state(config: &Config) -> Option<FriendState> {
    config.friend().map(|f| FriendState {
        name: f.name.clone(),
        connected: false,
        door_open: false,
    })
}

fn start_link(
    endpoint: &Endpoint,
    config: &Config,
    friend_addr: Option<&EndpointAddr>,
    door: &watch::Sender<bool>,
) -> (AbortOnDrop<()>, mpsc::Receiver<LinkEvent>) {
    let (tx, rx) = mpsc::channel(16);
    let task = match config.friend() {
        Some(friend) => {
            let target = match friend_addr {
                Some(addr) if addr.id == friend.id => FriendTarget {
                    id: friend.id,
                    addr: addr.clone(),
                },
                _ => FriendTarget::by_id(friend.id),
            };
            tokio::spawn(
                link::run(
                    endpoint.clone(),
                    config.me.clone(),
                    target,
                    door.subscribe(),
                    tx,
                )
                .in_current_span(),
            )
        }
        None => tokio::spawn(link::reject_strangers(endpoint.clone()).in_current_span()),
    };
    (AbortOnDrop(task), rx)
}
