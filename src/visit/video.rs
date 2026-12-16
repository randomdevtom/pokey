//! The full-screen view as H.264 video: the owner encodes their monitor,
//! the visitor decodes it. Only what changed travels, so a whole screen at
//! full size fits a home connection where JPEG pictures didn't.

use anyhow::{Context, Result};
use openh264::{
    OpenH264API,
    decoder::Decoder,
    encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, QpRange,
        RateControlMode, UsageType, VuiConfig,
    },
    formats::YUVSource,
};

use super::screen::Image;

/// Bits a second the encoder aims for: plenty for 540p, and light enough
/// that moving video stays smooth on an ordinary home upload.
const BITRATE: u32 = 3_000_000;
/// A full picture this often anyway, so a lost frame heals by itself.
const KEYFRAME_EVERY: u32 = 120;

/// The owner's encoder, for one size of picture.
pub struct VideoEncoder {
    encoder: Encoder,
    yuv: Planes,
    size: (u32, u32),
}

/// Encoder settings, to measure others (`examples/video_bench.rs`).
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub bitrate: u32,
    pub qp: (u8, u8),
    pub threads: u16,
    pub complexity: u8,
    /// 0 bitrate, 1 quality, 2 off (fixed QP), 3 buffer-based.
    pub rc: u8,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            bitrate: BITRATE,
            qp: (0, 51),
            threads: 0,
            complexity: 1,
            rc: 0,
        }
    }
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, fps: f32) -> Result<VideoEncoder> {
        Self::tuned(width, height, fps, Tuning::default())
    }

    pub fn tuned(width: u32, height: u32, fps: f32, tuning: Tuning) -> Result<VideoEncoder> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(tuning.bitrate))
            .qp(QpRange::new(tuning.qp.0, tuning.qp.1))
            .num_threads(tuning.threads)
            .complexity(match tuning.complexity {
                0 => Complexity::Low,
                2 => Complexity::High,
                _ => Complexity::Medium,
            })
            .max_frame_rate(FrameRate::from_hz(fps))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(match tuning.rc {
                1 => RateControlMode::Quality,
                2 => RateControlMode::Off,
                3 => RateControlMode::Bufferbased,
                _ => RateControlMode::Bitrate,
            })
            .intra_frame_period(IntraFramePeriod::from_num_frames(KEYFRAME_EVERY))
            .vui(VuiConfig::bt709_full())
            .adaptive_quantization(false)
            .background_detection(false)
            // Lets the rate control hold the bitrate.
            .skip_frames(true);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .context("cannot start the video encoder")?;
        Ok(VideoEncoder {
            encoder,
            yuv: Planes::new(width as usize, height as usize),
            size: (width, height),
        })
    }

    /// The picture size this encoder takes.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The next frame starts a fresh picture (the visitor lost track).
    pub fn keyframe(&mut self) {
        self.encoder.force_intra_frame();
    }

    /// Encodes `image`, which must be [`VideoEncoder::size`].
    pub fn encode(&mut self, image: &Image) -> Result<Vec<u8>> {
        let (w, h) = self.size;
        anyhow::ensure!(
            (image.width, image.height) == (w, h),
            "picture size changed"
        );
        self.yuv.read(image);
        let stream = self
            .encoder
            .encode(&self.yuv)
            .context("video encoding failed")?;
        Ok(stream.to_vec())
    }
}

/// Video sizes have to be even.
pub fn even(image: Image) -> Image {
    let (w, h) = (image.width & !1, image.height & !1);
    if (w, h) == (image.width, image.height) || w == 0 || h == 0 {
        return image;
    }
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for row in 0..h {
        let start = (row * image.width * 3) as usize;
        rgb.extend_from_slice(&image.rgb[start..start + (w * 3) as usize]);
    }
    Image {
        width: w,
        height: h,
        rgb,
    }
}

/// A picture as full-range BT.709 Y, U and V planes (chroma at half size).
/// openh264's own conversion is limited-range and truncates, which leaves
/// text soft and colors a shade off; this one rounds and uses every level.
struct Planes {
    width: usize,
    height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

// Fixed-point (16 bits) BT.709 coefficients.
const YR: i32 = 13933; // 0.2126
const YG: i32 = 46871; // 0.7152
const YB: i32 = 4732; // 0.0722
const UR: i32 = -7509; // -0.1146
const UG: i32 = -25259; // -0.3854
const UB: i32 = 32768; // 0.5
const VR: i32 = 32768; // 0.5
const VG: i32 = -29763; // -0.4542
const VB: i32 = -3005; // -0.0458
const RV: i32 = 103206; // 1.5748
const GU: i32 = -12276; // -0.1873
const GV: i32 = -30679; // -0.4681
const BU: i32 = 121609; // 1.8556
const HALF: i32 = 1 << 15;

impl Planes {
    fn new(width: usize, height: usize) -> Planes {
        Planes {
            width,
            height,
            y: vec![0; width * height],
            u: vec![128; (width / 2) * (height / 2)],
            v: vec![128; (width / 2) * (height / 2)],
        }
    }

    fn read(&mut self, image: &Image) {
        let (w, h) = (self.width, self.height);
        let rgb = &image.rgb;
        for (i, out) in self.y.iter_mut().enumerate() {
            let p = &rgb[i * 3..i * 3 + 3];
            let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
            *out = ((YR * r + YG * g + YB * b + HALF) >> 16) as u8;
        }
        let half = w / 2;
        for cy in 0..h / 2 {
            for cx in 0..half {
                let (mut r, mut g, mut b) = (0, 0, 0);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let i = ((cy * 2 + dy) * w + cx * 2 + dx) * 3;
                    r += i32::from(rgb[i]);
                    g += i32::from(rgb[i + 1]);
                    b += i32::from(rgb[i + 2]);
                }
                // Sums of four: divide by 4 with the rounding.
                let u = (UR * r + UG * g + UB * b + 4 * HALF) >> 18;
                let v = (VR * r + VG * g + VB * b + 4 * HALF) >> 18;
                self.u[cy * half + cx] = (u + 128).clamp(0, 255) as u8;
                self.v[cy * half + cx] = (v + 128).clamp(0, 255) as u8;
            }
        }
    }
}

impl YUVSource for Planes {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }

    fn y(&self) -> &[u8] {
        &self.y
    }

    fn u(&self) -> &[u8] {
        &self.u
    }

    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// `image` through the color conversion alone, no video (to measure what
/// the conversion costs, `examples/video_bench.rs`).
#[doc(hidden)]
pub fn colors_only(image: &Image) -> Image {
    let mut planes = Planes::new(image.width as usize, image.height as usize);
    planes.read(image);
    to_rgb(&planes)
}

/// Converts `image` to planes and drops them (to time the conversion).
#[doc(hidden)]
pub fn convert_only(image: &Image) -> usize {
    let mut planes = Planes::new(image.width as usize, image.height as usize);
    planes.read(image);
    planes.y.len()
}

/// A decoded picture back to RGB (the inverse of [`Planes::read`]).
fn to_rgb(yuv: &impl YUVSource) -> Image {
    let (w, h) = yuv.dimensions();
    let (sy, su, sv) = yuv.strides();
    let (yp, up, vp) = (yuv.y(), yuv.u(), yuv.v());
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let out = &mut rgb[row * w * 3..(row + 1) * w * 3];
        let (yrow, urow, vrow) = (
            &yp[row * sy..],
            &up[(row / 2) * su..],
            &vp[(row / 2) * sv..],
        );
        for x in 0..w {
            let y = i32::from(yrow[x]) << 16;
            let u = i32::from(urow[x / 2]) - 128;
            let v = i32::from(vrow[x / 2]) - 128;
            let p = &mut out[x * 3..x * 3 + 3];
            p[0] = ((y + RV * v + HALF) >> 16).clamp(0, 255) as u8;
            p[1] = ((y + GU * u + GV * v + HALF) >> 16).clamp(0, 255) as u8;
            p[2] = ((y + BU * u + HALF) >> 16).clamp(0, 255) as u8;
        }
    }
    Image {
        width: w as u32,
        height: h as u32,
        rgb,
    }
}

/// The visitor's decoder: keeps the last picture, for frames that only move
/// the arrow.
pub struct VideoDecoder {
    decoder: Decoder,
    last: Option<Image>,
}

impl VideoDecoder {
    pub fn new() -> Result<VideoDecoder> {
        Ok(VideoDecoder {
            decoder: Decoder::new().context("cannot start the video decoder")?,
            last: None,
        })
    }

    /// Decodes one frame; empty `data` means the same picture as before.
    /// `None` while there's nothing to show yet.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<&Image>> {
        if !data.is_empty() {
            match self.decoder.decode(data).context("bad video frame")? {
                Some(yuv) => self.last = Some(to_rgb(&yuv)),
                None => return Ok(None),
            }
        }
        Ok(self.last.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_goes_through_and_comes_back() {
        let (w, h) = (64u32, 48u32);
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgb.extend_from_slice(&[(x * 4) as u8, (y * 5) as u8, 128]);
            }
        }
        let image = Image {
            width: w,
            height: h,
            rgb,
        };
        let mut encoder = VideoEncoder::new(w, h, 30.0).unwrap();
        let mut decoder = VideoDecoder::new().unwrap();
        let mut shown = None;
        for _ in 0..3 {
            let data = encoder.encode(&image).unwrap();
            if let Some(picture) = decoder.decode(&data).unwrap() {
                shown = Some(picture.clone());
            }
        }
        let shown = shown.expect("a picture came out");
        assert_eq!((shown.width, shown.height), (w, h));
        // Close to what went in (video is lossy).
        let i = ((20 * w + 30) * 3) as usize;
        assert!(
            (i32::from(shown.rgb[i]) - 120).abs() < 20,
            "{}",
            shown.rgb[i]
        );
        // An empty frame is the same picture again.
        assert!(decoder.decode(&[]).unwrap().is_some());
    }

    #[test]
    fn odd_sizes_are_cut_to_even() {
        let image = Image {
            width: 5,
            height: 3,
            rgb: vec![7; 5 * 3 * 3],
        };
        let image = even(image);
        assert_eq!((image.width, image.height), (4, 2));
        assert_eq!(image.rgb.len(), 4 * 2 * 3);
    }
}
