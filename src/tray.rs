//! Linux tray icon (StatusNotifierItem, shown by waybar and most panels).

use anyhow::Result;
use ksni::{
    Icon, MenuItem, ToolTip, TrayMethods,
    menu::{CheckmarkItem, StandardItem},
};
use tokio::sync::{mpsc, watch};

use crate::app::{AppState, Command};

const ICON_SIZE: i32 = 22;

struct PokeyTray {
    state: AppState,
    commands: mpsc::UnboundedSender<Command>,
    open_window: mpsc::UnboundedSender<()>,
}

impl PokeyTray {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn status_line(&self) -> String {
        match &self.state.friend {
            None => "Not paired yet".into(),
            Some(f) if self.state.visiting => {
                format!("Visiting {} (Ctrl+Alt+Q to come back)", f.name)
            }
            Some(f) if self.state.flicked => format!("{} flicked you out", f.name),
            Some(f) if self.state.visitor_here => {
                format!("{} is on your screen (Ctrl+Alt+Q flicks)", f.name)
            }
            Some(f) if !f.connected => format!("{}: offline", f.name),
            Some(f) => format!(
                "{}: connected, their door {}",
                f.name,
                if f.door_open { "open" } else { "closed" }
            ),
        }
    }
}

impl ksni::Tray for PokeyTray {
    fn id(&self) -> String {
        "pokey".into()
    }

    fn title(&self) -> String {
        "Pokey".into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.open_window.send(());
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![door_icon(self.state.door_open)]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: format!(
                "Pokey: door {}",
                if self.state.door_open {
                    "open"
                } else {
                    "closed"
                }
            ),
            description: self.status_line(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let paired = self.state.friend.is_some();
        vec![
            StandardItem {
                label: "Open Pokey".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.open_window.send(());
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: self.status_line(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Door open".into(),
                checked: self.state.door_open,
                activate: Box::new(|this: &mut Self| {
                    this.send(Command::SetDoor(!this.state.door_open))
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Keep door open".into(),
                checked: self.state.keep_door_open,
                activate: Box::new(|this: &mut Self| {
                    this.send(Command::SetKeepDoorOpen(!this.state.keep_door_open))
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Bring windows back".into(),
                enabled: self.state.lending > 0,
                activate: Box::new(|this: &mut Self| this.send(Command::ReturnLent)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Forget friend".into(),
                enabled: paired,
                activate: Box::new(|this: &mut Self| this.send(Command::ForgetFriend)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|this: &mut Self| this.send(Command::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Shows the tray icon and keeps it in sync with `state` in the background.
pub async fn spawn(
    mut state: watch::Receiver<AppState>,
    commands: mpsc::UnboundedSender<Command>,
    open_window: mpsc::UnboundedSender<()>,
) -> Result<()> {
    let initial = state.borrow_and_update().clone();
    let handle = PokeyTray {
        state: initial,
        commands,
        open_window,
    }
    .spawn()
    .await?;
    tokio::spawn(async move {
        while state.changed().await.is_ok() {
            let next = state.borrow_and_update().clone();
            if handle.update(|tray| tray.state = next).await.is_none() {
                break;
            }
        }
    });
    Ok(())
}

/// A filled orange circle when the door is open, a grey ring when closed.
fn door_icon(open: bool) -> Icon {
    let size = ICON_SIZE;
    let center = (size as f32 - 1.0) / 2.0;
    let outer = size as f32 / 2.0 - 1.0;
    let inner = outer - 3.0;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 - center).powi(2) + (y as f32 - center).powi(2)).sqrt();
            let inside = d <= outer && (open || d >= inner);
            let [r, g, b] = if open {
                [0xff, 0x6b, 0x1a]
            } else {
                [0x9a, 0x9a, 0x9a]
            };
            // ARGB32, network byte order.
            data.extend_from_slice(&[if inside { 0xff } else { 0 }, r, g, b]);
        }
    }
    Icon {
        width: size,
        height: size,
        data,
    }
}
