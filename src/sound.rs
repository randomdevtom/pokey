//! The gun's bang, played through the system's own sound player
//! (`pw-play`, `paplay` or `aplay` on Linux, `PlaySound` on Windows), so
//! Pokey needs no audio library. The sound is made up here, not a file.

use std::{path::PathBuf, sync::OnceLock};

use tracing::debug;

use crate::protocol::Weapon;

const RATE: u32 = 44_100;
const LENGTH: f64 = 0.35;

/// Plays a shot of `weapon` without waiting for it.
pub fn shot(weapon: Weapon) {
    static PISTOL: OnceLock<Option<PathBuf>> = OnceLock::new();
    static AK: OnceLock<Option<PathBuf>> = OnceLock::new();
    static SHOTGUN: OnceLock<Option<PathBuf>> = OnceLock::new();
    static SNIPER: OnceLock<Option<PathBuf>> = OnceLock::new();
    let file = match weapon {
        Weapon::Pistol => PISTOL.get_or_init(|| write("bang", &bang_samples(LENGTH, 1.0))),
        // Shorter and sharper, so ten a second don't smear into a roar.
        Weapon::Ak => AK.get_or_init(|| write("rat", &bang_samples(0.14, 1.8))),
        // Long and rough.
        Weapon::Shotgun => SHOTGUN.get_or_init(|| write("boom", &bang_samples(0.5, 0.7))),
        // A crack that rolls away.
        Weapon::Sniper => SNIPER.get_or_init(|| write("crack", &bang_samples(0.7, 2.4))),
    };
    let Some(path) = file.clone() else {
        return;
    };
    std::thread::spawn(move || play(&path));
}

fn write(name: &str, samples: &[i16]) -> Option<PathBuf> {
    let path = std::env::temp_dir().join(format!("pokey-{name}-{}.wav", std::process::id()));
    match std::fs::write(&path, wav(samples)) {
        Ok(()) => Some(path),
        Err(e) => {
            debug!("no bang sound: {e}");
            None
        }
    }
}

/// A shot: a burst of noise over a low thump, both dying away fast.
/// `sharp` makes it die away faster.
fn bang_samples(length: f64, sharp: f64) -> Vec<i16> {
    let count = (f64::from(RATE) * length) as usize;
    let mut noise: u32 = 0x9e37_79b9;
    let mut low = 0.0f64;
    (0..count)
        .map(|i| {
            let t = i as f64 / f64::from(RATE);
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let white = f64::from(noise) / f64::from(u32::MAX) * 2.0 - 1.0;
            // A little low-passing makes it a bang rather than a hiss.
            low += (white - low) * 0.35;
            let crack = low * (-t * 22.0 * sharp).exp();
            let thump = (t * 2.0 * std::f64::consts::PI * 70.0).sin() * (-t * 14.0 * sharp).exp();
            let attack = (t / 0.002).min(1.0);
            let sample = (crack * 0.8 + thump * 0.6) * attack;
            (sample.clamp(-1.0, 1.0) * f64::from(i16::MAX) * 0.9) as i16
        })
        .collect()
}

/// 16-bit mono PCM in a WAV container.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(not(windows))]
fn play(path: &std::path::Path) {
    use std::process::{Command, Stdio};
    let players: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["afplay"]]
    } else {
        &[&["pw-play"], &["paplay"], &["aplay", "-q"]]
    };
    for player in players {
        let started = Command::new(player[0])
            .args(&player[1..])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if started.is_ok_and(|s| s.success()) {
            return;
        }
    }
    debug!("no sound player worked (tried {players:?})");
}

#[cfg(windows)]
fn play(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_FILENAME, SND_NODEFAULT, SND_SYNC};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated path that outlives the (synchronous) call.
    unsafe {
        PlaySoundW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            SND_FILENAME | SND_NODEFAULT | SND_SYNC,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bang_is_a_short_loud_wav() {
        assert_eq!(
            bang_samples(0.14, 1.8).len(),
            (f64::from(RATE) * 0.14) as usize
        );
        let samples = bang_samples(LENGTH, 1.0);
        assert_eq!(samples.len(), (f64::from(RATE) * LENGTH) as usize);
        assert!(samples.iter().any(|s| s.unsigned_abs() > 10_000), "audible");
        assert!(
            samples.last().is_some_and(|s| s.unsigned_abs() < 500),
            "dies away"
        );
        let file = wav(&samples);
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(file.len(), 44 + samples.len() * 2);
    }
}
