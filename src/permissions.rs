//! What macOS makes people allow before Pokey can do its job. Elsewhere
//! nothing needs allowing, and everything here is a no-op.
//!
//! - Accessibility: to click and type for a visitor, and to move the
//!   pointer.
//! - Input Monitoring: to notice the cursor leaving at the edge and to send
//!   what you do over to a neighbor.
//! - Screen Recording: for the bubble showing your screen to your visitor.
//!
//! macOS shows its own prompt the first time Pokey asks for each; after
//! that, only System Settings can change them.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Accessibility,
    InputMonitoring,
    ScreenRecording,
}

impl Permission {
    pub const ALL: [Permission; 3] = [
        Permission::Accessibility,
        Permission::InputMonitoring,
        Permission::ScreenRecording,
    ];

    /// Its name in System Settings, Privacy & Security.
    pub fn name(self) -> &'static str {
        match self {
            Permission::Accessibility => "Accessibility",
            Permission::InputMonitoring => "Input Monitoring",
            Permission::ScreenRecording => "Screen Recording",
        }
    }

    /// What Pokey can't do without it.
    pub fn why(self) -> &'static str {
        match self {
            Permission::Accessibility => "so visitors can click and type on your Mac",
            Permission::InputMonitoring => "so your cursor can cross to a neighbor",
            Permission::ScreenRecording => "so visitors see your screen in their bubble",
        }
    }

    /// Opens its page in System Settings.
    pub fn open_settings(self) {
        let pane = match self {
            Permission::Accessibility => "Privacy_Accessibility",
            Permission::InputMonitoring => "Privacy_ListenEvent",
            Permission::ScreenRecording => "Privacy_ScreenCapture",
        };
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
        if let Err(e) = std::process::Command::new("open").arg(url).spawn() {
            tracing::warn!("could not open System Settings: {e}");
        }
    }

    #[cfg(target_os = "macos")]
    fn granted(self) -> bool {
        use objc2_core_graphics::{
            CGPreflightListenEventAccess, CGPreflightPostEventAccess,
            CGPreflightScreenCaptureAccess,
        };
        match self {
            Permission::Accessibility => CGPreflightPostEventAccess(),
            Permission::InputMonitoring => CGPreflightListenEventAccess(),
            Permission::ScreenRecording => CGPreflightScreenCaptureAccess(),
        }
    }

    /// Shows macOS's prompt, if it hasn't been answered before.
    #[cfg(target_os = "macos")]
    fn request(self) {
        use objc2_core_graphics::{
            CGRequestListenEventAccess, CGRequestPostEventAccess, CGRequestScreenCaptureAccess,
        };
        let _ = match self {
            Permission::Accessibility => CGRequestPostEventAccess(),
            Permission::InputMonitoring => CGRequestListenEventAccess(),
            Permission::ScreenRecording => CGRequestScreenCaptureAccess(),
        };
    }
}

/// The permissions Pokey still needs here.
pub fn missing() -> Vec<Permission> {
    #[cfg(target_os = "macos")]
    {
        Permission::ALL
            .into_iter()
            .filter(|p| !p.granted())
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Asks for each missing permission (macOS prompts only the first time).
pub fn ask() {
    #[cfg(target_os = "macos")]
    for permission in missing() {
        tracing::info!("asking for {}", permission.name());
        permission.request();
    }
}
