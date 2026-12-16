//! Auto-update from Pokey's GitHub releases.
//!
//! Pokey asks which release is the latest, downloads the binary for this
//! system, checks it against the release's `.sha256` file, and swaps it in
//! for the running one. The caller restarts Pokey when nothing is going on.
//! Downloads use `curl`, which Linux desktops and Windows 10+ ship.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

const REPO: &str = "randomdevtom/pokey";

/// This Pokey's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// The release asset for this system.
fn asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("pokey-linux-x86_64"),
        ("linux", "aarch64") => Some("pokey-linux-aarch64"),
        ("windows", "x86_64") => Some("pokey-windows-x86_64.exe"),
        ("macos", "aarch64") => Some("pokey-macos-aarch64"),
        ("macos", "x86_64") => Some("pokey-macos-x86_64"),
        _ => None,
    }
}

/// The binary an update would replace, or why there is none.
pub fn target() -> Result<PathBuf> {
    if cfg!(debug_assertions) {
        bail!("development builds don't update themselves");
    }
    asset().context("no Pokey releases are built for this system")?;
    let exe = std::env::current_exe().context("cannot tell where Pokey is installed")?;
    let exe = installed_path(exe);
    let exe = exe.canonicalize().unwrap_or(exe);
    if exe.components().any(|c| c.as_os_str() == "target") {
        bail!("Pokey runs from a build directory; it won't replace itself there");
    }
    Ok(exe)
}

/// Where Pokey is installed, from where this one runs: once its file has
/// been replaced (an update), Linux names the running one `pokey (deleted)`,
/// which is no file to update or start again.
fn installed_path(exe: PathBuf) -> PathBuf {
    match exe
        .to_str()
        .and_then(|path| path.strip_suffix(" (deleted)"))
    {
        Some(path) => PathBuf::from(path),
        None => exe,
    }
}

fn curl() -> Command {
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--retry",
        "2",
        "--max-time",
        "300",
        "--user-agent",
        "pokey-updater",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn run(mut command: Command) -> Result<Vec<u8>> {
    let output = command
        .output()
        .context("cannot run curl to check for updates")?;
    if !output.status.success() {
        bail!(
            "download failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// The latest release's version, like `0.3.0`.
pub fn latest() -> Result<String> {
    // github.com/<repo>/releases/latest redirects to .../releases/tag/v<version>.
    let mut command = curl();
    // Headers only: cheap enough to ask every few minutes.
    command.args([
        "--head",
        "--output",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
        "--write-out",
        "%{url_effective}",
        &format!("https://github.com/{REPO}/releases/latest"),
    ]);
    let url = String::from_utf8(run(command)?).context("odd answer from GitHub")?;
    let tag = url.trim().rsplit('/').next().unwrap_or_default();
    let version = tag.strip_prefix('v').unwrap_or(tag);
    parse(version).with_context(|| format!("no release version in {url}"))?;
    Ok(version.to_string())
}

/// `major.minor.patch`, ignoring anything after a `-`.
fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split('-').next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let parsed = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(parsed)
}

/// Whether `candidate` is a later version than `current`.
pub fn newer(candidate: &str, current: &str) -> bool {
    // A test version comes before its release: 0.10.0-test.1 < 0.10.0.
    let rank = |v: &str| parse(v).map(|core| (core, !v.contains('-')));
    match (rank(candidate), rank(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// The newest test version (a GitHub pre-release, which auto-update never
/// installs), like "0.10.0-test.1".
pub fn latest_test() -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
        prerelease: bool,
        draft: bool,
    }
    let mut command = curl();
    command.arg(format!(
        "https://api.github.com/repos/{REPO}/releases?per_page=30"
    ));
    let releases: Vec<Release> =
        serde_json::from_slice(&run(command)?).context("odd answer from GitHub")?;
    let tag = releases
        .into_iter()
        .find(|r| r.prerelease && !r.draft)
        .map(|r| r.tag_name)
        .context("there is no test version right now")?;
    let version = tag.strip_prefix('v').unwrap_or(&tag).to_owned();
    parse(&version).with_context(|| format!("no version in the tag {tag}"))?;
    Ok(version)
}

/// Installs the newest test version, unless it is the one running.
pub fn install_test() -> Result<Option<String>> {
    target()?;
    let version = latest_test()?;
    if version == CURRENT {
        return Ok(None);
    }
    install(&version)?;
    Ok(Some(version))
}

/// Downloads `version`, checks it, and puts it in place of the running
/// binary (which keeps running until restarted).
pub fn install(version: &str) -> Result<()> {
    let exe = target()?;
    let asset = asset().context("no Pokey releases are built for this system")?;
    let dir = exe.parent().context("Pokey's folder")?;
    let url = format!("https://github.com/{REPO}/releases/download/v{version}/{asset}");

    let mut sums = curl();
    sums.arg(format!("{url}.sha256"));
    let sums = String::from_utf8(run(sums)?).context("odd checksum file")?;
    let expected = sums
        .split_whitespace()
        .next()
        .context("empty checksum file")?
        .to_ascii_lowercase();

    let download = dir.join(".pokey.update");
    let mut get = curl();
    get.arg("--output").arg(&download).arg(&url);
    if let Err(e) = run(get) {
        let _ = std::fs::remove_file(&download);
        return Err(e);
    }
    let actual = sha256_hex(&std::fs::read(&download)?);
    if actual != expected {
        let _ = std::fs::remove_file(&download);
        bail!("the downloaded Pokey {version} does not match its checksum; not installing it");
    }
    swap(&exe, &download)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(unix)]
fn swap(exe: &Path, new: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755))?;
    // Renaming over a running binary is fine: it keeps running from the old file.
    std::fs::rename(new, exe).context("cannot replace the Pokey binary")?;
    #[cfg(target_os = "macos")]
    resign_app(exe);
    Ok(())
}

/// Signs Pokey.app again around its new binary, as the installer did: with
/// this Mac's own Pokey certificate when there is one (so macOS keeps the
/// permissions it gave), else ad hoc.
#[cfg(target_os = "macos")]
fn resign_app(exe: &Path) {
    let Some(app) = exe
        .ancestors()
        .find(|dir| dir.extension().is_some_and(|e| e == "app"))
    else {
        return;
    };
    // The installer's own keychain for Pokey's certificate, and its password.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let keychain = home.join("Library/Keychains/pokey-signing.keychain-db");
    let password = std::fs::read_to_string(
        home.join("Library/Application Support/pokey/signing-keychain-password"),
    )
    .map(|p| p.trim().to_owned());
    if let Ok(password) = &password {
        let _ = Command::new("security")
            .args(["unlock-keychain", "-p", password])
            .arg(&keychain)
            .output();
        search_keychain(&keychain);
    }
    // A keychain prompt nobody answers must not hold the update up.
    let sign = |identity: &str| {
        let mut codesign = Command::new("codesign");
        codesign.arg("--force");
        if identity != "-" {
            codesign.arg("--keychain").arg(&keychain);
        }
        let Ok(mut child) = codesign
            .args(["--sign", identity])
            .arg(app)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return false;
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    };
    if password.is_ok() && sign("Pokey Local Signing") {
        return;
    }
    tracing::warn!("no Pokey certificate to sign with: macOS may ask for permissions again");
    if !sign("-") {
        tracing::warn!("could not sign {} again", app.display());
    }
}

/// codesign finds an identity only in a keychain on the user's search list,
/// even when given `--keychain` ("no identity found"): puts Pokey's keychain
/// on it, after the ones already there.
#[cfg(target_os = "macos")]
fn search_keychain(keychain: &Path) {
    let Ok(out) = Command::new("security")
        .args(["list-keychains", "-d", "user"])
        .output()
    else {
        return;
    };
    let mut list: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().trim_matches('"').to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    let ours = keychain.to_string_lossy().into_owned();
    if list.contains(&ours) {
        return;
    }
    list.push(ours);
    let _ = Command::new("security")
        .args(["list-keychains", "-d", "user", "-s"])
        .args(&list)
        .output();
}

#[cfg(windows)]
fn swap(exe: &Path, new: &Path) -> Result<()> {
    // A running .exe can't be overwritten, but it can be renamed out of the way.
    let old = old_exe(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).context("cannot move the running Pokey aside")?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).context("cannot put the new Pokey in place");
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn swap(_exe: &Path, _new: &Path) -> Result<()> {
    bail!("updating is not supported on this system")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn old_exe(exe: &Path) -> PathBuf {
    exe.with_extension("exe.old")
}

/// Removes what an earlier update left behind.
pub fn clean_up() {
    let Ok(exe) = target() else { return };
    if let Some(dir) = exe.parent() {
        let _ = std::fs::remove_file(dir.join(".pokey.update"));
    }
    if cfg!(windows) {
        let _ = std::fs::remove_file(old_exe(&exe));
    }
    // An older Pokey updated `pokey (deleted)` in place of itself, then kept
    // starting that one again: it's no Pokey anyone wants.
    if let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) {
        let stray = dir.join(format!("{} (deleted)", name.to_string_lossy()));
        if stray.is_file() && std::fs::remove_file(&stray).is_ok() {
            tracing::info!("removed {}, left by an older update", stray.display());
        }
    }
}

/// Installs the latest release if it is newer. `Some(version)` when it did.
pub fn check_and_install() -> Result<Option<String>> {
    target()?;
    let latest = latest()?;
    if !newer(&latest, CURRENT) {
        return Ok(None);
    }
    install(&latest)?;
    Ok(Some(latest))
}

/// Starts the (updated) Pokey again with `args`; it waits for this one to quit.
pub fn relaunch(args: &[String]) -> Result<()> {
    // On Linux, current_exe of a replaced binary ends in " (deleted)".
    let exe = target().unwrap_or(installed_path(std::env::current_exe()?));
    let mut command = Command::new(exe);
    command.args(args).arg("--replace");
    command.spawn().context("cannot start the updated Pokey")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_binary_is_updated_where_it_was_installed() {
        assert_eq!(
            installed_path(PathBuf::from("/home/sam/.local/bin/pokey (deleted)")),
            PathBuf::from("/home/sam/.local/bin/pokey")
        );
        assert_eq!(
            installed_path(PathBuf::from("/home/sam/.local/bin/pokey")),
            PathBuf::from("/home/sam/.local/bin/pokey")
        );
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("1.0.0", "0.3.0"));
        assert!(!newer("0.3.0", "0.3.0"));
        assert!(!newer("0.2.9", "0.3.0"));
        assert!(!newer("garbage", "0.3.0"));
        assert!(
            newer("0.10.0", "0.10.0-test.1"),
            "the release replaces its test"
        );
        assert!(!newer("0.10.0-test.1", "0.10.0"));
        assert!(newer("0.10.0-test.1", "0.9.2"));
        assert!(!newer("0.10.0-test.1", "0.10.0-test.1"));
        assert_eq!(parse("0.3.0-rc1"), Some((0, 3, 0)));
        assert_eq!(parse("0.3"), None);
    }

    #[test]
    fn checksum_is_lowercase_hex() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
