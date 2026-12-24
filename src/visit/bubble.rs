//! The bubble: a live view of the friend's whole screen, shrunk, while you
//! visit.
//!
//! The owner's side grabs the monitor the visitor is on, shrinks it to fit
//! [`WIDTH`]×[`HEIGHT`] up to [`FPS`] times a second, skips unchanged frames
//! (unless the visitor moved), and sends JPEGs. The
//! visitor acknowledges each frame; at most [`IN_FLIGHT`] are unacknowledged,
//! so a slow connection gets fewer frames instead of a growing delay.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use super::{
    screen::{Image, Screen},
    video::{self, VideoEncoder},
};
use crate::{
    desktop::Rect,
    protocol::{Message, Outbox},
};

pub const WIDTH: f64 = 480.0;
pub const HEIGHT: f64 = 300.0;
/// The largest frame sent for the full-screen view: 540p. Smooth beats
/// sharp here: a quarter of full HD's pixels to grab, squeeze and send, so
/// many more frames a second.
pub const FULL_W: u32 = 960;
pub const FULL_H: u32 = 540;
/// Frames a second at most; acknowledgements slow it to what the
/// connection and the visitor's computer keep up with.
const FPS: u64 = 30;
/// The full-screen view aims higher: as smooth as the owner's computer can
/// grab and encode (a slower one just sends fewer).
const VIDEO_FPS: u64 = 60;
/// Bubble frames sent ahead of the visitor's acknowledgements.
const IN_FLIGHT: usize = 3;
/// Video frames sent ahead: small, and over the internet an acknowledgement
/// takes 100-250 ms, so 3 would cap the full view at 12-30 fps.
const VIDEO_IN_FLIGHT: usize = 8;
const QUALITY: u8 = 80;
/// Frames not acknowledged after this long count as lost.
pub const STALL: Duration = Duration::from_secs(1);

/// Where to look: the visitor's position and how far along the entry edge
/// it is (0..1), on the owner's desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    /// The visitor: where frames go.
    pub to: crate::protocol::Peer,
    pub bounds: Rect,
    /// The monitor the visitor is on: what the bubble shows.
    pub screen: Rect,
    pub x: f64,
    pub y: f64,
    pub along: f64,
    /// The visitor shows my screen full-size, not in the bubble.
    pub full: bool,
    /// In battle: where my own pointer is, so the visitor can aim at it.
    pub owner: Option<(f64, f64)>,
}

/// The owner's end: a thread that grabs and sends frames while there is a
/// target.
pub struct Streamer {
    target: watch::Sender<Option<Target>>,
    in_flight: Arc<AtomicUsize>,
    /// The visitor lost track of the video: start a fresh picture.
    keyframe: Arc<AtomicBool>,
}

impl Streamer {
    /// `screen` is created on the streaming thread, when the first visitor
    /// arrives.
    pub fn spawn(
        screen: impl Fn() -> Result<Box<dyn Screen>> + Send + Sync + 'static,
        out: Outbox,
    ) -> Streamer {
        let screen: std::sync::Arc<dyn Fn() -> Result<Box<dyn Screen>> + Send + Sync> =
            std::sync::Arc::new(screen);
        let screen = move || super::screen::prefetching(screen.clone());
        let (target, target_rx) = watch::channel(None);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let keyframe = Arc::new(AtomicBool::new(false));
        let counter = in_flight.clone();
        let wants_keyframe = keyframe.clone();
        let spawned = std::thread::Builder::new()
            .name("pokey-bubble".into())
            .spawn(move || stream(screen, target_rx, counter, wants_keyframe, out));
        if let Err(e) = spawned {
            warn!("cannot show the bubble: {e}");
        }
        Streamer {
            target,
            in_flight,
            keyframe,
        }
    }

    /// The visitor asked for a fresh picture.
    pub fn want_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }

    pub fn follow(&self, target: Option<Target>) {
        if target.is_none() {
            self.in_flight.store(0, Ordering::Relaxed);
        }
        self.target.send_replace(target);
    }

    pub fn acknowledged(&self) {
        // Only this side lowers the count, so check-then-subtract is safe.
        if self.in_flight.load(Ordering::Relaxed) > 0 {
            self.in_flight.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// After this many failed grabs in a row, the grabber is made again.
const GRAB_FAILURES: u32 = 10;
/// Wait this long before making a grabber again after that failed.
const GRABBER_RETRY: Duration = Duration::from_secs(3);

fn stream(
    make_screen: impl Fn() -> Result<Box<dyn Screen>>,
    target: watch::Receiver<Option<Target>>,
    in_flight: Arc<AtomicUsize>,
    keyframe: Arc<AtomicBool>,
    out: Outbox,
) {
    let mut grabber: Option<Box<dyn Screen>> = None;
    let mut not_before = Instant::now();
    let mut failures = 0u32;
    let mut last_frame: Option<Last> = None;
    let mut encoder: Option<VideoEncoder> = None;
    let mut stats = Stats::default();
    let bubble_period = Duration::from_millis(1000 / FPS);
    let video_period = Duration::from_millis(1000 / VIDEO_FPS);
    let mut last_sent = Instant::now();
    loop {
        let started = Instant::now();
        if target.has_changed().is_err() {
            return; // the host is gone
        }
        let period = match *target.borrow() {
            Some(target) if target.full => video_period,
            _ => bubble_period,
        };
        // A frame dropped on the way never gets its acknowledgement.
        if last_sent.elapsed() > STALL {
            in_flight.store(0, Ordering::Relaxed);
        }
        let current = *target.borrow();
        match current {
            None => {
                last_frame = None;
                encoder = None;
            }
            Some(target)
                if in_flight.load(Ordering::Relaxed)
                    < if target.full {
                        VIDEO_IN_FLIGHT
                    } else {
                        IN_FLIGHT
                    } =>
            {
                if grabber.is_none() && Instant::now() >= not_before {
                    match make_screen() {
                        Ok(made) => grabber = Some(made),
                        Err(e) => {
                            warn!("cannot capture the screen for the bubble: {e:#}");
                            crate::problems::set(crate::problems::Area::Screen, screen_problem(&e));
                            not_before = Instant::now() + GRABBER_RETRY;
                        }
                    }
                }
                let Some(screen) = grabber.as_mut() else {
                    std::thread::sleep(period);
                    continue;
                };
                if keyframe.swap(false, Ordering::Relaxed)
                    && let Some(encoder) = encoder.as_mut()
                {
                    debug!("the visitor asked for a fresh picture");
                    encoder.keyframe();
                }
                let made = Instant::now();
                match frame(screen.as_mut(), target, &mut last_frame, &mut encoder) {
                    Ok(Some(message)) => {
                        stats.sent(&message, made.elapsed());
                        failures = 0;
                        crate::problems::clear(crate::problems::Area::Screen);
                        in_flight.fetch_add(1, Ordering::Relaxed);
                        last_sent = Instant::now();
                        if out.blocking_send((target.to, message)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        failures = 0;
                        crate::problems::clear(crate::problems::Area::Screen);
                    }
                    Err(e) => {
                        failures += 1;
                        debug!("bubble frame skipped: {e:#}");
                        if failures >= GRAB_FAILURES {
                            warn!("screen capture keeps failing, starting it again: {e:#}");
                            crate::problems::set(crate::problems::Area::Screen, screen_problem(&e));
                            grabber = None;
                            failures = 0;
                            not_before = Instant::now() + GRABBER_RETRY;
                        }
                    }
                }
            }
            Some(_) => stats.waited += 1, // waiting for acknowledgements
        }
        stats.report();
        std::thread::sleep(period.saturating_sub(started.elapsed()));
    }
}

/// How streaming goes, logged every few seconds while someone watches.
struct Stats {
    since: Instant,
    frames: u32,
    bytes: usize,
    busy: Duration,
    /// Ticks spent waiting for the visitor to acknowledge.
    waited: u32,
}

impl Default for Stats {
    fn default() -> Stats {
        Stats {
            since: Instant::now(),
            frames: 0,
            bytes: 0,
            busy: Duration::ZERO,
            waited: 0,
        }
    }
}

impl Stats {
    fn sent(&mut self, message: &Message, took: Duration) {
        self.frames += 1;
        self.busy += took;
        self.bytes += match message {
            Message::Video { data, .. } => data.len(),
            Message::Bubble { jpeg, .. } => jpeg.len(),
            _ => 0,
        };
    }

    fn report(&mut self) {
        let span = self.since.elapsed();
        if span < Duration::from_secs(5) {
            return;
        }
        if self.frames > 0 {
            let secs = span.as_secs_f64();
            info!(
                fps = format!("{:.1}", f64::from(self.frames) / secs),
                kbit_s = (self.bytes as f64 * 8.0 / 1000.0 / secs).round(),
                ms_per_frame = (self.busy.as_secs_f64() * 1000.0 / f64::from(self.frames)).round(),
                waiting_for_visitor = self.waited,
                "streaming your screen"
            );
        }
        *self = Stats::default();
    }
}

/// Why a visitor can't see this screen, for the window.
fn screen_problem(e: &anyhow::Error) -> String {
    if cfg!(target_os = "macos") {
        format!(
            "macOS won't let Pokey capture your screen. In System Settings, Privacy & \
             Security, Screen Recording, turn Pokey off and on again. Pokey keeps \
             trying. ({e})"
        )
    } else {
        format!("Pokey can't capture your screen. It keeps trying. ({e})")
    }
}

/// The region shown around the visitor, kept on the desktop.
/// What the bubble shows: the whole monitor the visitor is on.
pub fn region(target: &Target) -> Rect {
    let b = target.screen;
    let w = b.w;
    let h = b.h;
    Rect {
        x: b.x,
        y: b.y,
        w,
        h,
    }
}

/// What the last frame showed: the picture, where the arrows were, and
/// which part of the screen in which mode.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Last {
    picture: u64,
    pointers: u64,
    rect: Rect,
    full: bool,
}

/// Grabs and encodes one frame, or `None` when nothing changed. The
/// full-screen view is video (`encoder`); the bubble is a small JPEG.
fn frame(
    screen: &mut dyn Screen,
    target: Target,
    last: &mut Option<Last>,
    encoder: &mut Option<VideoEncoder>,
) -> Result<Option<Message>> {
    let rect = region(&target);
    let image = screen.grab(rect)?;
    let mut hasher = DefaultHasher::new();
    image.rgb.hash(&mut hasher);
    let picture = hasher.finish();
    // The arrows are drawn from `cursor` and `owner`, so a moved pointer is
    // a new frame even over a still screen.
    let mut hasher = DefaultHasher::new();
    target.x.to_bits().hash(&mut hasher);
    target.y.to_bits().hash(&mut hasher);
    if let Some((ox, oy)) = target.owner {
        ox.to_bits().hash(&mut hasher);
        oy.to_bits().hash(&mut hasher);
    }
    let pointers = hasher.finish();
    let now = Last {
        picture,
        pointers,
        rect,
        full: target.full,
    };
    if *last == Some(now) {
        return Ok(None);
    }
    let same_picture =
        last.is_some_and(|l| l.picture == picture && l.rect == rect && l.full == target.full);
    *last = Some(now);
    // Where the visitor (and in battle the owner) is inside the frame, so
    // the visitor's side can tell even if the frame was clamped at the
    // screen's edge.
    let cursor = (
        ((target.x - rect.x) / rect.w) as f32,
        ((target.y - rect.y) / rect.h) as f32,
    );
    let owner = target.owner.map(|(ox, oy)| {
        (
            ((ox - rect.x) / rect.w) as f32,
            ((oy - rect.y) / rect.h) as f32,
        )
    });
    if !target.full {
        *encoder = None;
        let jpeg = encode(&image.shrunk_to_fit(WIDTH as u32, HEIGHT as u32))?;
        return Ok(Some(Message::Bubble {
            along: target.along,
            cursor,
            jpeg,
            owner,
        }));
    }
    let data = if same_picture && encoder.is_some() {
        Vec::new()
    } else {
        let image = video::even(image.shrunk_fast(FULL_W, FULL_H));
        let size = (image.width, image.height);
        if encoder.as_ref().map(VideoEncoder::size) != Some(size) {
            *encoder = Some(VideoEncoder::new(size.0, size.1, VIDEO_FPS as f32)?);
        }
        let data = encoder.as_mut().expect("just made").encode(&image)?;
        if data.is_empty() {
            // The encoder skipped this one to hold its bitrate. Try again
            // next time even if nothing moves until then, or the visitor
            // is left looking at the picture before it.
            *last = None;
        }
        data
    };
    Ok(Some(Message::Video {
        along: target.along,
        cursor,
        size: (rect.w as f32, rect.h as f32),
        owner,
        data,
    }))
}

pub fn encode(image: &Image) -> Result<Vec<u8>> {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, QUALITY).encode(
        &image.rgb,
        image.width.try_into().context("frame too wide")?,
        image.height.try_into().context("frame too tall")?,
        jpeg_encoder::ColorType::Rgb,
    )?;
    Ok(jpeg)
}

/// The largest frame a neighbor may send (lent windows are scaled to 1600
/// wide): a few kilobytes of JPEG can claim any size, and decoding a huge one
/// would take gigabytes.
const MAX_DECODED: usize = 4096;

pub fn decode(jpeg: &[u8]) -> Result<Image> {
    let options = zune_jpeg::zune_core::options::DecoderOptions::default()
        .set_max_width(MAX_DECODED)
        .set_max_height(MAX_DECODED);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(
        zune_jpeg::zune_core::bytestream::ZCursor::new(jpeg),
        options,
    );
    let rgb = decoder.decode().context("bad bubble frame")?;
    let info = decoder.info().context("bad bubble frame")?;
    let (width, height) = (info.width as u32, info.height as u32);
    anyhow::ensure!(
        rgb.len() == (width * height * 3) as usize,
        "bubble frame is not RGB"
    );
    Ok(Image { width, height, rgb })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::visit::screen::FakeScreen;

    #[test]
    fn a_frame_claiming_to_be_huge_is_refused() {
        let image = Image {
            width: 8,
            height: 8,
            rgb: vec![128; 8 * 8 * 3],
        };
        let mut jpeg = encode(&image).unwrap();
        // The size sits in the start-of-frame marker: height, then width.
        let sof = jpeg
            .windows(2)
            .position(|w| w == [0xFF, 0xC0])
            .expect("baseline JPEG");
        jpeg[sof + 5..sof + 9].copy_from_slice(&[0x9C, 0x40, 0x9C, 0x40]); // 40000 x 40000
        let err = format!("{:#}", decode(&jpeg).unwrap_err());
        assert!(err.contains("40000"), "{err}");
    }

    const SCREEN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };

    fn target(x: f64, y: f64) -> Target {
        Target {
            to: crate::protocol::Peer(2),
            bounds: Rect {
                w: 3840.0,
                ..SCREEN
            },
            screen: SCREEN,
            x,
            y,
            along: 0.5,
            full: false,
            owner: None,
        }
    }

    #[test]
    fn the_bubble_shows_the_visitors_whole_monitor() {
        let r = region(&target(5.0, 1075.0));
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn frames_round_trip_and_unchanged_ones_are_skipped() {
        let mut screen = FakeScreen;
        let mut last = None;
        let Some(Message::Bubble { jpeg, cursor, .. }) =
            frame(&mut screen, target(960.0, 540.0), &mut last, &mut None).unwrap()
        else {
            panic!("expected a frame");
        };
        assert_eq!(cursor, (0.5, 0.5));
        assert!(jpeg.len() < 60_000, "frame is {} bytes", jpeg.len());
        let image = decode(&jpeg).unwrap();
        // 16:9 shrunk into 480x300 keeps its shape.
        assert_eq!((image.width, image.height), (480, 270));
        assert!(
            frame(&mut screen, target(960.0, 540.0), &mut last, &mut None)
                .unwrap()
                .is_none(),
            "same picture, same place: no frame"
        );
        assert!(
            frame(&mut screen, target(100.0, 540.0), &mut last, &mut None)
                .unwrap()
                .is_some(),
            "the visitor moved: a frame, so the arrow follows"
        );
    }
}
