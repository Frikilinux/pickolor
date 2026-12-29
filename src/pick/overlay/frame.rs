//! Captured screen frames, pixel-format conversion and output transforms.
//!
//! Frames are stored display-oriented with four bytes per pixel in little
//! endian BGRA order, which is the layout Cairo uses for `RGB24` surfaces and
//! Wayland uses for `XRGB8888`.

use wayland_client::WEnum;
use wayland_client::protocol::wl_shm;

use crate::color::Color;

/// A frozen output image in display orientation.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// A rotation and optional horizontal mirror derived from `wl_output.transform`.
///
/// `quarter_turns` counts clockwise turns applied to the raw captured pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputTransform {
    /// Number of clockwise 90-degree turns.
    pub quarter_turns: u8,
    /// Whether the rotated image is mirrored horizontally.
    pub flipped: bool,
}

impl OutputTransform {
    /// Builds a transform from the low three bits of `wl_output.transform`.
    #[must_use]
    pub const fn new(quarter_turns: u8, flipped: bool) -> Self {
        Self {
            quarter_turns: quarter_turns % 4,
            flipped,
        }
    }
}

/// Pixel layouts accepted from `zwlr_screencopy_frame_v1.buffer` that use four
/// bytes per pixel. All are interpreted on little-endian hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawFormat {
    /// `XRGB8888` / `ARGB8888`: bytes B, G, R, X.
    Bgrx,
    /// `XBGR8888` / `ABGR8888`: bytes R, G, B, X.
    Rgbx,
}

impl RawFormat {
    /// Maps a compositor shm format to a supported conversion.
    #[must_use]
    pub fn from_wl(format: WEnum<wl_shm::Format>) -> Option<Self> {
        match format {
            WEnum::Value(wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888) => Some(Self::Bgrx),
            WEnum::Value(wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888) => Some(Self::Rgbx),
            _ => None,
        }
    }
}

/// Converts a raw compositor buffer into display-oriented BGRA pixels.
///
/// `y_invert` removes the bottom-up row order flagged by
/// `zwlr_screencopy_frame_v1.flags`.
///
/// # Errors
///
/// Returns a message when the raw buffer is too small or dimensions overflow.
#[allow(clippy::too_many_arguments)]
pub fn convert_frame(
    raw: &[u8],
    raw_width: u32,
    raw_height: u32,
    stride: u32,
    format: RawFormat,
    transform: OutputTransform,
    y_invert: bool,
) -> Result<Frame, String> {
    if raw_width == 0 || raw_height == 0 {
        return Err("captured frame has zero size".to_owned());
    }
    let row_bytes = raw_width
        .checked_mul(4)
        .ok_or_else(|| "captured frame is too large".to_owned())?;
    let needed = stride
        .checked_mul(raw_height)
        .ok_or_else(|| "captured frame is too large".to_owned())?;
    if stride < row_bytes || raw.len() < needed as usize {
        return Err("captured frame buffer is smaller than its stride".to_owned());
    }

    let quarter_turns = transform.quarter_turns % 4;
    let swapped = quarter_turns % 2 == 1;
    let (width, height) = if swapped {
        (raw_height, raw_width)
    } else {
        (raw_width, raw_height)
    };
    let mut pixels = vec![0_u8; (width as usize) * (height as usize) * 4];

    for raw_y in 0..raw_height {
        let row_start = (raw_y * stride) as usize;
        let row = &raw[row_start..row_start + row_bytes as usize];
        let source_y = if y_invert {
            raw_height - 1 - raw_y
        } else {
            raw_y
        };
        for raw_x in 0..raw_width {
            let (dest_x, dest_y) = map_pixel(
                raw_x,
                source_y,
                raw_width,
                raw_height,
                quarter_turns,
                transform.flipped,
            );
            let src = (raw_x * 4) as usize;
            let dst = ((dest_y * width + dest_x) * 4) as usize;
            let (b, g, r) = match format {
                RawFormat::Bgrx => (row[src], row[src + 1], row[src + 2]),
                RawFormat::Rgbx => (row[src + 2], row[src + 1], row[src]),
            };
            pixels[dst] = b;
            pixels[dst + 1] = g;
            pixels[dst + 2] = r;
            pixels[dst + 3] = 0xFF;
        }
    }

    Ok(Frame {
        width,
        height,
        pixels,
    })
}

#[inline]
fn map_pixel(
    raw_x: u32,
    raw_y: u32,
    raw_w: u32,
    raw_h: u32,
    quarter_turns: u8,
    flipped: bool,
) -> (u32, u32) {
    let (mut x, y) = match quarter_turns % 4 {
        0 => (raw_x, raw_y),
        1 => (raw_h - 1 - raw_y, raw_x),
        2 => (raw_w - 1 - raw_x, raw_h - 1 - raw_y),
        _ => (raw_y, raw_w - 1 - raw_x),
    };
    if flipped {
        let display_w = if quarter_turns % 2 == 1 { raw_h } else { raw_w };
        x = display_w - 1 - x;
    }
    (x, y)
}

impl Frame {
    /// Returns the BGRA bytes of one pixel, clamping coordinates to the frame.
    #[inline]
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let x = x.min(self.width.saturating_sub(1));
        let y = y.min(self.height.saturating_sub(1));
        let offset = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
            self.pixels[offset + 3],
        ]
    }

    /// Returns the opaque sRGB color of one pixel.
    #[inline]
    #[must_use]
    pub fn color_at(&self, x: u32, y: u32) -> Color {
        let [b, g, r, _] = self.pixel(x, y);
        Color::from_rgb8(r, g, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a raw 2x3 frame whose red channel is `1..=6`, in BGRA byte order.
    fn raw_2x3(y_invert_rows: bool) -> Vec<u8> {
        let mut rows = Vec::new();
        for value in 1_u8..=6 {
            rows.extend_from_slice(&[0, 0, value, 0]);
        }
        if y_invert_rows {
            rows.as_chunks::<8>()
                .0
                .iter()
                .rev()
                .flatten()
                .copied()
                .collect::<Vec<u8>>()
        } else {
            rows
        }
    }

    #[test]
    fn xrgb_bytes_become_bgra_and_preserve_channels() {
        let raw = [10_u8, 20, 30, 0, 40, 50, 60, 0];
        let frame = convert_frame(
            &raw,
            2,
            1,
            8,
            RawFormat::Bgrx,
            OutputTransform::new(0, false),
            false,
        )
        .unwrap();
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(frame.pixel(0, 0), [10, 20, 30, 255]);
        assert_eq!(frame.pixel(1, 0), [40, 50, 60, 255]);
    }

    #[test]
    fn xbgr_swaps_first_and_third_bytes() {
        let raw = [10_u8, 20, 30, 0];
        let frame = convert_frame(
            &raw,
            1,
            1,
            4,
            RawFormat::Rgbx,
            OutputTransform::new(0, false),
            false,
        )
        .unwrap();
        assert_eq!(frame.pixel(0, 0), [30, 20, 10, 255]);
    }

    fn red_values(frame: &Frame) -> Vec<u8> {
        (0..frame.height)
            .flat_map(|y| (0..frame.width).map(move |x| (x, y)))
            .map(|(x, y)| frame.pixel(x, y)[2])
            .collect()
    }

    #[test]
    fn y_invert_flips_rows() {
        let raw = raw_2x3(false);
        let frame = convert_frame(
            &raw,
            2,
            3,
            8,
            RawFormat::Bgrx,
            OutputTransform::new(0, false),
            true,
        )
        .unwrap();
        assert_eq!(red_values(&frame), vec![5, 6, 3, 4, 1, 2]);
    }

    #[test]
    fn all_rotations_produce_expected_orientation() {
        let raw = raw_2x3(false);
        let transform = |turns| {
            convert_frame(
                &raw,
                2,
                3,
                8,
                RawFormat::Bgrx,
                OutputTransform::new(turns, false),
                false,
            )
            .unwrap()
        };

        let rotated_90 = transform(1);
        assert_eq!((rotated_90.width, rotated_90.height), (3, 2));
        assert_eq!(red_values(&rotated_90), vec![5, 3, 1, 6, 4, 2]);

        let rotated_180 = transform(2);
        assert_eq!((rotated_180.width, rotated_180.height), (2, 3));
        assert_eq!(red_values(&rotated_180), vec![6, 5, 4, 3, 2, 1]);

        let rotated_270 = transform(3);
        assert_eq!((rotated_270.width, rotated_270.height), (3, 2));
        assert_eq!(red_values(&rotated_270), vec![2, 4, 6, 1, 3, 5]);
    }

    #[test]
    fn flip_mirrors_after_rotation() {
        let raw = raw_2x3(false);
        let frame = convert_frame(
            &raw,
            2,
            3,
            8,
            RawFormat::Bgrx,
            OutputTransform::new(1, true),
            false,
        )
        .unwrap();
        assert_eq!(red_values(&frame), vec![1, 3, 5, 2, 4, 6]);
    }

    #[test]
    fn rejects_short_buffers_and_unknown_formats() {
        let raw = [0_u8; 8];
        assert!(
            convert_frame(
                &raw,
                2,
                2,
                8,
                RawFormat::Bgrx,
                OutputTransform::new(0, false),
                false
            )
            .is_err()
        );
        assert_eq!(
            RawFormat::from_wl(WEnum::Value(wl_shm::Format::Xrgb2101010)),
            None
        );
        assert_eq!(
            RawFormat::from_wl(WEnum::Value(wl_shm::Format::Xrgb8888)),
            Some(RawFormat::Bgrx)
        );
    }
}
