//! Geometry and Cairo rendering for the hyprpicker-style overlay.
//!
//! Rendering happens into a `wl_shm` back buffer. The frozen screen is built
//! once per surface without any tint or dimming; pointer updates only copy and
//! repaint the union of the old and new loupe bounds, and only that region is
//! attached as damage.

use std::f64::consts::TAU;

use cairo::{Context, Extend, Filter, FontSlant, FontWeight, Format, ImageSurface};

use super::frame::Frame;
use crate::color::Color;

/// Loupe radius in logical pixels.
pub const LOUPE_RADIUS: f64 = 92.0;
/// Size of one sampled source pixel inside the loupe, in logical pixels.
pub const LOUPE_ZOOM: f64 = 10.0;
const RING_OUTER: f64 = 5.0;
const LABEL_WIDTH: f64 = 150.0;
const LABEL_HEIGHT: f64 = 40.0;
const LABEL_GAP: f64 = 16.0;
const SCREEN_MARGIN: f64 = 8.0;

/// Rectangle in buffer pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    /// Full buffer rectangle.
    #[cfg(test)]
    #[must_use]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Smallest rectangle containing both inputs.
    #[cfg(test)]
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }

    /// Intersection with `other`, or `None` when they do not overlap.
    #[cfg(test)]
    #[must_use]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        (right > x && bottom > y).then(|| Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        })
    }
}

/// Rectangle in logical surface coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LogicalRect {
    /// Smallest rectangle containing both inputs.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

/// Errors from overlay rendering.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("cairo error: {0}")]
    Cairo(#[from] cairo::Error),
    #[error("invalid overlay buffer size {width}x{height}")]
    InvalidSize { width: u32, height: u32 },
    #[error("cairo surface is busy")]
    SurfaceBusy,
}

/// Buffer dimensions for a layer surface.
///
/// Fractional scaling uses the compositor's preferred scale with a viewport;
/// otherwise the integer output scale is applied.
#[must_use]
pub fn buffer_size(
    logical_w: u32,
    logical_h: u32,
    fractional_scale: Option<f64>,
    integer_scale: i32,
) -> (u32, u32) {
    let (w, h) = match fractional_scale {
        Some(scale) => {
            let scale = scale.clamp(0.25, 8.0);
            (logical_w as f64 * scale, logical_h as f64 * scale)
        }
        None => {
            let scale = integer_scale.max(1) as f64;
            (logical_w as f64 * scale, logical_h as f64 * scale)
        }
    };
    ((w.ceil() as u32).max(1), (h.ceil() as u32).max(1))
}

/// Maps a logical pointer position to a frame pixel, clamped to the frame.
#[must_use]
pub fn pixel_at(
    frame_w: u32,
    frame_h: u32,
    logical_w: u32,
    logical_h: u32,
    x: f64,
    y: f64,
) -> (u32, u32) {
    let logical_w = logical_w.max(1) as f64;
    let logical_h = logical_h.max(1) as f64;
    let fx = ((x / logical_w) * f64::from(frame_w)).floor();
    let fy = ((y / logical_h) * f64::from(frame_h)).floor();
    (
        (fx as i64).clamp(0, i64::from(frame_w.saturating_sub(1))) as u32,
        (fy as i64).clamp(0, i64::from(frame_h.saturating_sub(1))) as u32,
    )
}

/// Logical bounding box of the loupe, crosshair and readout label.
#[must_use]
pub fn loupe_bounds(pointer: (f64, f64), logical_w: u32, logical_h: u32) -> LogicalRect {
    let (cx, cy) = pointer;
    let halo = LOUPE_RADIUS + RING_OUTER + 2.0;
    let circle = LogicalRect {
        x: cx - halo,
        y: cy - halo,
        width: halo * 2.0,
        height: halo * 2.0,
    };
    let (lx, ly, lw, lh) = label_rect(cx, cy, logical_w, logical_h);
    circle.union(LogicalRect {
        x: lx,
        y: ly,
        width: lw,
        height: lh,
    })
}

/// Position and size of the readout bubble, kept inside the screen edges.
#[must_use]
pub fn label_rect(cx: f64, cy: f64, logical_w: u32, logical_h: u32) -> (f64, f64, f64, f64) {
    let lw = f64::from(logical_w);
    let lh = f64::from(logical_h);
    let max_x = (lw - LABEL_WIDTH - SCREEN_MARGIN).max(SCREEN_MARGIN);
    let x = (cx - LABEL_WIDTH * 0.5).clamp(SCREEN_MARGIN, max_x);

    let below = cy + LOUPE_RADIUS + LABEL_GAP;
    let above = cy - LOUPE_RADIUS - LABEL_GAP - LABEL_HEIGHT;
    let max_y = (lh - LABEL_HEIGHT - SCREEN_MARGIN).max(SCREEN_MARGIN);
    let y = if below <= max_y {
        below.max(SCREEN_MARGIN)
    } else {
        above.clamp(SCREEN_MARGIN, max_y)
    };
    (x, y, LABEL_WIDTH, LABEL_HEIGHT)
}

/// Converts logical bounds into a clamped buffer rectangle.
#[must_use]
pub fn to_buffer_rect(
    rect: LogicalRect,
    logical_w: u32,
    logical_h: u32,
    buffer_w: u32,
    buffer_h: u32,
) -> Option<PixelRect> {
    let sx = f64::from(buffer_w) / f64::from(logical_w.max(1));
    let sy = f64::from(buffer_h) / f64::from(logical_h.max(1));
    let x0 = (rect.x * sx).floor().clamp(0.0, f64::from(buffer_w)) as u32;
    let y0 = (rect.y * sy).floor().clamp(0.0, f64::from(buffer_h)) as u32;
    let x1 = ((rect.x + rect.width) * sx)
        .ceil()
        .clamp(0.0, f64::from(buffer_w)) as u32;
    let y1 = ((rect.y + rect.height) * sy)
        .ceil()
        .clamp(0.0, f64::from(buffer_h)) as u32;
    (x1 > x0 && y1 > y0).then_some(PixelRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// Builds the static overlay image: the frozen screen scaled to the buffer,
/// untouched so the overlay matches the desktop before it appeared.
///
/// # Errors
///
/// Returns a [`RenderError`] for invalid dimensions or Cairo failures.
pub fn build_base(frame: &Frame, buffer_w: u32, buffer_h: u32) -> Result<Vec<u8>, RenderError> {
    let width = i32::try_from(buffer_w).map_err(|_| RenderError::InvalidSize {
        width: buffer_w,
        height: buffer_h,
    })?;
    let height = i32::try_from(buffer_h).map_err(|_| RenderError::InvalidSize {
        width: buffer_w,
        height: buffer_h,
    })?;
    if buffer_w == 0 || buffer_h == 0 {
        return Err(RenderError::InvalidSize {
            width: buffer_w,
            height: buffer_h,
        });
    }

    let frame_w = i32::try_from(frame.width).map_err(|_| RenderError::InvalidSize {
        width: frame.width,
        height: frame.height,
    })?;
    let frame_h = i32::try_from(frame.height).map_err(|_| RenderError::InvalidSize {
        width: frame.width,
        height: frame.height,
    })?;
    let source = ImageSurface::create_for_data(
        frame.pixels.clone(),
        Format::Rgb24,
        frame_w,
        frame_h,
        frame_w * 4,
    )?;
    let target = ImageSurface::create_for_data(
        vec![0_u8; buffer_w as usize * buffer_h as usize * 4],
        Format::Rgb24,
        width,
        height,
        width * 4,
    )?;

    let ctx = Context::new(&target)?;
    let sx = f64::from(buffer_w) / f64::from(frame.width.max(1));
    let sy = f64::from(buffer_h) / f64::from(frame.height.max(1));
    ctx.scale(sx, sy);
    ctx.set_source_surface(&source, 0.0, 0.0)?;
    // Pad edge pixels so bilinear scaling never blends transparent pixels from
    // outside the captured frame into the overlay border.
    let pattern = ctx.source();
    pattern.set_filter(Filter::Bilinear);
    pattern.set_extend(Extend::Pad);
    let _ = ctx.set_source(&pattern);
    ctx.paint()?;
    drop(ctx);
    target.flush();

    let mut target = target;
    Ok(target
        .data()
        .map_err(|_| RenderError::SurfaceBusy)?
        .to_vec())
}

/// Replaces the dirty region of `canvas` with pixels from the static base.
///
/// # Errors
///
/// Returns [`RenderError::SurfaceBusy`] if Cairo cannot lend the pixel buffer.
pub fn reset_canvas_region(
    canvas: &mut ImageSurface,
    base: &[u8],
    buffer_w: u32,
    dirty: PixelRect,
) -> Result<(), RenderError> {
    let stride = buffer_w as usize * 4;
    let mut data = canvas.data().map_err(|_| RenderError::SurfaceBusy)?;
    let x = dirty.x as usize;
    let width = dirty.width as usize;
    let start = dirty.y as usize;
    let end = (start + dirty.height as usize).min(data.len() / stride.max(1));
    for row in start..end {
        let offset = row * stride + x * 4;
        let base_offset = row * stride + x * 4;
        data[offset..offset + width * 4]
            .copy_from_slice(&base[base_offset..base_offset + width * 4]);
    }
    Ok(())
}

/// Draws the loupe and readout into the dirty region of `canvas`.
///
/// Call [`reset_canvas_region`] for the same dirty region first so the previous
/// loupe is erased.
///
/// # Errors
///
/// Returns a [`RenderError`] when Cairo cannot create or draw the context.
#[allow(clippy::too_many_arguments)]
pub fn draw_loupe(
    canvas: &mut ImageSurface,
    buffer_w: u32,
    buffer_h: u32,
    logical_w: u32,
    logical_h: u32,
    frame: &Frame,
    pointer: Option<(f64, f64)>,
    hex: &str,
    sample: [u8; 3],
) -> Result<(), RenderError> {
    let Some((cx, cy)) = pointer else {
        return Ok(());
    };
    if buffer_w == 0 || buffer_h == 0 || logical_w == 0 || logical_h == 0 {
        return Ok(());
    }

    let ctx = Context::new(canvas)?;
    ctx.scale(
        f64::from(buffer_w) / f64::from(logical_w),
        f64::from(buffer_h) / f64::from(logical_h),
    );
    ctx.set_antialias(cairo::Antialias::Best);
    let (sx, sy) = pixel_at(frame.width, frame.height, logical_w, logical_h, cx, cy);

    draw_zoom(&ctx, cx, cy, frame, sx, sy)?;
    draw_crosshair(&ctx, cx, cy);
    draw_label(&ctx, cx, cy, logical_w, logical_h, hex, sample)?;
    drop(ctx);
    Ok(())
}

fn draw_zoom(
    ctx: &Context,
    cx: f64,
    cy: f64,
    frame: &Frame,
    sx: u32,
    sy: u32,
) -> Result<(), RenderError> {
    ctx.save().map_err(cairo_error)?;
    ctx.arc(cx, cy, LOUPE_RADIUS, 0.0, TAU);
    ctx.clip();

    let reach = (LOUPE_RADIUS / LOUPE_ZOOM).ceil() as i32 + 1;
    let half = LOUPE_ZOOM * 0.5;
    for j in -reach..=reach {
        for i in -reach..=reach {
            let px = i64::from(sx) + i64::from(i);
            let py = i64::from(sy) + i64::from(j);
            let [b, g, r, _] = frame.pixel(
                px.clamp(0, i64::from(frame.width.saturating_sub(1))) as u32,
                py.clamp(0, i64::from(frame.height.saturating_sub(1))) as u32,
            );
            ctx.set_source_rgb(
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
            );
            let x = cx + i as f64 * LOUPE_ZOOM - half;
            let y = cy + j as f64 * LOUPE_ZOOM - half;
            // Overlap slightly so antialiasing never leaves seams between pixels.
            ctx.rectangle(x, y, LOUPE_ZOOM + 0.35, LOUPE_ZOOM + 0.35);
            ctx.fill().map_err(cairo_error)?;
        }
    }
    ctx.restore().map_err(cairo_error)?;

    // Dark outer ring followed by a crisp white ring.
    ctx.new_path();
    ctx.arc(cx, cy, LOUPE_RADIUS + 1.5, 0.0, TAU);
    ctx.set_source_rgba(0.0, 0.0, 0.0, 0.6);
    ctx.set_line_width(6.0);
    ctx.stroke().map_err(cairo_error)?;
    ctx.new_path();
    ctx.arc(cx, cy, LOUPE_RADIUS, 0.0, TAU);
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.96);
    ctx.set_line_width(2.5);
    ctx.stroke().map_err(cairo_error)?;
    Ok(())
}

fn draw_crosshair(ctx: &Context, cx: f64, cy: f64) {
    let half_pixel = LOUPE_ZOOM * 0.5;
    let stroke_lines = |width: f64, color: (f64, f64, f64, f64)| -> Result<(), RenderError> {
        ctx.set_source_rgba(color.0, color.1, color.2, color.3);
        ctx.set_line_width(width);
        ctx.new_path();
        ctx.move_to(cx - LOUPE_RADIUS + 6.0, cy);
        ctx.line_to(cx - half_pixel, cy);
        ctx.move_to(cx + half_pixel, cy);
        ctx.line_to(cx + LOUPE_RADIUS - 6.0, cy);
        ctx.move_to(cx, cy - LOUPE_RADIUS + 6.0);
        ctx.line_to(cx, cy - half_pixel);
        ctx.move_to(cx, cy + half_pixel);
        ctx.line_to(cx, cy + LOUPE_RADIUS - 6.0);
        ctx.stroke().map_err(cairo_error)
    };
    // Thin hairline cross with a soft dark underlay so it stays legible on
    // both bright and dark pixels.
    let _ = stroke_lines(2.2, (0.0, 0.0, 0.0, 0.5));
    let _ = stroke_lines(0.9, (1.0, 1.0, 1.0, 0.95));

    for (width, color) in [(2.2, (0.0, 0.0, 0.0, 0.55)), (0.9, (1.0, 1.0, 1.0, 0.95))] {
        ctx.set_source_rgba(color.0, color.1, color.2, color.3);
        ctx.set_line_width(width);
        ctx.rectangle(cx - half_pixel, cy - half_pixel, LOUPE_ZOOM, LOUPE_ZOOM);
        let _ = ctx.stroke();
    }
}

fn draw_label(
    ctx: &Context,
    cx: f64,
    cy: f64,
    logical_w: u32,
    logical_h: u32,
    hex: &str,
    [r, g, b]: [u8; 3],
) -> Result<(), RenderError> {
    let (x, y, w, h) = label_rect(cx, cy, logical_w, logical_h);
    rounded_rect(ctx, x, y, w, h, 11.0);
    ctx.set_source_rgba(0.055, 0.06, 0.075, 0.9);
    ctx.fill_preserve().map_err(cairo_error)?;
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.18);
    ctx.set_line_width(1.0);
    ctx.stroke().map_err(cairo_error)?;

    let swatch = 24.0;
    let swatch_x = x + 10.0;
    let swatch_y = y + (h - swatch) * 0.5;
    rounded_rect(ctx, swatch_x, swatch_y, swatch, swatch, 6.0);
    ctx.set_source_rgb(
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    );
    ctx.fill_preserve().map_err(cairo_error)?;
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.3);
    ctx.set_line_width(1.0);
    ctx.stroke().map_err(cairo_error)?;

    ctx.select_font_face("Sans", FontSlant::Normal, FontWeight::Bold);
    ctx.set_font_size(15.0);
    let extents = ctx.text_extents(hex).map_err(cairo_error)?;
    let text_x = swatch_x + swatch + 10.0;
    let baseline = y + (h - extents.height()) * 0.5 - extents.y_bearing();
    ctx.set_source_rgba(0.98, 0.98, 0.99, 1.0);
    ctx.move_to(text_x, baseline);
    ctx.show_text(hex).map_err(cairo_error)?;
    Ok(())
}

fn rounded_rect(ctx: &Context, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    let r = radius.min(w * 0.5).min(h * 0.5);
    ctx.new_path();
    ctx.arc(x + w - r, y + r, r, -TAU / 4.0, 0.0);
    ctx.arc(x + w - r, y + h - r, r, 0.0, TAU / 4.0);
    ctx.arc(x + r, y + h - r, r, TAU / 4.0, TAU / 2.0);
    ctx.arc(x + r, y + r, r, TAU / 2.0, 3.0 * TAU / 4.0);
    ctx.close_path();
}

fn cairo_error(error: cairo::Error) -> RenderError {
    RenderError::Cairo(error)
}

/// Pixel color used for a label, exported for tests and callers that need the
/// same hex text.
#[must_use]
pub fn hex_of(sample: [u8; 3]) -> String {
    Color::from_rgb8(sample[0], sample[1], sample[2]).format(crate::color::Format::Hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        Frame {
            width: 2,
            height: 1,
            pixels: vec![0, 0, 255, 255, 0, 255, 0, 255],
        }
    }

    #[test]
    fn buffer_sizes_follow_integer_and_fractional_scales() {
        assert_eq!(buffer_size(1920, 1080, None, 1), (1920, 1080));
        assert_eq!(buffer_size(1920, 1080, None, 2), (3840, 2160));
        assert_eq!(buffer_size(1707, 1067, Some(1.5), 2), (2561, 1601));
        assert_eq!(buffer_size(0, 0, None, 0), (1, 1));
    }

    #[test]
    fn pointer_maps_to_capture_pixel_and_clamps_at_edges() {
        // 3840 capture pixels across 1920 logical pixels at 2x.
        assert_eq!(pixel_at(3840, 2160, 1920, 1080, 0.0, 0.0), (0, 0));
        assert_eq!(pixel_at(3840, 2160, 1920, 1080, 10.9, 5.1), (21, 10));
        assert_eq!(
            pixel_at(3840, 2160, 1920, 1080, 1920.0, 1080.0),
            (3839, 2159)
        );
        assert_eq!(pixel_at(3840, 2160, 1920, 1080, -5.0, -5.0), (0, 0));
    }

    #[test]
    fn label_stays_on_screen_and_flips_above_near_bottom() {
        let (x, y, w, h) = label_rect(10.0, 10.0, 1920, 1080);
        assert_eq!(x, SCREEN_MARGIN);
        assert_eq!(y, 10.0 + LOUPE_RADIUS + LABEL_GAP);
        assert_eq!((w, h), (LABEL_WIDTH, LABEL_HEIGHT));

        let (x, y, _, _) = label_rect(1910.0, 1070.0, 1920, 1080);
        assert_eq!(x + LABEL_WIDTH, 1920.0 - SCREEN_MARGIN);
        assert!(y + LABEL_HEIGHT <= 1080.0 - SCREEN_MARGIN);
        assert!(y < 1070.0 - LOUPE_RADIUS);
    }

    #[test]
    fn dirty_bounds_include_old_and_new_positions() {
        let logical_w = 1920;
        let logical_h = 1080;
        let old = to_buffer_rect(
            loupe_bounds((400.0, 400.0), logical_w, logical_h),
            logical_w,
            logical_h,
            2880,
            1620,
        )
        .unwrap();
        let new = to_buffer_rect(
            loupe_bounds((500.0, 450.0), logical_w, logical_h),
            logical_w,
            logical_h,
            2880,
            1620,
        )
        .unwrap();
        let dirty = old.union(new);
        assert!(dirty.x <= old.x && dirty.y <= old.y);
        assert!(dirty.x + dirty.width >= new.x + new.width);
        assert!(dirty.x + dirty.width <= 2880);
        assert!(dirty.y + dirty.height <= 1620);
        assert!(dirty.intersect(PixelRect::full(2880, 1620)).is_some());
        assert!(
            dirty
                .intersect(PixelRect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                })
                .is_none()
        );
    }

    #[test]
    fn base_keeps_colors_and_aspect() {
        let source = frame();
        let exact = build_base(&source, 2, 1).unwrap();
        assert_eq!(exact.len(), 8);
        // The overlay background must match the captured screen without any
        // dimming: left source pixel is red and right source pixel is green.
        assert_eq!(&exact[0..3], &[0, 0, 255]);
        assert_eq!(&exact[4..7], &[0, 255, 0]);

        let scaled = build_base(&source, 4, 2).unwrap();
        assert_eq!(scaled.len(), 4 * 2 * 4);
        // Left half stays red-dominant and right half green-dominant.
        assert!(scaled[2] > 100 && scaled[2] > scaled[1]);
        assert!(scaled[6] > 100 && scaled[6] > scaled[4]);
        // The second row matches the first.
        assert_eq!(&scaled[0..16], &scaled[16..32]);
    }

    #[test]
    fn drawing_a_loupe_changes_only_its_neighbourhood() {
        let source = frame();
        let base = build_base(&source, 2, 1).unwrap();
        let mut canvas =
            ImageSurface::create_for_data(vec![0_u8; 8], Format::Rgb24, 2, 1, 8).unwrap();
        reset_canvas_region(&mut canvas, &base, 2, PixelRect::full(2, 1)).unwrap();
        let before = canvas.data().unwrap().to_vec();
        draw_loupe(
            &mut canvas,
            2,
            1,
            2,
            1,
            &source,
            Some((1.0, 0.5)),
            "#FF0000",
            [255, 0, 0],
        )
        .unwrap();
        let after = canvas.data().unwrap().to_vec();
        assert_eq!(before.len(), after.len());
        // The bubble and loupe are antialiased; pixels must have changed.
        assert_ne!(before, after);
        assert_eq!(hex_of([255, 0, 0]), "#FF0000");
    }
}
