//! Images held in the document.
//!
//! An image stays **live**: the source pixels and the tonal adjustments are
//! stored separately, and the two are only combined at toolpath time. That way
//! the user can retune contrast, swap dither mode, or invert without
//! reimporting, and nothing is ever lost to a destructive edit.

use serde::{Deserialize, Serialize};

/// Greyscale source pixels plus their placement.
///
/// Only greyscale is retained. Colour carries no information a laser can use,
/// and a 4000x3000 photo is 12MB in greyscale against 36MB in RGB — worth the
/// reduction for something that lives in every autosave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageData {
    pub width: u32,
    pub height: u32,
    /// Row-major greyscale, `width * height` bytes. `0` is black.
    #[serde(with = "base64_bytes")]
    pub pixels: Vec<u8>,
    /// Original filename, for the UI.
    pub source_name: String,
}

impl ImageData {
    /// Build from raw greyscale, validating the buffer length.
    #[must_use]
    pub fn new(width: u32, height: u32, pixels: Vec<u8>, source_name: String) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?;
        (pixels.len() == expected && width > 0 && height > 0).then_some(Self {
            width,
            height,
            pixels,
            source_name,
        })
    }

    /// Natural size in millimetres at the given resolution.
    #[must_use]
    pub fn natural_size_mm(&self, dpi: f64) -> (f64, f64) {
        let dpi = if dpi.is_finite() && dpi > 0.0 {
            dpi
        } else {
            96.0
        };
        let mm_per_pixel = 25.4 / dpi;
        (
            f64::from(self.width) * mm_per_pixel,
            f64::from(self.height) * mm_per_pixel,
        )
    }

    /// Aspect ratio, width over height.
    #[must_use]
    pub fn aspect(&self) -> f64 {
        if self.height == 0 {
            1.0
        } else {
            f64::from(self.width) / f64::from(self.height)
        }
    }
}

/// Base64 for the pixel buffer.
///
/// JSON has no byte-array type, and serde's default for `Vec<u8>` is an array
/// of integers — roughly four characters per byte, so a modest photo would
/// produce a 50MB project file. Base64 costs 33% instead of 300%.
mod base64_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(char::from(ALPHABET[((n >> 18) & 63) as usize]));
            out.push(char::from(ALPHABET[((n >> 12) & 63) as usize]));
            out.push(if chunk.len() > 1 {
                char::from(ALPHABET[((n >> 6) & 63) as usize])
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                char::from(ALPHABET[(n & 63) as usize])
            } else {
                '='
            });
        }
        serializer.serialize_str(&out)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        let mut lookup = [255u8; 256];
        for (i, &c) in ALPHABET.iter().enumerate() {
            lookup[c as usize] = u8::try_from(i).unwrap_or(0);
        }

        let mut out = Vec::with_capacity(text.len() / 4 * 3);
        let mut accumulator = 0u32;
        let mut bits = 0u32;
        for c in text.bytes() {
            if c == b'=' {
                break;
            }
            let value = lookup[c as usize];
            if value == 255 {
                continue; // skip whitespace and newlines
            }
            accumulator = (accumulator << 6) | u32::from(value);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(u8::try_from((accumulator >> bits) & 0xFF).unwrap_or(0));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn construction_validates_the_buffer() {
        assert!(ImageData::new(2, 2, vec![0; 4], "a.png".into()).is_some());
        assert!(ImageData::new(2, 2, vec![0; 3], "a.png".into()).is_none());
        assert!(ImageData::new(0, 2, vec![], "a.png".into()).is_none());
    }

    #[test]
    fn natural_size_uses_dpi() {
        let img = ImageData::new(96, 48, vec![0; 96 * 48], "a.png".into()).expect("valid");
        let (w, h) = img.natural_size_mm(96.0);
        assert!((w - 25.4).abs() < 1e-9, "width {w}");
        assert!((h - 12.7).abs() < 1e-9, "height {h}");

        // A nonsense DPI must not produce a zero-sized or infinite placement.
        let (w, _) = img.natural_size_mm(0.0);
        assert!(w.is_finite() && w > 0.0);
    }

    #[test]
    fn aspect_survives_a_degenerate_height() {
        let img = ImageData {
            width: 10,
            height: 0,
            pixels: Vec::new(),
            source_name: String::new(),
        };
        assert!(img.aspect().is_finite());
    }

    #[test]
    fn pixels_round_trip_through_json() {
        let pixels: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let img = ImageData::new(100, 10, pixels.clone(), "photo.png".into()).expect("valid");

        let json = serde_json::to_string(&img).expect("serializes");
        let back: ImageData = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back.pixels, pixels);
        assert_eq!(back, img);
    }

    #[test]
    fn base64_handles_every_padding_case() {
        // Lengths mod 3 of 0, 1 and 2 pad differently; all must round-trip.
        for len in [0usize, 1, 2, 3, 4, 5, 6, 7] {
            let pixels: Vec<u8> = (0..len)
                .map(|i| u8::try_from(i * 37 % 256).unwrap_or(0))
                .collect();
            let img = ImageData {
                width: u32::try_from(len).unwrap_or(0).max(1),
                height: 1,
                pixels: pixels.clone(),
                source_name: String::new(),
            };
            let json = serde_json::to_string(&img).expect("serializes");
            let back: ImageData = serde_json::from_str(&json).expect("deserializes");
            assert_eq!(back.pixels, pixels, "failed at length {len}");
        }
    }

    #[test]
    fn base64_is_far_smaller_than_a_json_integer_array() {
        // The reason for the custom codec: serde's default Vec<u8> encoding is
        // an array of decimal integers, which is roughly 4x the raw size.
        let pixels = vec![200u8; 3000];
        let img = ImageData::new(100, 30, pixels.clone(), String::new()).expect("valid");

        let encoded = serde_json::to_string(&img).expect("serializes").len();
        let naive = serde_json::to_string(&pixels).expect("serializes").len();
        assert!(
            encoded < naive / 2,
            "base64 {encoded} bytes vs naive {naive} bytes"
        );
    }
}
