// Release builds on Windows are GUI apps (no console window); see
// `attach_parent_console` for output when started from a terminal.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::{fs::File, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use pokey::{
    app::{self, AppState, Command},
    config::{Color, Edge, Profile, Store},
    fake_friend, link, pairing, ui,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    runtime::Runtime,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "Two friends, two computers, one shared desktop.")]
struct Cli {
    /// Run against a simulated friend on this computer instead of the real one.
    #[arg(long)]
    fake_friend: bool,

    /// Start in the tray without opening the window (for starting at login).
    #[arg(long)]
    hidden: bool,

    /// No window or tray: control Pokey by typing commands in the terminal.
    #[arg(long)]
    headless: bool,

    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show a pairing code for your friend to type in.
    Pair {
        /// The edge of your screen that leads to your friend.
        #[arg(long, default_value_t = Edge::Right)]
        edge: Edge,
        #[command(flatten)]
        profile: ProfileArgs,
    },
    /// Pair using the code your friend gave you.
    Join {
        /// The code, like 7-guitar-ocean.
        code: String,
        #[command(flatten)]
        profile: ProfileArgs,
    },
    /// Show this computer's id, the paired friend and the door settings.
    Status,
    /// Forget the paired friend.
    Forget,
    /// Flick your visitor off your screen (what Ctrl+Alt+Q runs).
    Flick,
    /// Lend the focused window to your friend (what Ctrl+Alt+S runs).
    Lend,
    /// Bring every lent window home.
    BringBack,
    /// Open or close the running Pokey's door.
    Door {
        #[arg(value_enum)]
        state: DoorState,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum DoorState {
    Open,
    Close,
}

#[derive(clap::Args)]
struct ProfileArgs {
    /// Your name, as your friend will see it.
    #[arg(long)]
    name: Option<String>,
    /// Your color, as #rrggbb.
    #[arg(long)]
    color: Option<Color>,
}

fn main() -> Result<()> {
    #[cfg(windows)]
    attach_parent_console();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("pokey=info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let runtime = Runtime::new()?;
    match cli.command {
        None if cli.headless => runtime.block_on(run_headless(cli.fake_friend)),
        None => run_window(&runtime, cli.fake_friend, cli.hidden),
        Some(Cmd::Pair { edge, profile }) => runtime.block_on(pair(edge, profile)),
        Some(Cmd::Join { code, profile }) => runtime.block_on(join(&code, profile)),
        Some(Cmd::Status) => status(),
        Some(Cmd::Flick) => pokey::eject::send_flick(),
        Some(Cmd::Lend) => pokey::eject::send_lend(),
        Some(Cmd::BringBack) => pokey::eject::send_bring_back(),
        Some(Cmd::Door { state }) => pokey::eject::send_door(matches!(state, DoorState::Open)),
        Some(Cmd::Forget) => {
            Store::default_location()?.update(|c| c.forget_friend())?;
            println!("Friend forgotten.");
            Ok(())
        }
    }
}

/// The running app plus the channels its UIs use.
struct Core {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<AppState>,
    open_window: mpsc::UnboundedReceiver<()>,
    /// My friend's lent windows, for the Pokey window to show.
    proxies: mpsc::UnboundedReceiver<app::ProxyEvent>,
    has_tray: bool,
    task: JoinHandle<Result<()>>,
    /// Held while running so a second Pokey refuses to start.
    _lock: Option<File>,
    /// Keeps Ctrl+Alt+Q flicking visitors out.
    _eject: Option<pokey::eject::Guard>,
}

/// `window`: the Pokey window runs (with a tray icon where possible).
async fn start_core(fake: bool, window: bool) -> Result<Core> {
    let mut lock = None;
    let (endpoint, store, friend_addr, fake) = if fake {
        let fake = fake_friend::start().await?;
        (
            fake.endpoint.clone(),
            fake.store.clone(),
            Some(fake.friend_addr.clone()),
            Some(fake),
        )
    } else {
        let store = Store::default_location()?;
        lock = Some(lock_single_instance(&store)?);
        let endpoint = link::bind_endpoint(store.secret_key()?).await?;
        (endpoint, store, None, None)
    };

    let mut visiting = app::Visiting::native_or_unsupported();
    let (proxies_tx, proxies) = mpsc::unbounded_channel();
    if window {
        visiting.borrowing = app::Borrowing::Proxies(proxies_tx);
    }
    let (commands, commands_rx) = mpsc::unbounded_channel();
    let (state_tx, state) = watch::channel(AppState::default());
    let (open_tx, open_window) = mpsc::unbounded_channel();
    let eject = pokey::eject::install(commands.clone());

    #[cfg(target_os = "linux")]
    let has_tray = window
        && match pokey::tray::spawn(state.clone(), commands.clone(), open_tx.clone()).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("no tray icon ({e:#}); closing the window will quit Pokey");
                false
            }
        };
    #[cfg(not(target_os = "linux"))]
    let has_tray = false;

    tokio::spawn({
        let commands = commands.clone();
        async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = commands.send(Command::Quit);
            }
        }
    });

    let task = tokio::spawn(async move {
        // Keep the simulated friend and the tray's window requests alive.
        let _fake = fake;
        let _open_tx = open_tx;
        let result = app::run(
            endpoint.clone(),
            store,
            friend_addr,
            visiting,
            commands_rx,
            state_tx,
        )
        .await;
        endpoint.close().await;
        result
    });

    Ok(Core {
        commands,
        state,
        open_window,
        proxies,
        has_tray,
        task,
        _lock: lock,
        _eject: eject,
    })
}

fn lock_single_instance(store: &Store) -> Result<File> {
    std::fs::create_dir_all(store.dir())?;
    let file = File::create(store.dir().join("pokey.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!("Pokey is already running (look for its icon in the tray)")
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn run_window(runtime: &Runtime, fake: bool, hidden: bool) -> Result<()> {
    let Core {
        commands,
        state,
        open_window,
        proxies,
        has_tray,
        task,
        _lock,
        _eject,
    } = runtime.block_on(start_core(fake, true))?;

    let shown = ui::run(ui::Handles {
        commands: commands.clone(),
        state,
        open_window,
        proxies,
        has_tray,
        start_hidden: hidden && has_tray,
    });

    let _ = commands.send(Command::Quit);
    let stopped = runtime
        .block_on(tokio::time::timeout(Duration::from_secs(5), task))
        .context("Pokey took too long to stop")?;
    stopped??;
    shown.context("the window failed")?;
    Ok(())
}

async fn run_headless(fake: bool) -> Result<()> {
    let core = start_core(fake, false).await?;
    println!("Type `open`, `close`, `keep`, `forget` or `quit`.");
    tokio::spawn(console(core.commands.clone(), core.state.clone()));
    core.task.await??;
    Ok(())
}

/// Door control from the terminal (`--headless`).
async fn console(commands: mpsc::UnboundedSender<Command>, state: watch::Receiver<AppState>) {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let command = match line.trim() {
            "" => continue,
            "open" => Command::SetDoor(true),
            "close" => Command::SetDoor(false),
            "keep" => {
                let keep = !state.borrow().keep_door_open;
                println!("Keep door open: {}", if keep { "on" } else { "off" });
                Command::SetKeepDoorOpen(keep)
            }
            "forget" => Command::ForgetFriend,
            "quit" | "exit" => Command::Quit,
            other => {
                println!("Unknown command {other:?}. Try open, close, keep, forget or quit.");
                continue;
            }
        };
        if commands.send(command).is_err() {
            return;
        }
    }
}

async fn pair(edge: Edge, profile: ProfileArgs) -> Result<()> {
    let store = Store::default_location()?;
    let me = apply_profile(&store, profile)?;
    let my_id = store.secret_key()?.public();
    println!("Contacting the pairing server…");
    let friend = pairing::host(&me, my_id, edge, |code| {
        println!("Your pairing code: {code}");
        println!("Your friend runs: pokey join {code}");
        println!("Waiting for your friend…");
    })
    .await?;
    finish_pairing(&store, friend)
}

async fn join(code: &str, profile: ProfileArgs) -> Result<()> {
    let store = Store::default_location()?;
    let me = apply_profile(&store, profile)?;
    let my_id = store.secret_key()?.public();
    let friend = pairing::join(code, &me, my_id).await?;
    finish_pairing(&store, friend)
}

fn apply_profile(store: &Store, args: ProfileArgs) -> Result<Profile> {
    let config = store.update(|c| {
        if let Some(name) = args.name {
            c.me.name = name;
        }
        if let Some(color) = args.color {
            c.me.color = color;
        }
    })?;
    Ok(config.me)
}

fn finish_pairing(store: &Store, friend: pokey::config::Friend) -> Result<()> {
    let message = format!(
        "Paired with {}. They sit on your {} side.",
        friend.name, friend.edge
    );
    if let Some(old) = store
        .load_config()?
        .friend()
        .filter(|old| old.id != friend.id)
    {
        info!("replacing previous friend {}", old.name);
    }
    store.update(|c| c.set_friend(friend))?;
    println!("{message}");
    Ok(())
}

fn status() -> Result<()> {
    let store = Store::default_location()?;
    let config = store.load_config()?;
    println!("Config:     {}", store.config_path().display());
    println!("This computer: {}", store.secret_key()?.public());
    println!("You:        {} ({})", config.me.name, config.me.color);
    match config.friend() {
        Some(f) => println!(
            "Friend:     {} ({}), on your {} side\n            {}",
            f.name, f.color, f.edge, f.id
        ),
        None => println!("Friend:     not paired"),
    }
    println!(
        "Door:       {}",
        if config.keep_door_open {
            "kept as left (keep door open is on)"
        } else {
            "closed on every launch"
        }
    );
    Ok(())
}

/// A Windows GUI app has no console; when started from a terminal, write
/// logs and command output to that terminal instead.
#[cfg(windows)]
fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: plain Win32 call with a constant argument; failure (no parent
    // console, e.g. started from the Start menu) is fine to ignore.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
