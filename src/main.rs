// Release builds on Windows are GUI apps (no console window); see
// `attach_parent_console` for output when started from a terminal.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::{
    fs::File,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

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

    /// Stay attached to the terminal instead of running in the background.
    #[arg(long)]
    foreground: bool,

    /// Wait for a Pokey that is quitting (used when restarting after an update).
    #[arg(long, hide = true)]
    replace: bool,

    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show a pairing code for your friend to type in.
    Pair {
        /// The edge of your screen that leads to your friend. Without it
        /// they go on your friends list (join them in a party to visit).
        #[arg(long)]
        edge: Option<Edge>,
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
    /// Show this computer's id, your neighbors and the door settings.
    Status,
    /// Forget a paired friend: the one behind that edge, or everyone.
    Forget {
        #[arg(long)]
        edge: Option<Edge>,
    },
    /// Offer a file to a neighbor (they accept or decline it in Pokey).
    Send {
        file: std::path::PathBuf,
        /// Which neighbor; needed when you have one on each side.
        #[arg(long)]
        edge: Option<Edge>,
    },
    /// Flick your visitor off your screen (what Ctrl+Alt+Q runs).
    Flick,
    /// Pull your gun, switch guns or put it away, in battle mode (what
    /// Ctrl+Alt+G runs).
    Gun,
    /// Fire your gun: the left button going down or up while it's out
    /// (what Pokey binds the button to on Hyprland).
    #[command(hide = true)]
    Trigger { state: TriggerState },
    /// Lend the focused window (what Ctrl+Alt+S runs): to the neighbor
    /// behind that edge, or the nearest one.
    Lend {
        #[arg(long)]
        edge: Option<Edge>,
    },
    /// Install the latest Pokey release now, if it is newer.
    Update {
        /// Install the newest test version instead (auto-update never
        /// installs those).
        #[arg(long)]
        test: bool,
    },
    /// Bring every lent window home.
    BringBack,
    /// Fetch the logs of your connected neighbors' Pokeys, to see what went
    /// wrong on their side.
    Logs,
    /// Start, join or leave a party (everyone sits in a circle).
    Party {
        #[command(subcommand)]
        action: PartyAction,
    },
    /// Take your pointer straight onto the screen of the neighbor on that
    /// side.
    Go {
        #[arg(value_enum)]
        side: Edge,
    },
    /// Open or close the running Pokey's door.
    Door {
        #[arg(value_enum)]
        state: DoorState,
    },
}

#[derive(Subcommand)]
enum PartyAction {
    /// Start a party with you as its host (`pokey status` shows its code).
    Start,
    /// Join a party with its code.
    Join { code: String },
    /// Leave your party (or end it, if it's yours).
    Leave,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum TriggerState {
    Down,
    Up,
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

/// Started from a terminal: runs Pokey again in the background, out of the
/// terminal's reach (closing it or Ctrl+C leaves Pokey running), and
/// returns true. False when there's no terminal to leave.
#[cfg(unix)]
fn detach() -> Result<bool> {
    use std::{io::IsTerminal, os::unix::process::CommandExt, process::Stdio};
    if !std::io::stdin().is_terminal() && !std::io::stdout().is_terminal() {
        return Ok(false);
    }
    let exe = std::env::current_exe()?;
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    args.push("--foreground".into());
    std::process::Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    println!("Pokey is running in the background (look for it in your tray).");
    Ok(true)
}

fn main() -> Result<()> {
    #[cfg(windows)]
    attach_parent_console();

    let cli = Cli::parse();
    #[cfg(unix)]
    if cli.command.is_none() && !cli.headless && !cli.foreground && detach()? {
        return Ok(());
    }
    init_logging(cli.command.is_none(), cli.fake_friend);
    log_panics();
    let runtime = Runtime::new()?;
    let start = Start {
        fake: cli.fake_friend,
        replace: cli.replace,
        show_existing: cli.command.is_none() && !cli.headless && !cli.hidden,
    };
    let done = match cli.command {
        None if cli.headless => runtime.block_on(run_headless(start)),
        None => run_window(&runtime, start, cli.hidden),
        Some(Cmd::Update { test }) => update_now(test),
        Some(Cmd::Pair { edge, profile }) => runtime.block_on(pair(edge, profile)),
        Some(Cmd::Join { code, profile }) => runtime.block_on(join(&code, profile)),
        Some(Cmd::Status) => status(),
        Some(Cmd::Flick) => pokey::eject::send_flick(),
        Some(Cmd::Send { file, edge }) => {
            pokey::eject::send_file(&file, edge)?;
            println!("Offered {}. They accept it in Pokey.", file.display());
            Ok(())
        }
        Some(Cmd::Lend { edge }) => pokey::eject::send_lend(edge),
        Some(Cmd::Gun) => pokey::eject::send("gun"),
        Some(Cmd::Party { action }) => pokey::eject::send(&match action {
            PartyAction::Start => "party start".to_string(),
            PartyAction::Join { code } => format!("party join {code}"),
            PartyAction::Leave => "party leave".to_string(),
        }),
        Some(Cmd::Go { side }) => pokey::eject::send(&format!("go {side}")),
        Some(Cmd::Trigger { state }) => pokey::eject::send(match state {
            TriggerState::Down => "trigger down",
            TriggerState::Up => "trigger up",
        }),
        Some(Cmd::BringBack) => pokey::eject::send_bring_back(),
        Some(Cmd::Logs) => fetch_logs(),
        Some(Cmd::Door { state }) => pokey::eject::send_door(matches!(state, DoorState::Open)),
        Some(Cmd::Forget { edge }) => {
            let store = Store::default_location()?;
            match edge {
                Some(edge) => {
                    let Some(friend) = store.load_config()?.friend_on(edge).cloned() else {
                        anyhow::bail!("nobody sits on your {edge} side");
                    };
                    store.update(|c| c.forget_friend(friend.id))?;
                    println!("Forgot {}.", friend.name);
                }
                None => {
                    store.update(|c| c.forget_all_friends())?;
                    println!("Forgot everyone.");
                }
            }
            Ok(())
        }
    };
    // Not by dropping it, which waits for reads and downloads still going
    // on: the terminal's next line, with --headless, or an update.
    runtime.shutdown_timeout(Duration::from_secs(1));
    done
}

/// Logs to the terminal, and for the app itself also to `pokey.log` next to
/// the settings (started from a launcher, the terminal goes nowhere).
/// `pokey logs`: asks the running Pokey for the neighbors' logs and lists
/// the ones that arrive.
fn fetch_logs() -> Result<()> {
    let dir = pokey::logs::neighbors_dir().context("no settings folder")?;
    let asked = std::time::SystemTime::now();
    let fresh = || -> Vec<std::path::PathBuf> {
        std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                e.metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= asked)
            })
            .map(|e| e.path())
            .collect()
    };
    pokey::eject::send("logs")?;
    println!("Asked your neighbors for their logs...");
    let until = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < until && fresh().is_empty() {
        std::thread::sleep(Duration::from_millis(500));
    }
    // Give a second neighbor a moment to answer too.
    std::thread::sleep(Duration::from_secs(2));
    let found = fresh();
    anyhow::ensure!(
        !found.is_empty(),
        "no neighbor answered: are they connected, with Pokey 0.10 or newer?"
    );
    for path in found {
        println!("{}", path.display());
    }
    Ok(())
}

/// Writes panics to the log too: started from a launcher, Pokey's terminal
/// goes nowhere, and a crash would leave no trace.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(
            "crashed in thread {}: {info}\n{backtrace}",
            thread.name().unwrap_or("unnamed")
        );
        default(info);
    }));
}

fn init_logging(app: bool, fake: bool) {
    use tracing_subscriber::{Layer, fmt, layer::SubscriberExt, util::SubscriberInitExt};

    let filter =
        || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("pokey=info"));
    let file = app
        .then(|| {
            let store = Store::default_location().ok()?;
            std::fs::create_dir_all(store.dir()).ok()?;
            let path = store
                .dir()
                .join(if fake { "pokey-fake.log" } else { "pokey.log" });
            if std::fs::metadata(&path).is_ok_and(|m| m.len() > 2_000_000) {
                let _ = std::fs::rename(&path, path.with_extension("old.log"));
            }
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        })
        .flatten();
    let terminal = fmt::layer().with_target(false).with_filter(filter());
    let registry = tracing_subscriber::registry().with(terminal);
    match file {
        Some(file) => registry
            .with(
                fmt::layer()
                    .with_target(false)
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(file))
                    .with_filter(filter()),
            )
            .init(),
        None => registry.init(),
    }
}

fn update_now(test: bool) -> Result<()> {
    use pokey::update;
    update::target()?;
    if test {
        println!(
            "Pokey {} is installed. Looking for a test version…",
            update::CURRENT
        );
        match update::install_test()? {
            Some(version) => println!(
                "Installed test version {version}. Quit Pokey and open it again to use it. \
                 (Auto-update moves you on when the real release comes out.)"
            ),
            None => println!("You already have the newest test version."),
        }
        return Ok(());
    }
    println!(
        "Pokey {} is installed. Checking for a newer release…",
        update::CURRENT
    );
    match update::check_and_install()? {
        Some(version) => {
            println!("Installed Pokey {version}. A running Pokey switches to it when it restarts.")
        }
        None => println!("This is the latest release."),
    }
    Ok(())
}

/// How the app starts.
#[derive(Clone, Copy)]
struct Start {
    /// Against the simulated friend.
    fake: bool,
    /// Wait for a quitting Pokey to let go of the lock (after an update).
    replace: bool,
    /// If Pokey already runs, show its window instead of failing (opening
    /// Pokey from the app launcher a second time).
    show_existing: bool,
}

/// How often Pokey looks for a new release.
const UPDATE_EVERY: Duration = Duration::from_secs(5 * 60);
/// The least time between update checks prompted by a newer neighbor.
const MISMATCH_RECHECK: Duration = Duration::from_secs(5 * 60);
/// The first check waits this long, so starting Pokey stays quick.
const FIRST_UPDATE_CHECK: Duration = Duration::from_secs(30);

/// Checks for releases; once one is installed, waits until nothing is going
/// on (no visit, no lent windows, no pairing) and asks Pokey to restart.
async fn auto_update(
    store: Store,
    mut state: watch::Receiver<AppState>,
    commands: mpsc::UnboundedSender<Command>,
    restart: Arc<AtomicBool>,
) {
    use pokey::update;
    if let Err(e) = update::target() {
        tracing::debug!("no automatic updates: {e:#}");
        return;
    }
    tokio::time::sleep(FIRST_UPDATE_CHECK).await;
    loop {
        let on = store.load_config().map_or(true, |c| !c.auto_update_off);
        if on {
            match tokio::task::spawn_blocking(update::check_and_install).await {
                Ok(Ok(Some(version))) => {
                    tracing::info!("installed Pokey {version}; restarting into it when idle");
                    let idle = state
                        .wait_for(|s| {
                            !s.visiting
                                && !s.visitor_here
                                && s.lending == 0
                                && s.borrowed == 0
                                && s.passing == 0
                                && s.files.transfers.is_empty()
                                && s.pairing == app::Pairing::Idle
                        })
                        .await
                        .is_ok();
                    if idle {
                        restart.store(true, Ordering::SeqCst);
                        let _ = commands.send(Command::Quit);
                    }
                    return;
                }
                Ok(Ok(None)) => tracing::debug!("Pokey is up to date"),
                Ok(Err(e)) => tracing::info!("update check failed: {e:#}"),
                Err(e) => tracing::warn!("update check crashed: {e}"),
            }
        }
        // The next check: on schedule, or sooner when a neighbor turns out
        // to run a newer Pokey (we can't talk until I catch up). Not more
        // than every few minutes, in case their newer one isn't released.
        let soonest = tokio::time::Instant::now() + MISMATCH_RECHECK;
        tokio::select! {
            () = tokio::time::sleep(UPDATE_EVERY) => {}
            behind = async {
                state
                    .wait_for(|s| {
                        s.friends.iter().any(|f| {
                            f.mismatch
                                .is_some_and(|theirs| theirs > pokey::protocol::PROTOCOL_VERSION)
                        })
                    })
                    .await
                    .map(|_| ())
            } => {
                if behind.is_err() {
                    return;
                }
                tokio::time::sleep_until(soonest).await;
                tracing::info!("a neighbor runs a newer Pokey: checking for it now");
            }
        }
    }
}

/// After an update: start the new Pokey with this one's arguments.
fn relaunch(window_in_tray: bool) {
    let mut args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--replace")
        .collect();
    if window_in_tray && !args.iter().any(|a| a == "--hidden") {
        args.push("--hidden".into());
    }
    if let Err(e) = pokey::update::relaunch(&args) {
        tracing::warn!("{e:#}");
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
    /// Set when Pokey quits to restart into an update.
    restart: Arc<AtomicBool>,
}

/// `window`: the Pokey window runs (with a tray icon where possible).
async fn start_core(start: Start, window: bool) -> Result<Core> {
    let Start {
        fake,
        replace,
        show_existing,
    } = start;
    let mut lock = None;
    let restart = Arc::new(AtomicBool::new(false));
    let mut updates_from = None;
    let (endpoint, store, friend_addr, fake) = if fake {
        let fake = fake_friend::start().await?;
        (
            fake.endpoint.clone(),
            fake.store.clone(),
            vec![fake.friend_addr.clone()],
            Some(fake),
        )
    } else {
        let store = Store::default_location()?;
        lock = Some(lock_single_instance(&store, replace, show_existing).await?);
        pokey::update::clean_up();
        // KDE: KWin lets Pokey take screen pictures and move the pointer
        // only when its launcher entry asks (read when Pokey connects).
        #[cfg(target_os = "linux")]
        if let Ok(exe) = pokey::update::target()
            && let Err(e) = pokey::kde::allow_pokey(&exe)
        {
            tracing::warn!("KDE: {e:#}");
        }
        pokey::lend::rescue_left_behind(&store.dir().join(pokey::lend::PARKED_FILE));
        updates_from = Some(store.clone());
        let endpoint = link::bind_endpoint(store.secret_key()?).await?;
        (endpoint, store, Vec::new(), None)
    };

    let mut visiting = app::Visiting::native_or_unsupported();
    let (proxies_tx, proxies) = mpsc::unbounded_channel();
    if window {
        visiting.borrowing = app::Borrowing::Proxies(proxies_tx);
    }
    let (commands, commands_rx) = mpsc::unbounded_channel();
    let (state_tx, state) = watch::channel(AppState::default());
    let (open_tx, open_window) = mpsc::unbounded_channel();
    let eject = pokey::eject::install(commands.clone(), open_tx.clone());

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

    // Ctrl+C, and on Linux being told to stop (logging out, `kill`, an
    // installer): quit properly, so lent windows come home first.
    tokio::spawn({
        let commands = commands.clone();
        async move {
            stop_requested().await;
            leave_within(STOP_AT_MOST);
            let _ = commands.send(Command::Quit);
        }
    });

    if let Some(store) = updates_from {
        tokio::spawn(auto_update(
            store,
            state.clone(),
            commands.clone(),
            restart.clone(),
        ));
    }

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
        restart,
    })
}

/// How long quitting may take, windows coming home included.
const STOP_AT_MOST: Duration = Duration::from_secs(10);

/// Pokey is quitting: if part of it hangs, it's gone after `limit` anyway
/// (a hung Pokey used to ignore being told to stop, even at logout).
fn leave_within(limit: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        tracing::warn!("Pokey took too long to stop: leaving now");
        pokey::visit::range::clean_up();
        pokey::watchdog::leave_now();
    });
}

/// Has a Pokey that hangs start over, which gives the mouse back.
fn watch_for_hangs(window_in_tray: bool) {
    pokey::watchdog::start(move |what| {
        tracing::error!("Pokey hung ({what}): starting over, so the mouse is free again");
        relaunch(window_in_tray);
        pokey::watchdog::leave_now();
    });
}

/// Waits for Ctrl+C, or (Unix) SIGTERM or SIGHUP.
async fn stop_requested() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hangup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => tracing::info!("asked to stop"),
            _ = hangup.recv() => tracing::info!("asked to stop (hangup)"),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// `replace`: a Pokey that is quitting may still hold the lock; wait for it.
/// `show_existing`: if one runs, ask it to show its window and exit.
async fn lock_single_instance(store: &Store, replace: bool, show_existing: bool) -> Result<File> {
    std::fs::create_dir_all(store.dir())?;
    let file = File::create(store.dir().join("pokey.lock"))?;
    let mut waited = Duration::ZERO;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock)
                if replace && waited < Duration::from_secs(15) =>
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
                waited += Duration::from_millis(200);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if show_existing && pokey::eject::send("show").is_ok() {
                    println!("Pokey is already running: showing its window.");
                    std::process::exit(0);
                }
                bail!("Pokey is already running (look for its icon in the tray)")
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn run_window(runtime: &Runtime, start: Start, hidden: bool) -> Result<()> {
    let Core {
        commands,
        state,
        open_window,
        proxies,
        has_tray,
        task,
        _lock,
        _eject,
        restart,
    } = runtime.block_on(start_core(start, true))?;
    watch_for_hangs(has_tray);

    let shown = ui::run(ui::Handles {
        commands: commands.clone(),
        state,
        open_window,
        proxies,
        has_tray,
        // Windows and macOS make their tray icon once the window's event
        // loop runs (and open the window if they can't).
        start_hidden: hidden && (has_tray || cfg!(any(windows, target_os = "macos"))),
    });

    leave_within(STOP_AT_MOST);
    let _ = commands.send(Command::Quit);
    let stopped = runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), task).await })
        .context("Pokey took too long to stop")?;
    stopped??;
    shown.context("the window failed")?;
    drop((_lock, _eject));
    if restart.load(Ordering::SeqCst) {
        relaunch(has_tray);
    }
    Ok(())
}

async fn run_headless(start: Start) -> Result<()> {
    let core = start_core(start, false).await?;
    watch_for_hangs(false);
    println!("Type `open`, `close`, `keep`, `forget` or `quit`.");
    tokio::spawn(console(core.commands.clone(), core.state.clone()));
    core.task.await??;
    let restart = core.restart.load(Ordering::SeqCst);
    drop((core._lock, core._eject));
    if restart {
        relaunch(false);
    }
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
            "forget left" => Command::ForgetFriend(Edge::Left),
            "forget right" => Command::ForgetFriend(Edge::Right),
            "quit" | "exit" => Command::Quit,
            other => {
                println!(
                    "Unknown command {other:?}. Try open, close, keep, forget left, forget right or quit."
                );
                continue;
            }
        };
        if commands.send(command).is_err() {
            return;
        }
    }
}

async fn pair(edge: Option<Edge>, profile: ProfileArgs) -> Result<()> {
    let store = Store::default_location()?;
    let me = apply_profile(&store, profile)?;
    let my_id = store.secret_key()?.public();
    println!("Contacting the pairing server…");
    let seated = app::seated(&store.load_config()?);
    let friend = pairing::host(&me, my_id, edge, &seated, |code| {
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
    let seated = app::seated(&store.load_config()?);
    let friend = pairing::join(code, &me, my_id, &seated).await?;
    finish_pairing(&store, friend)
}

fn apply_profile(store: &Store, args: ProfileArgs) -> Result<Profile> {
    let config = store.update(|c| {
        if let Some(name) = args.name {
            c.me.name = pokey::config::tidy_name(&name);
        }
        if let Some(color) = args.color {
            c.me.color = color;
        }
    })?;
    Ok(config.me)
}

fn finish_pairing(store: &Store, friend: pokey::config::Friend) -> Result<()> {
    let message = match friend.edge {
        Some(edge) => format!("Paired with {}. They sit on your {edge} side.", friend.name),
        None => format!("Paired with {}. They're on your friends list.", friend.name),
    };
    if let Some(edge) = friend.edge
        && let Some(old) = store
            .load_config()?
            .friend_on(edge)
            .filter(|old| old.id != friend.id)
    {
        info!("{} moves off your {edge} side to make room", old.name);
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
    if config.friends.is_empty() {
        println!("Friends:    not paired");
    }
    for f in &config.friends {
        let seat = match f.edge {
            Some(edge) => format!("on your {edge} side"),
            None => "on your friends list".into(),
        };
        println!(
            "Friend:     {} ({}), {seat}\n            {}",
            f.name, f.color, f.id
        );
    }
    if let Some(party) = &config.party {
        let names: Vec<&str> = party.members.iter().map(|m| m.name.as_str()).collect();
        println!("Party:      {} (code {})", names.join(", "), party.code());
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
