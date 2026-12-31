//! Cairo rendering for the custom picker widgets.
//!
//! Drawing is stateless: every function reads the shared [`PickerState`] and
//! paints in widget coordinates, so GTK can redraw only the widgets that
//! changed.

use std::f64::consts::TAU;

use cairo::{Context, FontSlant, FontWeight, LinearGradient};

use crate::color::{Color, Hsv, PickerState, nearest_name};

fn alpha_knob_radius(height: f64) -> f64 {
    (height * 0.5 - 5.0).clamp(7.0, 10.0)
}

/// Center x of the opacity knob for `alpha` in `[0, 1]`. The knob travels
/// between the two rounded ends of the track so it never leaves the content
/// bounds.
pub(super) fn alpha_knob_center(width: f64, height: f64, alpha: f64) -> f64 {
    let r = alpha_knob_radius(height);
    let usable = (width - 2.0 * r).max(0.0);
    r + alpha.clamp(0.0, 1.0) * usable
}

/// Inverse of [`alpha_knob_center`]: maps a pointer x to alpha in `[0, 1]`.
pub(super) fn alpha_at_position(x: f64, width: f64, height: f64) -> f64 {
    let r = alpha_knob_radius(height);
    let usable = width - 2.0 * r;
    if usable <= 0.0 {
        return 0.0;
    }
    ((x - r) / usable).clamp(0.0, 1.0)
}

fn rgb(color: Color) -> (f64, f64, f64) {
    (f64::from(color.r), f64::from(color.g), f64::from(color.b))
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    cr.new_path();
    if r <= 0.0 {
        cr.rectangle(x, y, w, h);
        return;
    }
    cr.arc(x + w - r, y + r, r, -TAU / 4.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, TAU / 4.0);
    cr.arc(x + r, y + h - r, r, TAU / 4.0, TAU / 2.0);
    cr.arc(x + r, y + r, r, TAU / 2.0, 3.0 * TAU / 4.0);
    cr.close_path();
}

/// Paints `draw` into a transparent group and masks the result once with a
/// rounded rectangle. Clipping every layer separately would apply the
/// antialiased edge mask repeatedly and let the light checkerboard bleed
/// through as a bright outline around the corners.
fn rounded_paint(cr: &Context, x: f64, y: f64, w: f64, h: f64, radius: f64, draw: impl FnOnce()) {
    let _ = cr.save();
    cr.translate(x, y);
    cr.push_group();
    draw();
    if cr.pop_group_to_source().is_ok() {
        rounded_rect(cr, 0.0, 0.0, w, h, radius);
        let _ = cr.fill();
    }
    let _ = cr.restore();
}

fn checkerboard(cr: &Context, w: f64, h: f64, cell: f64) {
    cr.set_source_rgb(0.93, 0.93, 0.94);
    let _ = cr.paint();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    let cols = (w / cell).ceil() as i32;
    let rows = (h / cell).ceil() as i32;
    for row in 0..rows {
        for col in 0..cols {
            if (row + col) % 2 == 1 {
                cr.rectangle(f64::from(col) * cell, f64::from(row) * cell, cell, cell);
            }
        }
    }
    let _ = cr.fill();
}

fn set_font(cr: &Context, size: f64, bold: bool) {
    cr.select_font_face(
        "Cantarell",
        FontSlant::Normal,
        if bold {
            FontWeight::Bold
        } else {
            FontWeight::Normal
        },
    );
    cr.set_font_size(size);
}

fn hue_color(hue: f32) -> (f64, f64, f64) {
    let (r, g, b) = Hsv {
        h: hue,
        s: 1.0,
        v: 1.0,
    }
    .to_rgb();
    (f64::from(r), f64::from(g), f64::from(b))
}

/// Draws the preview card: checkerboard, color, gradient sheen and color name.
pub(super) fn preview(cr: &Context, width: i32, height: i32, state: &PickerState) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 2.0 || h < 2.0 {
        return;
    }

    let color = state.color;
    rounded_paint(cr, 0.0, 0.0, w, h, 13.0, || {
        checkerboard(cr, w, h, 10.0);
        let (r, g, b) = rgb(color);
        cr.set_source_rgba(r, g, b, f64::from(color.a));
        let _ = cr.paint();

        // Gentle sheen keeps flat colors from looking lifeless while leaving
        // the actual color untouched in the middle of the card.
        let sheen = LinearGradient::new(0.0, 0.0, 0.0, h);
        sheen.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.10);
        sheen.add_color_stop_rgba(0.45, 1.0, 1.0, 1.0, 0.0);
        sheen.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.08);
        let _ = cr.set_source(&sheen);
        let _ = cr.paint();
    });

    rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, 12.5);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    // Text contrast is judged against the color composited over the average
    // checker tone, so translucent colors still get a legible title.
    let bg = 0.87_f32;
    let a = color.a;
    let effective = Color::new(
        color.r * a + bg * (1.0 - a),
        color.g * a + bg * (1.0 - a),
        color.b * a + bg * (1.0 - a),
        1.0,
    );
    let (text_r, text_g, text_b, shadow_r, shadow_g, shadow_b, shadow_a) =
        if effective.prefers_dark_text() {
            (0.08, 0.09, 0.11, 1.0, 1.0, 1.0, 0.35)
        } else {
            (1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.30)
        };

    let name = nearest_name(color);
    let label = if name.exact {
        name.label.to_owned()
    } else {
        format!("≈ {}", name.label)
    };

    let max_text_width = (w - 40.0).max(40.0);
    let mut font_size = 25.0;
    set_font(cr, font_size, true);
    if let Ok(extents) = cr.text_extents(&label)
        && extents.width() > max_text_width
    {
        font_size *= max_text_width / extents.width();
        set_font(cr, font_size, true);
    }
    let Ok(extents) = cr.text_extents(&label) else {
        return;
    };
    let x = 20.0;
    let baseline = h - 18.0 - extents.height() - extents.y_bearing();

    cr.move_to(x, baseline + 1.0);
    cr.set_source_rgba(shadow_r, shadow_g, shadow_b, shadow_a);
    let _ = cr.show_text(&label);
    cr.move_to(x, baseline);
    cr.set_source_rgba(text_r, text_g, text_b, 0.97);
    let _ = cr.show_text(&label);

    if color.a < 0.999 {
        let alpha_text = format!("{:.0}%", color.a * 100.0);
        set_font(cr, 12.5, true);
        let Ok(pill) = cr.text_extents(&alpha_text) else {
            return;
        };
        let pill_w = (pill.width() + 18.0).max(40.0);
        let pill_h = 24.0;
        let pill_x = w - 14.0 - pill_w;
        let pill_y = 14.0;
        rounded_rect(cr, pill_x, pill_y, pill_w, pill_h, 12.0);
        cr.set_source_rgba(0.04, 0.05, 0.07, 0.46);
        let _ = cr.fill();
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        let tx = pill_x + (pill_w - pill.width()) * 0.5 - pill.x_bearing();
        let ty = pill_y + (pill_h - pill.height()) * 0.5 - pill.y_bearing();
        cr.move_to(tx, ty);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
        let _ = cr.show_text(&alpha_text);
    }
}

/// Draws the saturation/brightness square with its selection marker.
pub(super) fn color_field(cr: &Context, width: i32, height: i32, state: &PickerState) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 4.0 || h < 4.0 {
        return;
    }
    let hsv = state.hsv.normalized();

    rounded_paint(cr, 0.0, 0.0, w, h, 14.0, || {
        let (r, g, b) = hue_color(hsv.h);
        cr.set_source_rgb(r, g, b);
        let _ = cr.paint();

        // Saturation: white on the left fading to transparent on the right.
        let saturation = LinearGradient::new(0.0, 0.0, w, 0.0);
        saturation.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 1.0);
        saturation.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
        let _ = cr.set_source(&saturation);
        let _ = cr.paint();

        // Brightness: transparent at the top fading to black at the bottom.
        let brightness = LinearGradient::new(0.0, 0.0, 0.0, h);
        brightness.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
        brightness.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 1.0);
        let _ = cr.set_source(&brightness);
        let _ = cr.paint();
    });

    rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, 13.5);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.16);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let (r, g, b) = rgb(state.color);
    let mx = (f64::from(hsv.s) * w).clamp(2.0, w - 2.0);
    let my = (f64::from(1.0 - hsv.v) * h).clamp(2.0, h - 2.0);

    // Soft outer ring for contrast on any background, crisp white ring, and a
    // dot of the selected color in the middle (matching the preview card).
    cr.new_path();
    cr.arc(mx, my, 11.0, 0.0, TAU);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    cr.set_line_width(2.0);
    let _ = cr.stroke();

    cr.new_path();
    cr.arc(mx, my, 9.0, 0.0, TAU);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.98);
    cr.set_line_width(3.0);
    let _ = cr.stroke();

    cr.new_path();
    cr.arc(mx, my, 4.5, 0.0, TAU);
    cr.set_source_rgba(r, g, b, 1.0);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.28);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

/// Draws the vertical hue strip and its handle.
pub(super) fn hue_strip(cr: &Context, width: i32, height: i32, state: &PickerState) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 4.0 || h < 4.0 {
        return;
    }

    let _ = cr.save();
    rounded_rect(cr, 0.0, 0.0, w, h, w * 0.5);
    cr.clip();
    let gradient = LinearGradient::new(0.0, 0.0, 0.0, h);
    for step in 0_u8..=6 {
        let (r, g, b) = hue_color(f32::from(step) * 60.0);
        gradient.add_color_stop_rgb(f64::from(step) / 6.0, r, g, b);
    }
    let _ = cr.set_source(&gradient);
    let _ = cr.paint();
    let _ = cr.restore();

    rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, w * 0.5 - 0.5);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.16);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let hue = f64::from(state.hsv.h.rem_euclid(360.0));
    let cy = ((hue / 360.0) * h).clamp(5.0, h - 5.0);
    rounded_rect(cr, 1.5, cy - 6.0, w - 3.0, 12.0, 5.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.28);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.98);
    cr.set_line_width(3.0);
    let _ = cr.stroke_preserve();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

/// Draws the opacity strip: checkerboard, transparent-to-opaque gradient and
/// a draggable knob.
pub(super) fn alpha_strip(cr: &Context, width: i32, height: i32, state: &PickerState) {
    let w = f64::from(width);
    let h = f64::from(height);
    if w < 20.0 || h < 12.0 {
        return;
    }
    let bar_x = 0.0;
    let bar_w = w;
    let bar_h = (h * 0.5).clamp(10.0, 14.0).min(h - 6.0);
    let bar_y = (h - bar_h) * 0.5;

    let (r, g, b) = rgb(state.color);
    rounded_paint(cr, bar_x, bar_y, bar_w, bar_h, bar_h * 0.5, || {
        checkerboard(cr, bar_w, bar_h, 7.0);
        let gradient = LinearGradient::new(0.0, 0.0, bar_w, 0.0);
        gradient.add_color_stop_rgba(0.0, r, g, b, 0.0);
        gradient.add_color_stop_rgba(1.0, r, g, b, 1.0);
        let _ = cr.set_source(&gradient);
        let _ = cr.paint();
    });

    rounded_rect(
        cr,
        bar_x + 0.5,
        bar_y + 0.5,
        bar_w - 1.0,
        bar_h - 1.0,
        bar_h * 0.5 - 0.5,
    );
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.2);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let alpha = f64::from(state.color.a.clamp(0.0, 1.0));
    let kx = alpha_knob_center(w, h, alpha);
    let ky = h * 0.5;
    let knob_r = alpha_knob_radius(h);

    cr.new_path();
    cr.arc(kx, ky, knob_r + 1.5, 0.0, TAU);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
    let _ = cr.fill();

    cr.new_path();
    cr.arc(kx, ky, knob_r, 0.0, TAU);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    cr.new_path();
    cr.arc(kx, ky, knob_r * 0.38, 0.0, TAU);
    cr.set_source_rgba(r, g, b, alpha);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
    let _ = cr.stroke();
}

/// Number of recent-color swatches shown below the preview card.
pub(super) const RECENT_SLOTS: usize = 8;
const RECENT_GAP: f64 = 6.0;

fn recent_slot_width(width: f64) -> f64 {
    (width - RECENT_GAP * (RECENT_SLOTS - 1) as f64) / RECENT_SLOTS as f64
}

/// Returns the recent-color slot under `x`, if any.
pub(super) fn recent_slot_at(x: f64, width: f64) -> Option<usize> {
    let slot_w = recent_slot_width(width);
    if slot_w <= 0.0 {
        return None;
    }
    (0..RECENT_SLOTS).find(|&index| {
        let left = index as f64 * (slot_w + RECENT_GAP);
        x >= left && x <= left + slot_w
    })
}

/// Draws the row of recent-color swatches below the preview card.
pub(super) fn recents(cr: &Context, width: i32, height: i32, colors: &[Color]) {
    let w = f64::from(width);
    let h = f64::from(height);
    let slot_w = recent_slot_width(w);
    if w < 16.0 || h < 8.0 || slot_w <= 0.0 {
        return;
    }
    let top = 1.0;
    let box_h = h - 2.0;
    for index in 0..RECENT_SLOTS {
        let x = index as f64 * (slot_w + RECENT_GAP);
        if let Some(color) = colors.get(index) {
            let (r, g, b) = rgb(*color);
            let alpha = f64::from(color.a.clamp(0.0, 1.0));
            rounded_paint(cr, x, top, slot_w, box_h, 7.0, || {
                checkerboard(cr, slot_w, box_h, 6.0);
                cr.set_source_rgba(r, g, b, alpha);
                let _ = cr.paint();
            });

            rounded_rect(cr, x + 0.5, top + 0.5, slot_w - 1.0, box_h - 1.0, 6.5);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        } else {
            rounded_rect(cr, x, top, slot_w, box_h, 7.0);
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.10);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.22);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_paint_has_no_checker_fringe_at_edges() {
        use cairo::{Format, ImageSurface};

        let mut surface = ImageSurface::create(Format::ARgb32, 24, 24).unwrap();
        {
            let cr = Context::new(&surface).unwrap();
            rounded_paint(&cr, 0.0, 0.0, 24.0, 24.0, 8.0, || {
                checkerboard(&cr, 24.0, 24.0, 6.0);
                cr.set_source_rgba(0.6, 0.3, 0.2, 1.0);
                let _ = cr.paint();
            });
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let mut partial = 0_usize;
        for y in 0..24 {
            for x in 0..24 {
                let offset = y * stride + x * 4;
                let b = f64::from(data[offset]);
                let g = f64::from(data[offset + 1]);
                let r = f64::from(data[offset + 2]);
                let a = f64::from(data[offset + 3]);
                if a == 0.0 {
                    continue;
                }
                if a < 255.0 {
                    partial += 1;
                }
                // Premultiplied color must stay pure brown, never picking up
                // the light checkerboard, including on antialiased corners.
                assert!((r - 0.6 * a).abs() <= 1.5, "x={x} y={y} r={r} a={a}");
                assert!((g - 0.3 * a).abs() <= 1.5, "x={x} y={y} g={g} a={a}");
                assert!((b - 0.2 * a).abs() <= 1.5, "x={x} y={y} b={b} a={a}");
            }
        }
        assert!(partial > 20, "expected antialiased corner pixels");
    }

    #[test]
    fn alpha_knob_stays_inside_track() {
        let (w, h) = (200.0, 30.0);
        let r = alpha_knob_radius(h);
        assert_eq!(alpha_knob_center(w, h, 0.0), r);
        assert_eq!(alpha_knob_center(w, h, 1.0), w - r);
        assert_eq!(alpha_knob_center(w, h, -1.0), r);
        assert_eq!(alpha_knob_center(w, h, 2.0), w - r);
        assert_eq!(alpha_at_position(0.0, w, h), 0.0);
        assert_eq!(alpha_at_position(w, w, h), 1.0);
        for step in 0..=10 {
            let alpha = f64::from(step) / 10.0;
            let x = alpha_knob_center(w, h, alpha);
            assert!((alpha_at_position(x, w, h) - alpha).abs() < 1e-9);
        }
    }

    #[test]
    fn recent_slots_map_pointer_positions() {
        let width = 8.0 * 30.0 + 7.0 * RECENT_GAP;
        assert_eq!(recent_slot_at(1.0, width), Some(0));
        assert_eq!(recent_slot_at(30.0 + RECENT_GAP + 15.0, width), Some(1));
        assert_eq!(recent_slot_at(width - 1.0, width), Some(7));
        assert_eq!(recent_slot_at(31.0, width), None);
        assert_eq!(recent_slot_at(0.0, 0.0), None);
    }
}
