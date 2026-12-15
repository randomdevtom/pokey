//! The tray icon on Windows and the menu bar icon on macOS (`tray-icon`).
//! It lives on the UI thread, made once iced's event loop runs; the window
//! polls its clicks. Linux uses [`crate::tray`] instead.

use anyhow::Result;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

use crate::app::{AppState, Command};

pub struct SysTray {
    icon: TrayIcon,
    door: CheckMenuItem,
    keep: CheckMenuItem,
    bring_back: MenuItem,
    /// What the icon shows now, to redraw only on change.
    shown: Option<bool>,
}

/// What a click on the tray asks for.
pub enum Click {
    Open,
    Command(Command),
}

const OPEN: &str = "open";
const DOOR: &str = "door";
const KEEP: &str = "keep";
const BRING_BACK: &str = "bring-back";
const QUIT: &str = "quit";

impl SysTray {
    pub fn new(state: &AppState) -> Result<SysTray> {
        let menu = Menu::new();
        let open = MenuItem::with_id(OPEN, "Open Pokey", true, None);
        let door = CheckMenuItem::with_id(DOOR, "Door open", true, state.door_open, None);
        let keep = CheckMenuItem::with_id(KEEP, "Keep door open", true, state.keep_door_open, None);
        let bring_back =
            MenuItem::with_id(BRING_BACK, "Bring windows back", state.lending > 0, None);
        let quit = MenuItem::with_id(QUIT, "Quit", true, None);
        menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &door,
            &keep,
            &bring_back,
            &PredefinedMenuItem::separator(),
            &quit,
        ])?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .with_tooltip(tooltip(state))
            .with_icon(door_icon(state.door_open)?)
            .build()?;
        Ok(SysTray {
            icon,
            door,
            keep,
            bring_back,
            shown: Some(state.door_open),
        })
    }

    /// Keeps the icon and the menu in step with `state`.
    pub fn update(&mut self, state: &AppState) {
        self.door.set_checked(state.door_open);
        self.keep.set_checked(state.keep_door_open);
        self.bring_back.set_enabled(state.lending > 0);
        let _ = self.icon.set_tooltip(Some(tooltip(state)));
        if self.shown != Some(state.door_open) {
            self.shown = Some(state.door_open);
            if let Ok(icon) = door_icon(state.door_open) {
                let _ = self.icon.set_icon(Some(icon));
            }
        }
    }

    /// Clicks since the last look.
    pub fn clicks(&self, state: &AppState) -> Vec<Click> {
        let mut clicks = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            clicks.push(match event.id().as_ref() {
                OPEN => Click::Open,
                DOOR => Click::Command(Command::SetDoor(!state.door_open)),
                KEEP => Click::Command(Command::SetKeepDoorOpen(!state.keep_door_open)),
                BRING_BACK => Click::Command(Command::ReturnLent),
                QUIT => Click::Command(Command::Quit),
                _ => continue,
            });
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            // Windows: a left click opens the window (the menu is on the
            // right button).
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
                && cfg!(windows)
            {
                clicks.push(Click::Open);
            }
        }
        clicks
    }
}

fn tooltip(state: &AppState) -> String {
    let door = if state.door_open { "open" } else { "closed" };
    let visitor = match &state.visitor {
        Some(guest) => format!("\n{} is on your screen", guest.name),
        None => String::new(),
    };
    format!("Pokey: door {door}{visitor}")
}

/// The logo, greyed out while the door is closed.
fn door_icon(open: bool) -> Result<Icon> {
    let size = crate::icon::SIZE;
    Ok(Icon::from_rgba(crate::icon::rgba(!open), size, size)?)
}
