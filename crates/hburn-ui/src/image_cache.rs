//! CPU-side cache of adjusted image pixels.
//!
//! Applying brightness/contrast/gamma is a 256-entry lookup over every pixel —
//! fast, but not free on a twelve-megapixel photo, and the canvas redraws many
//! times a second while a slider is being dragged. Recomputing per frame would
//! turn every adjustment into a slideshow.
//!
//! Keyed by image and by the adjustments themselves, so the work happens once
//! per distinct setting and the GPU upload happens once per change.

use hburn_doc::{Document, ImageAdjustments, ImageId};
use hburn_geom::Rect;
use hburn_raster::{Adjustments, GrayImage};
use std::collections::HashMap;
use std::sync::Arc;

/// One prepared image, ready to hand to the renderer.
struct Prepared {
    version: u64,
    width: u32,
    height: u32,
    pixels: Arc<Vec<u8>>,
    /// Frame this was last asked for, so entries for deleted shapes go away.
    last_used: u64,
}

/// Frames an entry may go unused before it is dropped.
const EVICT_AFTER_FRAMES: u64 = 120;

#[derive(Default)]
pub struct ImageCache {
    entries: HashMap<ImageId, Prepared>,
    frame: u64,
}

impl ImageCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the draw list for every visible image in the document.
    pub fn draws(&mut self, doc: &Document) -> Vec<hburn_render::ImageDraw> {
        self.frame = self.frame.wrapping_add(1);
        let mut draws = Vec::new();

        for (_, shape) in doc.iter() {
            if !shape.visible {
                continue;
            }
            if !doc.layer(shape.layer).is_some_and(|l| l.visible) {
                continue;
            }
            let (Some(id), Some(area), Some(adjustments)) =
                (shape.image_id(), shape.image_area(), shape.adjustments())
            else {
                continue;
            };
            let Some(data) = doc.image(id) else { continue };

            let version = version_of(&adjustments);
            let prepared = self.prepare(id, version, data, adjustments);

            draws.push(hburn_render::ImageDraw {
                key: key_of(id),
                version,
                area: normalise(area),
                width: prepared.0,
                height: prepared.1,
                pixels: prepared.2,
            });
        }

        self.evict_stale();
        draws
    }

    /// Adjusted pixels for one image, computing them only if they changed.
    fn prepare(
        &mut self,
        id: ImageId,
        version: u64,
        data: &hburn_doc::ImageData,
        adjustments: ImageAdjustments,
    ) -> (u32, u32, Arc<Vec<u8>>) {
        if let Some(entry) = self.entries.get_mut(&id)
            && entry.version == version
        {
            entry.last_used = self.frame;
            return (entry.width, entry.height, Arc::clone(&entry.pixels));
        }

        let source = GrayImage::new(data.width, data.height, data.pixels.clone());
        let adjusted = source.map_or_else(
            || GrayImage::filled(data.width.max(1), data.height.max(1), 255),
            |image| {
                hburn_raster::apply(
                    &image,
                    &Adjustments {
                        brightness: adjustments.brightness,
                        contrast: adjustments.contrast,
                        gamma: adjustments.gamma,
                        invert: adjustments.invert,
                    },
                )
            },
        );

        let pixels = Arc::new(adjusted.pixels);
        self.entries.insert(
            id,
            Prepared {
                version,
                width: adjusted.width,
                height: adjusted.height,
                pixels: Arc::clone(&pixels),
                last_used: self.frame,
            },
        );
        (adjusted.width, adjusted.height, pixels)
    }

    fn evict_stale(&mut self) {
        let frame = self.frame;
        self.entries
            .retain(|_, e| frame.saturating_sub(e.last_used) < EVICT_AFTER_FRAMES);
    }

    /// Entries currently held, for diagnostics.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A value that changes whenever the adjustments do.
///
/// Hashing the raw bits rather than the values so that any change at all, however
/// small, invalidates the cache. Two settings that differ in the last bit
/// produce the same picture, but treating them as equal would need a tolerance,
/// and a tolerance is a source of stale frames.
fn version_of(a: &ImageAdjustments) -> u64 {
    let mut v = u64::from(a.brightness.to_bits());
    v = v
        .wrapping_mul(31)
        .wrapping_add(u64::from(a.contrast.to_bits()));
    v = v
        .wrapping_mul(31)
        .wrapping_add(u64::from(a.gamma.to_bits()));
    v.wrapping_mul(31).wrapping_add(u64::from(a.invert))
}

/// Stable `u64` for an image handle, for the GPU-side cache key.
fn key_of(id: ImageId) -> u64 {
    use slotmap::Key as _;
    id.data().as_ffi()
}

/// Ensure a rectangle has positive extent.
///
/// A mirrored image has a transform with negative scale, which produces a
/// rectangle whose `x1` is left of its `x0`. Drawing that would collapse the
/// quad; the flip belongs in the texture coordinates, not the geometry.
fn normalise(r: Rect) -> Rect {
    Rect::new(
        r.x0.min(r.x1),
        r.y0.min(r.y1),
        r.x0.max(r.x1),
        r.y0.max(r.y1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::ImageData;

    fn doc_with_image() -> Document {
        let mut doc = Document::new();
        let data = ImageData::new(4, 2, vec![0, 64, 128, 255, 255, 128, 64, 0], "a.png".into())
            .expect("valid");
        doc.add_image(data, Rect::new(10.0, 10.0, 50.0, 30.0));
        doc
    }

    #[test]
    fn a_visible_image_produces_one_draw() {
        let doc = doc_with_image();
        let mut cache = ImageCache::new();
        let draws = cache.draws(&doc);

        assert_eq!(draws.len(), 1);
        assert_eq!((draws[0].width, draws[0].height), (4, 2));
        assert_eq!(draws[0].pixels.len(), 8);
    }

    #[test]
    fn unchanged_adjustments_reuse_the_same_buffer() {
        // The point of the cache: dragging a slider must not re-run the whole
        // image on every frame, and an unchanged image must not re-upload.
        let doc = doc_with_image();
        let mut cache = ImageCache::new();

        let first = cache.draws(&doc);
        let second = cache.draws(&doc);

        assert_eq!(first[0].version, second[0].version);
        assert!(
            Arc::ptr_eq(&first[0].pixels, &second[0].pixels),
            "buffer was recomputed"
        );
    }

    #[test]
    fn changing_an_adjustment_changes_the_version_and_the_pixels() {
        let mut doc = doc_with_image();
        let mut cache = ImageCache::new();
        let before = cache.draws(&doc).remove(0);

        let id = doc.order[0];
        doc.get_mut(id)
            .expect("shape")
            .adjustments_mut()
            .expect("image")
            .invert = true;

        let after = cache.draws(&doc).remove(0);
        assert_ne!(before.version, after.version, "version did not change");
        assert_ne!(before.pixels, after.pixels, "pixels did not change");
        // Inverting 0 gives 255.
        assert_eq!(after.pixels[0], 255);
    }

    #[test]
    fn hidden_images_and_hidden_layers_are_not_drawn() {
        let mut doc = doc_with_image();
        let mut cache = ImageCache::new();
        let id = doc.order[0];

        doc.get_mut(id).expect("shape").visible = false;
        assert!(cache.draws(&doc).is_empty());

        doc.get_mut(id).expect("shape").visible = true;
        doc.layer_mut(0).expect("layer").visible = false;
        assert!(cache.draws(&doc).is_empty());
    }

    #[test]
    fn the_draw_area_matches_the_shape_placement() {
        let doc = doc_with_image();
        let mut cache = ImageCache::new();
        let area = cache.draws(&doc).remove(0).area;

        assert!(
            (area.x0 - 10.0).abs() < 1e-9 && (area.y0 - 10.0).abs() < 1e-9,
            "{area:?}"
        );
        assert!((area.width() - 40.0).abs() < 1e-9, "{area:?}");
        assert!((area.height() - 20.0).abs() < 1e-9, "{area:?}");
    }

    #[test]
    fn a_mirrored_placement_still_has_positive_extent() {
        // Negative scale is legitimate — it is how mirroring works — but a
        // rectangle with x1 left of x0 would collapse the quad to nothing.
        let mut doc = doc_with_image();
        let id = doc.order[0];
        doc.get_mut(id).expect("shape").transform = hburn_geom::Affine::translate((50.0, 10.0))
            * hburn_geom::Affine::scale_non_uniform(-40.0, 20.0);

        let mut cache = ImageCache::new();
        let area = cache.draws(&doc).remove(0).area;
        assert!(area.width() > 0.0 && area.height() > 0.0, "{area:?}");
    }

    #[test]
    fn entries_for_removed_images_are_eventually_dropped() {
        let mut doc = doc_with_image();
        let mut cache = ImageCache::new();
        cache.draws(&doc);
        assert_eq!(cache.len(), 1);

        doc.remove(doc.order[0]);
        for _ in 0..(EVICT_AFTER_FRAMES + 2) {
            cache.draws(&doc);
        }
        assert!(cache.is_empty(), "cache held {} entries", cache.len());
    }

    #[test]
    fn a_document_without_images_produces_nothing() {
        let doc = Document::new();
        let mut cache = ImageCache::new();
        assert!(cache.draws(&doc).is_empty());
    }
}
