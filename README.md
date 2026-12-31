# Pickolor

A fast, compact color picker for Wayland, built in Rust with GTK4 and
libadwaita. Combines a full color editor with a native screen color picker.

## Features

- **Compact GTK4 + libadwaita window**.
- **Live preview card** with the nearest CSS color name and an alpha badge.
- **Color editing** through a saturation/brightness field, a hue strip, and an
  opacity slider.
- **HEX, RGB, and OKLCH** formats:
  - switch formats with the segmented buttons;
  - edit the value and press Enter to apply it;
  - copy the current value to the clipboard with one click.
- **Recent colors**: eight persisted swatches below the preview card. Click a
  swatch to reuse it; it moves to the front of the list.
- **Native screen picker**:
  - freezes the screen and draws an overlay on every monitor;
  - circular loupe and crosshair for precise pixel selection;
  - live hex readout next to the cursor;
  - left click picks, right click or Esc cancels;
- **Desktop portal fallback** using the XDG portal `PickColor` interface when
  the native overlay is unavailable.
- **Safe Rust**: no `unsafe` code.

## Requirements

- A Wayland session.
- GTK 4.16 or newer and libadwaita 1.7 or newer.
- Rust 1.92 or newer (edition 2024) for building.

The native picker requires a compositor that implements
`zwlr_layer_shell_v1` and `zwlr_screencopy_manager_v1` (common on wlroots-based
compositors such as niri, Sway, and Hyprland). Without those protocols,
Pickolor uses the XDG desktop portal.

## Build

```bash
cargo build --release --locked
```

The binary is written to `target/release/pickolor`.

## Run

```bash
cargo run --release --locked
```

Or run the built binary directly:

```bash
./target/release/pickolor
```

## Usage

- Drag in the color field or hue strip to adjust the color.
- Drag the opacity slider, or click anywhere on its track.
- Type a value in the entry and press Enter to apply it; invalid input shows a
  short error message.
- Use the **Pick** button in the header to sample a color from the screen.
  The main window stays visible while the picker is open.
- Click any recent swatch to apply that color.

### Picker backends

Pickolor prefers the native overlay and falls back to the desktop portal
automatically. You can force a backend with an environment variable:

```bash
PICKOLOR_PICKER=native ./target/release/pickolor
PICKOLOR_PICKER=portal ./target/release/pickolor
```

Picked colors are returned as opaque sRGB colors.

### Recent colors storage

Recent colors are stored as one hex color per line, newest first, in:

```
$XDG_STATE_HOME/pickolor/recent-colors
```

If `XDG_STATE_HOME` is unset, Pickolor uses
`~/.local/state/pickolor/recent-colors`. Up to eight unique colors are kept.

## License

Pickolor is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version.

See [LICENSE](LICENSE) for the full license text.
