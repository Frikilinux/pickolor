# Changelog

All notable changes to Pickolor are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Keep the main window visible while picking a color from the screen.
- Make the opacity slider a full-width pill track aligned with the rest of the
  content, with its knob kept inside the track bounds.

## [0.1.0] - 2026-12-29

### Added

- Initial release.
- GTK4 + libadwaita interface with a floating fixed-size window.
- Live preview card with the nearest CSS color name and alpha badge.
- Saturation/brightness color field, hue strip, and opacity slider.
- HEX, RGB, and OKLCH editing, formatting, and clipboard copy.
- Eight persisted recent-color swatches.
- Native Wayland screen picker using `zwlr_layer_shell_v1` and
  `zwlr_screencopy_manager_v1`, with a frozen multi-monitor overlay, circular
  loupe, crosshair, live hex label, and no screen dimming.
- XDG desktop portal `PickColor` fallback with `PICKOLOR_PICKER` backend
  override.
- Antialiased rounded corners for the preview card, color field, opacity
  strip, and recent swatches.
