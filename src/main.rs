use anyhow::Result;
use clap::{Parser, Subcommand};
use pokey::{
    app::{self, AppState, Command},
    config::{Color, Edge, Profile, Store},
    fake_friend, link, pairing,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::{mpsc, watch},
};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "Two friends, two computers, one shared desktop.")]
struct Cli {
    /// Run against a simulated friend on this computer instead of the real one.
    #[arg(long)]
    fake_friend: bool,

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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("pokey=info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    match cli.command {
        None => run(cli.fake_friend).await,
        Some(Cmd::Pair { edge, profile }) => pair(edge, profile).await,
        Some(Cmd::Join { code, profile }) => join(&code, profile).await,
        Some(Cmd::Status) => status(),
        Some(Cmd::Forget) => {
            Store::default_location()?.update(|c| c.forget_friend())?;
            println!("Friend forgotten.");
            Ok(())
        }
    }
}

async fn run(fake: bool) -> Result<()> {
    let (endpoint, store, friend_addr, _fake) = if fake {
        let fake = fake_friend::start().await?;
        (
            fake.endpoint.clone(),
            fake.store.clone(),
            Some(fake.friend_addr.clone()),
            Some(fake),
        )
    } else {
        let store = Store::default_location()?;
        let endpoint = link::bind_endpoint(store.secret_key()?).await?;
        (endpoint, store, None, None)
    };

    if store.load_config()?.friend().is_none() {
        println!(
            "Not paired yet. Run `pokey pair` and give your friend the code, or `pokey join <code>`."
        );
    }
    println!("Type `open`, `close`, `keep`, `forget` or `quit`.");

    let (commands, commands_rx) = mpsc::unbounded_channel();
    let (state_tx, state) = watch::channel(AppState::default());

    #[cfg(target_os = "linux")]
    if let Err(e) = pokey::tray::spawn(state.clone(), commands.clone()).await {
        tracing::warn!("no tray icon ({e:#}); use the console commands instead");
    }
    tokio::spawn(console(commands.clone(), state));
    tokio::spawn({
        let commands = commands.clone();
        async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = commands.send(Command::Quit);
            }
        }
    });

    app::run(endpoint.clone(), store, friend_addr, commands_rx, state_tx).await?;
    endpoint.close().await;
    Ok(())
}

/// Door control from the terminal, until there is a settings window (and on
/// platforms without a tray icon yet).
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
