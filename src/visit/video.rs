//! The full-screen view as H.264 video: the owner encodes their monitor,
//! the visitor decodes it. Only what changed travels, so a whole screen at
//! full size fits a home connection where JPEG pictures didn't.

use anyhow::{Context, Result};
use openh264::{
    OpenH264API,
    decoder::Decoder,
    encoder::{
        BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType,
    },
    formats::{RgbSliceU8, YUVBuffer, YUVSource},
};

use super::screen::Image;

/// Bits a second the encoder aims for: plenty for a sharp still screen,
/// and moving video stays smooth on an ordinary home upload.
const BITRATE: u32 = 6_000_000;
/// A full picture this often anyway, so a lost frame heals by itself.
const KEYFRAME_EVERY: u32 = 120;

/// The owner's encoder, for one size of picture.
pub struct VideoEncoder {
    encoder: Encoder,
    yuv: YUVBuffer,
    size: (u32, u32),
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, fps: f32) -> Result<VideoEncoder> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(BITRATE))
            .max_frame_rate(FrameRate::from_hz(fps))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .intra_frame_period(IntraFramePeriod::from_num_frames(KEYFRAME_EVERY))
            .adaptive_quantization(false)
            .background_detection(false)
            // Lets the rate control hold the bitrate.
            .skip_frames(true);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .context("cannot start the video encoder")?;
        Ok(VideoEncoder {
            encoder,
            yuv: YUVBuffer::new(width as usize, height as usize),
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
        self.yuv
            .read_rgb8(RgbSliceU8::new(&image.rgb, (w as usize, h as usize)));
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
                Some(yuv) => {
                    let (w, h) = yuv.dimensions();
                    let mut rgb = vec![0u8; w * h * 3];
                    yuv.write_rgb8(&mut rgb);
                    self.last = Some(Image {
                        width: w as u32,
                        height: h as u32,
                        rgb,
                    });
                }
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
