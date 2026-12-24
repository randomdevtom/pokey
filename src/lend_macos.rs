//! Lending windows on macOS. A lent window waits beyond the right end of
//! the displays, moved there with the Accessibility API; its pixels come
//! from the window itself (`CGWindowListCreateImage` with its window
//! number), and the neighbor's clicks and keys are posted to its app, so
//! the owner's pointer and focus stay where they are.
//!
//! Plain C calls into CoreFoundation, CoreGraphics and ApplicationServices.

use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{LazyLock, Mutex},
};

use anyhow::{Result, anyhow, bail};

use crate::{
    desktop::Rect,
    lend::{Parking, WindowInfo},
    protocol::Input,
    visit::screen::{Image, Screen},
};

type CFTypeRef = *const c_void;
type AXError = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> CFTypeRef;
    fn CFStringGetCString(string: CFTypeRef, buffer: *mut i8, size: isize, encoding: u32) -> u8;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    fn CFDataGetLength(data: CFTypeRef) -> isize;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFTypeRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyElementAtPosition(
        application: CFTypeRef,
        x: f32,
        y: f32,
        element: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> AXError;
    fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> u8;
    /// Private, but long stable: the window number of a window element.
    fn _AXUIElementGetWindow(element: CFTypeRef, window: *mut u32) -> AXError;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCreateImage(bounds: CGRect, list: u32, window: u32, options: u32) -> CFTypeRef;
    fn CGImageGetWidth(image: CFTypeRef) -> usize;
    fn CGImageGetHeight(image: CFTypeRef) -> usize;
    fn CGImageGetBytesPerRow(image: CFTypeRef) -> usize;
    fn CGImageGetBitsPerPixel(image: CFTypeRef) -> usize;
    fn CGImageGetDataProvider(image: CFTypeRef) -> CFTypeRef;
    fn CGDataProviderCopyData(provider: CFTypeRef) -> CFTypeRef;
    fn CGEventCreate(source: CFTypeRef) -> CFTypeRef;
    fn CGEventGetLocation(event: CFTypeRef) -> CGPoint;
    fn CGEventCreateMouseEvent(source: CFTypeRef, kind: u32, at: CGPoint, button: u32)
    -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(source: CFTypeRef, key: u16, down: bool) -> CFTypeRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CFTypeRef,
        units: u32,
        wheels: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CFTypeRef;
    fn CGEventSetIntegerValueField(event: CFTypeRef, field: u32, value: i64);
    fn CGEventSetFlags(event: CFTypeRef, flags: u64);
    fn CGEventSetLocation(event: CFTypeRef, at: CGPoint);
    fn CGEventPostToPid(pid: i32, event: CFTypeRef);
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
}

const UTF8: u32 = 0x0800_0100;
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;
const LIST_INCLUDING_WINDOW: u32 = 1 << 3;
const IMAGE_IGNORE_FRAMING: u32 = 1;
const IMAGE_NOMINAL: u32 = 1 << 4;
const WINDOW_UNDER_POINTER: u32 = 91;
const WINDOW_THAT_CAN_HANDLE: u32 = 92;
const CLICK_STATE: u32 = 1;

/// Room between parked windows, and between them and the displays.
const GAP: f64 = 200.0;
/// How far apart parked windows wait (wider than any lent window).
const SLOT: f64 = 4000.0;

/// A CoreFoundation object this code owns: released when dropped.
struct Owned(CFTypeRef);

// SAFETY: CoreFoundation objects may be used from any thread, and AX
// elements are plain references to another process's UI.
unsafe impl Send for Owned {}

impl Owned {
    fn new(cf: CFTypeRef) -> Option<Owned> {
        (!cf.is_null()).then_some(Owned(cf))
    }
}

impl Clone for Owned {
    fn clone(&self) -> Owned {
        // SAFETY: self.0 is a live object.
        Owned(unsafe { CFRetain(self.0) })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: we hold one reference.
        unsafe { CFRelease(self.0) }
    }
}

fn cf_string(text: &str) -> Owned {
    // SAFETY: the bytes are valid for their length.
    Owned(unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            UTF8,
            0,
        )
    })
}

fn rust_string(cf: CFTypeRef) -> String {
    // SAFETY: plain queries; the buffer is as long as we say.
    unsafe {
        if cf.is_null() || CFGetTypeID(cf) != CFStringGetTypeID() {
            return String::new();
        }
        let mut buffer = [0i8; 512];
        if CFStringGetCString(cf, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) == 0 {
            return String::new();
        }
        std::ffi::CStr::from_ptr(buffer.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

fn attribute(element: &Owned, name: &str) -> Option<Owned> {
    let name = cf_string(name);
    let mut value: CFTypeRef = std::ptr::null();
    // SAFETY: element and name are live; value receives a +1 reference.
    let error = unsafe { AXUIElementCopyAttributeValue(element.0, name.0, &mut value) };
    if error != 0 {
        return None;
    }
    Owned::new(value)
}

fn set_attribute(element: &Owned, name: &str, value: &Owned) -> Result<()> {
    let name = cf_string(name);
    // SAFETY: all three are live objects.
    let error = unsafe { AXUIElementSetAttributeValue(element.0, name.0, value.0) };
    if error != 0 {
        bail!(
            "macOS would not change the window ({name_error})",
            name_error = error
        );
    }
    Ok(())
}

fn point_of(element: &Owned) -> Option<CGPoint> {
    let value = attribute(element, "AXPosition")?;
    let mut point = CGPoint { x: 0.0, y: 0.0 };
    // SAFETY: value is an AXValue; point is the right type for it.
    let ok = unsafe { AXValueGetValue(value.0, AX_POINT, (&raw mut point).cast()) };
    (ok != 0).then_some(point)
}

fn size_of(element: &Owned) -> Option<CGSize> {
    let value = attribute(element, "AXSize")?;
    let mut size = CGSize {
        width: 0.0,
        height: 0.0,
    };
    // SAFETY: as above.
    let ok = unsafe { AXValueGetValue(value.0, AX_SIZE, (&raw mut size).cast()) };
    (ok != 0).then_some(size)
}

fn move_to(element: &Owned, x: f64, y: f64) -> Result<()> {
    let point = CGPoint { x, y };
    // SAFETY: point lives through the call; AXValueCreate copies it.
    let value = Owned::new(unsafe { AXValueCreate(AX_POINT, (&raw const point).cast()) })
        .ok_or_else(|| anyhow!("could not make a position"))?;
    set_attribute(element, "AXPosition", &value)
}

fn resize_to(element: &Owned, w: f64, h: f64) -> Result<()> {
    let size = CGSize {
        width: w,
        height: h,
    };
    // SAFETY: as above.
    let value = Owned::new(unsafe { AXValueCreate(AX_SIZE, (&raw const size).cast()) })
        .ok_or_else(|| anyhow!("could not make a size"))?;
    set_attribute(element, "AXSize", &value)
}

fn rect_of(element: &Owned) -> Option<Rect> {
    let (point, size) = (point_of(element)?, size_of(element)?);
    Some(Rect {
        x: point.x,
        y: point.y,
        w: size.width,
        h: size.height,
    })
}

fn pid_of(element: &Owned) -> Option<i32> {
    let mut pid = 0;
    // SAFETY: element is live; pid is a valid out pointer.
    (unsafe { AXUIElementGetPid(element.0, &mut pid) } == 0).then_some(pid)
}

fn number_of(element: &Owned) -> Option<u32> {
    let mut number = 0;
    // SAFETY: as above.
    (unsafe { _AXUIElementGetWindow(element.0, &mut number) } == 0 && number != 0).then_some(number)
}

/// "pid:window number", what the lender knows a window by.
fn address(pid: i32, number: u32) -> String {
    format!("{pid}:{number}")
}

fn parse_address(address: &str) -> Option<(i32, u32)> {
    let (pid, number) = address.split_once(':')?;
    Some((pid.parse().ok()?, number.parse().ok()?))
}

fn info(window: &Owned) -> Option<WindowInfo> {
    let (pid, number) = (pid_of(window)?, number_of(window)?);
    let title = attribute(window, "AXTitle")
        .map(|t| rust_string(t.0))
        .unwrap_or_default();
    // Pokey's own windows are never lent.
    let class = if pid == std::process::id() as i32 {
        "pokey".to_string()
    } else {
        format!("app {pid}")
    };
    Some(WindowInfo {
        address: address(pid, number),
        title,
        class,
        workspace: String::new(),
        rect: rect_of(window)?,
        floating: true,
    })
}

/// The window element an app shows with that number.
fn find_window(pid: i32, number: u32) -> Option<Owned> {
    // SAFETY: creating an element for a process id.
    let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) })?;
    let windows = attribute(&app, "AXWindows")?;
    // SAFETY: windows is a CFArray of AX elements.
    let count = unsafe { CFArrayGetCount(windows.0) };
    (0..count).find_map(|i| {
        // SAFETY: i is in range; the value is borrowed, so retain it.
        let window = unsafe { CFArrayGetValueAtIndex(windows.0, i) };
        let window = Owned(unsafe { CFRetain(window) });
        (number_of(&window) == Some(number)).then_some(window)
    })
}

/// The window that holds `element` (which may be the window itself).
fn window_of(element: Owned) -> Option<Owned> {
    if number_of(&element).is_some() {
        return Some(element);
    }
    attribute(&element, "AXWindow")
}

/// Just past the right end of all the displays, and their top.
fn beyond() -> (f64, f64) {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: both pointers are valid for the sizes given.
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    let bounds: Vec<CGRect> = ids[..count as usize]
        .iter()
        // SAFETY: a plain query.
        .map(|&id| unsafe { CGDisplayBounds(id) })
        .collect();
    let right = bounds
        .iter()
        .map(|b| b.origin.x + b.size.width)
        .fold(0.0, f64::max);
    let top = bounds.iter().map(|b| b.origin.y).fold(0.0, f64::min);
    (right + GAP, top)
}

/// The parked windows' numbers and where they are, for [`ParkedScreen`].
static PARKED: LazyLock<Mutex<HashMap<u32, Rect>>> = LazyLock::new(Default::default);

fn note_parked(number: u32, rect: Option<Rect>) {
    if let Ok(mut parked) = PARKED.lock() {
        match rect {
            Some(rect) => parked.insert(number, rect),
            None => parked.remove(&number),
        };
    }
}

#[derive(Default)]
pub struct MacParking {
    /// The parked windows, by address: the element and where it came from.
    parked: HashMap<String, (Owned, Rect)>,
    /// Where each parked window waits (its left side).
    slots: HashMap<String, f64>,
    /// Where parked windows are listed ([`crate::lend::PARKED_FILE`]).
    saved: Option<std::path::PathBuf>,
    /// Buttons held, for drags.
    held: Vec<u32>,
}

impl MacParking {
    pub fn new(saved: Option<std::path::PathBuf>) -> MacParking {
        MacParking {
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
            .map(|(address, (_, r))| format!("{address} {} {} {} {}\n", r.x, r.y, r.w, r.h))
            .collect();
        let _ = std::fs::write(path, lines);
    }

    fn element(&self, address: &str) -> Option<Owned> {
        if let Some((element, _)) = self.parked.get(address) {
            return Some(element.clone());
        }
        let (pid, number) = parse_address(address)?;
        find_window(pid, number)
    }

    fn focused_window(&self) -> Option<Owned> {
        // SAFETY: the system-wide element is always there.
        let system = Owned::new(unsafe { AXUIElementCreateSystemWide() })?;
        let app = attribute(&system, "AXFocusedApplication")?;
        attribute(&app, "AXFocusedWindow")
    }
}

/// Posts a made-up event to an app.
fn post(pid: i32, event: CFTypeRef) {
    if event.is_null() {
        return;
    }
    // SAFETY: event is a live CGEvent we made; we release our reference.
    unsafe {
        CGEventPostToPid(pid, event);
        CFRelease(event);
    }
}

/// Modifier names as event flags.
fn flags(mods: &[&str]) -> u64 {
    mods.iter()
        .map(|m| match *m {
            "SHIFT" => 0x2_0000,
            "CTRL" => 0x4_0000,
            "ALT" => 0x8_0000,
            "SUPER" => 0x10_0000,
            _ => 0,
        })
        .fold(0, |all, f| all | f)
}

/// An evdev key code as a macOS key code.
fn mac_key(key: u32) -> Option<u16> {
    let key = u16::try_from(key).ok()?;
    keycode::KeyMap::from_key_mapping(keycode::KeyMapping::Evdev(key))
        .ok()
        .map(|k| k.mac)
}

impl Parking for MacParking {
    fn focused(&mut self) -> Result<Option<WindowInfo>> {
        Ok(self.focused_window().as_ref().and_then(info))
    }

    fn window_at(&mut self, x: f64, y: f64) -> Result<Option<WindowInfo>> {
        // SAFETY: the system-wide element is always there.
        let Some(system) = Owned::new(unsafe { AXUIElementCreateSystemWide() }) else {
            return Ok(None);
        };
        let mut element: CFTypeRef = std::ptr::null();
        // SAFETY: element receives a +1 reference.
        let error =
            unsafe { AXUIElementCopyElementAtPosition(system.0, x as f32, y as f32, &mut element) };
        if error != 0 {
            return Ok(None);
        }
        Ok(Owned::new(element)
            .and_then(window_of)
            .as_ref()
            .and_then(info))
    }

    fn drag_probe(&mut self) -> Result<Option<(WindowInfo, (f64, f64))>> {
        let Some(window) = self.focused()? else {
            return Ok(None);
        };
        // SAFETY: an event made only to read where the pointer is.
        let Some(event) = Owned::new(unsafe { CGEventCreate(std::ptr::null()) }) else {
            return Ok(None);
        };
        // SAFETY: event is live.
        let at = unsafe { CGEventGetLocation(event.0) };
        Ok(Some((window, (at.x, at.y))))
    }

    fn park(&mut self, window: &WindowInfo, size: (u32, u32)) -> Result<Rect> {
        let Some(element) = self.element(&window.address) else {
            bail!("the window closed");
        };
        let (start, y) = beyond();
        let x = match self.slots.values().copied().reduce(f64::max) {
            Some(last) => last + SLOT,
            None => start,
        };
        // Listed first: if it only gets halfway, `unpark` knows its home.
        self.parked
            .insert(window.address.clone(), (element.clone(), window.rect));
        self.slots.insert(window.address.clone(), x);
        self.save();
        resize_to(&element, f64::from(size.0), f64::from(size.1))?;
        move_to(&element, x, y)?;
        let rect = rect_of(&element).ok_or_else(|| anyhow!("the window closed"))?;
        if let Some((_, number)) = parse_address(&window.address) {
            note_parked(number, Some(rect));
        }
        Ok(rect)
    }

    fn window(&mut self, address: &str) -> Result<Option<WindowInfo>> {
        let found = self.element(address).as_ref().and_then(info);
        if let (Some(found), Some((_, number))) = (&found, parse_address(address))
            && self.parked.contains_key(address)
        {
            note_parked(number, Some(found.rect));
        }
        Ok(found)
    }

    fn resize(&mut self, address: &str, size: (u32, u32)) -> Result<Rect> {
        let Some(element) = self.element(address) else {
            bail!("the window closed");
        };
        resize_to(&element, f64::from(size.0), f64::from(size.1))?;
        let rect = rect_of(&element).ok_or_else(|| anyhow!("the window closed"))?;
        if let Some((_, number)) = parse_address(address) {
            note_parked(number, Some(rect));
        }
        Ok(rect)
    }

    fn unpark(&mut self, window: &WindowInfo) -> Result<()> {
        self.slots.remove(&window.address);
        let parked = self.parked.remove(&window.address);
        self.save();
        if let Some((_, number)) = parse_address(&window.address) {
            note_parked(number, None);
        }
        let Some((element, home)) = parked else {
            return Ok(());
        };
        move_to(&element, home.x, home.y)?;
        resize_to(&element, home.w, home.h)
    }

    fn pointer(&mut self, address: &str, at: (f64, f64), input: &Input) -> Result<bool> {
        let Some((pid, number)) = parse_address(address) else {
            return Ok(true);
        };
        let point = CGPoint { x: at.0, y: at.1 };
        let aim = |event: CFTypeRef| {
            if !event.is_null() {
                // SAFETY: event is live.
                unsafe {
                    CGEventSetIntegerValueField(event, WINDOW_UNDER_POINTER, i64::from(number));
                    CGEventSetIntegerValueField(event, WINDOW_THAT_CAN_HANDLE, i64::from(number));
                }
            }
            event
        };
        match *input {
            Input::Motion { .. } => {
                // A drag while a button is held.
                let (kind, button) = match self.held.last() {
                    Some(0x111) => (7, 1),
                    Some(0x112) => (27, 2),
                    Some(_) => (6, 0),
                    None => (5, 0),
                };
                // SAFETY: making an event.
                post(
                    pid,
                    aim(unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, point, button) }),
                );
            }
            Input::Button { button, pressed } => {
                let (down, up, number_of_button) = match button {
                    0x111 => (3, 4, 1),
                    0x112 => (25, 26, 2),
                    _ => (1, 2, 0),
                };
                if pressed {
                    self.held.push(button);
                } else {
                    self.held.retain(|b| *b != button);
                }
                let kind = if pressed { down } else { up };
                // SAFETY: making an event.
                let event = aim(unsafe {
                    CGEventCreateMouseEvent(std::ptr::null(), kind, point, number_of_button)
                });
                if !event.is_null() {
                    // SAFETY: event is live.
                    unsafe { CGEventSetIntegerValueField(event, CLICK_STATE, 1) };
                }
                post(pid, event);
            }
            Input::ScrollDiscrete { axis, value } => {
                let lines = -value / 120;
                let (vertical, horizontal) = if axis == 0 { (lines, 0) } else { (0, lines) };
                // SAFETY: making an event (line units).
                let event = unsafe {
                    CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, vertical, horizontal, 0)
                };
                if !event.is_null() {
                    // SAFETY: event is live.
                    unsafe { CGEventSetLocation(event, point) };
                }
                post(pid, aim(event));
            }
            Input::Scroll { axis, value } => {
                let pixels = -value.round() as i32;
                let (vertical, horizontal) = if axis == 0 { (pixels, 0) } else { (0, pixels) };
                // SAFETY: making an event (pixel units).
                let event = unsafe {
                    CGEventCreateScrollWheelEvent2(std::ptr::null(), 0, 2, vertical, horizontal, 0)
                };
                if !event.is_null() {
                    // SAFETY: event is live.
                    unsafe { CGEventSetLocation(event, point) };
                }
                post(pid, aim(event));
            }
            Input::Key { .. } => return Ok(false),
        }
        Ok(true)
    }

    fn send_key(&mut self, address: &str, mods: &[&str], key: u32) -> Result<()> {
        let Some((pid, _)) = parse_address(address) else {
            bail!("the window closed");
        };
        let Some(code) = mac_key(key) else {
            bail!("no Mac key for evdev code {key}");
        };
        let held = flags(mods);
        for down in [true, false] {
            // SAFETY: making an event.
            let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), code, down) };
            if !event.is_null() {
                // SAFETY: event is live.
                unsafe { CGEventSetFlags(event, held) };
            }
            post(pid, event);
        }
        Ok(())
    }

    fn close(&mut self) {}
}

/// Captures lent windows: parked ones by window number (they are off every
/// display), others from the screen.
pub struct ParkedScreen;

impl Screen for ParkedScreen {
    fn grab(&mut self, rect: Rect) -> Result<Image> {
        let number = PARKED.lock().ok().and_then(|parked| {
            parked
                .iter()
                .find(|(_, r)| (r.x - rect.x).abs() < 2.0 && (r.y - rect.y).abs() < 2.0)
                .map(|(n, _)| *n)
        });
        let Some(number) = number else {
            return crate::visit::screen::native()?.grab(rect);
        };
        let null = CGRect {
            origin: CGPoint {
                x: f64::INFINITY,
                y: f64::INFINITY,
            },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        // SAFETY: a plain call; the image comes back with a +1 reference.
        let image = Owned::new(unsafe {
            CGWindowListCreateImage(
                null,
                LIST_INCLUDING_WINDOW,
                number,
                IMAGE_IGNORE_FRAMING | IMAGE_NOMINAL,
            )
        })
        .ok_or_else(|| {
            anyhow!("could not copy the lent window (Pokey may need Screen Recording)")
        })?;
        // SAFETY: plain queries on a live image.
        let (width, height, row, bits) = unsafe {
            (
                CGImageGetWidth(image.0),
                CGImageGetHeight(image.0),
                CGImageGetBytesPerRow(image.0),
                CGImageGetBitsPerPixel(image.0),
            )
        };
        if bits != 32 || width == 0 || height == 0 || row < width * 4 {
            bail!("the window copy came in a form Pokey can't read ({bits} bits a pixel)");
        }
        // SAFETY: the provider is borrowed from the image; the data is ours.
        let data = Owned::new(unsafe { CGDataProviderCopyData(CGImageGetDataProvider(image.0)) })
            .ok_or_else(|| anyhow!("could not read the window copy"))?;
        // SAFETY: the pointer is valid for the data's length while it lives.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                CFDataGetBytePtr(data.0),
                CFDataGetLength(data.0).max(0) as usize,
            )
        };
        if bytes.len() < row * height {
            bail!("the window copy is shorter than it says");
        }
        // BGRA, rows padded to `row` bytes.
        let mut rgb = Vec::with_capacity(width * height * 3);
        for line in bytes.chunks_exact(row).take(height) {
            for pixel in line[..width * 4].as_chunks::<4>().0 {
                rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
            }
        }
        Ok(Image {
            width: width as u32,
            height: height as u32,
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
        let [address, x, y, w, h] = parts[..] else {
            continue;
        };
        let (Some((pid, number)), Ok(x), Ok(y), Ok(w), Ok(h)) = (
            parse_address(address),
            x.parse::<f64>(),
            y.parse::<f64>(),
            w.parse::<f64>(),
            h.parse::<f64>(),
        ) else {
            continue;
        };
        if let Some(window) = find_window(pid, number) {
            let _ = move_to(&window, x, y);
            let _ = resize_to(&window, w, h);
        }
    }
    let _ = std::fs::remove_file(saved);
}
