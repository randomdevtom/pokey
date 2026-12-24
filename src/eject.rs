//! Pokey's keys: Ctrl+Alt+Q flicks a visitor off your screen, Ctrl+Alt+S
//! lends the focused window to your friend.
//!
//! While you visit, your keyboard is captured and the visiting side sees the
//! key itself. At home the key has to reach Pokey from outside:
//! - Hyprland: Pokey binds it to `pokey flick`, which tells the running
//!   Pokey through a local socket.
//! - Windows: a system-wide hotkey.
//!
//! `pokey flick`, `lend`, `door`, `send`, `bring-back` and a second `pokey`
//! (which asks for the window) reach the running Pokey through a local
//! socket on Linux and a per-user named pipe on Windows.

use std::path::PathBuf;

use anyhow::Result;
use tokio::sync::mpsc;
#[cfg(any(target_os = "linux", windows))]
use tracing::info;
use tracing::{debug, warn};

use crate::{app::Command, config::Edge};

/// Pokey's keys: Hyprland modifiers and key, description (shown in
/// Hyprland's bind list and used to find the bind again), and the `pokey`
/// subcommand they run.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const KEYS: [((&str, &str), &str, &str); 3] = [
    (("CTRL ALT", "Q"), "Pokey: flick your visitor out", "flick"),
    (
        ("CTRL ALT", "S"),
        "Pokey: lend this window to your friend",
        "lend",
    ),
    (
        ("CTRL ALT", "G"),
        "Pokey: pull your gun (battle mode)",
        "gun",
    ),
];

/// The running Pokey's command socket.
/// `POKEY_SOCKET` overrides it (tests, a second Pokey).
pub fn socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("POKEY_SOCKET") {
        return PathBuf::from(path);
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("pokey.sock")
}

/// Asks the running Pokey to flick its visitor out (`pokey flick`).
pub fn send_flick() -> Result<()> {
    send("flick")
}

/// Asks the running Pokey to lend the focused window (`pokey lend`).
pub fn send_lend(edge: Option<Edge>) -> Result<()> {
    send(match edge {
        Some(Edge::Left) => "lend left",
        Some(Edge::Right) => "lend right",
        _ => "lend",
    })
}

/// Asks the running Pokey to open or close the door (`pokey door`).
pub fn send_door(open: bool) -> Result<()> {
    send(if open { "door open" } else { "door close" })
}

/// Asks the running Pokey to bring lent windows home (`pokey bring-back`).
pub fn send_bring_back() -> Result<()> {
    send("bring-back")
}

/// Sends one command line to the running Pokey.
/// Asks the running Pokey to offer a file (`pokey send`).
pub fn send_file(path: &std::path::Path, edge: Option<Edge>) -> Result<()> {
    let path = std::path::absolute(path)?;
    anyhow::ensure!(path.is_file(), "{} is not a file", path.display());
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("the file's path is not valid text"))?;
    anyhow::ensure!(
        !path.contains('\n'),
        "the file's path has a line break in it"
    );
    let side = match edge {
        Some(Edge::Left) => "left",
        Some(Edge::Right) => "right",
        _ => "any",
    };
    send(&format!("send {side} {path}"))
}

/// One command line from `pokey <command>` (the socket, or the pipe on
/// Windows).
fn handle_line(
    line: &str,
    commands: &mpsc::UnboundedSender<Command>,
    open_window: &mpsc::UnboundedSender<()>,
) {
    let command = match line.trim() {
        "flick" => {
            debug!("eject key pressed");
            Command::Flick
        }
        "lend" => {
            debug!("lend key pressed");
            Command::Lend(None)
        }
        "lend left" => Command::Lend(Some(Edge::Left)),
        "lend right" => Command::Lend(Some(Edge::Right)),
        "door open" => Command::SetDoor(true),
        "door close" => Command::SetDoor(false),
        "bring-back" => Command::ReturnLent,
        "gun" => Command::Gun,
        "trigger down" => Command::Trigger(true),
        "trigger up" => Command::Trigger(false),
        "logs" => Command::FetchLogs,
        "party start" => Command::StartParty,
        "party leave" => Command::LeaveParty,
        "go left" => Command::GoIn(Edge::Left),
        "go right" => Command::GoIn(Edge::Right),
        "go top" => Command::GoIn(Edge::Top),
        "go bottom" => Command::GoIn(Edge::Bottom),
        "show" => {
            let _ = open_window.send(());
            return;
        }
        other if other.starts_with("party join ") => {
            Command::JoinPartyCode(other["party join ".len()..].trim().to_string())
        }
        other => match parse_send(other) {
            Some(command) => command,
            None => {
                debug!("unknown command: {other:?}");
                return;
            }
        },
    };
    let _ = commands.send(command);
}

/// `send <left|right|any> <path>` from the socket.
fn parse_send(line: &str) -> Option<Command> {
    let rest = line.strip_prefix("send ")?;
    let (side, path) = rest.split_once(' ')?;
    let to = match side {
        "left" => Some(crate::app::FileTo::Side(Edge::Left)),
        "right" => Some(crate::app::FileTo::Side(Edge::Right)),
        "any" => None,
        _ => return None,
    };
    Some(Command::SendFile {
        path: path.into(),
        to,
    })
}

pub fn send(command: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;

        use anyhow::Context;
        let mut stream = std::os::unix::net::UnixStream::connect(socket_path())
            .context("Pokey is not running")?;
        stream.write_all(format!("{command}\n").as_bytes())?;
        Ok(())
    }
    #[cfg(windows)]
    {
        platform::send_to(&platform::pipe_name(), command)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
        anyhow::bail!("on this system, use the keys instead (Ctrl+Alt+Q, Ctrl+Alt+S)")
    }
}

/// Makes Ctrl+Alt+Q reach Pokey as [`Command::Flick`], for as long as the
/// returned guard lives.
/// `open_window`: where `pokey` started a second time asks for the window.
pub fn install(
    commands: mpsc::UnboundedSender<Command>,
    open_window: mpsc::UnboundedSender<()>,
) -> Option<Guard> {
    match platform::install(commands, open_window) {
        Ok(guard) => Some(guard),
        Err(e) => {
            warn!("Ctrl+Alt+Q will not flick visitors out: {e:#}");
            None
        }
    }
}

pub use platform::Guard;
#[cfg(target_os = "linux")]
pub(crate) use platform::shell_quote;

#[cfg(unix)]
mod platform {
    use std::path::PathBuf;

    use anyhow::{Context, Result};
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        net::UnixListener,
        sync::mpsc,
    };

    use super::*;

    /// How long a client may take to say its command.
    const LINE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

    /// Removes the socket (and the Hyprland bind) when dropped.
    pub struct Guard {
        path: PathBuf,
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        bound: bool,
        _task: crate::link::AbortOnDrop<()>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            #[cfg(target_os = "linux")]
            if self.bound {
                if let Ok(sway) = crate::desktop::sway::Sway::connect() {
                    for (keys, _, _) in KEYS {
                        let _ = sway.unbind(keys);
                    }
                } else if let Ok(hyprland) = crate::desktop::hyprland::Hyprland::connect() {
                    for (keys, _, _) in KEYS {
                        let _ = hyprland.unbind(keys);
                    }
                }
            }
        }
    }

    pub fn install(
        commands: mpsc::UnboundedSender<Command>,
        open_window: mpsc::UnboundedSender<()>,
    ) -> Result<Guard> {
        let path = socket_path();
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            anyhow::bail!("another Pokey already listens on {}", path.display());
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("cannot listen on {}", path.display()))?;
        #[cfg(target_os = "macos")]
        let keys = commands.clone();
        let task = tokio::spawn(async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        // Out of files, say: the keys must work again after.
                        warn!("a `pokey` command didn't get through: {e}");
                        tokio::time::sleep(LINE_WAIT).await;
                        continue;
                    }
                };
                // One at a time, so a press comes before its release; but a
                // client that says nothing doesn't hold up the keys.
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                let read = tokio::time::timeout(LINE_WAIT, reader.read_line(&mut line)).await;
                if matches!(read, Ok(Ok(_))) {
                    handle_line(&line, &commands, &open_window);
                }
            }
        });
        // A Pokey on its own socket (tests, a second Pokey) leaves the keys
        // to the main one: binding them would point them at itself, and
        // unbinding on quit would leave the main one without them.
        let main = std::env::var_os("POKEY_SOCKET").is_none();
        if main {
            crate::visit::range::clean_up();
        }
        let bound = main && bind_hyprland_key();
        #[cfg(target_os = "macos")]
        if std::env::var_os("POKEY_SOCKET").is_none() {
            macos::register(keys);
        }
        Ok(Guard {
            path,
            bound,
            _task: crate::link::AbortOnDrop(task),
        })
    }

    /// Binds Ctrl+Alt+Q in Hyprland; returns whether it did.
    fn bind_hyprland_key() -> bool {
        #[cfg(target_os = "linux")]
        {
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(e) => {
                    warn!("cannot bind Ctrl+Alt+Q: {e}");
                    return false;
                }
            };
            if let Ok(sway) = crate::desktop::sway::Sway::connect() {
                let mut bound = false;
                for (keys, _, subcommand) in KEYS {
                    let command = format!("{} {subcommand}", shell_quote(&exe.to_string_lossy()));
                    match sway.bind(keys, &command) {
                        Ok(()) => bound = true,
                        Err(e) => warn!("cannot bind {} {} in Sway: {e:#}", keys.0, keys.1),
                    }
                }
                return bound;
            }
            let Ok(hyprland) = crate::desktop::hyprland::Hyprland::connect() else {
                return false;
            };
            let mut bound = false;
            for (keys, description, subcommand) in KEYS {
                let command = format!("{} {subcommand}", shell_quote(&exe.to_string_lossy()));
                match hyprland.bind(keys, description, &command) {
                    Ok(()) => bound = true,
                    Err(e) => warn!("cannot bind {} {} in Hyprland: {e:#}", keys.0, keys.1),
                }
            }
            if bound {
                info!("Ctrl+Alt+Q flicks visitors out, Ctrl+Alt+S lends a window");
            }
            bound
        }
        #[cfg(not(target_os = "linux"))]
        false
    }

    #[cfg(target_os = "macos")]
    mod macos {
        //! Ctrl+Option+Q and Ctrl+Option+S as system-wide hotkeys (Carbon,
        //! through `global-hotkey`). They need the app's event loop on the
        //! main thread, which iced runs: without the window (`--headless`)
        //! they never fire.

        use dispatch2::DispatchQueue;
        use global_hotkey::{
            GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
            hotkey::{Code, HotKey, Modifiers},
        };
        use tokio::sync::mpsc;
        use tracing::{debug, info, warn};

        use crate::app::Command;

        thread_local! {
            /// Kept for as long as Pokey runs (main thread).
            static MANAGER: std::cell::RefCell<Option<GlobalHotKeyManager>> =
                const { std::cell::RefCell::new(None) };
        }

        pub fn register(commands: mpsc::UnboundedSender<Command>) {
            let mods = Some(Modifiers::CONTROL | Modifiers::ALT);
            let flick = HotKey::new(mods, Code::KeyQ);
            let lend = HotKey::new(mods, Code::KeyS);
            let (flick_id, lend_id) = (flick.id(), lend.id());
            GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
                if event.state != HotKeyState::Pressed {
                    return;
                }
                let command = if event.id == flick_id {
                    Command::Flick
                } else if event.id == lend_id {
                    Command::Lend(None)
                } else {
                    return;
                };
                debug!(?command, "hotkey pressed");
                let _ = commands.send(command);
            }));
            DispatchQueue::main().exec_async(move || {
                let manager = match GlobalHotKeyManager::new() {
                    Ok(manager) => manager,
                    Err(e) => {
                        warn!("no Ctrl+Option+Q: {e}");
                        return;
                    }
                };
                match manager.register(flick) {
                    Ok(()) => info!("Ctrl+Option+Q flicks visitors out"),
                    Err(e) => warn!("Ctrl+Option+Q is taken: {e}"),
                }
                // Lending is optional: Ctrl+Option+S may be taken.
                if let Err(e) = manager.register(lend) {
                    warn!("Ctrl+Option+S is taken: {e}");
                }
                MANAGER.set(Some(manager));
            });
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn shell_quote(text: &str) -> String {
        if text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
        {
            text.to_string()
        } else {
            format!("'{}'", text.replace('\'', r"'\''"))
        }
    }
}

#[cfg(windows)]
mod platform {
    use anyhow::Result;
    use tokio::sync::mpsc;
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey},
        WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY},
    };

    use super::*;

    /// The hotkeys live as long as Pokey (their thread is never stopped);
    /// the pipe as long as this.
    pub struct Guard {
        _pipe: Option<crate::link::AbortOnDrop<()>>,
    }

    /// The pipe `pokey <command>` talks to, one per user. `POKEY_SOCKET`
    /// (a pipe name) overrides it.
    pub fn pipe_name() -> String {
        if let Some(name) = std::env::var_os("POKEY_SOCKET") {
            return name.to_string_lossy().into_owned();
        }
        let user = std::env::var("USERNAME").unwrap_or_default();
        let user: String = user
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        format!(r"\\.\pipe\pokey-{user}")
    }

    /// Sends one command line to the Pokey listening on `name`.
    pub fn send_to(name: &str, command: &str) -> Result<()> {
        use std::io::Write;

        use anyhow::Context;
        // ERROR_PIPE_BUSY: between two clients the server is still making
        // the next instance; it's there in a moment.
        const PIPE_BUSY: i32 = 231;
        let mut tries = 0;
        let mut pipe = loop {
            match std::fs::OpenOptions::new().write(true).open(name) {
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && tries < 100 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => break other.context("Pokey is not running")?,
            }
        };
        pipe.write_all(format!("{command}\n").as_bytes())?;
        Ok(())
    }

    /// Listens on `name` for command lines until dropped.
    pub fn serve(
        name: &str,
        commands: mpsc::UnboundedSender<Command>,
        open_window: mpsc::UnboundedSender<()>,
    ) -> Result<crate::link::AbortOnDrop<()>> {
        use tokio::{
            io::{AsyncBufReadExt, BufReader},
            net::windows::named_pipe::ServerOptions,
        };
        let name = name.to_string();
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)?;
        let task = tokio::spawn(async move {
            loop {
                if let Err(e) = server.connect().await {
                    // A client that left at once: listen for the next one.
                    debug!("a `pokey` command didn't get through: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    match ServerOptions::new().create(&name) {
                        Ok(next) => server = next,
                        Err(e) => warn!("cannot renew the command pipe: {e}"),
                    }
                    continue;
                }
                // The next one waits for the next client while this is read.
                let next = match ServerOptions::new().create(&name) {
                    Ok(next) => next,
                    Err(e) => {
                        warn!("the command pipe stopped: {e}");
                        break;
                    }
                };
                let client = std::mem::replace(&mut server, next);
                let (commands, open_window) = (commands.clone(), open_window.clone());
                tokio::spawn(async move {
                    let mut line = String::new();
                    if BufReader::new(client).read_line(&mut line).await.is_ok() {
                        handle_line(&line, &commands, &open_window);
                    }
                });
            }
        });
        Ok(crate::link::AbortOnDrop(task))
    }

    pub fn install(
        commands: mpsc::UnboundedSender<Command>,
        open_window: mpsc::UnboundedSender<()>,
    ) -> Result<Guard> {
        let pipe = match serve(&pipe_name(), commands.clone(), open_window) {
            Ok(pipe) => Some(pipe),
            Err(e) => {
                warn!("`pokey` commands won't reach this Pokey: {e}");
                None
            }
        };
        let (ready_tx, ready) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("pokey-hotkey".into())
            .spawn(move || {
                // SAFETY: registers a thread hotkey and pumps this thread's
                // messages; no pointers outlive the calls.
                unsafe {
                    let ok = RegisterHotKey(
                        std::ptr::null_mut(),
                        1,
                        MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                        'Q' as u32,
                    ) != 0;
                    // Lending and the gun are optional: their keys may be taken.
                    RegisterHotKey(
                        std::ptr::null_mut(),
                        2,
                        MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                        'S' as u32,
                    );
                    RegisterHotKey(
                        std::ptr::null_mut(),
                        3,
                        MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                        'G' as u32,
                    );
                    let _ = ready_tx.send(ok);
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        if msg.message == WM_HOTKEY {
                            let command = match msg.wParam {
                                2 => Command::Lend(None),
                                3 => Command::Gun,
                                _ => Command::Flick,
                            };
                            debug!(?command, "hotkey pressed");
                            let _ = commands.send(command);
                        }
                    }
                }
            })?;
        match ready.recv() {
            Ok(true) => info!("Ctrl+Alt+Q flicks visitors out"),
            _ => warn!("Ctrl+Alt+Q is taken by another program"),
        }
        Ok(Guard { _pipe: pipe })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn commands_come_through_the_pipe() {
            let name = format!(r"\\.\pipe\pokey-test-{}", std::process::id());
            let (commands, mut commands_rx) = mpsc::unbounded_channel();
            let (open, mut open_rx) = mpsc::unbounded_channel();
            let _pipe = serve(&name, commands, open).unwrap();
            for line in ["door open", "show", "send left C:\\photo.png"] {
                let name = name.clone();
                tokio::task::spawn_blocking(move || send_to(&name, line))
                    .await
                    .unwrap()
                    .unwrap();
            }
            let within = std::time::Duration::from_secs(5);
            let first = tokio::time::timeout(within, commands_rx.recv())
                .await
                .unwrap();
            assert!(matches!(first, Some(Command::SetDoor(true))), "{first:?}");
            tokio::time::timeout(within, open_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let file = tokio::time::timeout(within, commands_rx.recv())
                .await
                .unwrap();
            assert!(
                matches!(
                    &file,
                    Some(Command::SendFile {
                        to: Some(crate::app::FileTo::Side(Edge::Left)),
                        ..
                    })
                ),
                "{file:?}"
            );
            // A second Pokey can't take the same pipe.
            let (c2, _) = mpsc::unbounded_channel();
            let (o2, _) = mpsc::unbounded_channel();
            assert!(serve(&name, c2, o2).is_err());
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::*;
    pub struct Guard;
    pub fn install(
        _: mpsc::UnboundedSender<Command>,
        _: mpsc::UnboundedSender<()>,
    ) -> Result<Guard> {
        anyhow::bail!("not supported on this system")
    }
}
