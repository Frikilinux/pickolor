//! Color model, conversions and CSS-style parsing/formatting.
//!
//! The canonical representation is gamma-encoded sRGB with linear alpha. OKLCH
//! is derived on demand using the CSS Color 4 matrices and D65 white point.

pub mod names;

pub use names::{ColorName, nearest_name};

use std::fmt::Write as _;

/// Default color shown at startup.
pub const DEFAULT_COLOR: Color = Color::from_rgba8(0x46, 0x72, 0xF9, 255);

/// A gamma-encoded sRGB color with alpha, both in the `0.0..=1.0` range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Default for Color {
    fn default() -> Self {
        Self::from_rgba8(0, 0, 0, 255)
    }
}

impl Color {
    /// Creates a color from normalized channels, clamping every component.
    #[must_use]
    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: clamp_unit(r),
            g: clamp_unit(g),
            b: clamp_unit(b),
            a: clamp_unit(a),
        }
    }

    /// Creates an opaque color from 8-bit sRGB channels.
    #[must_use]
    pub const fn from_rgb8(r: u8, g: u8, b: u8) -> Self {
        Self::from_rgba8(r, g, b, 255)
    }

    /// Creates a color from 8-bit channels, including alpha.
    #[must_use]
    pub const fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    /// Returns the color with a different alpha.
    #[must_use]
    pub fn with_alpha(self, alpha: f32) -> Self {
        Self {
            a: clamp_unit(alpha),
            ..self
        }
    }

    /// Quantizes the color to 8-bit sRGB and 8-bit alpha.
    #[must_use]
    pub fn to_rgba8(self) -> [u8; 4] {
        [
            unit_to_u8(self.r),
            unit_to_u8(self.g),
            unit_to_u8(self.b),
            unit_to_u8(self.a),
        ]
    }

    /// Converts to OKLCH, preserving alpha separately in the caller when needed.
    #[must_use]
    pub fn to_oklch(self) -> Oklch {
        let [l, a, b] = oklab_from_linear([
            srgb_to_linear(self.r),
            srgb_to_linear(self.g),
            srgb_to_linear(self.b),
        ]);
        let chroma = a.hypot(b);
        let hue = if chroma > 1e-6 {
            b.atan2(a).to_degrees().rem_euclid(360.0)
        } else {
            0.0
        };
        Oklch {
            l,
            c: chroma,
            h: hue,
        }
    }

    /// Converts OKLCH to sRGB. Returns the color and whether chroma had to be
    /// reduced to bring it into the sRGB gamut.
    ///
    /// Gamut mapping keeps lightness and hue fixed and reduces chroma with a
    /// binary search, which is predictable and avoids the hue shifts produced
    /// by clipping individual RGB channels.
    #[must_use]
    pub fn from_oklch(oklch: Oklch, alpha: f32) -> (Self, bool) {
        let l = clamp_unit(oklch.l);
        let hue = oklch.h.rem_euclid(360.0);
        let mut chroma = oklch.c.max(0.0);
        let mut linear = oklch_to_linear_srgb(l, chroma, hue);
        let mut mapped = false;

        if !in_srgb_gamut(linear) {
            mapped = true;
            let mut low = 0.0_f32;
            let mut high = chroma;
            for _ in 0..24 {
                let mid = (low + high) * 0.5;
                if in_srgb_gamut(oklch_to_linear_srgb(l, mid, hue)) {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            chroma = low;
            linear = oklch_to_linear_srgb(l, chroma, hue);
        }

        let color = Self::new(
            linear_to_srgb(linear[0]),
            linear_to_srgb(linear[1]),
            linear_to_srgb(linear[2]),
            alpha,
        );
        (color, mapped)
    }

    /// WCAG relative luminance of the opaque part of the color.
    #[must_use]
    pub fn relative_luminance(self) -> f32 {
        0.2126 * srgb_to_linear(self.r)
            + 0.7152 * srgb_to_linear(self.g)
            + 0.0722 * srgb_to_linear(self.b)
    }

    /// Whether dark text is more legible on top of this color.
    #[must_use]
    pub fn prefers_dark_text(self) -> bool {
        // Saturated blues such as the default look better with white text even
        // though black wins the strict WCAG contrast ratio by a small margin.
        self.relative_luminance() > 0.30
    }

    /// Formats the color in the requested CSS-compatible notation.
    #[must_use]
    pub fn format(self, format: Format) -> String {
        let mut output = String::with_capacity(32);
        match format {
            Format::Hex => self.write_hex(&mut output),
            Format::Rgb => self.write_rgb(&mut output),
            Format::Oklch => self.write_oklch(&mut output),
        }
        output
    }

    fn write_hex(self, out: &mut String) {
        let [r, g, b, a] = self.to_rgba8();
        if a == 255 {
            let _ = write!(out, "#{r:02X}{g:02X}{b:02X}");
        } else {
            let _ = write!(out, "#{r:02X}{g:02X}{b:02X}{a:02X}");
        }
    }

    fn write_rgb(self, out: &mut String) {
        let [r, g, b, a] = self.to_rgba8();
        if a == 255 {
            let _ = write!(out, "rgb({r} {g} {b})");
        } else {
            let _ = write!(out, "rgb({r} {g} {b} / {}%)", alpha_percent(self.a));
        }
    }

    fn write_oklch(self, out: &mut String) {
        let oklch = self.to_oklch();
        let l = oklch.l * 100.0;
        let c = oklch.c;
        let h = if c < 0.0005 { 0.0 } else { oklch.h };
        if self.a == 1.0 {
            let _ = write!(out, "oklch({l:.1}% {c:.3} {h:.1})");
        } else {
            let _ = write!(
                out,
                "oklch({l:.1}% {c:.3} {h:.1} / {}%)",
                alpha_percent(self.a)
            );
        }
    }

    /// Parses a value written in the given format.
    ///
    /// # Errors
    ///
    /// Returns a [`ParseError`] when the syntax is invalid or a channel is out
    /// of its accepted range.
    pub fn parse(format: Format, input: &str) -> Result<ParsedColor, ParseError> {
        let input = input.trim();
        match format {
            Format::Hex => parse_hex(input),
            Format::Rgb => parse_rgb(input),
            Format::Oklch => parse_oklch(input),
        }
    }
}

/// Supported clipboard/display formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Format {
    #[default]
    Hex,
    Rgb,
    Oklch,
}

impl Format {
    /// All formats in display order.
    pub const ALL: [Self; 3] = [Self::Hex, Self::Rgb, Self::Oklch];

    /// Short label used by the format chips and menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
            Self::Oklch => "OKLCH",
        }
    }
}

/// A parsed color plus a note when OKLCH input was outside the sRGB gamut.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParsedColor {
    pub color: Color,
    pub gamut_mapped: bool,
}

/// Errors returned when user input cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("invalid hex color; use #RGB, #RGBA, #RRGGBB or #RRGGBBAA")]
    InvalidHex,
    #[error("rgb() needs three channels, for example rgb(70 114 249 / 80%)")]
    InvalidRgbSyntax,
    #[error("rgb() channels must be 0-255 or 0%-100%")]
    InvalidRgbChannel,
    #[error("oklch() needs lightness, chroma and hue, for example oklch(58% 0.21 264)")]
    InvalidOklchSyntax,
    #[error("OKLCH lightness must be 0-1 or 0%-100%")]
    InvalidLightness,
    #[error("OKLCH chroma must be between 0 and 0.6")]
    InvalidChroma,
    #[error("OKLCH hue must be a finite number of degrees")]
    InvalidHue,
    #[error("alpha must be 0-1 or 0%-100%")]
    InvalidAlpha,
}

/// An OKLCH color; hue is measured in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    pub l: f32,
    pub c: f32,
    pub h: f32,
}

/// HSV anchor used by the saturation/brightness square and the hue strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hsv {
    pub h: f32,
    pub s: f32,
    pub v: f32,
}

impl Hsv {
    /// Builds an HSV anchor from sRGB channels. Hue is `0` for achromatic input.
    #[must_use]
    pub fn from_rgb(r: f32, g: f32, b: f32) -> Self {
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;

        let hue = if delta <= 1e-6 {
            0.0
        } else if (max - r).abs() <= 1e-6 {
            60.0 * ((g - b) / delta).rem_euclid(6.0)
        } else if (max - g).abs() <= 1e-6 {
            60.0 * ((b - r) / delta + 2.0)
        } else {
            60.0 * ((r - g) / delta + 4.0)
        };

        Self {
            h: hue.rem_euclid(360.0),
            s: if max <= 1e-6 { 0.0 } else { delta / max },
            v: max,
        }
    }

    /// Normalizes hue into `0..360` and clamps saturation/value.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            h: self.h.rem_euclid(360.0),
            s: clamp_unit(self.s),
            v: clamp_unit(self.v),
        }
    }

    /// Converts the anchor to sRGB channels.
    #[must_use]
    pub fn to_rgb(self) -> (f32, f32, f32) {
        let Self { h, s, v } = self.normalized();
        let chroma = v * s;
        let sector = h / 60.0;
        let x = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());

        let (r, g, b) = match sector as u32 {
            0 => (chroma, x, 0.0),
            1 => (x, chroma, 0.0),
            2 => (0.0, chroma, x),
            3 => (0.0, x, chroma),
            4 => (x, 0.0, chroma),
            _ => (chroma, 0.0, x),
        };
        let m = v - chroma;
        (
            (r + m).clamp(0.0, 1.0),
            (g + m).clamp(0.0, 1.0),
            (b + m).clamp(0.0, 1.0),
        )
    }
}

/// Mutable picker state shared by the UI widgets.
///
/// The HSV anchor is kept separately from the RGB color so dragging through
/// black, white or gray never loses the hue or saturation the user selected.
#[derive(Debug, Clone, PartialEq)]
pub struct PickerState {
    pub color: Color,
    pub hsv: Hsv,
    pub format: Format,
}

impl Default for PickerState {
    fn default() -> Self {
        let mut state = Self {
            color: DEFAULT_COLOR,
            hsv: Hsv::from_rgb(DEFAULT_COLOR.r, DEFAULT_COLOR.g, DEFAULT_COLOR.b),
            format: Format::Hex,
        };
        state.color = DEFAULT_COLOR;
        state
    }
}

impl PickerState {
    /// Replaces hue, saturation and brightness while keeping alpha.
    pub fn set_hsv(&mut self, hsv: Hsv) {
        let hsv = hsv.normalized();
        let (r, g, b) = hsv.to_rgb();
        self.hsv = hsv;
        self.color = Color::new(r, g, b, self.color.a);
    }

    /// Applies a color built from UI input, preserving the HSV anchor's hue
    /// and saturation for achromatic colors.
    pub fn apply_color(&mut self, color: Color) {
        let color = Color::new(color.r, color.g, color.b, color.a);
        let parsed = Hsv::from_rgb(color.r, color.g, color.b);
        let is_neutral = parsed.s <= 1e-4 || parsed.v <= 1e-6;
        let hsv = if is_neutral {
            Hsv {
                h: self.hsv.h,
                s: if parsed.v <= 1e-6 { self.hsv.s } else { 0.0 },
                v: parsed.v,
            }
        } else {
            parsed
        };
        self.hsv = hsv.normalized();
        self.color = color;
    }

    /// Sets opacity from a 0-100 percentage.
    pub fn set_alpha_percent(&mut self, percent: f32) {
        self.color.a = clamp_unit(percent.clamp(0.0, 100.0) / 100.0);
    }

    /// Returns opacity as a 0-100 percentage.
    #[must_use]
    pub fn alpha_percent(&self) -> f32 {
        self.color.a * 100.0
    }
}

/// Normalizes an angle in degrees into `0..360`.
#[inline]
#[must_use]
pub fn normalize_hue(hue: f32) -> f32 {
    hue.rem_euclid(360.0)
}

#[inline]
fn clamp_unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

#[inline]
fn unit_to_u8(value: f32) -> u8 {
    (clamp_unit(value) * 255.0 + 0.5) as u8
}

#[inline]
fn alpha_percent(alpha: f32) -> u8 {
    (clamp_unit(alpha) * 100.0 + 0.5) as u8
}

#[inline]
fn srgb_to_linear(channel: f32) -> f32 {
    let c = clamp_unit(channel);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(channel: f32) -> f32 {
    if channel <= 0.003_130_8 {
        12.92 * channel
    } else {
        1.055 * channel.powf(1.0 / 2.4) - 0.055
    }
    .clamp(0.0, 1.0)
}

#[inline]
fn oklab_from_linear(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let l = 0.412_221_47 * r + 0.536_332_54 * g + 0.051_445_995 * b;
    let m = 0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b;
    let s = 0.088_302_46 * r + 0.281_718_84 * g + 0.629_978_7 * b;
    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();
    [
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    ]
}

#[inline]
fn oklch_to_linear_srgb(l: f32, c: f32, hue_deg: f32) -> [f32; 3] {
    let hue = hue_deg.to_radians();
    let a = c * hue.cos();
    let b = c * hue.sin();

    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;

    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;

    [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_4 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ]
}

#[inline]
fn in_srgb_gamut(linear: [f32; 3]) -> bool {
    const EPSILON: f32 = 2e-4;
    linear
        .iter()
        .all(|&channel| (-EPSILON..=1.0 + EPSILON).contains(&channel))
}

fn parse_hex(input: &str) -> Result<ParsedColor, ParseError> {
    let digits = input.strip_prefix('#').unwrap_or(input);
    if !matches!(digits.len(), 3 | 4 | 6 | 8) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseError::InvalidHex);
    }

    let nibble = |byte: u8| -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => 0,
        }
    };
    let bytes = digits.as_bytes();
    let (r, g, b, a) = match bytes.len() {
        3 | 4 => {
            let mut channels = [0_u8; 4];
            channels[3] = 0xFF;
            for (index, byte) in bytes.iter().copied().enumerate() {
                channels[index] = nibble(byte) * 17;
            }
            (channels[0], channels[1], channels[2], channels[3])
        }
        6 | 8 => {
            let pair = |index: usize| -> u8 {
                let high = nibble(bytes[index]);
                let low = nibble(bytes[index + 1]);
                high * 16 + low
            };
            (
                pair(0),
                pair(2),
                pair(4),
                if bytes.len() == 8 { pair(6) } else { 0xFF },
            )
        }
        _ => return Err(ParseError::InvalidHex),
    };

    Ok(ParsedColor {
        color: Color::from_rgba8(r, g, b, a),
        gamut_mapped: false,
    })
}

fn parse_rgb(input: &str) -> Result<ParsedColor, ParseError> {
    let lower = input.to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))
        .and_then(|rest| rest.strip_suffix(')'))
        .ok_or(ParseError::InvalidRgbSyntax)?;

    let (color_part, alpha_part) = split_alpha(inner).ok_or(ParseError::InvalidRgbSyntax)?;
    let comma = color_part.contains(',');
    let mut parts: Vec<&str> = if comma {
        color_part.split(',').map(str::trim).collect()
    } else {
        color_part.split_whitespace().collect()
    };

    let mut alpha_source = alpha_part;
    if alpha_source.is_none() && comma && parts.len() == 4 {
        alpha_source = parts.pop();
    }
    if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
        return Err(ParseError::InvalidRgbSyntax);
    }

    let mut channels = [0_u8; 3];
    for (slot, part) in channels.iter_mut().zip(parts.iter().copied()) {
        let value = parse_rgb_channel(part)?;
        *slot = (value + 0.5).clamp(0.0, 255.0) as u8;
    }
    let alpha = match alpha_source {
        Some(value) => parse_alpha(value)?,
        None => 1.0,
    };

    Ok(ParsedColor {
        color: Color::new(
            f32::from(channels[0]) / 255.0,
            f32::from(channels[1]) / 255.0,
            f32::from(channels[2]) / 255.0,
            alpha,
        ),
        gamut_mapped: false,
    })
}

fn parse_rgb_channel(part: &str) -> Result<f32, ParseError> {
    if let Some(percent) = part.strip_suffix('%') {
        let value = parse_finite(percent).ok_or(ParseError::InvalidRgbChannel)?;
        if !(0.0..=100.0).contains(&value) {
            return Err(ParseError::InvalidRgbChannel);
        }
        Ok(value * 2.55)
    } else {
        let value = parse_finite(part).ok_or(ParseError::InvalidRgbChannel)?;
        if !(0.0..=255.0).contains(&value) {
            return Err(ParseError::InvalidRgbChannel);
        }
        Ok(value)
    }
}

fn parse_oklch(input: &str) -> Result<ParsedColor, ParseError> {
    let lower = input.to_ascii_lowercase();
    let inner = lower
        .strip_prefix("oklch(")
        .and_then(|rest| rest.strip_suffix(')'))
        .ok_or(ParseError::InvalidOklchSyntax)?;

    let (color_part, alpha_part) = split_alpha(inner).ok_or(ParseError::InvalidOklchSyntax)?;
    let parts: Vec<&str> = color_part.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(ParseError::InvalidOklchSyntax);
    }

    let l = if let Some(percent) = parts[0].strip_suffix('%') {
        let value = parse_finite(percent).ok_or(ParseError::InvalidLightness)?;
        if !(0.0..=100.0).contains(&value) {
            return Err(ParseError::InvalidLightness);
        }
        value / 100.0
    } else {
        let value = parse_finite(parts[0]).ok_or(ParseError::InvalidLightness)?;
        if !(0.0..=1.0).contains(&value) {
            return Err(ParseError::InvalidLightness);
        }
        value
    };

    let c = if let Some(percent) = parts[1].strip_suffix('%') {
        let value = parse_finite(percent).ok_or(ParseError::InvalidChroma)?;
        if !(0.0..=150.0).contains(&value) {
            return Err(ParseError::InvalidChroma);
        }
        value * 0.004
    } else {
        let value = parse_finite(parts[1]).ok_or(ParseError::InvalidChroma)?;
        if !(0.0..=0.6).contains(&value) {
            return Err(ParseError::InvalidChroma);
        }
        value
    };

    let hue_part = parts[2].strip_suffix("deg").unwrap_or(parts[2]);
    let hue = if hue_part == "none" {
        0.0
    } else {
        parse_finite(hue_part).ok_or(ParseError::InvalidHue)?
    };
    let alpha = match alpha_part {
        Some(value) => parse_alpha(value)?,
        None => 1.0,
    };

    let (color, gamut_mapped) = Color::from_oklch(Oklch { l, c, h: hue }, alpha);
    Ok(ParsedColor {
        color,
        gamut_mapped,
    })
}

/// Splits `inner` around at most one `/` alpha separator.
fn split_alpha(inner: &str) -> Option<(&str, Option<&str>)> {
    match inner.split_once('/') {
        Some((color, alpha)) => {
            if alpha.contains('/') || color.trim().is_empty() || alpha.trim().is_empty() {
                None
            } else {
                Some((color.trim(), Some(alpha.trim())))
            }
        }
        None => {
            let color = inner.trim();
            (!color.is_empty()).then_some((color, None))
        }
    }
}

fn parse_alpha(part: &str) -> Result<f32, ParseError> {
    let raw = if let Some(percent) = part.strip_suffix('%') {
        let value = parse_finite(percent).ok_or(ParseError::InvalidAlpha)?;
        if !(0.0..=100.0).contains(&value) {
            return Err(ParseError::InvalidAlpha);
        }
        value
    } else {
        let value = parse_finite(part).ok_or(ParseError::InvalidAlpha)?;
        if !(0.0..=1.0).contains(&value) {
            return Err(ParseError::InvalidAlpha);
        }
        value * 100.0
    };
    Ok(clamp_unit(raw / 100.0))
}

fn parse_finite(part: &str) -> Option<f32> {
    let trimmed = part.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32, tolerance: f32) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected} ± {tolerance}, got {actual}"
        );
    }

    #[test]
    fn formats_hex_like_the_reference_card() {
        let state = PickerState::default();
        assert_eq!(state.color.format(Format::Hex), "#4672F9");
        assert_eq!(state.color.format(Format::Rgb), "rgb(70 114 249)");
    }

    #[test]
    fn alpha_is_only_added_when_transparent() {
        let mut state = PickerState::default();
        state.set_alpha_percent(80.0);
        assert_eq!(state.color.format(Format::Hex), "#4672F9CC");
        assert_eq!(state.color.format(Format::Rgb), "rgb(70 114 249 / 80%)");
        assert!(state.color.format(Format::Oklch).ends_with(" / 80%)"));
    }

    #[test]
    fn white_and_black_have_expected_oklch_lightness() {
        let white = Color::from_rgb8(255, 255, 255).to_oklch();
        let black = Color::from_rgb8(0, 0, 0).to_oklch();
        assert_close(white.l, 1.0, 0.002);
        assert_close(white.c, 0.0, 0.002);
        assert_close(black.l, 0.0, 0.002);
        assert_close(black.c, 0.0, 0.002);
    }

    #[test]
    fn css_red_matches_reference_oklch() {
        // CSS Color 4 sample: red is oklch(62.8% 0.258 29.23).
        let red = Color::from_rgb8(255, 0, 0).to_oklch();
        assert_close(red.l, 0.627_955, 0.001);
        assert_close(red.c, 0.257_683, 0.001);
        assert_close(red.h, 29.2339, 0.05);
    }

    #[test]
    fn oklch_round_trip_for_representative_colors() {
        for rgb in [
            [0x46, 0x72, 0xF9],
            [0xFF, 0x00, 0x00],
            [0x12, 0x34, 0x56],
            [0xFE, 0xF1, 0xE0],
            [0x00, 0x80, 0x40],
        ] {
            let original = Color::from_rgb8(rgb[0], rgb[1], rgb[2]);
            let oklch = original.to_oklch();
            let (round_trip, mapped) = Color::from_oklch(oklch, 1.0);
            assert!(!mapped);
            let [r, g, b, _] = round_trip.to_rgba8();
            assert_eq!([r, g, b], rgb);
        }
    }

    #[test]
    fn out_of_gamut_oklch_reduces_only_chroma() {
        let requested = Oklch {
            l: 0.6,
            c: 0.5,
            h: 25.0,
        };
        let (color, mapped) = Color::from_oklch(requested, 1.0);
        assert!(mapped);
        let result = color.to_oklch();
        assert_close(result.l, requested.l, 0.003);
        assert_close(result.h, requested.h, 0.6);
        assert!(result.c < requested.c);
        let [r, g, b, _] = color.to_rgba8();
        assert!(
            r == 255 || g == 0 || b == 0 || r == 0,
            "on gamut boundary: {r} {g} {b}"
        );
    }

    #[test]
    fn parses_all_hex_lengths() {
        let short = Color::parse(Format::Hex, "#f80").unwrap().color;
        assert_eq!(short.to_rgba8(), [0xFF, 0x88, 0x00, 0xFF]);

        let short_alpha = Color::parse(Format::Hex, "f808").unwrap().color;
        assert_eq!(short_alpha.to_rgba8(), [0xFF, 0x88, 0x00, 0x88]);

        let long = Color::parse(Format::Hex, " #4672f9 ").unwrap().color;
        assert_eq!(long.to_rgba8(), [0x46, 0x72, 0xF9, 0xFF]);

        let transparent = Color::parse(Format::Hex, "#4672F900").unwrap().color;
        assert_eq!(transparent.a, 0.0);
        assert_eq!(
            Color::parse(Format::Hex, "#12").unwrap_err(),
            ParseError::InvalidHex
        );
        assert_eq!(
            Color::parse(Format::Hex, "#12345").unwrap_err(),
            ParseError::InvalidHex
        );
        assert_eq!(
            Color::parse(Format::Hex, "#GGGGGG").unwrap_err(),
            ParseError::InvalidHex
        );
    }

    #[test]
    fn parses_modern_and_legacy_rgb() {
        let modern = Color::parse(Format::Rgb, "rgb(70 114 249 / 80%)")
            .unwrap()
            .color;
        assert_eq!(modern.to_rgba8(), [70, 114, 249, 204]);
        assert_eq!(modern.a, 0.8);

        let legacy = Color::parse(Format::Rgb, "rgba(100%, 50%, 0%, 0.5)")
            .unwrap()
            .color;
        assert_eq!(legacy.to_rgba8(), [255, 128, 0, 128]);

        let decimal = Color::parse(Format::Rgb, "rgb(70, 114, 249)")
            .unwrap()
            .color;
        assert_eq!(decimal.to_rgba8(), [70, 114, 249, 255]);

        assert_eq!(
            Color::parse(Format::Rgb, "rgb(70 114)").unwrap_err(),
            ParseError::InvalidRgbSyntax
        );
        assert_eq!(
            Color::parse(Format::Rgb, "rgb(300 0 0)").unwrap_err(),
            ParseError::InvalidRgbChannel
        );
        assert_eq!(
            Color::parse(Format::Rgb, "rgb(0 0 0 / 2)").unwrap_err(),
            ParseError::InvalidAlpha
        );
    }

    #[test]
    fn parses_oklch_and_reports_gamut_mapping() {
        let parsed = Color::parse(Format::Oklch, "oklch(62.7955% 0.257683 29.2339)").unwrap();
        assert!(!parsed.gamut_mapped);

        // The rounded CSS sample sits a hair outside sRGB and is gamut mapped.
        let rounded = Color::parse(Format::Oklch, "oklch(62.8% 0.258 29.23)").unwrap();
        assert!(rounded.gamut_mapped);
        let [r, g, b, _] = parsed.color.to_rgba8();
        assert!(r > 250 && g < 10 && b < 10, "{r} {g} {b}");

        let wide = Color::parse(Format::Oklch, "oklch(0.6 0.5 25deg / 50%)").unwrap();
        assert!(wide.gamut_mapped);
        assert_eq!(wide.color.a, 0.5);

        assert_eq!(
            Color::parse(Format::Oklch, "oklch(120% 0.1 20)").unwrap_err(),
            ParseError::InvalidLightness
        );
        assert_eq!(
            Color::parse(Format::Oklch, "oklch(0.5 -0.1 20)").unwrap_err(),
            ParseError::InvalidChroma
        );
    }

    #[test]
    fn picker_state_keeps_hue_through_gray_and_black() {
        let mut state = PickerState::default();
        state.set_hsv(Hsv {
            h: 264.0,
            s: 0.8,
            v: 0.9,
        });
        state.set_hsv(Hsv {
            h: state.hsv.h,
            s: 0.0,
            v: 0.9,
        });
        assert_eq!(state.hsv.h, 264.0);
        state.set_hsv(Hsv {
            h: state.hsv.h,
            s: 0.8,
            v: 0.9,
        });
        state.apply_color(Color::from_rgb8(0, 0, 0));
        assert_eq!(state.hsv.h, 264.0);
        assert_eq!(state.hsv.s, 0.8);
        state.set_hsv(Hsv {
            h: state.hsv.h,
            s: state.hsv.s,
            v: 1.0,
        });
        assert!(
            state.color.b > state.color.r && state.color.b > state.color.g,
            "hue was preserved after black"
        );
    }

    #[test]
    fn apply_color_from_text_replaces_alpha() {
        let mut state = PickerState::default();
        state.apply_color(Color::from_rgba8(255, 0, 0, 128));
        assert_eq!(state.color.r, 1.0);
        assert_eq!(state.color.a, 128.0 / 255.0);
        assert!((state.hsv.h - 0.0).abs() < 1e-3);
        assert_eq!(state.hsv.s, 1.0);
    }

    #[test]
    fn contrast_preference_flips_between_white_and_black() {
        assert!(Color::from_rgb8(255, 255, 255).prefers_dark_text());
        assert!(!Color::from_rgb8(0, 0, 0).prefers_dark_text());
        assert!(!Color::from_rgb8(70, 114, 249).prefers_dark_text());
    }
}
