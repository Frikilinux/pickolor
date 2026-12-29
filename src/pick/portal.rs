//! XDG desktop portal backend (`org.freedesktop.portal.Screenshot.PickColor`).

use ashpd::desktop::Color;
use ashpd::desktop::screenshot::ScreenshotProxy;
use tokio::runtime::Builder;

use super::PickOutcome;
use crate::color::Color as PickerColor;

/// Portal version that introduced `PickColor`.
const MIN_PORTAL_VERSION: u32 = 2;

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("could not start async runtime: {error}"))
}

/// Checks whether the session portal implements the Screenshot interface at
/// version 2 or newer. Blocking; call from a worker thread.
#[must_use]
pub fn is_available() -> bool {
    let Ok(runtime) = runtime() else {
        return false;
    };
    runtime.block_on(async {
        match ScreenshotProxy::new().await {
            Ok(proxy) => proxy.version() >= MIN_PORTAL_VERSION,
            Err(_) => false,
        }
    })
}

/// Runs the portal's color picker. Blocking; call from a worker thread.
#[must_use]
pub fn pick() -> PickOutcome {
    let Ok(runtime) = runtime() else {
        return PickOutcome::Failed("could not start async runtime".to_owned());
    };

    let result = runtime.block_on(async {
        let color: Color = Color::pick().send().await?.response()?;
        Ok::<Color, ashpd::Error>(color)
    });

    match result {
        Ok(color) => PickOutcome::Picked(PickerColor::new(
            color.red() as f32,
            color.green() as f32,
            color.blue() as f32,
            1.0,
        )),
        Err(error) => {
            let message = error.to_string();
            if is_cancellation(&message) {
                PickOutcome::Cancelled
            } else {
                PickOutcome::Failed(message)
            }
        }
    }
}

fn is_cancellation(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("cancelled") || lower.contains("canceled") || lower.contains("dismissed")
}
