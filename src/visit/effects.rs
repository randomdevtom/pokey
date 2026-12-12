//! Gun effects on the owner's screen: bullet holes that fade out, and the
//! muzzle flash.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use super::overlay::{HOLES, Overlay};

/// How long a hole stays before it starts fading.
const HOLD: Duration = Duration::from_secs(8);
/// How long the fade takes, in steps.
const FADE: Duration = Duration::from_secs(2);
const FADE_STEPS: u32 = 10;
const FLASH: Duration = Duration::from_millis(80);

/// The holes on screen: each slot remembers which shot it shows, so an old
/// fade never hides a newer hole in the same slot.
#[derive(Default)]
pub struct Effects {
    slots: [Arc<AtomicU64>; HOLES as usize],
    flash: Arc<AtomicU64>,
    next: u8,
}

impl Effects {
    /// A shot at `x`,`y`: a flash, and a hole that fades after [`HOLD`].
    pub fn shoot(&mut self, overlay: &Overlay, x: f64, y: f64) {
        let slot = self.next;
        self.next = (self.next + 1) % HOLES;
        let shot = Arc::clone(&self.slots[slot as usize]);
        let this_shot = shot.fetch_add(1, Ordering::SeqCst) + 1;
        overlay.show_hole(slot, x, y, 1.0);
        overlay.show_flash(x, y);

        let flash = Arc::clone(&self.flash);
        let this_flash = flash.fetch_add(1, Ordering::SeqCst) + 1;
        let flash_overlay = overlay.clone();
        tokio::spawn(async move {
            tokio::time::sleep(FLASH).await;
            if flash.load(Ordering::SeqCst) == this_flash {
                flash_overlay.hide_flash();
            }
        });

        let overlay = overlay.clone();
        tokio::spawn(async move {
            tokio::time::sleep(HOLD).await;
            for step in 1..=FADE_STEPS {
                if shot.load(Ordering::SeqCst) != this_shot {
                    return;
                }
                let opacity = 1.0 - f64::from(step) / f64::from(FADE_STEPS);
                if step < FADE_STEPS {
                    overlay.show_hole(slot, x, y, opacity);
                }
                tokio::time::sleep(FADE / FADE_STEPS).await;
            }
            if shot.load(Ordering::SeqCst) == this_shot {
                overlay.hide_hole(slot);
            }
        });
    }
}
