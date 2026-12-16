//! Gun effects on the owner's screen: the visitor's gun and its kick,
//! bullet holes that fade out, each shot's burst (flash, sparks, debris,
//! smoke, casing) and the jolt that shakes the screen around a hit.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant},
};

use tracing::debug;

use super::{
    fx,
    overlay::{BURSTS, HOLES, Overlay},
    screen,
};
use crate::{config::Color, desktop::Rect, protocol::Weapon};

/// How long a hole stays before it starts fading.
const HOLD: Duration = Duration::from_secs(8);
/// How long the fade takes, in steps.
const FADE: Duration = Duration::from_secs(2);
const FADE_STEPS: u32 = 10;
/// Time between frames of a burst, a kick and a jolt.
const FRAME: Duration = Duration::from_millis(40);

/// The gun as it is drawn now.
#[derive(Clone, Copy)]
struct GunLook {
    weapon: Weapon,
    color: Color,
    /// Where the gunman stands (the pointer holding the gun).
    pos: (f64, f64),
    /// Where it aims: the visitor's pointer, under the crosshair.
    target: (f64, f64),
    /// How far the AK has climbed while firing, in degrees.
    climb: f64,
    shown: bool,
    /// Which way it points (radians), and which way it was drawn pointing.
    aim: f64,
    drawn: f64,
    /// When it was last drawn (turning redraws at most every [`REDRAW`]).
    drawn_at: Instant,
}

/// A request to shake the screen around a hit.
struct JoltJob {
    monitor: Rect,
    strong: bool,
}

/// The gun, holes and bursts on screen. Each hole and burst slot remembers
/// which shot it shows, so an old animation never touches a newer one.
pub struct Effects {
    holes: [Arc<AtomicU64>; HOLES as usize],
    next_hole: u8,
    bursts: [Arc<AtomicU64>; BURSTS as usize],
    next_burst: u8,
    gun: Arc<Mutex<Option<GunLook>>>,
    /// Counts kicks, so a new one takes over from an old one.
    kick: Arc<AtomicU64>,
    shots: u64,
    /// The jolt's thread (it grabs the screen), started on the first jolt.
    jolt: Option<std_mpsc::Sender<JoltJob>>,
}

impl Default for Effects {
    fn default() -> Effects {
        Effects {
            holes: Default::default(),
            next_hole: 0,
            bursts: Default::default(),
            next_burst: 0,
            gun: Arc::new(Mutex::new(None)),
            kick: Arc::new(AtomicU64::new(0)),
            shots: 0,
            jolt: None,
        }
    }
}

impl Effects {
    /// Shows the visitor's gunman at `body`, aiming at the crosshair on
    /// their pointer at `target`.
    pub fn show_gun(
        &self,
        overlay: &Overlay,
        body: (f64, f64),
        target: (f64, f64),
        weapon: Weapon,
        color: Color,
    ) {
        let old = self
            .gun
            .lock()
            .unwrap()
            .map_or(fx::AIM_LEFT, |look| look.aim);
        let aim = aim_from(body, target, old);
        *self.gun.lock().unwrap() = Some(GunLook {
            weapon,
            color,
            pos: body,
            target,
            climb: 0.0,
            shown: true,
            aim,
            drawn: aim,
            drawn_at: Instant::now(),
        });
        self.kick.fetch_add(1, Ordering::SeqCst);
        overlay.show_gun(
            body.0,
            body.1,
            Some(fx::gun(weapon, color, aim, 0.0, 0.0, true)),
        );
        overlay.show_crosshair(target.0, target.1, Some(fx::crosshair(color)));
    }

    /// The gunman walks to `body` and turns to the crosshair at `target`.
    pub fn move_gun(&self, overlay: &Overlay, body: (f64, f64), target: (f64, f64)) {
        let mut redraw = None;
        if let Some(look) = self.gun.lock().unwrap().as_mut() {
            look.aim = aim_from(body, target, look.aim);
            look.pos = body;
            look.target = target;
            if angle_between(look.aim, look.drawn) > TURN_STEP
                && look.climb == 0.0
                && look.drawn_at.elapsed() >= REDRAW
            {
                look.drawn = look.aim;
                look.drawn_at = Instant::now();
                redraw = Some((look.weapon, look.color, look.aim));
            }
        }
        overlay.show_gun(
            body.0,
            body.1,
            redraw.map(|(weapon, color, aim)| fx::gun(weapon, color, aim, 0.0, 0.0, true)),
        );
        overlay.show_crosshair(target.0, target.1, None);
    }

    /// Draws the gun at its latest aim if a turn was left undrawn (called
    /// on a clock while the gun is out, so it settles when the pointer stops).
    pub fn settle_gun(&self, overlay: &Overlay) {
        let mut redraw = None;
        if let Some(look) = self.gun.lock().unwrap().as_mut()
            && look.shown
            && look.climb == 0.0
            && look.aim != look.drawn
            && look.drawn_at.elapsed() >= REDRAW
        {
            look.drawn = look.aim;
            look.drawn_at = Instant::now();
            redraw = Some((look.pos, look.weapon, look.color, look.aim));
        }
        if let Some((pos, weapon, color, aim)) = redraw {
            overlay.show_gun(
                pos.0,
                pos.1,
                Some(fx::gun(weapon, color, aim, 0.0, 0.0, true)),
            );
        }
    }

    pub fn hide_gun(&self, overlay: &Overlay) {
        if let Some(look) = self.gun.lock().unwrap().as_mut() {
            look.shown = false;
        }
        self.kick.fetch_add(1, Ordering::SeqCst);
        overlay.hide_gun();
        overlay.hide_crosshair();
    }

    /// Tips the AK up by `degrees` while it keeps firing (0: back level).
    pub fn climb(&self, overlay: &Overlay, degrees: f64) {
        let look = {
            let mut gun = self.gun.lock().unwrap();
            let Some(look) = gun.as_mut() else { return };
            if look.climb == degrees {
                return;
            }
            look.climb = degrees;
            *look
        };
        if look.shown && degrees == 0.0 {
            overlay.show_gun(
                look.pos.0,
                look.pos.1,
                Some(fx::gun(look.weapon, look.color, look.aim, 0.0, 0.0, true)),
            );
        }
    }

    /// A shot landing at `x`,`y`: the gun kicks, a burst plays, a hole stays
    /// a while. With `jolt` (the monitor the hit is on) the screen around it
    /// shakes too. `round` counts the AK's shots in one spray.
    pub fn shoot(
        &mut self,
        overlay: &Overlay,
        x: f64,
        y: f64,
        weapon: Weapon,
        round: u32,
        jolt: Option<Rect>,
    ) {
        self.shots += 1;
        let seed = self.shots;
        self.kick(overlay, weapon);
        self.hole(overlay, x, y, weapon, seed);
        self.burst(overlay, x, y, weapon, seed);
        // The shotgun's other pellets: holes only.
        for (i, &(px, py)) in pellets(weapon, x, y).iter().enumerate() {
            self.hole(overlay, px, py, weapon, seed * 31 + i as u64);
        }
        let strong = weapon.heavy();
        if let Some(monitor) = jolt
            && (strong || round.is_multiple_of(3))
        {
            let job = JoltJob { monitor, strong };
            let sender = self.jolt.get_or_insert_with(|| start_jolt(overlay.clone()));
            if let Err(std_mpsc::SendError(job)) = sender.send(job) {
                // The thread is gone: start a new one.
                let _ = self.jolt.insert(start_jolt(overlay.clone())).send(job);
            }
        }
    }

    /// The gun jumps up and back, then settles.
    fn kick(&self, overlay: &Overlay, weapon: Weapon) {
        let this_kick = self.kick.fetch_add(1, Ordering::SeqCst) + 1;
        let (kick, gun, overlay) = (
            Arc::clone(&self.kick),
            Arc::clone(&self.gun),
            overlay.clone(),
        );
        let (steps, frame): (&[(f64, f64)], Duration) = match weapon {
            Weapon::Pistol => (
                &[
                    (26.0, 12.0),
                    (18.0, 8.0),
                    (9.0, 4.0),
                    (3.0, 1.0),
                    (0.0, 0.0),
                ],
                FRAME,
            ),
            Weapon::Ak => (
                &[(6.0, 9.0), (3.0, 4.0), (0.0, 0.0)],
                Duration::from_millis(30),
            ),
            Weapon::Shotgun => (
                &[
                    (22.0, 18.0),
                    (16.0, 12.0),
                    (9.0, 6.0),
                    (4.0, 2.0),
                    (0.0, 0.0),
                ],
                FRAME,
            ),
            Weapon::Sniper => (
                &[
                    (14.0, 24.0),
                    (10.0, 16.0),
                    (6.0, 9.0),
                    (3.0, 4.0),
                    (1.0, 1.0),
                    (0.0, 0.0),
                ],
                FRAME,
            ),
        };
        tokio::spawn(async move {
            for &(angle, back) in steps {
                if kick.load(Ordering::SeqCst) != this_kick {
                    return;
                }
                let Some(look) = *gun.lock().unwrap() else {
                    return;
                };
                if !look.shown {
                    return;
                }
                overlay.show_gun(
                    look.pos.0,
                    look.pos.1,
                    Some(fx::gun(
                        look.weapon,
                        look.color,
                        look.aim,
                        angle + look.climb,
                        back,
                        true,
                    )),
                );
                tokio::time::sleep(frame).await;
            }
        });
    }

    /// A cracked-glass hole that stays, then fades.
    fn hole(&mut self, overlay: &Overlay, x: f64, y: f64, weapon: Weapon, seed: u64) {
        let slot = self.next_hole;
        self.next_hole = (self.next_hole + 1) % HOLES;
        let shot = Arc::clone(&self.holes[slot as usize]);
        let this_shot = shot.fetch_add(1, Ordering::SeqCst) + 1;
        let scale = match weapon {
            Weapon::Pistol => 1.0,
            Weapon::Ak => 0.62,
            Weapon::Shotgun => 0.5,
            Weapon::Sniper => 1.3,
        };
        overlay.show_hole(slot, x, y, fx::hole(seed, scale, 1.0));
        let overlay = overlay.clone();
        tokio::spawn(async move {
            tokio::time::sleep(HOLD).await;
            for step in 1..=FADE_STEPS {
                if shot.load(Ordering::SeqCst) != this_shot {
                    return;
                }
                let opacity = 1.0 - f64::from(step) / f64::from(FADE_STEPS);
                if step < FADE_STEPS {
                    overlay.show_hole(slot, x, y, fx::hole(seed, scale, opacity));
                }
                tokio::time::sleep(FADE / FADE_STEPS).await;
            }
            if shot.load(Ordering::SeqCst) == this_shot {
                overlay.hide_hole(slot);
            }
        });
    }

    /// The burst: flash, shockwave, sparks, debris, smoke and casing.
    fn burst(&mut self, overlay: &Overlay, x: f64, y: f64, weapon: Weapon, seed: u64) {
        let slot = self.next_burst;
        self.next_burst = (self.next_burst + 1) % BURSTS;
        let shot = Arc::clone(&self.bursts[slot as usize]);
        let this_shot = shot.fetch_add(1, Ordering::SeqCst) + 1;
        let overlay = overlay.clone();
        tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            loop {
                if shot.load(Ordering::SeqCst) != this_shot {
                    return;
                }
                let t = started.elapsed().as_secs_f64();
                if t >= fx::burst_length(weapon) {
                    break;
                }
                // Drawn off the async threads: a frame is real work.
                let Ok(pixels) =
                    tokio::task::spawn_blocking(move || fx::burst(weapon, seed, t)).await
                else {
                    break;
                };
                if shot.load(Ordering::SeqCst) != this_shot {
                    return;
                }
                overlay.show_burst(slot, x, y, pixels);
                tokio::time::sleep(FRAME).await;
            }
            if shot.load(Ordering::SeqCst) == this_shot {
                overlay.hide_burst(slot);
            }
        });
    }
}

/// The jolt's thread: grabs the screen around a hit, shows it shaking over
/// the real thing for a moment, then takes it away. Hits that come while it
/// is busy are skipped (all but the latest).
fn start_jolt(overlay: Overlay) -> std_mpsc::Sender<JoltJob> {
    let (tx, rx) = std_mpsc::channel::<JoltJob>();
    let spawned = std::thread::Builder::new()
        .name("pokey-jolt".into())
        .spawn(move || {
            let mut grabber: Option<Box<dyn screen::Screen>> = None;
            while let Ok(first) = rx.recv() {
                let job = rx.try_iter().last().unwrap_or(first);
                if grabber.is_none() {
                    match screen::native() {
                        Ok(made) => grabber = Some(made),
                        Err(e) => {
                            debug!("no jolt: cannot grab the screen: {e:#}");
                            continue;
                        }
                    }
                }
                // The whole monitor shakes.
                let rect = job.monitor;
                let image = match grabber.as_mut().expect("just made").grab(rect) {
                    Ok(image) => image,
                    Err(e) => {
                        debug!("no jolt: {e:#}");
                        grabber = None;
                        continue;
                    }
                };
                let shakes: &[(i32, i32)] = if job.strong {
                    &[(-14, 9), (12, -10), (-9, 6), (6, -4), (-3, 2)]
                } else {
                    &[(-6, 4), (5, -3), (-2, 1)]
                };
                let (w, h) = (image.width as i32, image.height as i32);
                for &(dx, dy) in shakes {
                    overlay.show_jolt(rect.x, rect.y, w, h, fx::jolt(&image, dx, dy));
                    std::thread::sleep(FRAME);
                }
                overlay.hide_jolt();
            }
        });
    if let Err(e) = spawned {
        debug!("no jolt thread: {e}");
    }
    tx
}

/// Where a shotgun's other pellets land around the first one at `x`,`y`
/// (none for other guns). The spread is the same everywhere it's worked
/// out, so holes and hits agree.
pub fn pellets(weapon: Weapon, x: f64, y: f64) -> Vec<(f64, f64)> {
    let seed = (x.abs() as u64)
        .wrapping_mul(31)
        .wrapping_add(y.abs() as u64);
    (1..weapon.pellets())
        .map(|i| {
            let angle = f64::from(i) * 2.399 + (seed % 7) as f64;
            let reach = 22.0
                + 14.0
                    * ((f64::from(i) * 12.9898 + seed as f64).sin() * 43_758.545)
                        .fract()
                        .abs();
            (x + angle.cos() * reach, y + angle.sin() * reach)
        })
        .collect()
}

/// Which way a gunman at `body` points to aim at `target` (radians, 0
/// right); `old` when the two are on top of each other.
pub fn aim_from(body: (f64, f64), target: (f64, f64), old: f64) -> f64 {
    let (dx, dy) = (target.0 - body.0, target.1 - body.1);
    if dx.hypot(dy) < 4.0 {
        old
    } else {
        dy.atan2(dx).rem_euclid(std::f64::consts::TAU)
    }
}

/// How far the gun turns before it's drawn again.
pub const TURN_STEP: f64 = 0.06;

/// The gun is drawn again at most this often while it turns: drawing it
/// takes a millisecond or two, and a mouse moves 125 times a second.
pub const REDRAW: Duration = Duration::from_millis(33);

/// The smaller angle between two directions, in radians.
pub fn angle_between(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(std::f64::consts::TAU);
    d.min(std::f64::consts::TAU - d)
}

#[cfg(test)]
mod aim_tests {
    use super::aim_from;

    #[test]
    fn the_gunman_aims_at_the_crosshair() {
        let right = aim_from((0.0, 0.0), (100.0, 0.0), 1.0);
        assert!(right.abs() < 1e-9, "{right}");
        let down = aim_from((0.0, 0.0), (0.0, 50.0), 1.0);
        assert!((down - std::f64::consts::FRAC_PI_2).abs() < 1e-9, "{down}");
        let up_left = aim_from((10.0, 10.0), (0.0, 0.0), 0.0);
        assert!(
            (up_left - 1.25 * std::f64::consts::PI).abs() < 1e-9,
            "{up_left}"
        );
        // On top of each other: keeps the way it pointed.
        assert_eq!(aim_from((5.0, 5.0), (6.0, 5.0), 2.5), 2.5);
    }
}
