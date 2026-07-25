//! Turning greyscale into laser power.
//!
//! A laser has one continuous control — how hard it fires — but many materials
//! respond to it as if it were binary. Wood chars or it does not; the range in
//! between is narrow and unpredictable. Dithering trades spatial resolution for
//! apparent tonal range: scatter on/off dots so that their local density
//! reproduces the original tone.
//!
//! [`DitherMode::Grayscale`] skips that and modulates power directly, which is
//! the better choice on materials with genuine tonal response — anodised
//! aluminium, painted steel, slate.

use crate::adjust::GrayImage;
use hburn_doc::DitherMode;

/// Per-pixel laser power, `0.0..=1.0`, row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct PowerMap {
    pub width: u32,
    pub height: u32,
    pub power: Vec<f32>,
}

impl PowerMap {
    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> f32 {
        if x >= self.width || y >= self.height {
            return 0.0;
        }
        self.power[(y as usize) * (self.width as usize) + (x as usize)]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Mean power, useful for checking that a dither preserved overall tone.
    #[must_use]
    pub fn mean(&self) -> f32 {
        if self.power.is_empty() {
            return 0.0;
        }
        self.power.iter().sum::<f32>() / self.power.len() as f32
    }
}

/// A pixel offset and the fraction of error to push there.
type Diffusion = &'static [(i32, i32, f32)];

/// Floyd-Steinberg: the classic. Tight kernel, good detail, some worm artefacts.
const FLOYD_STEINBERG: Diffusion = &[
    (1, 0, 7.0 / 16.0),
    (-1, 1, 3.0 / 16.0),
    (0, 1, 5.0 / 16.0),
    (1, 1, 1.0 / 16.0),
];

/// Jarvis-Judice-Ninke: wider reach, smoother gradients, softer detail.
const JARVIS: Diffusion = &[
    (1, 0, 7.0 / 48.0),
    (2, 0, 5.0 / 48.0),
    (-2, 1, 3.0 / 48.0),
    (-1, 1, 5.0 / 48.0),
    (0, 1, 7.0 / 48.0),
    (1, 1, 5.0 / 48.0),
    (2, 1, 3.0 / 48.0),
    (-2, 2, 1.0 / 48.0),
    (-1, 2, 3.0 / 48.0),
    (0, 2, 5.0 / 48.0),
    (1, 2, 3.0 / 48.0),
    (2, 2, 1.0 / 48.0),
];

/// Stucki: Jarvis's reach with more contrast.
const STUCKI: Diffusion = &[
    (1, 0, 8.0 / 42.0),
    (2, 0, 4.0 / 42.0),
    (-2, 1, 2.0 / 42.0),
    (-1, 1, 4.0 / 42.0),
    (0, 1, 8.0 / 42.0),
    (1, 1, 4.0 / 42.0),
    (2, 1, 2.0 / 42.0),
    (-2, 2, 1.0 / 42.0),
    (-1, 2, 2.0 / 42.0),
    (0, 2, 4.0 / 42.0),
    (1, 2, 2.0 / 42.0),
    (2, 2, 1.0 / 42.0),
];

/// Atkinson: diffuses only 6/8 of the error, deliberately.
///
/// Discarding a quarter of the error blows out highlights and deepens shadows,
/// which loses gradient fidelity but produces cleaner whites — often what you
/// want on a laser, where a faint isolated dot would not mark the material at
/// all and just wastes travel.
const ATKINSON: Diffusion = &[
    (1, 0, 1.0 / 8.0),
    (2, 0, 1.0 / 8.0),
    (-1, 1, 1.0 / 8.0),
    (0, 1, 1.0 / 8.0),
    (1, 1, 1.0 / 8.0),
    (0, 2, 1.0 / 8.0),
];

/// Normalized 8x8 Bayer threshold matrix.
const BAYER_8: [[f32; 8]; 8] = [
    [0.0, 32.0, 8.0, 40.0, 2.0, 34.0, 10.0, 42.0],
    [48.0, 16.0, 56.0, 24.0, 50.0, 18.0, 58.0, 26.0],
    [12.0, 44.0, 4.0, 36.0, 14.0, 46.0, 6.0, 38.0],
    [60.0, 28.0, 52.0, 20.0, 62.0, 30.0, 54.0, 22.0],
    [3.0, 35.0, 11.0, 43.0, 1.0, 33.0, 9.0, 41.0],
    [51.0, 19.0, 59.0, 27.0, 49.0, 17.0, 57.0, 25.0],
    [15.0, 47.0, 7.0, 39.0, 13.0, 45.0, 5.0, 37.0],
    [63.0, 31.0, 55.0, 23.0, 61.0, 29.0, 53.0, 21.0],
];

/// Convert a greyscale image to a power map.
///
/// Power is the *inverse* of brightness: a black pixel burns at full power, a
/// white pixel not at all.
#[must_use]
pub fn to_power_map(image: &GrayImage, mode: DitherMode) -> PowerMap {
    let (width, height) = (image.width, image.height);
    if image.is_empty() {
        return PowerMap {
            width,
            height,
            power: Vec::new(),
        };
    }

    // Work in "ink": how much this pixel wants to burn.
    let mut ink: Vec<f32> = image
        .pixels
        .iter()
        .map(|&p| 1.0 - f32::from(p) / 255.0)
        .collect();

    let power = match mode {
        DitherMode::Grayscale => ink,
        DitherMode::Threshold => {
            for v in &mut ink {
                *v = if *v >= 0.5 { 1.0 } else { 0.0 };
            }
            ink
        }
        DitherMode::Ordered => {
            for y in 0..height {
                for x in 0..width {
                    let index = (y as usize) * (width as usize) + (x as usize);
                    let threshold = BAYER_8[(y % 8) as usize][(x % 8) as usize] / 64.0;
                    ink[index] = if ink[index] > threshold { 1.0 } else { 0.0 };
                }
            }
            ink
        }
        DitherMode::FloydSteinberg => diffuse(ink, width, height, FLOYD_STEINBERG),
        DitherMode::Jarvis => diffuse(ink, width, height, JARVIS),
        DitherMode::Stucki => diffuse(ink, width, height, STUCKI),
        DitherMode::Atkinson => diffuse(ink, width, height, ATKINSON),
    };

    PowerMap {
        width,
        height,
        power,
    }
}

/// Error-diffusion dithering with serpentine traversal.
///
/// Alternating direction each row stops the error from consistently marching
/// one way, which is what produces the diagonal "worm" artefacts in naive
/// left-to-right diffusion. It also happens to match how the laser actually
/// sweeps in bidirectional mode.
fn diffuse(mut ink: Vec<f32>, width: u32, height: u32, kernel: Diffusion) -> Vec<f32> {
    let w = width as i32;
    let h = height as i32;

    for y in 0..h {
        let left_to_right = y % 2 == 0;
        for step in 0..w {
            let x = if left_to_right { step } else { w - 1 - step };
            let index = (y as usize) * (width as usize) + (x as usize);

            let old = ink[index];
            let new = if old >= 0.5 { 1.0 } else { 0.0 };
            ink[index] = new;
            let error = old - new;
            if error == 0.0 {
                continue;
            }

            for &(dx, dy, weight) in kernel {
                // Mirror the horizontal offsets when sweeping right to left,
                // so the error always travels in the direction of traversal.
                let dx = if left_to_right { dx } else { -dx };
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || nx >= w || ny < 0 || ny >= h {
                    continue;
                }
                let n = (ny as usize) * (width as usize) + (nx as usize);
                ink[n] += error * weight;
            }
        }
    }

    // Diffusion can push neighbours outside 0..1 before they are visited; the
    // binarisation above handles that, but clamp so callers see a valid range.
    for v in &mut ink {
        *v = v.clamp(0.0, 1.0);
    }
    ink
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A horizontal ramp from white to black.
    fn ramp(width: u32, height: u32) -> GrayImage {
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for _ in 0..height {
            for x in 0..width {
                let v = 255 - (x * 255 / (width - 1).max(1)) as u8;
                pixels.push(v);
            }
        }
        GrayImage::new(width, height, pixels).expect("valid")
    }

    #[test]
    fn black_burns_and_white_does_not() {
        let img = GrayImage::new(2, 1, vec![0, 255]).expect("valid");
        for mode in DitherMode::all() {
            let map = to_power_map(&img, mode);
            assert_eq!(map.get(0, 0), 1.0, "{mode:?}: black should burn fully");
            assert_eq!(map.get(1, 0), 0.0, "{mode:?}: white should not burn");
        }
    }

    #[test]
    fn grayscale_mode_preserves_continuous_tone() {
        let img = GrayImage::new(3, 1, vec![0, 128, 255]).expect("valid");
        let map = to_power_map(&img, DitherMode::Grayscale);
        assert_eq!(map.get(0, 0), 1.0);
        assert!(
            (map.get(1, 0) - 0.498).abs() < 0.01,
            "got {}",
            map.get(1, 0)
        );
        assert_eq!(map.get(2, 0), 0.0);
    }

    #[test]
    fn dither_modes_emit_only_full_on_or_full_off() {
        let img = ramp(64, 8);
        for mode in [
            DitherMode::Threshold,
            DitherMode::Ordered,
            DitherMode::FloydSteinberg,
            DitherMode::Jarvis,
            DitherMode::Stucki,
            DitherMode::Atkinson,
        ] {
            let map = to_power_map(&img, mode);
            assert!(
                map.power.iter().all(|p| *p == 0.0 || *p == 1.0),
                "{mode:?} produced intermediate power values"
            );
        }
    }

    #[test]
    fn error_diffusion_preserves_average_tone() {
        // The whole point of dithering: local density must reproduce the
        // original tone even though every pixel is binary. A ramp averages 50%.
        let img = ramp(128, 64);
        let reference = to_power_map(&img, DitherMode::Grayscale).mean();

        for mode in [
            DitherMode::FloydSteinberg,
            DitherMode::Jarvis,
            DitherMode::Stucki,
        ] {
            let mean = to_power_map(&img, mode).mean();
            assert!(
                (mean - reference).abs() < 0.03,
                "{mode:?} mean {mean} drifted from {reference}"
            );
        }
    }

    #[test]
    fn atkinson_deliberately_loses_tone_at_the_extremes() {
        // Atkinson diffuses only 6/8 of the error. That is a feature — it
        // cleans up highlights — but it means the mean will not match, and this
        // test exists so nobody "fixes" it into a plain Floyd-Steinberg.
        let img = ramp(128, 64);
        let reference = to_power_map(&img, DitherMode::Grayscale).mean();
        let atkinson = to_power_map(&img, DitherMode::Atkinson).mean();
        assert!(
            atkinson < reference,
            "Atkinson should lighten overall: {atkinson} vs {reference}"
        );
    }

    #[test]
    fn threshold_is_a_hard_cut_at_mid_grey() {
        let img = GrayImage::new(4, 1, vec![100, 120, 135, 200]).expect("valid");
        let map = to_power_map(&img, DitherMode::Threshold);
        // ink = 1 - v/255, so pixels darker than ~128 burn.
        assert_eq!(map.get(0, 0), 1.0);
        assert_eq!(map.get(1, 0), 1.0);
        assert_eq!(map.get(2, 0), 0.0);
        assert_eq!(map.get(3, 0), 0.0);
    }

    #[test]
    fn ordered_dither_breaks_up_a_flat_tone() {
        // A flat 50% grey must not come out uniformly on or uniformly off, or
        // it is not dithering at all.
        let img = GrayImage::filled(16, 16, 128);
        let map = to_power_map(&img, DitherMode::Ordered);
        let on = map.power.iter().filter(|p| **p > 0.5).count();
        assert!(
            on > 0 && on < map.power.len(),
            "{on} of {} on",
            map.power.len()
        );
    }

    #[test]
    fn serpentine_traversal_avoids_a_directional_bias() {
        // With naive left-to-right diffusion a flat tone accumulates error
        // toward one edge. Compare the on-pixel density of the left and right
        // halves; serpentine should keep them close.
        let img = GrayImage::filled(64, 64, 128);
        let map = to_power_map(&img, DitherMode::FloydSteinberg);

        let (mut left, mut right) = (0usize, 0usize);
        for y in 0..64 {
            for x in 0..64 {
                if map.get(x, y) > 0.5 {
                    if x < 32 { left += 1 } else { right += 1 }
                }
            }
        }
        let imbalance = (left as f32 - right as f32).abs() / (left + right) as f32;
        assert!(imbalance < 0.1, "left {left} vs right {right}");
    }

    #[test]
    fn an_empty_image_produces_an_empty_map() {
        let img = GrayImage::filled(0, 0, 0);
        for mode in DitherMode::all() {
            let map = to_power_map(&img, mode);
            assert!(map.is_empty());
            assert_eq!(map.mean(), 0.0);
        }
    }

    #[test]
    fn single_pixel_images_do_not_panic() {
        let img = GrayImage::filled(1, 1, 128);
        for mode in DitherMode::all() {
            let map = to_power_map(&img, mode);
            assert_eq!(map.power.len(), 1);
            assert!((0.0..=1.0).contains(&map.power[0]));
        }
    }

    #[test]
    fn kernel_weights_sum_correctly() {
        // A kernel that does not sum to 1 loses or invents brightness. Atkinson
        // is the deliberate exception at 6/8.
        for (name, kernel, expected) in [
            ("floyd-steinberg", FLOYD_STEINBERG, 1.0),
            ("jarvis", JARVIS, 1.0),
            ("stucki", STUCKI, 1.0),
            ("atkinson", ATKINSON, 0.75),
        ] {
            let sum: f32 = kernel.iter().map(|(_, _, w)| w).sum();
            assert!(
                (sum - expected).abs() < 1e-5,
                "{name} weights sum to {sum}, expected {expected}"
            );
        }
    }

    #[test]
    fn bayer_matrix_is_a_complete_permutation() {
        let mut seen: Vec<f32> = BAYER_8.iter().flatten().copied().collect();
        seen.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        let expected: Vec<f32> = (0..64).map(|i| i as f32).collect();
        assert_eq!(
            seen, expected,
            "Bayer matrix must use each value exactly once"
        );
    }
}
