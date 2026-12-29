//! Screen color picking backends.
//!
//! The native backend draws a frozen-screen overlay on compositors that expose
//! `zwlr_layer_shell_v1` and `zwlr_screencopy_manager_v1`. Everywhere else the
//! XDG desktop portal draws the picker and returns one sRGB sample.

mod overlay;
mod portal;

use crate::color::Color;

/// A screen picker backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Native,
    Portal,
}

/// Screen pickers available in the current session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub native: bool,
    pub portal: bool,
}

impl Capabilities {
    /// Whether at least one backend can be used.
    #[must_use]
    pub const fn any(self) -> bool {
        self.native || self.portal
    }
}

/// Result of one screen-pick interaction.
#[derive(Debug, Clone, PartialEq)]
pub enum PickOutcome {
    /// The user confirmed a color. It is always opaque.
    Picked(Color),
    /// The user dismissed the picker without choosing a color.
    Cancelled,
    /// The backend could not complete the pick.
    Failed(String),
}

/// Detects available backends. This performs blocking I/O and must run off the
/// GTK main thread.
#[must_use]
pub fn probe() -> Capabilities {
    Capabilities {
        native: overlay::is_supported(),
        portal: portal::is_available(),
    }
}

/// Picks a color, trying the native overlay first and falling back to the
/// desktop portal when the overlay cannot start or capture the screen.
///
/// `PICKOLOR_PICKER=portal` or `PICKOLOR_PICKER=native` forces one backend;
/// useful for testing the portal on a compositor that also supports overlays.
#[must_use]
pub fn pick(capabilities: Capabilities) -> PickOutcome {
    let preference = std::env::var("PICKOLOR_PICKER").unwrap_or_default();
    let try_native = capabilities.native && preference != "portal";
    let try_portal = capabilities.portal && (preference != "native" || !capabilities.native);

    let mut failures: Vec<String> = Vec::with_capacity(2);

    if try_native {
        match overlay::pick() {
            PickOutcome::Picked(color) => return PickOutcome::Picked(color),
            PickOutcome::Cancelled => return PickOutcome::Cancelled,
            PickOutcome::Failed(reason) => failures.push(format!("overlay: {reason}")),
        }
    }

    if try_portal {
        match portal::pick() {
            PickOutcome::Picked(color) => return PickOutcome::Picked(color),
            PickOutcome::Cancelled => return PickOutcome::Cancelled,
            PickOutcome::Failed(reason) => failures.push(format!("portal: {reason}")),
        }
    }

    if failures.is_empty() {
        PickOutcome::Failed("no screen picker is available".to_owned())
    } else {
        PickOutcome::Failed(failures.join("; "))
    }
}
