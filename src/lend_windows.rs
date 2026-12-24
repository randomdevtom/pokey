//! Lending windows on Windows. There is no hidden monitor to park on, so a
//! lent window waits beyond the right end of the desktop, where nobody sees
//! it: its pixels come from `PrintWindow`, and the neighbor's clicks and
//! keys are posted to it as window messages, so the owner's pointer and
//! focus stay where they are.

use std::collections::HashMap;

use anyhow::{Result, anyhow, bail};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, ScreenToClient,
        SelectObject,
    },
    Storage::Xps::PrintWindow,
    UI::{
        Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW},
        WindowsAndMessaging::{
            CWP_SKIPINVISIBLE, ChildWindowFromPointEx, GA_ROOT, GUITHREADINFO, GetAncestor,
            GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
            GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
            IsWindowVisible, IsZoomed, PW_RENDERFULLCONTENT, PostMessageW, SM_CXVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_KEYDOWN, WM_KEYUP,
            WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
            WM_RBUTTONDOWN, WindowFromPoint,
        },
    },
};

use crate::{
    desktop::Rect,
    lend::{Parking, WindowInfo},
    protocol::Input,
    visit::screen::{Image, Screen},
};

/// Room between parked windows, and between them and the desktop.
const GAP: i32 = 200;
/// How far apart parked windows wait (wider than any lent window).
const SLOT: i32 = 4000;

/// Where a parked window was, to put it back.
#[derive(Clone, Copy)]
struct Home {
    rect: Rect,
    maximized: bool,
}

#[derive(Default)]
pub struct WindowsParking {
    /// The parked windows, by address, and where they came from.
    parked: HashMap<String, Home>,
    /// Where each parked window waits (its left side).
    slots: HashMap<String, i32>,
    /// Where parked windows are listed ([`crate::lend::PARKED_FILE`]).
    saved: Option<std::path::PathBuf>,
    /// Buttons held, as `MK_*` flags for mouse messages.
    held: usize,
}

fn hwnd(address: &str) -> Option<HWND> {
    let raw = usize::from_str_radix(address.strip_prefix("0x")?, 16).ok()?;
    let window = raw as HWND;
    // SAFETY: IsWindow takes any value.
    (unsafe { IsWindow(window) } != 0).then_some(window)
}

fn address(window: HWND) -> String {
    format!("0x{:x}", window as usize)
}

fn title(window: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: the buffer is as long as we say.
    let n = unsafe { GetWindowTextW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..n.max(0) as usize])
}

fn class(window: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: the buffer is as long as we say.
    let n = unsafe { GetClassNameW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..n.max(0) as usize])
}

fn rect_of(window: HWND) -> Option<Rect> {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: r is a valid RECT.
    if unsafe { GetWindowRect(window, &mut r) } == 0 {
        return None;
    }
    Some(Rect {
        x: f64::from(r.left),
        y: f64::from(r.top),
        w: f64::from(r.right - r.left),
        h: f64::from(r.bottom - r.top),
    })
}

/// Windows that are the desktop or the taskbar, not something to lend.
const SHELL: [&str; 5] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
];

fn info(window: HWND) -> Option<WindowInfo> {
    if window.is_null() {
        return None;
    }
    // SAFETY: plain queries on a window handle.
    let window = unsafe { GetAncestor(window, GA_ROOT) };
    if window.is_null() || unsafe { IsWindowVisible(window) } == 0 {
        return None;
    }
    let class = class(window);
    if SHELL.contains(&class.as_str()) {
        return None;
    }
    Some(WindowInfo {
        address: address(window),
        title: title(window),
        class,
        workspace: String::new(),
        rect: rect_of(window)?,
        floating: true,
    })
}

/// Moves and sizes a window without focusing it or changing its order.
fn place(window: HWND, x: i32, y: i32, w: i32, h: i32, flags: u32) -> Result<()> {
    // SAFETY: a plain call on a window handle.
    let ok = unsafe {
        SetWindowPos(
            window,
            std::ptr::null_mut(),
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE | flags,
        )
    };
    if ok == 0 {
        bail!("Windows would not move the window");
    }
    Ok(())
}

/// Just past the right end of the whole desktop, and its top.
fn beyond() -> (i32, i32) {
    // SAFETY: plain queries.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) + GAP,
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}

fn point_lparam(p: POINT) -> LPARAM {
    (((p.y as u16 as u32) << 16) | p.x as u16 as u32) as i32 as LPARAM
}

impl WindowsParking {
    pub fn new(saved: Option<std::path::PathBuf>) -> WindowsParking {
        WindowsParking {
            saved,
            ..Default::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.saved else { return };
        if self.parked.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let lines: String = self
            .parked
            .iter()
            .map(|(address, home)| {
                let r = home.rect;
                format!(
                    "{address} {} {} {} {} {}\n",
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    u8::from(home.maximized)
                )
            })
            .collect();
        let _ = std::fs::write(path, lines);
    }

    /// The child window under `at` (desktop coordinates), and `at` in its
    /// own client coordinates.
    fn target(window: HWND, at: (f64, f64)) -> (HWND, POINT) {
        let screen = POINT {
            x: at.0.round() as i32,
            y: at.1.round() as i32,
        };
        let mut current = window;
        // SAFETY: plain calls on window handles and local POINTs.
        unsafe {
            loop {
                let mut local = screen;
                ScreenToClient(current, &mut local);
                let child = ChildWindowFromPointEx(current, local, CWP_SKIPINVISIBLE);
                if child.is_null() || child == current {
                    break;
                }
                current = child;
            }
            let mut local = screen;
            ScreenToClient(current, &mut local);
            (current, local)
        }
    }
}

impl Parking for WindowsParking {
    fn focused(&mut self) -> Result<Option<WindowInfo>> {
        // SAFETY: a plain query.
        Ok(info(unsafe { GetForegroundWindow() }))
    }

    fn window_at(&mut self, x: f64, y: f64) -> Result<Option<WindowInfo>> {
        let point = POINT {
            x: x.round() as i32,
            y: y.round() as i32,
        };
        // SAFETY: a plain query.
        Ok(info(unsafe { WindowFromPoint(point) }))
    }

    fn drag_probe(&mut self) -> Result<Option<(WindowInfo, (f64, f64))>> {
        let Some(window) = self.focused()? else {
            return Ok(None);
        };
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: p is a valid POINT.
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return Ok(None);
        }
        Ok(Some((window, (f64::from(p.x), f64::from(p.y)))))
    }

    fn park(&mut self, window: &WindowInfo, size: (u32, u32)) -> Result<Rect> {
        let Some(handle) = hwnd(&window.address) else {
            bail!("the window closed");
        };
        // SAFETY: plain calls on a window handle.
        let maximized = unsafe { IsZoomed(handle) } != 0;
        if maximized || unsafe { IsIconic(handle) } != 0 {
            // SAFETY: as above.
            unsafe { ShowWindow(handle, SW_RESTORE) };
        }
        let home = Home {
            rect: if maximized {
                rect_of(handle).unwrap_or(window.rect)
            } else {
                window.rect
            },
            maximized,
        };
        let (start, y) = beyond();
        let x = match self.slots.values().max() {
            Some(last) => last + SLOT,
            None => start,
        };
        // Listed first: if it only gets halfway, `unpark` knows its home.
        self.parked.insert(window.address.clone(), home);
        self.slots.insert(window.address.clone(), x);
        self.save();
        place(handle, x, y, size.0 as i32, size.1 as i32, 0)?;
        rect_of(handle).ok_or_else(|| anyhow!("the window closed"))
    }

    fn window(&mut self, address: &str) -> Result<Option<WindowInfo>> {
        Ok(hwnd(address).and_then(|window| {
            let mut found = info(window)?;
            found.address = address.to_string();
            Some(found)
        }))
    }

    fn resize(&mut self, address: &str, size: (u32, u32)) -> Result<Rect> {
        let Some(handle) = hwnd(address) else {
            bail!("the window closed");
        };
        place(handle, 0, 0, size.0 as i32, size.1 as i32, SWP_NOMOVE)?;
        rect_of(handle).ok_or_else(|| anyhow!("the window closed"))
    }

    fn unpark(&mut self, window: &WindowInfo) -> Result<()> {
        self.slots.remove(&window.address);
        let home = self.parked.remove(&window.address);
        self.save();
        let (Some(handle), Some(home)) = (hwnd(&window.address), home) else {
            return Ok(());
        };
        let r = home.rect;
        place(handle, r.x as i32, r.y as i32, r.w as i32, r.h as i32, 0)?;
        if home.maximized {
            // SAFETY: a plain call on a window handle.
            unsafe { ShowWindow(handle, SW_MAXIMIZE) };
        }
        Ok(())
    }

    fn pointer(&mut self, address: &str, at: (f64, f64), input: &Input) -> Result<bool> {
        // Even if the window is gone, or the next one gets a drag.
        if let Input::Button { button, pressed } = *input {
            let flag = match button {
                0x111 => 0x2,
                0x112 => 0x10,
                _ => 0x1,
            };
            if pressed {
                self.held |= flag;
            } else {
                self.held &= !flag;
            }
        }
        let Some(handle) = hwnd(address) else {
            return Ok(true);
        };
        let (target, local) = Self::target(handle, at);
        let post = |message: u32, wparam: usize, lparam: LPARAM| {
            // SAFETY: posting a message to a window handle.
            unsafe { PostMessageW(target, message, wparam as WPARAM, lparam) };
        };
        match *input {
            Input::Motion { .. } => post(WM_MOUSEMOVE, self.held, point_lparam(local)),
            Input::Button { button, pressed } => {
                let down = match button {
                    0x111 => WM_RBUTTONDOWN,
                    0x112 => WM_MBUTTONDOWN,
                    _ => WM_LBUTTONDOWN,
                };
                // Each *BUTTONUP is its *BUTTONDOWN + 1.
                let message = if pressed { down } else { down + 1 };
                post(message, self.held, point_lparam(local));
            }
            Input::ScrollDiscrete { axis, value } => {
                let message = if axis == 0 {
                    WM_MOUSEWHEEL
                } else {
                    WM_MOUSEHWHEEL
                };
                // Wheel messages carry desktop coordinates; up is positive.
                let delta = if axis == 0 { -value } else { value };
                let screen = POINT {
                    x: at.0.round() as i32,
                    y: at.1.round() as i32,
                };
                let wparam = ((delta as i16 as u16 as usize) << 16) | self.held;
                post(message, wparam, point_lparam(screen));
            }
            Input::Scroll { axis, value } => {
                let notches = Input::ScrollDiscrete {
                    axis,
                    value: (value * 12.0).round() as i32,
                };
                return self.pointer(address, at, &notches);
            }
            Input::Key { .. } => return Ok(false),
        }
        Ok(true)
    }

    fn send_key(&mut self, address: &str, mods: &[&str], key: u32) -> Result<()> {
        let Some(handle) = hwnd(address) else {
            bail!("the window closed");
        };
        // The thread's focused control, else the window itself.
        // SAFETY: plain queries; gui is sized as the call wants.
        let target = unsafe {
            let thread = GetWindowThreadProcessId(handle, std::ptr::null_mut());
            let mut gui: GUITHREADINFO = std::mem::zeroed();
            gui.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            if GetGUIThreadInfo(thread, &mut gui) != 0 && !gui.hwndFocus.is_null() {
                gui.hwndFocus
            } else {
                handle
            }
        };
        let press = |key: u32, down: bool| -> Option<()> {
            let (vk, scan, extended) = virtual_key(key)?;
            let mut lparam: u32 = 1 | (scan << 16) | (u32::from(extended) << 24);
            if !down {
                lparam |= (1 << 30) | (1 << 31);
            }
            let message = if down { WM_KEYDOWN } else { WM_KEYUP };
            // SAFETY: posting a message to a window handle.
            unsafe { PostMessageW(target, message, vk as WPARAM, lparam as i32 as LPARAM) };
            Some(())
        };
        let held: Vec<u32> = mods
            .iter()
            .filter_map(|m| match *m {
                "SHIFT" => Some(42),
                "CTRL" => Some(29),
                "ALT" => Some(56),
                "SUPER" => Some(125),
                _ => None,
            })
            .collect();
        for &m in &held {
            press(m, true);
        }
        if press(key, true).is_none() {
            bail!("no Windows key for evdev code {key}");
        }
        press(key, false);
        for &m in held.iter().rev() {
            press(m, false);
        }
        Ok(())
    }

    fn close(&mut self) {}
}

/// An evdev key code as a Windows virtual key, scan code and extended flag.
fn virtual_key(key: u32) -> Option<(u32, u32, bool)> {
    use input_event::scancode;
    let linux = scancode::Linux::try_from(key).ok()?;
    let windows = scancode::Windows::try_from(linux).ok()? as u32;
    let extended = windows > 0xff;
    let scan = windows & 0xff;
    let lookup = if extended { 0xe000 | scan } else { scan };
    // SAFETY: a plain lookup.
    let vk = unsafe { MapVirtualKeyW(lookup, MAPVK_VSC_TO_VK_EX) };
    (vk != 0).then_some((vk, scan, extended))
}

/// Captures lent windows: parked ones by handle (they are off every
/// monitor), others from the screen.
pub struct ParkedScreen;

/// The top-level window covering the point just inside `rect`'s corner.
fn window_with_rect(rect: Rect) -> Option<HWND> {
    let point = POINT {
        x: rect.x.round() as i32 + 8,
        y: rect.y.round() as i32 + 8,
    };
    // SAFETY: plain queries.
    let window = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
    (!window.is_null()).then_some(window)
}

impl Screen for ParkedScreen {
    fn grab(&mut self, rect: Rect) -> Result<Image> {
        let (start, _) = beyond();
        if (rect.x as i32) < start {
            return crate::visit::screen::native()?.grab(rect);
        }
        let Some(window) = window_with_rect(rect) else {
            bail!("no window there");
        };
        let (w, h) = (rect.w.round() as i32, rect.h.round() as i32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // SAFETY: plain GDI calls on handles created and released here.
        let copied = unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let memory = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(memory, bitmap);
            let ok = PrintWindow(window, memory, PW_RENDERFULLCONTENT) != 0;
            SelectObject(memory, old);
            let mut bitmap_info: BITMAPINFO = std::mem::zeroed();
            bitmap_info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let lines = GetDIBits(
                memory,
                bitmap,
                0,
                h as u32,
                bgra.as_mut_ptr().cast(),
                &mut bitmap_info,
                DIB_RGB_COLORS,
            );
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);
            ok && lines == h
        };
        if !copied {
            bail!("could not draw the lent window");
        }
        let rgb = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        Ok(Image {
            width: w as u32,
            height: h as u32,
            rgb,
        })
    }
}

pub fn parked_screen() -> Result<Box<dyn Screen>> {
    Ok(Box::new(ParkedScreen))
}

/// Puts back windows a previous Pokey left parked.
pub fn rescue(saved: &std::path::Path) {
    let Ok(lines) = std::fs::read_to_string(saved) else {
        return;
    };
    for line in lines.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [address, x, y, w, h, maximized] = parts[..] else {
            continue;
        };
        let (Some(handle), Ok(x), Ok(y), Ok(w), Ok(h)) = (
            hwnd(address),
            x.parse::<f64>(),
            y.parse::<f64>(),
            w.parse::<f64>(),
            h.parse::<f64>(),
        ) else {
            continue;
        };
        let _ = place(handle, x as i32, y as i32, w as i32, h as i32, 0);
        if maximized == "1" {
            // SAFETY: a plain call on a window handle.
            unsafe { ShowWindow(handle, SW_MAXIMIZE) };
        }
    }
    let _ = std::fs::remove_file(saved);
}
