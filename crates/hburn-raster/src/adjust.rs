//! Greyscale conversion and tonal adjustment.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// An 8-bit greyscale image. `0` is black, `255` is white.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    /// Row-major, `width * height` bytes.
    pub pixels: Vec<u8>,
}

impl GrayImage {
    /// Build from raw bytes, or `None` if the length does not match.
    #[must_use]
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?;
        (pixels.len() == expected).then_some(Self {
            width,
            height,
            pixels,
        })
    }

    /// A uniform image, mostly for tests.
    #[must_use]
    pub fn filled(width: u32, height: u32, value: u8) -> Self {
        Self {
            width,
            height,
            pixels: vec![value; (width as usize) * (height as usize)],
        }
    }

    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 255; // outside the image reads as white, i.e. no burn
        }
        self.pixels[(y as usize) * (self.width as usize) + (x as usize)]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Convert any `image` crate buffer to greyscale.
    ///
    /// Uses Rec. 601 luma, which weights green most heavily because that is
    /// what the eye is most sensitive to. A flat average would render red and
    /// blue detail far too dark and burn it away.
    #[must_use]
    pub fn from_dynamic(source: &image::DynamicImage) -> Self {
        let luma = source.to_luma8();
        Self {
            width: luma.width(),
            height: luma.height(),
            pixels: luma.into_raw(),
        }
    }
}

/// Tonal adjustments applied before dithering.
///
/// Stored on the shape rather than baked into the pixels, so the user can
/// retune contrast without reimporting the file.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Adjustments {
    /// `-1.0..=1.0`, added to normalized brightness.
    pub brightness: f32,
    /// `-1.0..=1.0`. Positive pushes tones away from mid-grey.
    pub contrast: f32,
    /// `0.1..=5.0`. Below 1 darkens midtones, above 1 lightens them.
    pub gamma: f32,
    /// Swap black and white.
    ///
    /// Needed constantly in practice: engraving usually *removes* material to
    /// leave a light mark on a dark surface, so a photo often has to be
    /// inverted to look right.
    pub invert: bool,
}

impl Default for Adjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            gamma: 1.0,
            invert: false,
        }
    }
}

impl Adjustments {
    /// Whether these adjustments would leave the image unchanged.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.brightness == 0.0
            && self.contrast == 0.0
            && (self.gamma - 1.0).abs() < f32::EPSILON
            && !self.invert
    }

    /// Clamp to usable ranges.
    pub fn sanitize(&mut self) {
        self.brightness = clamp_finite(self.brightness, -1.0, 1.0, 0.0);
        // Never reach exactly 1.0: the contrast factor divides by (1 - c) and
        // would become infinite, turning the whole image into hard black and
        // white regardless of any other setting.
        self.contrast = clamp_finite(self.contrast, -0.99, 0.99, 0.0);
        self.gamma = clamp_finite(self.gamma, 0.1, 5.0, 1.0);
    }

    /// Apply to a single normalized brightness value.
    #[must_use]
    pub fn apply_value(&self, value: f32) -> f32 {
        let mut v = if self.invert { 1.0 - value } else { value };
        v += self.brightness;

        // Standard contrast pivot about mid-grey.
        let factor = (1.0 + self.contrast) / (1.0 - self.contrast);
        v = (v - 0.5).mul_add(factor, 0.5);

        v = v.clamp(0.0, 1.0);
        if (self.gamma - 1.0).abs() > f32::EPSILON {
            v = v.powf(1.0 / self.gamma);
        }
        v.clamp(0.0, 1.0)
    }
}

fn clamp_finite(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// Apply adjustments, returning a new image.
///
/// Parallelised by row: a 4000x4000 photo is 16 million pixels, and doing that
/// on the UI thread would freeze the window for a visible fraction of a second
/// on every slider drag.
#[must_use]
pub fn apply(image: &GrayImage, adjustments: &Adjustments) -> GrayImage {
    let mut adjustments = *adjustments;
    adjustments.sanitize();

    if adjustments.is_identity() {
        return image.clone();
    }

    // Adjustment is a pure function of one byte, so precompute all 256 answers
    // and the per-pixel work becomes a table lookup.
    let lut: Vec<u8> = (0..256)
        .map(|i| {
            let v = adjustments.apply_value(i as f32 / 255.0);
            (v * 255.0).round().clamp(0.0, 255.0) as u8
        })
        .collect();

    let pixels = image.pixels.par_iter().map(|&p| lut[p as usize]).collect();

    GrayImage {
        width: image.width,
        height: image.height,
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_adjustments_leave_the_image_alone() {
        let img = GrayImage::filled(4, 4, 128);
        let out = apply(&img, &Adjustments::default());
        assert_eq!(out, img);
    }

    #[test]
    fn invert_swaps_black_and_white() {
        let img = GrayImage::new(2, 1, vec![0, 255]).expect("valid");
        let out = apply(
            &img,
            &Adjustments {
                invert: true,
                ..Default::default()
            },
        );
        assert_eq!(out.pixels, vec![255, 0]);
    }

    #[test]
    fn brightness_shifts_tones() {
        let img = GrayImage::filled(1, 1, 128);
        let brighter = apply(
            &img,
            &Adjustments {
                brightness: 0.25,
                ..Default::default()
            },
        );
        let darker = apply(
            &img,
            &Adjustments {
                brightness: -0.25,
                ..Default::default()
            },
        );
        assert!(brighter.pixels[0] > 128);
        assert!(darker.pixels[0] < 128);
    }

    #[test]
    fn contrast_pushes_tones_away_from_mid_grey() {
        let img = GrayImage::new(3, 1, vec![64, 128, 192]).expect("valid");
        let out = apply(
            &img,
            &Adjustments {
                contrast: 0.5,
                ..Default::default()
            },
        );
        assert!(out.pixels[0] < 64, "dark got darker");
        assert!(out.pixels[2] > 192, "light got lighter");

        // Note byte 128 is *not* the pivot: normalized it is 0.502, and true
        // mid-grey sits at 127.5. It therefore drifts a little rather than
        // staying put, which is correct behaviour, not a rounding bug.
        assert!(
            out.pixels[1].abs_diff(128) <= 2,
            "near-mid tone moved to {}",
            out.pixels[1]
        );
    }

    #[test]
    fn contrast_never_inverts_the_tonal_order() {
        // Whatever the setting, a darker input must never come out lighter than
        // a lighter one — that would scramble the image rather than adjust it.
        let img = GrayImage::new(5, 1, vec![0, 60, 128, 200, 255]).expect("valid");
        for contrast in [-0.9, -0.4, 0.0, 0.4, 0.9, 1.0] {
            let out = apply(
                &img,
                &Adjustments {
                    contrast,
                    ..Default::default()
                },
            );
            assert!(
                out.pixels.windows(2).all(|w| w[0] <= w[1]),
                "contrast {contrast} produced {:?}",
                out.pixels
            );
        }
    }

    #[test]
    fn extreme_contrast_stays_finite() {
        // A contrast of exactly 1.0 makes the factor (1+c)/(1-c) divide by
        // zero. `sanitize` caps it just below, so the result must remain a
        // valid image rather than NaN propagating into every pixel.
        let img = GrayImage::new(5, 1, vec![0, 60, 128, 200, 255]).expect("valid");
        let out = apply(
            &img,
            &Adjustments {
                contrast: 1.0,
                ..Default::default()
            },
        );
        assert_eq!(out.pixels.len(), 5);
        assert_eq!(out.pixels[0], 0, "black stays black");
        assert_eq!(out.pixels[4], 255, "white stays white");

        // And the raw value function must not produce NaN either.
        let mut a = Adjustments {
            contrast: 1.0,
            ..Default::default()
        };
        a.sanitize();
        assert!(a.apply_value(0.5).is_finite());
    }

    #[test]
    fn gamma_moves_midtones_without_touching_the_ends() {
        let img = GrayImage::new(3, 1, vec![0, 128, 255]).expect("valid");
        let lifted = apply(
            &img,
            &Adjustments {
                gamma: 2.2,
                ..Default::default()
            },
        );
        assert_eq!(lifted.pixels[0], 0, "black stays black");
        assert_eq!(lifted.pixels[2], 255, "white stays white");
        assert!(lifted.pixels[1] > 128, "midtones lifted");
    }

    #[test]
    fn adjustments_are_clamped_to_usable_ranges() {
        let mut a = Adjustments {
            brightness: 99.0,
            contrast: f32::NAN,
            gamma: -3.0,
            invert: false,
        };
        a.sanitize();
        assert_eq!(a.brightness, 1.0);
        assert_eq!(a.contrast, 0.0);
        assert!(a.gamma >= 0.1);
    }

    #[test]
    fn output_is_never_out_of_range() {
        // Stacked extreme settings must still produce valid bytes.
        let img = GrayImage::new(5, 1, vec![0, 40, 128, 200, 255]).expect("valid");
        let out = apply(
            &img,
            &Adjustments {
                brightness: 1.0,
                contrast: 0.99,
                gamma: 0.1,
                invert: true,
            },
        );
        assert_eq!(out.pixels.len(), 5);
        assert_eq!(out.width, 5);
    }

    #[test]
    fn dimensions_are_validated_on_construction() {
        assert!(GrayImage::new(2, 2, vec![0; 4]).is_some());
        assert!(GrayImage::new(2, 2, vec![0; 3]).is_none(), "short buffer");
        assert!(GrayImage::new(2, 2, vec![0; 5]).is_none(), "long buffer");
    }

    #[test]
    fn sampling_outside_the_image_reads_as_white() {
        // White means "no burn", which is the safe direction for anything that
        // samples past an edge.
        let img = GrayImage::filled(2, 2, 0);
        assert_eq!(img.get(0, 0), 0);
        assert_eq!(img.get(9, 9), 255);
    }

    #[test]
    fn greyscale_uses_perceptual_luma_not_a_flat_average() {
        // A flat average would render pure green far too dark and burn away
        // detail that should be mid-tone.
        let green = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            1,
            1,
            image::Rgb([0, 255, 0]),
        ));
        let blue = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            1,
            1,
            image::Rgb([0, 0, 255]),
        ));
        let g = GrayImage::from_dynamic(&green).pixels[0];
        let b = GrayImage::from_dynamic(&blue).pixels[0];
        assert!(g > b, "green ({g}) should read lighter than blue ({b})");
        assert!(g > 128, "pure green should be a light tone, got {g}");
    }
}
