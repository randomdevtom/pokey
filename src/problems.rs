//! What isn't working right now, in plain words, for the window to show.
//!
//! Any part of Pokey that fails at something the person expects to work
//! (crossing, being visited, the full-screen view) reports it here instead of
//! only logging it, and clears it once it works again.

use std::{collections::BTreeMap, sync::OnceLock};

use tokio::sync::watch;

/// The things that can break, one problem each at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Area {
    /// Following my cursor to the edge, so I can visit.
    Crossing,
    /// Clicking and typing for a visitor on my computer.
    Clicks,
    /// Capturing my screen for a visitor to see.
    Screen,
    /// Drawing over my screen: cursors, their screen, effects.
    Overlay,
    /// Lending a window to a friend.
    Lending,
    /// A friend's Pokey turned us away: they unpaired.
    Friends,
}

impl Area {
    pub fn title(self) -> &'static str {
        match self {
            Area::Crossing => "You can't visit",
            Area::Clicks => "Visitors can't click or type here",
            Area::Screen => "Visitors can't see your screen",
            Area::Overlay => "Pokey can't draw on your screen",
            Area::Lending => "You can't lend that window",
            Area::Friends => "A friend removed you",
        }
    }
}

pub type Problems = BTreeMap<Area, String>;

fn channel() -> &'static watch::Sender<Problems> {
    static CHANNEL: OnceLock<watch::Sender<Problems>> = OnceLock::new();
    CHANNEL.get_or_init(|| watch::channel(Problems::new()).0)
}

/// Reports that `area` doesn't work, and why.
pub fn set(area: Area, why: impl Into<String>) {
    let why = why.into();
    channel().send_if_modified(|all| {
        if all.get(&area) == Some(&why) {
            return false;
        }
        all.insert(area, why);
        true
    });
}

/// Reports a one-off failure (a lend that didn't happen): it goes away on
/// its own after a while, unless something else was reported since.
pub fn set_briefly(area: Area, why: impl Into<String>) {
    let why = why.into();
    set(area, why.clone());
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        channel().send_if_modified(|all| {
            if all.get(&area) == Some(&why) {
                all.remove(&area);
                true
            } else {
                false
            }
        });
    });
}

/// `area` works (again).
pub fn clear(area: Area) {
    channel().send_if_modified(|all| all.remove(&area).is_some());
}

pub fn subscribe() -> watch::Receiver<Problems> {
    channel().subscribe()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_clear() {
        let mut rx = subscribe();
        rx.mark_unchanged();
        set(Area::Overlay, "no layer shell");
        assert!(rx.has_changed().unwrap());
        assert_eq!(
            rx.borrow_and_update()
                .get(&Area::Overlay)
                .map(String::as_str),
            Some("no layer shell")
        );
        set(Area::Overlay, "no layer shell");
        assert!(
            !rx.has_changed().unwrap(),
            "same problem twice is no change"
        );
        clear(Area::Overlay);
        assert!(rx.borrow_and_update().get(&Area::Overlay).is_none());
    }
}
