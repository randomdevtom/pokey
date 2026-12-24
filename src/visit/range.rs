//! The range: while my own gun is out at home (battle mode), my left button
//! fires it instead of clicking whatever is under the pointer.
//!
//! - Hyprland: Pokey binds the left button (press and release) to
//!   `pokey trigger down` / `pokey trigger up`, which reach the running Pokey
//!   through its socket as [`crate::app::Command::Trigger`]. Binds take the
//!   click, so apps never see it.
//! - Windows: a low-level mouse hook swallows left clicks (not injected ones:
//!   a visitor's clicks still land) and reports them to `trigger`.
//! - macOS: an event tap swallows real left clicks the same way.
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

    pub struct Inner {
        hyprland: Hyprland,
    }

    impl Inner {
        pub fn start(_trigger: Trigger) -> Result<Inner> {
            let hyprland = Hyprland::connect()
                .context("the gun at home works on Hyprland, Windows and macOS (Sway doesn't say where the pointer is)")?;
            let exe = std::env::current_exe()?;
            let exe = crate::eject::shell_quote(&exe.to_string_lossy());
            for (release, action) in [(false, "down"), (true, "up")] {
                let lua = format!(
                    "hl.bind({}, hl.dsp.exec_cmd({}), {{ description = {}, release = {release} }})",
                    lua_string(BUTTON),
                    lua_string(&format!("{exe} trigger {action}")),
                    lua_string(DESCRIPTION),
                );
                let refused = match hyprland.request(&format!("eval {lua}")) {
                    Ok(reply) if reply.trim() == "ok" => continue,
                    Ok(reply) => reply,
                    Err(e) => format!("{e:#}"),
                };
                // Never half bound: the press alone would eat every click.
                unbind(&hyprland);
                anyhow::bail!("Hyprland refused the gun's button: {refused}");
            }
            Ok(Inner { hyprland })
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

    /// Left bound, the left button is dead everywhere: a few tries.
    const TRIES: u32 = 3;

    fn unbind(hyprland: &Hyprland) {
        for attempt in 1..=TRIES {
            let error = match hyprland.request(&format!("eval hl.unbind({})", lua_string(BUTTON))) {
                Ok(reply) if reply.trim() == "ok" => return,
                Ok(reply) => reply.trim().to_string(),
                Err(e) => format!("{e:#}"),
            };
            tracing::warn!(attempt, "could not give the left button back: {error}");
            if attempt < TRIES {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            // Not `connect`, which asks Hyprland something first and gives
            // up if that one question fails.
            unbind(&self.hyprland);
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

#[cfg(target_os = "macos")]
mod platform {
    //! An event tap swallows real left clicks (from the hardware: a
    //! visitor's injected clicks still land) and reports them to `trigger`.
    //! It needs the Accessibility permission Pokey already asks for.

    use std::{ffi::c_void, ptr::NonNull, sync::mpsc};

    use anyhow::{Context, Result};
    use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
    use objc2_core_graphics::{
        CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
        CGEventTapProxy, CGEventType,
    };

    use super::Trigger;

    /// Where hardware events come from (`kCGEventSourceStateHIDSystemState`).
    const HARDWARE: i64 = 1;

    struct Shared {
        trigger: Trigger,
        tap: Option<CFRetained<CFMachPort>>,
    }

    /// The tap's run loop, to stop it.
    struct Stopper(CFRetained<CFRunLoop>);
    // SAFETY: CFRunLoopStop may be called from any thread.
    unsafe impl Send for Stopper {}

    pub struct Inner {
        stopper: Stopper,
    }

    unsafe extern "C-unwind" fn callback(
        _proxy: CGEventTapProxy,
        kind: CGEventType,
        event: NonNull<CGEvent>,
        info: *mut c_void,
    ) -> *mut CGEvent {
        // SAFETY: `info` is the `Shared` the tap thread keeps alive for as
        // long as the tap runs.
        let shared = unsafe { &*(info as *const Shared) };
        if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput
        {
            if let Some(tap) = &shared.tap {
                CGEvent::tap_enable(tap, true);
            }
            return event.as_ptr();
        }
        // SAFETY: the event is valid for the callback's duration.
        let source = CGEvent::integer_value_field(
            Some(unsafe { event.as_ref() }),
            CGEventField::EventSourceStateID,
        );
        if source != HARDWARE {
            return event.as_ptr();
        }
        if kind == CGEventType::LeftMouseDown {
            (shared.trigger)(true);
            return std::ptr::null_mut();
        }
        if kind == CGEventType::LeftMouseUp {
            (shared.trigger)(false);
            return std::ptr::null_mut();
        }
        event.as_ptr()
    }

    impl Inner {
        pub fn start(trigger: Trigger) -> Result<Inner> {
            let (ready_tx, ready) = mpsc::channel::<Result<Stopper, String>>();
            std::thread::Builder::new()
                .name("pokey-range".into())
                .spawn(move || {
                    let shared = Box::into_raw(Box::new(Shared { trigger, tap: None }));
                    let mask = (1u64 << CGEventType::LeftMouseDown.0)
                        | (1u64 << CGEventType::LeftMouseUp.0);
                    // SAFETY: `callback` matches the tap's signature and
                    // `shared` outlives the run loop below.
                    let tap = unsafe {
                        CGEvent::tap_create(
                            CGEventTapLocation::SessionEventTap,
                            CGEventTapPlacement::HeadInsertEventTap,
                            CGEventTapOptions::Default,
                            mask,
                            Some(callback),
                            shared.cast(),
                        )
                    };
                    let Some(tap) = tap else {
                        let _ = ready_tx.send(Err(
                            "macOS refused the click tap: give Pokey the Accessibility permission"
                                .into(),
                        ));
                        // SAFETY: nothing else holds it.
                        drop(unsafe { Box::from_raw(shared) });
                        return;
                    };
                    // SAFETY: only this thread writes it, before the run loop starts.
                    unsafe { (*shared).tap = Some(tap.clone()) };
                    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0);
                    let Some(run_loop) = CFRunLoop::current() else {
                        let _ = ready_tx.send(Err("no run loop for the click tap".into()));
                        return;
                    };
                    // SAFETY: a static CoreFoundation constant.
                    run_loop.add_source(source.as_deref(), unsafe { kCFRunLoopCommonModes });
                    CGEvent::tap_enable(&tap, true);
                    let _ = ready_tx.send(Ok(Stopper(run_loop)));
                    CFRunLoop::run();
                    CGEvent::tap_enable(&tap, false);
                    // SAFETY: the run loop is over; the callback can't run again.
                    drop(unsafe { Box::from_raw(shared) });
                })?;
            let stopper = ready
                .recv()
                .context("the click tap thread died")?
                .map_err(anyhow::Error::msg)?;
            Ok(Inner { stopper })
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            self.stopper.0.stop();
        }
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod platform {
    use anyhow::Result;

    use super::Trigger;

    pub struct Inner;

    impl Inner {
        pub fn start(_trigger: Trigger) -> Result<Inner> {
            anyhow::bail!("the gun at home works on Hyprland, Windows and macOS for now")
        }
    }
}
