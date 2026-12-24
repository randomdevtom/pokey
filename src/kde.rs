//! KDE Plasma: what Hyprland and Sway tell Pokey over their own sockets,
//! asked of KWin instead.
//!
//! - Where the pointer is: a small KWin script reports every move to
//!   Pokey over D-Bus.
//! - Pictures of the screen: KWin's `ScreenShot2` D-Bus interface, a frame
//!   at a time, with no dialog.
//! - Moving the pointer, clicking and typing: KWin's fake input Wayland
//!   protocol (what KDE Connect uses), with absolute moves.
//!
//! KWin lets an app use the last two only when the app's `.desktop` file
//! asks for them, so Pokey keeps its launcher's `pokey.desktop` asking
//! ([`allow_pokey`]).

use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use smithay_client_toolkit::reexports::client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};
use tracing::{debug, info, warn};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;
use zbus::zvariant::{Fd, OwnedValue, Value};

use crate::{desktop::Rect, visit::screen::Image};

/// KWin's D-Bus name.
const KWIN: &str = "org.kde.KWin";
/// Where KWin's script calls Pokey, and the name it's loaded under.
const POINTER_PATH: &str = "/dev/pokey/Pointer";
const POINTER_INTERFACE: &str = "dev.pokey.Pointer";
const SCRIPT_NAME: &str = "pokey-pointer";
/// What Pokey's `.desktop` file must say for KWin to let it in.
const DBUS_INTERFACES: &str = "org.kde.KWin.ScreenShot2";
const WAYLAND_INTERFACES: &str = "org_kde_kwin_fake_input";

/// Whether this is a KDE Plasma session (KWin on the session bus).
pub fn running() -> bool {
    kwin().is_some()
}

/// Pokey's link to KWin, made once: `None` when KWin isn't there.
fn kwin() -> Option<&'static KWin> {
    static KWIN_LINK: OnceLock<Option<KWin>> = OnceLock::new();
    KWIN_LINK
        .get_or_init(|| {
            let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
            if std::env::var_os("WAYLAND_DISPLAY").is_none()
                || !(desktop.to_uppercase().contains("KDE")
                    || std::env::var_os("KDE_SESSION_VERSION").is_some())
            {
                return None;
            }
            match KWin::start() {
                Ok(kwin) => Some(kwin),
                Err(e) => {
                    warn!("KDE: cannot talk to KWin: {e:#}");
                    None
                }
            }
        })
        .as_ref()
}

/// How long KWin may take over a picture.
const GRAB_WAIT: Duration = Duration::from_secs(3);

/// The real pointer position, as KWin last reported it.
pub fn cursor() -> Result<(f64, f64)> {
    let kwin = kwin().context("not running under KDE")?;
    let at = *kwin
        .pointer
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))?;
    at.context("KWin hasn't said where the pointer is yet")
}

/// A picture of `rect` (desktop coordinates, logical pixels).
pub fn grab(rect: Rect) -> Result<Image> {
    let kwin = kwin().context("not running under KDE")?;
    let (reply, answer) = mpsc::channel();
    kwin.jobs
        .send(Job::Grab(rect, reply))
        .map_err(|_| anyhow::anyhow!("the link to KWin stopped"))?;
    answer
        .recv_timeout(GRAB_WAIT)
        .map_err(|_| anyhow::anyhow!("KWin took too long to take a picture"))?
}

enum Job {
    Grab(Rect, mpsc::Sender<Result<Image>>),
}

struct KWin {
    jobs: tokio::sync::mpsc::UnboundedSender<Job>,
    pointer: Arc<Mutex<Option<(f64, f64)>>>,
}

impl KWin {
    /// Connects on a thread of its own (zbus can't block inside Pokey's
    /// runtime), and starts the pointer script.
    fn start() -> Result<KWin> {
        let (jobs, mut rx) = tokio::sync::mpsc::unbounded_channel::<Job>();
        let pointer = Arc::new(Mutex::new(None));
        let (ready, started) = mpsc::channel::<Result<()>>();
        let reported = pointer.clone();
        std::thread::Builder::new()
            .name("pokey-kwin".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = ready.send(Err(e.into()));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let bus = match connect(reported).await {
                        Ok(bus) => {
                            let _ = ready.send(Ok(()));
                            bus
                        }
                        Err(e) => {
                            let _ = ready.send(Err(e));
                            return;
                        }
                    };
                    while let Some(job) = rx.recv().await {
                        match job {
                            Job::Grab(rect, reply) => {
                                let taken = tokio::time::timeout(GRAB_WAIT, capture(&bus, rect))
                                    .await
                                    .unwrap_or_else(|_| {
                                        Err(anyhow::anyhow!("KWin took too long to take a picture"))
                                    });
                                let _ = reply.send(taken);
                            }
                        }
                    }
                });
            })?;
        started
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow::anyhow!("KWin didn't answer"))??;
        Ok(KWin { jobs, pointer })
    }
}

/// Where the script reports the pointer.
struct PointerSink(Arc<Mutex<Option<(f64, f64)>>>);

#[zbus::interface(name = "dev.pokey.Pointer")]
impl PointerSink {
    fn moved(&self, x: f64, y: f64) {
        if let Ok(mut at) = self.0.lock() {
            *at = Some((x, y));
        }
    }
}

async fn connect(pointer: Arc<Mutex<Option<(f64, f64)>>>) -> Result<zbus::Connection> {
    let bus = zbus::Connection::session().await?;
    let has_kwin: bool = bus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(KWIN),
        )
        .await?
        .body()
        .deserialize()?;
    if !has_kwin {
        bail!("KWin isn't on the session bus");
    }
    bus.object_server()
        .at(POINTER_PATH, PointerSink(pointer))
        .await?;
    let me = bus.unique_name().context("no name on the bus")?.to_string();
    if let Err(e) = start_script(&bus, &me).await {
        // Pictures and moves still work; only the pointer's place is
        // unknown (crossings start mid-edge).
        warn!("KDE: cannot follow the pointer: {e:#}");
    }
    info!("KDE: talking to KWin");
    Ok(bus)
}

/// Loads (again) the script that tells Pokey every pointer move.
async fn start_script(bus: &zbus::Connection, me: &str) -> Result<()> {
    let script = format!(
        r#"function report() {{
    var at = workspace.cursorPos;
    callDBus("{me}", "{POINTER_PATH}", "{POINTER_INTERFACE}", "Moved", at.x * 1.0 + 0.0001, at.y * 1.0 + 0.0001);
}}
workspace.cursorPosChanged.connect(report);
report();
"#
    );
    // My own runtime folder where there is one: in /tmp another user of this
    // computer could put a script of theirs in its place.
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("pokey");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("kwin-pointer.js");
    std::fs::write(&file, script)?;
    // One left by an earlier Pokey reports to a name that's gone.
    let _ = bus
        .call_method(
            Some(KWIN),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(SCRIPT_NAME),
        )
        .await;
    let id: i32 = bus
        .call_method(
            Some(KWIN),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "loadScript",
            &(file.to_string_lossy().as_ref(), SCRIPT_NAME),
        )
        .await?
        .body()
        .deserialize()?;
    if id < 0 {
        bail!("KWin wouldn't load the pointer script");
    }
    bus.call_method(
        Some(KWIN),
        format!("/Scripting/Script{id}").as_str(),
        Some("org.kde.kwin.Script"),
        "run",
        &(),
    )
    .await?;
    debug!(id, "KDE: following the pointer");
    Ok(())
}

/// One picture through `ScreenShot2.CaptureArea`, which writes the raw
/// pixels into a pipe and says how to read them.
async fn capture(bus: &zbus::Connection, rect: Rect) -> Result<Image> {
    let (mut reader, writer) = std::io::pipe()?;
    let pixels = std::thread::spawn(move || {
        let mut data = Vec::new();
        reader.read_to_end(&mut data).map(|_| data)
    });
    let options: HashMap<&str, Value> = HashMap::from([
        ("include-cursor", Value::from(false)),
        ("native-resolution", Value::from(false)),
    ]);
    let (w, h) = (
        rect.w.round().max(1.0) as u32,
        rect.h.round().max(1.0) as u32,
    );
    let reply = bus
        .call_method(
            Some(KWIN),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            "CaptureArea",
            &(
                rect.x.round() as i32,
                rect.y.round() as i32,
                w,
                h,
                options,
                Fd::from(&writer),
            ),
        )
        .await;
    drop(writer);
    let reply = reply.context(
        "KWin refused a picture of the screen (Pokey's pokey.desktop must allow it; restart Pokey once)",
    )?;
    let info: HashMap<String, OwnedValue> = reply.body().deserialize()?;
    let data = pixels
        .join()
        .map_err(|_| anyhow::anyhow!("reading the picture failed"))??;
    let number = |key: &str| -> Result<u32> {
        let value = info
            .get(key)
            .with_context(|| format!("KWin's picture has no {key}"))?;
        u32::try_from(value).with_context(|| format!("KWin's picture {key} isn't a number"))
    };
    let (width, height, stride, format) = (
        number("width")?,
        number("height")?,
        number("stride")?,
        number("format")?,
    );
    let image = to_rgb(&data, width, height, stride, format)?;
    Ok(if (image.width, image.height) == (w, h) {
        image
    } else {
        image.shrunk_fast(w, h)
    })
}

/// KWin's raw pixels (a `QImage` format) as RGB.
fn to_rgb(data: &[u8], width: u32, height: u32, stride: u32, format: u32) -> Result<Image> {
    // QImage::Format_RGB32, _ARGB32, _ARGB32_Premultiplied: B G R A in
    // memory on little-endian machines; _RGBX8888, _RGBA8888(_Premultiplied):
    // R G B A.
    let order: [usize; 3] = match format {
        4..=6 => [2, 1, 0],
        16..=18 => [0, 1, 2],
        other => bail!("KWin sent pixels in a format Pokey doesn't know ({other})"),
    };
    let (w, h, stride) = (width as usize, height as usize, stride as usize);
    if data.len() < stride * h.saturating_sub(1) + w * 4 {
        bail!("KWin's picture is cut short");
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in data.chunks(stride).take(h) {
        for pixel in row[..w * 4].as_chunks::<4>().0 {
            rgb.extend(order.map(|c| pixel[c]));
        }
    }
    Ok(Image { width, height, rgb })
}

/// KWin's fake input: moves the pointer (also straight to a spot), clicks,
/// scrolls and types.
pub struct FakeInput {
    queue: EventQueue<Registry>,
    input: OrgKdeKwinFakeInput,
}

struct Registry;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Registry {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<OrgKdeKwinFakeInput, ()> for Registry {
    fn event(
        _: &mut Self,
        _: &OrgKdeKwinFakeInput,
        _: <OrgKdeKwinFakeInput as smithay_client_toolkit::reexports::client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl FakeInput {
    /// Fails unless this is KDE and KWin lets Pokey in.
    pub fn connect() -> Result<FakeInput> {
        if !running() {
            bail!("not running under KDE");
        }
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue): (GlobalList, EventQueue<Registry>) = registry_queue_init(&conn)?;
        let qh = queue.handle();
        let input: OrgKdeKwinFakeInput = globals.bind(&qh, 4..=5, ()).context(
            "KWin doesn't let Pokey move the pointer (Pokey's pokey.desktop must allow it; restart Pokey once)",
        )?;
        input.authenticate(
            "Pokey".into(),
            "Lets your friends move the pointer and type on your screen".into(),
        );
        queue.roundtrip(&mut Registry)?;
        Ok(FakeInput { queue, input })
    }

    fn flush(&mut self) -> Result<()> {
        self.queue.flush()?;
        self.queue.dispatch_pending(&mut Registry)?;
        Ok(())
    }

    pub fn motion(&mut self, dx: f64, dy: f64) -> Result<()> {
        self.input.pointer_motion(dx, dy);
        self.flush()
    }

    /// Straight to `x, y` (desktop coordinates).
    pub fn move_to(&mut self, x: f64, y: f64) -> Result<()> {
        self.input.pointer_motion_absolute(x, y);
        self.flush()
    }

    pub fn button(&mut self, button: u32, pressed: bool) -> Result<()> {
        self.input.button(button, u32::from(pressed));
        self.flush()
    }

    /// `axis` 0 vertical, 1 horizontal; `value` in scroll units.
    pub fn axis(&mut self, axis: u32, value: f64) -> Result<()> {
        self.input.axis(axis, value);
        self.flush()
    }

    /// `key`: a Linux key code.
    pub fn key(&mut self, key: u32, pressed: bool) -> Result<()> {
        self.input.keyboard_key(key, u32::from(pressed));
        self.flush()
    }
}

/// Keeps the launcher's `pokey.desktop` asking KWin for what Pokey needs
/// (it reads it to decide what an app may use), naming the Pokey at `exe`.
/// Only under KDE; true when it changed something (KWin knows from the
/// next start of Pokey).
pub fn allow_pokey(exe: &Path) -> Result<bool> {
    if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| !d.to_uppercase().contains("KDE")) {
        return Ok(false);
    }
    let file = applications_dir()?.join("pokey.desktop");
    let old = std::fs::read_to_string(&file).unwrap_or_default();
    let entry = desktop_entry(&old, exe);
    if entry == old {
        return Ok(false);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, &entry).with_context(|| format!("cannot write {}", file.display()))?;
    // KDE reads .desktop files from its cache: bring it up to date.
    for tool in ["kbuildsycoca6", "kbuildsycoca5"] {
        if std::process::Command::new(tool)
            .arg("--noincremental")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
        {
            break;
        }
    }
    info!(
        "KDE: let Pokey take screen pictures and move the pointer ({})",
        file.display()
    );
    Ok(true)
}

fn applications_dir() -> Result<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .context("no home folder")?;
    Ok(data.join("applications"))
}

/// `old` (Pokey's launcher entry, maybe empty) pointing at `exe` and
/// asking KWin for its interfaces; other lines are kept.
fn desktop_entry(old: &str, exe: &Path) -> String {
    let exec = format!("Exec={}", exe.display());
    let wanted = [
        exec.as_str(),
        &format!("X-KDE-DBUS-Restricted-Interfaces={DBUS_INTERFACES}"),
        &format!("X-KDE-Wayland-Interfaces={WAYLAND_INTERFACES}"),
    ]
    .map(str::to_string);
    let keys = [
        "Exec=",
        "X-KDE-DBUS-Restricted-Interfaces=",
        "X-KDE-Wayland-Interfaces=",
    ];
    let mut lines: Vec<String> = if old.contains("[Desktop Entry]") {
        old.lines().map(str::to_string).collect()
    } else {
        [
            "[Desktop Entry]",
            "Type=Application",
            "Name=Pokey",
            "GenericName=Shared desktop",
            "Comment=Friends in a row, one shared desktop",
            "Icon=pokey",
            "Terminal=false",
            "Categories=Network;RemoteAccess;",
            "StartupWMClass=pokey",
        ]
        .map(str::to_string)
        .to_vec()
    };
    for (key, line) in keys.iter().zip(wanted) {
        match lines.iter_mut().find(|l| l.starts_with(key)) {
            Some(existing) => *existing = line,
            None => {
                // Into the [Desktop Entry] group: right after its header.
                let at = lines
                    .iter()
                    .position(|l| l.trim() == "[Desktop Entry]")
                    .map_or(lines.len(), |i| i + 1);
                lines.insert(at, line);
            }
        }
    }
    let mut entry = lines.join("\n");
    entry.push('\n');
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_entry_asks_kwin_and_keeps_the_rest() {
        let old = "[Desktop Entry]\nType=Application\nName=Pokey\nExec=/old/pokey\nIcon=pokey\n";
        let entry = desktop_entry(old, Path::new("/home/sam/.local/bin/pokey"));
        assert!(
            entry.contains("\nExec=/home/sam/.local/bin/pokey\n"),
            "{entry}"
        );
        assert!(!entry.contains("/old/pokey"));
        assert!(entry.contains("\nX-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n"));
        assert!(entry.contains("\nX-KDE-Wayland-Interfaces=org_kde_kwin_fake_input\n"));
        assert!(entry.contains("\nIcon=pokey\n"));
        // Already right: nothing to change.
        assert_eq!(
            desktop_entry(&entry, Path::new("/home/sam/.local/bin/pokey")),
            entry
        );
        // None yet: a whole one.
        let fresh = desktop_entry("", Path::new("/usr/bin/pokey"));
        assert!(fresh.starts_with("[Desktop Entry]\n"));
        assert!(fresh.contains("\nExec=/usr/bin/pokey\n"));
    }

    #[test]
    fn kwin_pixels_become_rgb() {
        // Two pixels per row, a row padded to 12 bytes.
        let bgra = [
            1, 2, 3, 255, 4, 5, 6, 255, 0, 0, 0, 0, 7, 8, 9, 255, 10, 11, 12, 255,
        ];
        let image = to_rgb(&bgra, 2, 2, 12, 5).expect("ARGB32");
        assert_eq!(image.rgb, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
        let image = to_rgb(&bgra, 2, 2, 12, 17).expect("RGBA8888");
        assert_eq!(image.rgb[..3], [1, 2, 3]);
        assert!(to_rgb(&bgra, 2, 2, 12, 99).is_err());
        assert!(to_rgb(&bgra[..10], 2, 2, 12, 5).is_err());
    }
}
