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
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::sync::watch;
use tracing::{debug, warn};

use super::screen::{Image, Screen};
use crate::{
    config::Edge,
    desktop::Rect,
    protocol::{Message, Outbox},
};

pub const WIDTH: f64 = 480.0;
pub const HEIGHT: f64 = 300.0;
/// The largest frame sent for the full-screen view: half of a big screen.
pub const FULL_W: u32 = 1280;
pub const FULL_H: u32 = 800;
const FPS: u64 = 10;
const IN_FLIGHT: usize = 2;
const QUALITY: u8 = 60;
/// Frames not acknowledged after this long count as lost.
pub const STALL: Duration = Duration::from_secs(1);

/// Where to look: the visitor's position and how far along the entry edge
/// it is (0..1), on the owner's desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    /// The neighbor the visitor came from: where frames go.
    pub to: Edge,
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
}

impl Streamer {
    /// `screen` is created on the streaming thread, when the first visitor
    /// arrives.
    pub fn spawn(
        screen: impl Fn() -> Result<Box<dyn Screen>> + Send + 'static,
        out: Outbox,
    ) -> Streamer {
        let (target, target_rx) = watch::channel(None);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let counter = in_flight.clone();
        let spawned = std::thread::Builder::new()
            .name("pokey-bubble".into())
            .spawn(move || stream(screen, target_rx, counter, out));
        if let Err(e) = spawned {
            warn!("cannot show the bubble: {e}");
        }
        Streamer { target, in_flight }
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
    out: Outbox,
) {
    let mut grabber: Option<Box<dyn Screen>> = None;
    let mut not_before = Instant::now();
    let mut failures = 0u32;
    let mut last_frame: Option<(u64, Rect)> = None;
    let period = Duration::from_millis(1000 / FPS);
    let mut last_sent = Instant::now();
    loop {
        let started = Instant::now();
        if target.has_changed().is_err() {
            return; // the host is gone
        }
        // A frame dropped on the way never gets its acknowledgement.
        if last_sent.elapsed() > STALL {
            in_flight.store(0, Ordering::Relaxed);
        }
        let current = *target.borrow();
        match current {
            None => last_frame = None,
            Some(target) if in_flight.load(Ordering::Relaxed) < IN_FLIGHT => {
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
                match frame(screen.as_mut(), target, &mut last_frame) {
                    Ok(Some(message)) => {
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
            Some(_) => {} // waiting for acknowledgements
        }
        std::thread::sleep(period.saturating_sub(started.elapsed()));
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

/// Grabs and encodes one frame, or `None` when nothing changed.
fn frame(
    screen: &mut dyn Screen,
    target: Target,
    last: &mut Option<(u64, Rect)>,
) -> Result<Option<Message>> {
    let rect = region(&target);
    let image = screen.grab(rect)?;
    let mut hasher = DefaultHasher::new();
    image.rgb.hash(&mut hasher);
    // The arrow is drawn from `cursor`, so a moved visitor is a new frame
    // even over a still screen.
    target.x.to_bits().hash(&mut hasher);
    target.y.to_bits().hash(&mut hasher);
    target.full.hash(&mut hasher);
    if let Some((ox, oy)) = target.owner {
        ox.to_bits().hash(&mut hasher);
        oy.to_bits().hash(&mut hasher);
    }
    let hash = hasher.finish();
    if *last == Some((hash, rect)) {
        return Ok(None);
    }
    *last = Some((hash, rect));
    let (w, h) = if target.full {
        // Half resolution, to keep up over a home connection.
        (
            (image.width / 2).clamp(1, FULL_W),
            (image.height / 2).clamp(1, FULL_H),
        )
    } else {
        (WIDTH as u32, HEIGHT as u32)
    };
    let jpeg = encode(&image.shrunk_to_fit(w, h))?;
    Ok(Some(Message::Bubble {
        along: target.along,
        // Where the visitor is inside the frame, so the visitor's side can
        // tell even if the frame was clamped at the screen's edge.
        cursor: (
            ((target.x - rect.x) / rect.w) as f32,
            ((target.y - rect.y) / rect.h) as f32,
        ),
        jpeg,
        owner: target.owner.map(|(ox, oy)| {
            (
                ((ox - rect.x) / rect.w) as f32,
                ((oy - rect.y) / rect.h) as f32,
            )
        }),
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
            to: Edge::Right,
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
            frame(&mut screen, target(960.0, 540.0), &mut last).unwrap()
        else {
            panic!("expected a frame");
        };
        assert_eq!(cursor, (0.5, 0.5));
        assert!(jpeg.len() < 60_000, "frame is {} bytes", jpeg.len());
        let image = decode(&jpeg).unwrap();
        // 16:9 shrunk into 480x300 keeps its shape.
        assert_eq!((image.width, image.height), (480, 270));
        assert!(
            frame(&mut screen, target(960.0, 540.0), &mut last)
                .unwrap()
                .is_none(),
            "same picture, same place: no frame"
        );
        assert!(
            frame(&mut screen, target(100.0, 540.0), &mut last)
                .unwrap()
                .is_some(),
            "the visitor moved: a frame, so the arrow follows"
        );
    }
}
