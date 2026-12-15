//! The range: while my own gun is out at home (battle mode), my left button
//! fires it instead of clicking whatever is under the pointer.
//!
//! - Hyprland: Pokey binds the left button (press and release) to
//!   `pokey trigger down` / `pokey trigger up`, which reach the running Pokey
//!   through its socket as [`crate::app::Command::Trigger`]. Binds take the
//!   click, so apps never see it.
//! - Windows: a low-level mouse hook swallows left clicks (not injected ones:
//!   a visitor's clicks still land) and reports them to `trigger`.
//! - Elsewhere there's no range yet: [`Range::start`] fails.

use anyhow::Result;

/// The range is open while this lives; dropping it gives the button back.
pub struct Range {
    _inner: platform::Inner,
}

impl Range {
    /// Opens the range. On Windows `trigger` hears each press (`true`) and
    /// release; on Hyprland they come through the socket instead.
    pub fn start(trigger: impl Fn(bool) + Send + Sync + 'static) -> Result<Range> {
        Ok(Range {
            _inner: platform::Inner::start(Box::new(trigger))?,
        })
    }
}

type Trigger = Box<dyn Fn(bool) + Send + Sync>;

/// Gives the left button back if a Pokey that crashed with its gun out
/// left it bound (Hyprland). Run at start.
pub fn clean_up() {
    #[cfg(target_os = "linux")]
    platform::clean_up();
}

#[cfg(target_os = "linux")]
mod platform {
    use anyhow::{Context, Result};

    use super::Trigger;
    use crate::desktop::hyprland::{Hyprland, lua_string};

    const BUTTON: &str = "mouse:272";
    const DESCRIPTION: &str = "Pokey: fire your gun (battle mode)";

    pub struct Inner;

    impl Inner {
        pub fn start(_trigger: Trigger) -> Result<Inner> {
            let hyprland = Hyprland::connect()
                .context("the gun at home works on Hyprland (and Windows) for now")?;
            let exe = std::env::current_exe()?;
            let exe = crate::eject::shell_quote(&exe.to_string_lossy());
            for (release, action) in [(false, "down"), (true, "up")] {
                let lua = format!(
                    "hl.bind({}, hl.dsp.exec_cmd({}), {{ description = {}, release = {release} }})",
                    lua_string(BUTTON),
                    lua_string(&format!("{exe} trigger {action}")),
                    lua_string(DESCRIPTION),
                );
                let reply = hyprland.request(&format!("eval {lua}"))?;
                if reply.trim() != "ok" {
                    unbind(&hyprland);
                    anyhow::bail!("Hyprland refused the gun's button: {reply}");
                }
            }
            Ok(Inner)
        }
    }

    pub fn clean_up() {
        let Ok(hyprland) = Hyprland::connect() else {
            return;
        };
        let left = hyprland.json("j/binds").is_ok_and(|binds| {
            binds
                .as_array()
                .is_some_and(|b| b.iter().any(|b| b["description"] == DESCRIPTION))
        });
        if left {
            tracing::info!("giving the left button back (Pokey stopped with its gun out)");
            unbind(&hyprland);
        }
    }

    fn unbind(hyprland: &Hyprland) {
        let _ = hyprland.request(&format!("eval hl.unbind({})", lua_string(BUTTON)));
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            match Hyprland::connect() {
                Ok(hyprland) => unbind(&hyprland),
                Err(e) => tracing::warn!("could not give the left button back: {e:#}"),
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::sync::Mutex;

    use anyhow::Result;
    use windows_sys::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            CallNextHookEx, GetMessageW, HC_ACTION, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT,
            PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_QUIT,
        },
    };

    use super::Trigger;

    /// Where the hook reports to; one range at a time.
    static TRIGGER: Mutex<Option<Trigger>> = Mutex::new(None);

    pub struct Inner {
        thread: u32,
    }

    unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: Windows hands a valid MSLLHOOKSTRUCT for HC_ACTION.
        unsafe {
            if code == HC_ACTION as i32 {
                let info = &*(lparam as *const MSLLHOOKSTRUCT);
                let real = info.flags & LLMHF_INJECTED == 0;
                let pressed = match wparam as u32 {
                    WM_LBUTTONDOWN => Some(true),
                    WM_LBUTTONUP => Some(false),
                    _ => None,
                };
                if let (true, Some(pressed)) = (real, pressed)
                    && let Ok(trigger) = TRIGGER.lock()
                    && let Some(trigger) = trigger.as_ref()
                {
                    trigger(pressed);
                    return 1;
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
        }
    }

    impl Inner {
        pub fn start(trigger: Trigger) -> Result<Inner> {
            *TRIGGER.lock().unwrap() = Some(trigger);
            let (ready_tx, ready) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("pokey-range".into())
                .spawn(move || {
                    // SAFETY: installs a hook on this thread and pumps its
                    // messages until WM_QUIT, then removes it.
                    unsafe {
                        let hhook = SetWindowsHookExW(
                            WH_MOUSE_LL,
                            Some(hook),
                            GetModuleHandleW(std::ptr::null()),
                            0,
                        );
                        if hhook.is_null() {
                            let _ = ready_tx.send(None);
                            return;
                        }
                        let _ = ready_tx.send(Some(GetCurrentThreadId()));
                        let mut msg: MSG = std::mem::zeroed();
                        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
                        UnhookWindowsHookEx(hhook);
                    }
                })?;
            match ready.recv() {
                Ok(Some(thread)) => Ok(Inner { thread }),
                _ => {
                    *TRIGGER.lock().unwrap() = None;
                    anyhow::bail!("Windows refused the mouse hook for the gun")
                }
            }
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            *TRIGGER.lock().unwrap() = None;
            // SAFETY: posts to the hook thread's queue; harmless if it's gone.
            unsafe {
                PostThreadMessageW(self.thread, WM_QUIT, 0, 0);
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use anyhow::Result;

    use super::Trigger;

    pub struct Inner;

    impl Inner {
        pub fn start(_trigger: Trigger) -> Result<Inner> {
            anyhow::bail!("the gun at home works on Hyprland and Windows for now")
        }
    }
}
