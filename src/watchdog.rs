//! The last resort against a stuck mouse: while my cursor is on a
//! neighbor's screen Pokey holds the real mouse, so a Pokey that hangs then
//! takes the mouse with it, and its own ways home (the eject key, "no word
//! from them") hang too. A thread of its own watches that the parts that
//! matter keep moving, and has Pokey start over when one stops: the
//! compositor frees the mouse as soon as the hung Pokey is gone.

use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

/// Something that has to keep moving while it runs.
pub struct Pulse {
    name: &'static str,
    beats: AtomicU64,
    running: AtomicBool,
}

/// The cursor capture, while it holds the mouse. It wakes up at least every
/// few seconds then (to notice a neighbor who went silent).
pub static CAPTURE: Pulse = Pulse::new("cursor capture");
/// Pokey's main loop, which wakes up every couple of seconds.
pub static MAIN_LOOP: Pulse = Pulse::new("main loop");

/// How often the watchdog looks.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Looks without a beat before the capture counts as hung. Well past what a
/// slow compositor can cost it (each question has a time limit of 2 s).
const CAPTURE_LOOKS: u32 = 10;
/// The same for the main loop, which doesn't hold the mouse itself.
const MAIN_LOOP_LOOKS: u32 = 30;

impl Pulse {
    const fn new(name: &'static str) -> Pulse {
        Pulse {
            name,
            beats: AtomicU64::new(0),
            running: AtomicBool::new(false),
        }
    }

    /// Still moving (and from now on expected to).
    pub fn beat(&self) {
        self.beats.fetch_add(1, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
    }

    /// Nothing to watch until the next beat.
    pub fn rest(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Rests when dropped, however the code that beats ends.
    pub fn rest_at_end(&'static self) -> RestAtEnd {
        RestAtEnd(self)
    }
}

pub struct RestAtEnd(&'static Pulse);

impl Drop for RestAtEnd {
    fn drop(&mut self) {
        self.0.rest();
    }
}

/// Watches one [`Pulse`]. It counts its own looks rather than the time: a
/// computer that sleeps or stalls holds up the watchdog as well, and that
/// is no hang.
struct Watch {
    pulse: &'static Pulse,
    limit: u32,
    seen: u64,
    missed: u32,
}

impl Watch {
    fn new(pulse: &'static Pulse, limit: u32) -> Watch {
        Watch {
            pulse,
            limit,
            seen: 0,
            missed: 0,
        }
    }

    /// Looks once; true when it has been still for too long.
    fn hung(&mut self) -> bool {
        let beats = self.pulse.beats.load(Ordering::SeqCst);
        if beats != self.seen || !self.pulse.running.load(Ordering::SeqCst) {
            self.seen = beats;
            self.missed = 0;
            return false;
        }
        self.missed += 1;
        self.missed >= self.limit
    }
}

/// Starts watching; `on_hang` hears once what hung, on the watchdog's own
/// thread (nothing else in Pokey can be relied on then).
pub fn start(on_hang: impl FnOnce(&'static str) + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("pokey-watchdog".into())
        .spawn(move || {
            let mut watches = [
                Watch::new(&CAPTURE, CAPTURE_LOOKS),
                Watch::new(&MAIN_LOOP, MAIN_LOOP_LOOKS),
            ];
            loop {
                std::thread::sleep(LOOK_EVERY);
                if let Some(watch) = watches.iter_mut().find_map(|w| w.hung().then_some(w)) {
                    return on_hang(watch.pulse.name);
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("no watchdog: {e}");
    }
}

/// Ends this process now, even if part of it hangs: leaving the ordinary
/// way can wait for a hung thread.
pub fn leave_now() -> ! {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        std::process::abort();
    });
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pulse_that_stops_is_noticed_and_a_resting_one_is_not() {
        static PULSE: Pulse = Pulse::new("test");
        let mut watch = Watch::new(&PULSE, 3);
        // Never started: nothing to notice.
        assert!((0..10).all(|_| !watch.hung()));
        // Beating between looks.
        for _ in 0..10 {
            PULSE.beat();
            assert!(!watch.hung());
        }
        // It stops: noticed at the third look without a beat.
        assert!(!watch.hung());
        assert!(!watch.hung());
        assert!(watch.hung());
        // One beat and it's fine again.
        PULSE.beat();
        assert!(!watch.hung());
        // At rest it may be still for as long as it likes.
        drop(PULSE.rest_at_end());
        assert!((0..10).all(|_| !watch.hung()));
    }
}
