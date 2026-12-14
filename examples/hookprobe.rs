//! Windows only: does a low-level keyboard hook still get called when a
//! window of this same process is in front? Pokey's visitor keys miss the
//! keyboard hook exactly then, while the mouse hook keeps working.
//!
//! Installs both hooks on their own thread, sends one key (F13, harmless)
//! and a 1-pixel mouse wiggle, and counts the hook calls: with no window,
//! with a plain window of ours in front, with that window registered for
//! raw input (as winit does), and with a winit window in front.
//!
//! `cargo run --example hookprobe`

fn main() {
    #[cfg(windows)]
    probe::run();
    #[cfg(not(windows))]
    eprintln!("hookprobe only runs on Windows");
}

#[cfg(windows)]
mod probe {
    use std::{
        ffi::c_void,
        sync::atomic::{AtomicU32, Ordering},
        thread,
        time::{Duration, Instant},
    };

    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::{
                KeyboardAndMouse::{
                    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
                    KEYEVENTF_SCANCODE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput, VK_F13,
                },
                RAWINPUTDEVICE, RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIDEV_REMOVE,
                RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CW_USEDEFAULT, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, FindWindowW, GetForegroundWindow, GetMessageW,
                GetWindowThreadProcessId, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW,
                SetForegroundWindow, SetWindowsHookExW, ShowWindow, TranslateMessage,
                WH_KEYBOARD_LL, WH_MOUSE_LL, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
            },
        },
    };

    static KEYS: AtomicU32 = AtomicU32::new(0);
    static MOUSE: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        KEYS.fetch_add(1, Ordering::SeqCst);
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
    }

    unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        MOUSE.fetch_add(1, Ordering::SeqCst);
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
    }

    unsafe extern "system" fn window_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn pump() {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn wait(time: Duration, pumping: bool) {
        let until = Instant::now() + time;
        while Instant::now() < until {
            if pumping {
                pump();
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn front() -> &'static str {
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() {
                return "nobody's";
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if pid == std::process::id() {
                "ours"
            } else {
                "another app's"
            }
        }
    }

    fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn nudge(dx: i32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Sends F13 twice (by virtual key, then by scan code, as Pokey's
    /// emulation does) and a mouse wiggle; four keyboard and two mouse hook
    /// calls are expected.
    fn probe(label: &str, pumping: bool) {
        wait(Duration::from_millis(300), pumping);
        KEYS.store(0, Ordering::SeqCst);
        MOUSE.store(0, Ordering::SeqCst);
        let inputs = [
            key(VK_F13, 0, 0),
            key(VK_F13, 0, KEYEVENTF_KEYUP),
            key(0, 0x64, KEYEVENTF_SCANCODE),
            key(0, 0x64, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP),
            nudge(1),
            nudge(-1),
        ];
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        wait(Duration::from_millis(600), pumping);
        println!(
            "hookprobe | {label} | keyboard hook calls {}/4 | mouse hook calls {}/2 | sent {sent}/6 | window in front: {}",
            KEYS.load(Ordering::SeqCst),
            MOUSE.load(Ordering::SeqCst),
            front()
        );
    }

    fn raw_input(window: HWND, flags: u32) {
        let devices = [1u16, 2, 6].map(|usage| RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: usage,
            dwFlags: flags,
            hwndTarget: if flags & RIDEV_REMOVE != 0 {
                std::ptr::null_mut()
            } else {
                window
            },
        });
        let ok = unsafe {
            RegisterRawInputDevices(
                devices.as_ptr(),
                devices.len() as u32,
                std::mem::size_of::<RAWINPUTDEVICE>() as u32,
            )
        };
        if ok == 0 {
            println!("hookprobe | raw input registration failed (flags {flags:#x})");
        }
    }

    /// What Pokey's capture thread does: keyboard (usage 6) only.
    fn stop_raw_keyboard() -> bool {
        let keyboard = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        };
        unsafe {
            RegisterRawInputDevices(&keyboard, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) != 0
        }
    }

    fn plain_window() -> HWND {
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class = wide("hookprobe-plain");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(window_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            RegisterClassW(&wc);
            let title = wide("hookprobe plain");
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                400,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null::<c_void>(),
            );
            ShowWindow(window, SW_SHOW);
            SetForegroundWindow(window);
            window
        }
    }

    pub fn run() {
        thread::spawn(|| unsafe {
            let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), std::ptr::null_mut(), 0);
            let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), std::ptr::null_mut(), 0);
            println!(
                "hookprobe | hooks installed: keyboard {}, mouse {}",
                !k.is_null(),
                !m.is_null()
            );
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
        });
        thread::sleep(Duration::from_millis(500));

        probe("no window of ours", false);
        let window = plain_window();
        probe("plain window of ours", true);
        raw_input(window, RIDEV_DEVNOTIFY);
        probe("plain window + raw input", true);
        raw_input(window, RIDEV_DEVNOTIFY | RIDEV_INPUTSINK);
        probe("plain window + raw input, inputsink", true);
        thread::spawn(stop_raw_keyboard).join().ok();
        probe("plain window, raw keyboard dropped by another thread", true);
        raw_input(window, RIDEV_REMOVE);
        unsafe { DestroyWindow(window) };
        probe("window closed again", true);

        // A winit window, as iced makes, on this (main) thread; the probe
        // runs from a side thread while winit pumps.
        thread::spawn(|| {
            thread::sleep(Duration::from_millis(1500));
            unsafe {
                let title = wide("hookprobe winit");
                let window = FindWindowW(std::ptr::null(), title.as_ptr());
                if !window.is_null() {
                    SetForegroundWindow(window);
                }
            }
            probe("winit window of ours", false);
            println!("hookprobe | dropping raw keyboard: {}", stop_raw_keyboard());
            probe("winit window, raw keyboard dropped", false);
            std::process::exit(0);
        });
        winit_window();
    }

    fn winit_window() {
        use winit::{
            application::ApplicationHandler,
            event::WindowEvent,
            event_loop::{ActiveEventLoop, EventLoop},
            window::{Window, WindowId},
        };

        struct App(Option<Window>);
        impl ApplicationHandler for App {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                if self.0.is_none() {
                    let attributes = Window::default_attributes().with_title("hookprobe winit");
                    match event_loop.create_window(attributes) {
                        Ok(window) => {
                            window.focus_window();
                            self.0 = Some(window);
                        }
                        Err(e) => {
                            println!("hookprobe | no winit window: {e}");
                            std::process::exit(1);
                        }
                    }
                }
            }
            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
                if let WindowEvent::KeyboardInput { event, .. } = event {
                    println!("hookprobe | (winit window got {:?})", event.physical_key);
                }
            }
        }

        match EventLoop::new() {
            Ok(event_loop) => {
                let _ = event_loop.run_app(&mut App(None));
            }
            Err(e) => println!("hookprobe | no winit event loop: {e}"),
        }
    }
}
