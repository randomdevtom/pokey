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
    use std::process::{Command, Stdio};

    use anyhow::{Result, bail};

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    fn reg(args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("reg.exe")
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
    }

    pub fn enabled() -> bool {
        reg(&["query", KEY, "/v", "Pokey"]).is_ok_and(|s| s.success())
    }

    pub fn set(on: bool) -> Result<()> {
        let status = if on {
            let exe = super::installed()?;
            reg(&[
                "add",
                KEY,
                "/v",
                "Pokey",
                "/t",
                "REG_SZ",
                "/d",
                &super::command_line(&exe),
                "/f",
            ])?
        } else {
            if !enabled() {
                return Ok(());
            }
            reg(&["delete", KEY, "/v", "Pokey", "/f"])?
        };
        if !status.success() {
            bail!("Windows refused to change the login programs");
        }
        Ok(())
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
