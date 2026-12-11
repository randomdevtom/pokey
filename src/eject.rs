//! The owner's eject key, Ctrl+Alt+Q: flicks a visitor off your screen.
//!
//! While you visit, your keyboard is captured and the visiting side sees the
//! key itself. At home the key has to reach Pokey from outside:
//! - Hyprland: Pokey binds it to `pokey flick`, which tells the running
//!   Pokey through a local socket.
//! - Windows: a system-wide hotkey.

use std::path::PathBuf;

use anyhow::Result;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::app::Command;

/// Shown in Hyprland's bind list (and used to find the bind again).
pub const BIND_DESCRIPTION: &str = "Pokey: flick your visitor out";

/// The running Pokey's command socket.
pub fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("pokey.sock")
}

/// Asks the running Pokey to flick its visitor out (`pokey flick`).
pub fn send_flick() -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;

        use anyhow::Context;
        let mut stream = std::os::unix::net::UnixStream::connect(socket_path())
            .context("Pokey is not running")?;
        stream.write_all(b"flick\n")?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("on this system, press Ctrl+Alt+Q instead")
    }
}

/// Makes Ctrl+Alt+Q reach Pokey as [`Command::Flick`], for as long as the
/// returned guard lives.
pub fn install(commands: mpsc::UnboundedSender<Command>) -> Option<Guard> {
    match platform::install(commands) {
        Ok(guard) => Some(guard),
        Err(e) => {
            warn!("Ctrl+Alt+Q will not flick visitors out: {e:#}");
            None
        }
    }
}

pub use platform::Guard;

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

    /// Removes the socket (and the Hyprland bind) when dropped.
    pub struct Guard {
        path: PathBuf,
        bound: bool,
        _task: crate::link::AbortOnDrop<()>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            #[cfg(target_os = "linux")]
            if self.bound
                && let Ok(hyprland) = crate::desktop::hyprland::Hyprland::connect()
            {
                let _ = hyprland.unbind(KEYS);
            }
        }
    }

    #[cfg(target_os = "linux")]
    const KEYS: (&str, &str) = ("CTRL ALT", "Q");

    pub fn install(commands: mpsc::UnboundedSender<Command>) -> Result<Guard> {
        let path = socket_path();
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            anyhow::bail!("another Pokey already listens on {}", path.display());
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("cannot listen on {}", path.display()))?;
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).await.is_ok() {
                    match line.trim() {
                        "flick" => {
                            debug!("eject key pressed");
                            let _ = commands.send(Command::Flick);
                        }
                        other => debug!("unknown command on the socket: {other:?}"),
                    }
                }
            }
        });
        let bound = bind_hyprland_key();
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
            let Ok(hyprland) = crate::desktop::hyprland::Hyprland::connect() else {
                return false;
            };
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(e) => {
                    warn!("cannot bind Ctrl+Alt+Q: {e}");
                    return false;
                }
            };
            let command = format!("{} flick", shell_quote(&exe.to_string_lossy()));
            match hyprland.bind(KEYS, BIND_DESCRIPTION, &command) {
                Ok(()) => {
                    info!("Ctrl+Alt+Q flicks visitors out");
                    true
                }
                Err(e) => {
                    warn!("cannot bind Ctrl+Alt+Q in Hyprland: {e:#}");
                    false
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn shell_quote(text: &str) -> String {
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

    /// The hotkey lives as long as Pokey (its thread is never stopped).
    pub struct Guard;

    pub fn install(commands: mpsc::UnboundedSender<Command>) -> Result<Guard> {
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
                    let _ = ready_tx.send(ok);
                    if !ok {
                        return;
                    }
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        if msg.message == WM_HOTKEY {
                            debug!("eject key pressed");
                            let _ = commands.send(Command::Flick);
                        }
                    }
                }
            })?;
        match ready.recv() {
            Ok(true) => {
                info!("Ctrl+Alt+Q flicks visitors out");
                Ok(Guard)
            }
            _ => anyhow::bail!("Ctrl+Alt+Q is taken by another program"),
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::*;
    pub struct Guard;
    pub fn install(_: mpsc::UnboundedSender<Command>) -> Result<Guard> {
        anyhow::bail!("not supported on this system")
    }
}
