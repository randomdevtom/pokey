//! Grabbing a small region of this computer's screen, for the bubble.
//!
//! Hyprland: wlr-screencopy region capture (no portal dialog: the open door
//! is the consent). Windows: GDI `BitBlt` from the screen. macOS:
//! CoreGraphics, which needs the Screen Recording permission.

use anyhow::Result;

use crate::desktop::Rect;

/// An RGB picture, 3 bytes a pixel, rows top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Image {
    /// A same-size image scaled down (or up) to `width`×`height`, nearest
    /// pixel.
    pub fn resized(&self, width: u32, height: u32) -> Image {
        if (width, height) == (self.width, self.height) {
            return self.clone();
        }
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            let sy = (y as u64 * self.height as u64 / height as u64) as u32;
            for x in 0..width {
                let sx = (x as u64 * self.width as u64 / width as u64) as u32;
                let i = ((sy * self.width + sx) * 3) as usize;
                rgb.extend_from_slice(&self.rgb[i..i + 3]);
            }
        }
        Image { width, height, rgb }
    }
}

impl Image {
    /// Scaled down (never up) to fit `max_w`×`max_h`, keeping its shape.
    /// Each pixel averages the ones it covers, so text doesn't shimmer.
    pub fn shrunk_to_fit(&self, max_w: u32, max_h: u32) -> Image {
        let scale = (f64::from(max_w) / f64::from(self.width))
            .min(f64::from(max_h) / f64::from(self.height))
            .min(1.0);
        let w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let h = ((f64::from(self.height) * scale).round() as u32).max(1);
        if (w, h) == (self.width, self.height) {
            return self.clone();
        }
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            let y0 = (u64::from(y) * u64::from(self.height) / u64::from(h)) as u32;
            let y1 =
                ((u64::from(y + 1) * u64::from(self.height) / u64::from(h)) as u32).max(y0 + 1);
            for x in 0..w {
                let x0 = (u64::from(x) * u64::from(self.width) / u64::from(w)) as u32;
                let x1 =
                    ((u64::from(x + 1) * u64::from(self.width) / u64::from(w)) as u32).max(x0 + 1);
                let mut sum = [0u32; 3];
                for sy in y0..y1 {
                    let row = (sy * self.width) as usize * 3;
                    for sx in x0..x1 {
                        let i = row + sx as usize * 3;
                        sum[0] += u32::from(self.rgb[i]);
                        sum[1] += u32::from(self.rgb[i + 1]);
                        sum[2] += u32::from(self.rgb[i + 2]);
                    }
                }
                let n = (x1 - x0) * (y1 - y0);
                rgb.extend(sum.map(|c| ((c + n / 2) / n) as u8));
            }
        }
        Image {
            width: w,
            height: h,
            rgb,
        }
    }

    /// [`Image::shrunk_to_fit`], quickly: each pixel the average of four
    /// samples rather than of everything under it. For video, where frames
    /// a second matter more than the last bit of sharpness.
    pub fn shrunk_fast(&self, max_w: u32, max_h: u32) -> Image {
        let scale = (f64::from(max_w) / f64::from(self.width))
            .min(f64::from(max_h) / f64::from(self.height))
            .min(1.0);
        let w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let h = ((f64::from(self.height) * scale).round() as u32).max(1);
        if (w, h) == (self.width, self.height) {
            return self.clone();
        }
        let (sw, sh) = (self.width as usize, self.height as usize);
        // Two sample columns and rows per target one, a quarter and three
        // quarters across it, worked out once.
        let at = |i: u32, n: u32, of: usize, quarter: u64| -> usize {
            ((u64::from(i) * 4 + quarter) * of as u64 / (u64::from(n) * 4)).min(of as u64 - 1)
                as usize
        };
        let xs: Vec<(usize, usize)> = (0..w)
            .map(|x| (at(x, w, sw, 1) * 3, at(x, w, sw, 3) * 3))
            .collect();
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for (y, out) in rgb.chunks_exact_mut(w as usize * 3).enumerate() {
            let y = y as u32;
            let top = &self.rgb[at(y, h, sh, 1) * sw * 3..][..sw * 3];
            let bottom = &self.rgb[at(y, h, sh, 3) * sw * 3..][..sw * 3];
            for (pixel, &(a, b)) in out.as_chunks_mut::<3>().0.iter_mut().zip(&xs) {
                for c in 0..3 {
                    let sum = u16::from(top[a + c])
                        + u16::from(top[b + c])
                        + u16::from(bottom[a + c])
                        + u16::from(bottom[b + c]);
                    pixel[c] = ((sum + 2) / 4) as u8;
                }
            }
        }
        Image {
            width: w,
            height: h,
            rgb,
        }
    }
}

/// Grabs regions of the screen. Lives on one thread.
pub trait Screen {
    /// The pixels of `rect` (desktop coordinates, logical pixels), scaled to
    /// `rect`'s size.
    fn grab(&mut self, rect: Rect) -> Result<Image>;
}

/// This computer's screen.
pub fn native() -> Result<Box<dyn Screen>> {
    #[cfg(target_os = "linux")]
    {
        match linux::Screencopy::connect() {
            Ok(screencopy) => Ok(Box::new(screencopy)),
            Err(_) if crate::kde::running() => Ok(Box::new(Kde)),
            Err(e) => Err(e),
        }
    }
    #[cfg(windows)]
    {
        Ok(Box::new(windows::Gdi))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::Quartz))
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        anyhow::bail!("screen capture is not supported on this system")
    }
}

/// A screen that grabs the next picture on its own thread while the last
/// one is being encoded: the compositor's copy (most of a grab) and the
/// encoding overlap, so frames come about twice as often. A picture is one
/// frame older when it's used.
pub fn prefetching(
    make: std::sync::Arc<dyn Fn() -> Result<Box<dyn Screen>> + Send + Sync>,
) -> Result<Box<dyn Screen>> {
    use std::sync::mpsc;
    let (ask, asked) = mpsc::sync_channel::<Rect>(1);
    let (give, given) = mpsc::sync_channel::<(Rect, Result<Image>)>(1);
    let (ready, made) = mpsc::sync_channel::<Result<()>>(1);
    std::thread::Builder::new()
        .name("pokey-grab".into())
        .spawn(move || {
            let mut screen = match make() {
                Ok(screen) => {
                    let _ = ready.send(Ok(()));
                    screen
                }
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            while let Ok(rect) = asked.recv() {
                if give.send((rect, screen.grab(rect))).is_err() {
                    return;
                }
            }
        })?;
    made.recv()
        .map_err(|_| anyhow::anyhow!("the screen thread stopped"))??;
    Ok(Box::new(Prefetch {
        ask,
        given,
        pending: None,
    }))
}

struct Prefetch {
    ask: std::sync::mpsc::SyncSender<Rect>,
    given: std::sync::mpsc::Receiver<(Rect, Result<Image>)>,
    /// The region being grabbed ahead.
    pending: Option<Rect>,
}

impl Prefetch {
    fn request(&mut self, rect: Rect) -> Result<()> {
        self.ask
            .send(rect)
            .map_err(|_| anyhow::anyhow!("the screen thread stopped"))?;
        self.pending = Some(rect);
        Ok(())
    }

    fn take(&mut self) -> Result<(Rect, Result<Image>)> {
        self.pending = None;
        self.given
            .recv()
            .map_err(|_| anyhow::anyhow!("the screen thread stopped"))
    }
}

impl Screen for Prefetch {
    fn grab(&mut self, rect: Rect) -> Result<Image> {
        let image = match self.pending {
            Some(ahead) if ahead == rect => self.take()?.1,
            ahead => {
                // Another region now (the visitor moved to another
                // monitor, or the bubble moved): grab this one first.
                if ahead.is_some() {
                    let _ = self.take()?;
                }
                self.request(rect)?;
                self.take()?.1
            }
        };
        self.request(rect)?;
        image
    }
}

/// A made-up screen: a dark grid with soft colors, so the bubble has
/// something to show in fake-friend mode.
pub struct FakeScreen;

impl Screen for FakeScreen {
    fn grab(&mut self, rect: Rect) -> Result<Image> {
        let (width, height) = (rect.w.round() as u32, rect.h.round() as u32);
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                let (dx, dy) = (rect.x + x as f64, rect.y + y as f64);
                let grid = dx.rem_euclid(60.0) < 1.5 || dy.rem_euclid(60.0) < 1.5;
                let pixel = if grid {
                    [70, 66, 80]
                } else {
                    [
                        (30.0 + 40.0 * (dx / 1920.0)) as u8,
                        (28.0 + 30.0 * (dy / 1080.0)) as u8,
                        48,
                    ]
                };
                rgb.extend_from_slice(&pixel);
            }
        }
        Ok(Image { width, height, rgb })
    }
}

/// KDE Plasma, whose KWin has no wlr-screencopy: pictures through
/// KWin's own screenshot interface.
#[cfg(target_os = "linux")]
struct Kde;

#[cfg(target_os = "linux")]
impl Screen for Kde {
    fn grab(&mut self, rect: Rect) -> Result<Image> {
        crate::kde::grab(rect)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use anyhow::{Context, Result, bail};
    use smithay_client_toolkit::{
        delegate_output, delegate_registry, delegate_shm,
        output::{OutputHandler, OutputState},
        reexports::client::{
            Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
            globals::{GlobalList, registry_queue_init},
            protocol::{wl_output, wl_shm},
        },
        registry::{ProvidesRegistryState, RegistryState},
        registry_handlers,
        shm::{Shm, ShmHandler, slot::SlotPool},
    };
    use wayland_protocols_wlr::screencopy::v1::client::{
        zwlr_screencopy_frame_v1::{self, Flags, ZwlrScreencopyFrameV1},
        zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    };

    use super::{Image, Screen};
    use crate::desktop::Rect;

    pub struct Screencopy {
        queue: EventQueue<State>,
        state: State,
        manager: ZwlrScreencopyManagerV1,
    }

    #[derive(Default, Clone, Copy)]
    struct BufferInfo {
        format: u32,
        width: u32,
        height: u32,
        stride: u32,
    }

    #[derive(Default)]
    struct Frame {
        buffer: Option<BufferInfo>,
        buffer_done: bool,
        y_invert: bool,
        ready: bool,
        failed: bool,
    }

    struct State {
        registry: RegistryState,
        outputs: OutputState,
        shm: Shm,
        pool: SlotPool,
        frame: Frame,
    }

    impl Screencopy {
        pub fn connect() -> Result<Screencopy> {
            let conn = Connection::connect_to_env()?;
            let (globals, mut queue): (GlobalList, EventQueue<State>) = registry_queue_init(&conn)?;
            let qh = queue.handle();
            let manager: ZwlrScreencopyManagerV1 = globals
                .bind(&qh, 1..=3, ())
                .context("the compositor does not offer wlr-screencopy")?;
            let shm = Shm::bind(&globals, &qh)?;
            let pool = SlotPool::new(480 * 300 * 4 * 2, &shm)?;
            let mut state = State {
                registry: RegistryState::new(&globals),
                outputs: OutputState::new(&globals, &qh),
                shm,
                pool,
                frame: Frame::default(),
            };
            // Learn the outputs and where they are.
            queue.roundtrip(&mut state)?;
            queue.roundtrip(&mut state)?;
            Ok(Screencopy {
                queue,
                state,
                manager,
            })
        }
    }

    impl Screen for Screencopy {
        fn grab(&mut self, rect: Rect) -> Result<Image> {
            let (cx, cy) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            let found = self.state.outputs.outputs().find_map(|output| {
                let info = self.state.outputs.info(&output)?;
                let (ox, oy) = info.logical_position?;
                let (ow, oh) = info.logical_size?;
                let area = Rect {
                    x: ox as f64,
                    y: oy as f64,
                    w: ow as f64,
                    h: oh as f64,
                };
                area.contains(cx, cy).then_some((output, area))
            });
            let Some((output, area)) = found else {
                bail!("no screen at {cx},{cy}");
            };
            // The region, inside that output, in its logical coordinates.
            let x = (rect.x - area.x).clamp(0.0, (area.w - 1.0).max(0.0));
            let y = (rect.y - area.y).clamp(0.0, (area.h - 1.0).max(0.0));
            let w = rect.w.min(area.w - x);
            let h = rect.h.min(area.h - y);

            self.state.frame = Frame::default();
            let qh = self.queue.handle();
            let frame = self.manager.capture_output_region(
                0,
                &output,
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                h.round() as i32,
                &qh,
                (),
            );
            let version = frame.version();
            // Wait for the buffer description (and BufferDone on v3).
            while self.state.frame.buffer.is_none()
                || (version >= 3 && !self.state.frame.buffer_done)
            {
                if self.state.frame.failed {
                    frame.destroy();
                    bail!("screen capture refused");
                }
                self.queue.blocking_dispatch(&mut self.state)?;
            }
            let info = self.state.frame.buffer.expect("buffer described");
            let format = wl_shm::Format::try_from(info.format)
                .map_err(|_| anyhow::anyhow!("unknown pixel format {}", info.format))?;
            let (buffer, _) = self.state.pool.create_buffer(
                info.width as i32,
                info.height as i32,
                info.stride as i32,
                format,
            )?;
            frame.copy(buffer.wl_buffer());
            while !self.state.frame.ready {
                if self.state.frame.failed {
                    frame.destroy();
                    bail!("screen capture failed");
                }
                self.queue.blocking_dispatch(&mut self.state)?;
            }
            frame.destroy();

            let canvas = self
                .state
                .pool
                .canvas(&buffer)
                .context("capture buffer is gone")?;
            // Little-endian: [A|X]RGB8888 is B,G,R,A in memory and
            // [A|X]BGR8888 is R,G,B,A.
            let bgr = !matches!(format, wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888);
            let (width, height) = (info.width as usize, info.height as usize);
            let mut rgb = vec![0u8; width * height * 3];
            for (row, out) in rgb.chunks_exact_mut(width * 3).enumerate() {
                let source = if self.state.frame.y_invert {
                    height - 1 - row
                } else {
                    row
                };
                let start = source * info.stride as usize;
                let line = &canvas[start..start + width * 4];
                let pixels = line.as_chunks::<4>().0.iter();
                if bgr {
                    for (o, p) in out.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
                        *o = [p[2], p[1], p[0]];
                    }
                } else {
                    for (o, p) in out.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
                        *o = [p[0], p[1], p[2]];
                    }
                }
            }
            let image = Image {
                width: info.width,
                height: info.height,
                rgb,
            };
            // Scaled outputs give more pixels than logical ones.
            Ok(image.resized(w.round() as u32, h.round() as u32))
        }
    }

    impl Dispatch<ZwlrScreencopyManagerV1, ()> for State {
        fn event(
            _: &mut Self,
            _: &ZwlrScreencopyManagerV1,
            _: <ZwlrScreencopyManagerV1 as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &ZwlrScreencopyFrameV1,
            event: zwlr_screencopy_frame_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let frame = &mut state.frame;
            match event {
                zwlr_screencopy_frame_v1::Event::Buffer {
                    format: WEnum::Value(format),
                    width,
                    height,
                    stride,
                } => {
                    let supported = matches!(
                        format,
                        wl_shm::Format::Xrgb8888
                            | wl_shm::Format::Argb8888
                            | wl_shm::Format::Xbgr8888
                            | wl_shm::Format::Abgr8888
                    );
                    if supported && frame.buffer.is_none() {
                        frame.buffer = Some(BufferInfo {
                            format: format.into(),
                            width,
                            height,
                            stride,
                        });
                    }
                }
                zwlr_screencopy_frame_v1::Event::BufferDone => frame.buffer_done = true,
                zwlr_screencopy_frame_v1::Event::Flags {
                    flags: WEnum::Value(flags),
                } => frame.y_invert = flags.contains(Flags::YInvert),
                zwlr_screencopy_frame_v1::Event::Ready { .. } => frame.ready = true,
                zwlr_screencopy_frame_v1::Event::Failed => frame.failed = true,
                _ => {}
            }
        }
    }

    impl OutputHandler for State {
        fn output_state(&mut self) -> &mut OutputState {
            &mut self.outputs
        }
        fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
        fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        }
        fn output_destroyed(
            &mut self,
            _: &Connection,
            _: &QueueHandle<Self>,
            _: wl_output::WlOutput,
        ) {
        }
    }

    impl ShmHandler for State {
        fn shm_state(&mut self) -> &mut Shm {
            &mut self.shm
        }
    }

    impl ProvidesRegistryState for State {
        fn registry(&mut self) -> &mut RegistryState {
            &mut self.registry
        }
        registry_handlers![OutputState];
    }

    delegate_output!(State);
    delegate_shm!(State);
    delegate_registry!(State);
}

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::{Context, Result, bail};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    // The older capture call: ScreenCaptureKit, its replacement, only
    // hands out frames asynchronously, and the bubble wants one now.
    #[allow(deprecated)]
    use objc2_core_graphics::CGWindowListCreateImage;
    use objc2_core_graphics::{
        CGDataProvider, CGImage, CGPreflightScreenCaptureAccess, CGWindowImageOption,
        CGWindowListOption,
    };

    use super::{Image, Screen};
    use crate::desktop::Rect;

    pub struct Quartz;

    impl Screen for Quartz {
        fn grab(&mut self, rect: Rect) -> Result<Image> {
            if !CGPreflightScreenCaptureAccess() {
                bail!(
                    "Pokey may not record the screen: allow it in System Settings, Privacy & Security, Screen Recording"
                );
            }
            let bounds = CGRect {
                origin: CGPoint {
                    x: rect.x,
                    y: rect.y,
                },
                size: CGSize {
                    width: rect.w,
                    height: rect.h,
                },
            };
            // One pixel per point even on Retina screens: the bubble is
            // small anyway, and half the pixels are a quarter of the work.
            #[allow(deprecated)]
            let image = CGWindowListCreateImage(
                bounds,
                CGWindowListOption::OptionOnScreenOnly,
                0,
                CGWindowImageOption::NominalResolution,
            )
            .context("could not copy the screen")?;
            let width = CGImage::width(Some(&image));
            let height = CGImage::height(Some(&image));
            let row = CGImage::bytes_per_row(Some(&image));
            let bits = CGImage::bits_per_pixel(Some(&image));
            if bits != 32 || width == 0 || height == 0 || row < width * 4 {
                bail!("the screen copy came in a form Pokey can't read ({bits} bits a pixel)");
            }
            let provider = CGImage::data_provider(Some(&image));
            let data = CGDataProvider::data(provider.as_deref())
                .context("could not read the screen copy")?
                .to_vec();
            if data.len() < row * height {
                bail!("the screen copy is shorter than it says");
            }
            // BGRA, rows padded to `row` bytes.
            let mut rgb = Vec::with_capacity(width * height * 3);
            for line in data.chunks_exact(row).take(height) {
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
}

#[cfg(windows)]
mod windows {
    use anyhow::{Result, bail};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SRCCOPY, SelectObject,
    };

    use super::{Image, Screen};
    use crate::desktop::Rect;

    pub struct Gdi;

    impl Screen for Gdi {
        fn grab(&mut self, rect: Rect) -> Result<Image> {
            let (x, y) = (rect.x.round() as i32, rect.y.round() as i32);
            let (w, h) = (rect.w.round() as i32, rect.h.round() as i32);
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            // SAFETY: plain GDI calls on handles created and released here.
            let copied = unsafe {
                let screen = GetDC(std::ptr::null_mut());
                let memory = CreateCompatibleDC(screen);
                let bitmap = CreateCompatibleBitmap(screen, w, h);
                let old = SelectObject(memory, bitmap);
                let ok = BitBlt(memory, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT) != 0;
                SelectObject(memory, old);
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader = BITMAPINFOHEADER {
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
                    &mut info,
                    DIB_RGB_COLORS,
                );
                DeleteObject(bitmap);
                DeleteDC(memory);
                ReleaseDC(std::ptr::null_mut(), screen);
                ok && lines == h
            };
            if !copied {
                bail!("could not copy the screen");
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
}

#[cfg(test)]
mod shrink_tests {
    use super::Image;

    #[test]
    fn shrinking_averages_and_keeps_the_shape() {
        // 4x2 of black/white columns shrinks to 2x1 mid-grey.
        let mut rgb = Vec::new();
        for _ in 0..2 {
            for x in 0..4 {
                let v = if x % 2 == 0 { 0 } else { 254 };
                rgb.extend_from_slice(&[v, v, v]);
            }
        }
        let image = Image {
            width: 4,
            height: 2,
            rgb,
        };
        let small = image.shrunk_to_fit(2, 2);
        assert_eq!((small.width, small.height), (2, 1));
        assert!(small.rgb.iter().all(|&c| c == 127));
        // Never scaled up.
        assert_eq!(image.shrunk_to_fit(100, 100).width, 4);
    }
}
