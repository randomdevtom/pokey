//! Linux tray icon (StatusNotifierItem, shown by waybar and most panels).

use anyhow::Result;
use ksni::{
    Icon, MenuItem, ToolTip, TrayMethods,
    menu::{CheckmarkItem, StandardItem},
};
use tokio::sync::{mpsc, watch};

use crate::app::{AppState, Command};

struct PokeyTray {
    state: AppState,
    commands: mpsc::UnboundedSender<Command>,
    open_window: mpsc::UnboundedSender<()>,
}

impl PokeyTray {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// What's going on, one line per neighbor.
    fn status_lines(&self) -> Vec<String> {
        let state = &self.state;
        if state.friends.is_empty() {
            return vec!["Not paired yet".into()];
        }
        let mut lines = Vec::new();
        if state.visiting {
            lines.push("Visiting (Ctrl+Alt+Q to come back)".into());
        }
        if state.flicked {
            lines.push("You got flicked out".into());
        }
        if state.visitor_here {
            lines.push("Someone is on your screen (Ctrl+Alt+Q flicks)".into());
        }
        for offer in &state.files.offers {
            lines.push(format!(
                "{} offers you {} (open Pokey to answer)",
                offer.owner.name, offer.name
            ));
        }
        if !state.files.transfers.is_empty() {
            lines.push(format!("Files on the way: {}", state.files.transfers.len()));
        }
        for f in &state.friends {
            let side = match f.edge {
                Some(crate::config::Edge::Left) => "left",
                Some(crate::config::Edge::Right) => "right",
                Some(crate::config::Edge::Top) => "top",
                Some(crate::config::Edge::Bottom) => "bottom",
                None => "friend",
            };
            lines.push(if !f.connected {
                format!("{} ({side}): offline", f.name)
            } else {
                format!(
                    "{} ({side}): door {}",
                    f.name,
                    if f.door_open { "open" } else { "closed" }
                )
            });
        }
        lines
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
            description: self.status_lines().join("\n"),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let status = self.status_lines().into_iter().map(|line| {
            StandardItem {
                label: line,
                enabled: false,
                ..Default::default()
            }
            .into()
        });
        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: "Open Pokey".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.open_window.send(());
                }),
                ..Default::default()
            }
            .into(),
        ];
        items.extend(status);
        items.extend([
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
                label: "Quit".into(),
                activate: Box::new(|this: &mut Self| this.send(Command::Quit)),
                ..Default::default()
            }
            .into(),
        ]);
        items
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

/// The logo, greyed out while the door is closed.
fn door_icon(open: bool) -> Icon {
    // ksni wants ARGB32 in network byte order.
    let data = crate::icon::rgba(!open)
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| [a, r, g, b])
        .collect();
    Icon {
        width: crate::icon::SIZE as i32,
        height: crate::icon::SIZE as i32,
        data,
    }
}
