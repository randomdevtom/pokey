//! Starting Pokey when you log in, hidden in the tray: with **Keep door
//! open**, the row stays connected without anyone opening Pokey.
//!
//! - Linux: `~/.config/autostart/pokey.desktop`, which GNOME, KDE, Xfce and
//!   sessions started by uwsm run. Plain Hyprland doesn't: there it's a
//!   line in your config (Pokey doesn't edit it for you).
//! - Windows: the `Run` key under `HKEY_CURRENT_USER`.
//! - macOS: a launch agent in `~/Library/LaunchAgents`.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// Only installed Pokeys start at login (not development builds).
fn installed() -> Result<PathBuf> {
    crate::update::target().context("only an installed Pokey can start at login")
}

/// What Pokey runs at login.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn command_line(exe: &std::path::Path) -> String {
    format!("\"{}\" --hidden", plain_path(&exe.display().to_string()))
}

/// `C:\...` rather than the `\\?\C:\...` that canonicalizing gives on
/// Windows, which not every launcher takes.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn plain_path(path: &str) -> &str {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_launch_agent_starts_pokey_hidden() {
        let plist = super::launch_agent(std::path::Path::new("/Users/sam/bin/R&D/pokey"));
        assert!(
            plist.contains("<string>/Users/sam/bin/R&amp;D/pokey</string>"),
            "{plist}"
        );
        assert!(plist.contains("<string>--hidden</string>"), "{plist}");
        assert!(
            plist.contains("<key>RunAtLoad</key>\n    <true/>"),
            "{plist}"
        );
    }

    #[test]
    fn verbatim_windows_paths_are_made_plain() {
        assert_eq!(
            super::plain_path(r"\\?\C:\Users\sam\pokey.exe"),
            r"C:\Users\sam\pokey.exe"
        );
        assert_eq!(super::plain_path(r"\\?\UNC\server\x"), r"\\?\UNC\server\x");
        assert_eq!(
            super::plain_path("/home/sam/.local/bin/pokey"),
            "/home/sam/.local/bin/pokey"
        );
    }
}

/// A note to show next to the setting, if it may not do what it says here.
pub fn note() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return Some(
            "On Hyprland this works if your session starts apps from ~/.config/autostart (uwsm does). Otherwise start \"pokey \u{2011}\u{2011}hidden\" from your Hyprland config.",
        );
    }
    None
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;

    use anyhow::{Context, Result};

    fn file() -> Result<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .context("no home folder")?;
        Ok(config.join("autostart").join("pokey.desktop"))
    }

    pub fn enabled() -> bool {
        file().is_ok_and(|f| f.exists())
    }

    pub fn set(on: bool) -> Result<()> {
        let exe = if on { Some(super::installed()?) } else { None };
        set_in(&file()?, exe.as_deref())
    }

    /// Writes (`exe`: the Pokey to start) or removes the entry at `file`.
    pub fn set_in(file: &std::path::Path, exe: Option<&std::path::Path>) -> Result<()> {
        let Some(exe) = exe else {
            return match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(e).with_context(|| format!("cannot remove {}", file.display()))
                }
                _ => Ok(()),
            };
        };
        let entry = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Pokey\n\
             Comment=Friends in a row, one shared desktop\n\
             Exec={}\n\
             Icon=pokey\n\
             Terminal=false\n\
             NoDisplay=true\n\
             X-GNOME-Autostart-enabled=true\n",
            super::command_line(exe)
        );
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        std::fs::write(file, entry).with_context(|| format!("cannot write {}", file.display()))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_entry_starts_pokey_hidden_and_goes_away_again() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("autostart").join("pokey.desktop");
            let exe = std::path::Path::new("/home/sam/.local/bin/pokey");
            super::set_in(&file, Some(exe)).unwrap();
            let entry = std::fs::read_to_string(&file).unwrap();
            assert!(entry.starts_with("[Desktop Entry]\n"), "{entry}");
            assert!(
                entry.contains("\nExec=\"/home/sam/.local/bin/pokey\" --hidden\n"),
                "{entry}"
            );
            super::set_in(&file, None).unwrap();
            assert!(!file.exists());
            // Turning off what is already off is fine.
            super::set_in(&file, None).unwrap();
        }
    }
}

#[cfg(windows)]
mod platform {
    use anyhow::{Result, bail};
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
            RegSetKeyValueW,
        },
    };

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "Pokey";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// What Windows runs for Pokey at login, if anything.
    fn current() -> Option<String> {
        let (key, name) = (wide(KEY), wide(NAME));
        let mut buffer = vec![0u16; 2048];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the strings end in 0 and `bytes` is the buffer's size.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        buffer.truncate((bytes as usize / 2).saturating_sub(1));
        Some(String::from_utf16_lossy(&buffer))
    }

    pub fn enabled() -> bool {
        current().is_some()
    }

    fn write(command: &str) -> Result<()> {
        let (key, name, value) = (wide(KEY), wide(NAME), wide(command));
        // SAFETY: as above; the value's size counts its ending 0.
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        if status != ERROR_SUCCESS {
            bail!("Windows refused to change the login programs (error {status})");
        }
        Ok(())
    }

    pub fn set(on: bool) -> Result<()> {
        if on {
            let command = super::command_line(&super::installed()?);
            write(&command)?;
            tracing::info!(command, "Pokey starts at login");
            return Ok(());
        }
        let (key, name) = (wide(KEY), wide(NAME));
        // SAFETY: as above.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            bail!("Windows refused to change the login programs (error {status})");
        }
        Ok(())
    }

    /// Points the login entry at this Pokey again if it names another
    /// program (an older install, or one written in another way).
    pub fn repair() {
        let Some(now) = current() else { return };
        let Ok(exe) = super::installed() else { return };
        let want = super::command_line(&exe);
        if now != want {
            tracing::info!(was = now, now = want, "fixing the login entry");
            if let Err(e) = write(&want) {
                tracing::warn!("{e:#}");
            }
        }
    }
}

/// The macOS launch agent that starts `exe` hidden at login.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn launch_agent(exe: &std::path::Path) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCH_AGENT}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>--hidden</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        escape(&exe.display().to_string())
    )
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const LAUNCH_AGENT: &str = "io.github.randomdevtom.pokey";

#[cfg(target_os = "macos")]
mod platform {
    use std::path::PathBuf;

    use anyhow::{Context, Result};

    fn file() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("no home folder")?;
        Ok(PathBuf::from(home)
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", super::LAUNCH_AGENT)))
    }

    pub fn enabled() -> bool {
        file().is_ok_and(|f| f.exists())
    }

    pub fn set(on: bool) -> Result<()> {
        let file = file()?;
        if !on {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(e).with_context(|| format!("cannot remove {}", file.display()))
                }
                _ => Ok(()),
            };
        }
        let exe = super::installed()?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        std::fs::write(&file, super::launch_agent(&exe))
            .with_context(|| format!("cannot write {}", file.display()))
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod platform {
    use anyhow::{Result, bail};

    pub fn enabled() -> bool {
        false
    }

    pub fn set(_: bool) -> Result<()> {
        bail!("not supported on this system")
    }
}

/// Whether Pokey starts at login now.
pub fn enabled() -> bool {
    platform::enabled()
}

/// Turns starting at login on or off.
pub fn set(on: bool) -> Result<()> {
    platform::set(on)
}

/// At start: points a login entry left by another install at this Pokey.
pub fn repair() {
    #[cfg(windows)]
    platform::repair();
}
