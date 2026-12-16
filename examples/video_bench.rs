//! Measures the full-screen view's pipeline on this machine
//! (`video_bench X Y W H [FRAMES]`, run with `--release`): grab the real
//! screen, scale, encode as the owner does, decode as the visitor does.
//! Prints the time each step takes, the frame rate the owner could reach,
//! the bitrate, and how close the decoded picture is to the original
//! (PSNR: above 40 dB looks the same, below 30 dB looks smeared).

use std::time::{Duration, Instant};

use pokey::{
    desktop::Rect,
    visit::{
        bubble::{FULL_H, FULL_W},
        screen,
        video::{self, Tuning, VideoDecoder, VideoEncoder},
    },
};

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let mse = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum::<f64>()
        / a.len() as f64;
    if mse == 0.0 {
        return 99.0;
    }
    10.0 * (255.0f64 * 255.0 / mse).log10()
}

#[derive(Default)]
struct Step(Duration, u32);

impl Step {
    fn add(&mut self, d: Duration) {
        self.0 += d;
        self.1 += 1;
    }
    fn ms(&self) -> f64 {
        self.0.as_secs_f64() * 1000.0 / f64::from(self.1.max(1))
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<f64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("numbers"))
        .collect();
    let [x, y, w, h] = args[..4] else {
        panic!("usage: video_bench X Y W H [FRAMES]");
    };
    let frames = args.get(4).copied().unwrap_or(150.0) as u32;
    // Settings to try, from the environment: BITRATE, QP_MIN, QP_MAX,
    // THREADS, COMPLEXITY (0-2); SCROLL=pixels a frame fakes scrolling a
    // page by sliding the first picture.
    let env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<f64>().ok());
    let mut tuning = Tuning::default();
    if let Some(v) = env("BITRATE") {
        tuning.bitrate = v as u32;
    }
    if let Some(v) = env("QP_MIN") {
        tuning.qp.0 = v as u8;
    }
    if let Some(v) = env("QP_MAX") {
        tuning.qp.1 = v as u8;
    }
    if let Some(v) = env("THREADS") {
        tuning.threads = v as u16;
    }
    if let Some(v) = env("COMPLEXITY") {
        tuning.complexity = v as u8;
    }
    if let Some(v) = env("RC") {
        tuning.rc = v as u8;
    }
    let aim = env("AIM").unwrap_or(30.0);
    let scroll = env("SCROLL").unwrap_or(0.0) as usize;
    println!("{tuning:?} scroll {scroll}");
    let mut first: Option<pokey::visit::screen::Image> = None;
    let rect = Rect { x, y, w, h };
    let mut grabber = if std::env::var("PREFETCH").is_ok() {
        screen::prefetching(std::sync::Arc::new(screen::native))?
    } else {
        screen::native()?
    };
    let mut encoder: Option<VideoEncoder> = None;
    let mut decoder = VideoDecoder::new()?;
    let mut draw = Step::default();
    let (mut grab, mut hash, mut scale, mut encode, mut decode) = (
        Step::default(),
        Step::default(),
        Step::default(),
        Step::default(),
        Step::default(),
    );
    let (mut bytes, mut keyframe_bytes, mut psnr_sum, mut psnr_min, mut shown) =
        (0usize, 0usize, 0.0, 99.0f64, 0u32);
    let started = Instant::now();
    for n in 0..frames {
        let frame_started = Instant::now();
        let t = Instant::now();
        let mut image = grabber.grab(rect)?;
        grab.add(t.elapsed());
        if scroll > 0 {
            let base = first.get_or_insert_with(|| image.clone());
            let row = base.width as usize * 3;
            let rows = base.height as usize;
            let shift = (n as usize * scroll) % rows;
            let mut rgb = Vec::with_capacity(base.rgb.len());
            rgb.extend_from_slice(&base.rgb[shift * row..]);
            rgb.extend_from_slice(&base.rgb[..shift * row]);
            image.rgb = rgb;
        }
        let t = Instant::now();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&image.rgb, &mut hasher);
        std::hint::black_box(std::hash::Hasher::finish(&hasher));
        hash.add(t.elapsed());
        let t = Instant::now();
        let image = video::even(image.shrunk_to_fit(FULL_W, FULL_H));
        scale.add(t.elapsed());
        if encoder.is_none() {
            encoder = Some(VideoEncoder::tuned(
                image.width,
                image.height,
                30.0,
                tuning,
            )?);
            println!("video size {}x{}", image.width, image.height);
        }
        if n == 0
            && let Ok(path) = std::env::var("DUMP")
        {
            let mut ppm = format!("P6 {} {} 255\n", image.width, image.height).into_bytes();
            ppm.extend_from_slice(&image.rgb);
            std::fs::write(&path, ppm)?;
        }
        if n == 0 {
            let t = Instant::now();
            for _ in 0..10 {
                std::hint::black_box(video::convert_only(&image));
            }
            println!("RGB to YUV {:.1} ms", t.elapsed().as_secs_f64() * 100.0);
            let back = video::colors_only(&image);
            let luma = |rgb: &[u8]| -> Vec<u8> {
                rgb.chunks(3)
                    .map(|p| {
                        ((u32::from(p[0]) * 54 + u32::from(p[1]) * 183 + u32::from(p[2]) * 19) >> 8)
                            as u8
                    })
                    .collect()
            };
            println!(
                "colors alone: PSNR {:.1} dB (brightness alone {:.1} dB)",
                psnr(&back.rgb, &image.rgb),
                psnr(&luma(&back.rgb), &luma(&image.rgb))
            );
        }
        let t = Instant::now();
        let data = encoder.as_mut().unwrap().encode(&image)?;
        encode.add(t.elapsed());
        if n == 0 {
            keyframe_bytes = data.len();
        } else {
            bytes += data.len();
        }
        let t = Instant::now();
        let decoded = decoder.decode(&data)?;
        decode.add(t.elapsed());
        if let Some(decoded) = decoded {
            let t = Instant::now();
            std::hint::black_box(pokey::visit::overlay::screen_sprite(
                decoded,
                Some((0.5, 0.5)),
                pokey::config::Color {
                    r: 255,
                    g: 90,
                    b: 54,
                },
                1920,
                1080,
                None,
            ));
            draw.add(t.elapsed());
        }
        if let Some(decoded) = decoded
            && decoded.rgb.len() == image.rgb.len()
        {
            let p = psnr(&decoded.rgb, &image.rgb);
            if n == frames - 1
                && let Ok(path) = std::env::var("DUMP")
            {
                let mut ppm = format!("P6 {} {} 255\n", decoded.width, decoded.height).into_bytes();
                ppm.extend_from_slice(&decoded.rgb);
                std::fs::write(format!("{path}.out.ppm"), ppm)?;
            }
            if n == frames - 1 {
                let luma = |rgb: &[u8]| -> Vec<u8> {
                    rgb.chunks(3)
                        .map(|p| {
                            ((u32::from(p[0]) * 54 + u32::from(p[1]) * 183 + u32::from(p[2]) * 19)
                                >> 8) as u8
                        })
                        .collect()
                };
                println!(
                    "last frame brightness PSNR {:.1} dB",
                    psnr(&luma(&decoded.rgb), &luma(&image.rgb))
                );
            }
            psnr_sum += p;
            psnr_min = psnr_min.min(p);
            shown += 1;
        }
        // Pace like the owner does (30 fps), so the bitrate is per second.
        let period = Duration::from_secs_f64(1.0 / aim);
        if let Some(rest) = period.checked_sub(frame_started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    let per_frame = grab.ms() + hash.ms() + scale.ms() + encode.ms();
    println!(
        "frames {frames} in {seconds:.1}s: {:.1} fps (aiming for {aim})",
        f64::from(frames) / seconds
    );
    println!(
        "owner: grab {:.1} ms, hash {:.1} ms, scale {:.1} ms, encode {:.1} ms = {:.1} ms/frame, at most {:.0} fps",
        grab.ms(),
        hash.ms(),
        scale.ms(),
        encode.ms(),
        per_frame,
        1000.0 / per_frame
    );
    println!(
        "visitor: decode {:.1} ms, draw for a 1920x1080 monitor {:.1} ms per frame",
        decode.ms(),
        draw.ms()
    );
    println!(
        "keyframe {} kB, then {:.0} kbit/s",
        keyframe_bytes / 1000,
        (bytes as f64 * 8.0 / 1000.0) / seconds
    );
    println!(
        "quality: PSNR mean {:.1} dB, worst {:.1} dB over {shown} frames",
        psnr_sum / f64::from(shown.max(1)),
        psnr_min
    );
    Ok(())
}
