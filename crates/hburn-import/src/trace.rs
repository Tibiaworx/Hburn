//! Bitmap tracing — a raster image to vector outlines that can be cut.
//!
//! This is the counterpart to raster engraving, not a variant of it.
//! [`hburn_raster`] modulates power while sweeping the whole image, so the
//! picture is burned into the surface. Tracing throws the pixels away and keeps
//! only the boundary between ink and background, producing closed contours the
//! machine follows once — which is what cuts a shape out.
//!
//! The pipeline:
//!
//! 1. Threshold greyscale to black and white
//! 2. Split into connected components, dropping specks
//! 3. Walk each component's boundary, and its interior holes
//! 4. Fit polygons or curves, and map pixels to millimetres
//!
//! # Registration
//!
//! Traced paths land exactly on top of the image they came from, because the
//! pixel-to-millimetre mapping is the same one the engraver uses: image row 0
//! is the *top* edge (`area.y1`) since world Y grows upward, and column 0 is
//! `area.x0`. A trace that disagreed would still look plausible on the canvas
//! and cut in the wrong place.
//!
//! Path vertices sit on pixel *corners*, so they map without the half-pixel
//! offset that [`hburn_raster::scan`] applies when sampling pixel *centres*.

use crate::ImportError;
use hburn_doc::{Document, Shape, ShapeId};
use hburn_geom::{BezPath, Point, Rect};
use hburn_raster::GrayImage;
use visioncortex::{BinaryImage, CompoundPathElement, PathSimplifyMode, PointF64};

/// How boundaries are fitted once they have been walked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TraceMode {
    /// Straight segments only.
    ///
    /// Honest about what the pixels actually said, and the right choice for
    /// artwork that is genuinely polygonal. On a photograph it produces a great
    /// many short segments.
    Polygon,
    /// Fit cubic curves through the boundary.
    ///
    /// Fewer, smoother moves — worth it for logos and lettering, where a
    /// polygonal approximation of a curve is visible in the cut edge.
    #[default]
    Spline,
}

/// How to turn an image into outlines.
#[derive(Debug, Clone)]
pub struct TraceOptions {
    /// Grey level splitting ink from background, 0-255.
    ///
    /// Pixels *darker* than this are treated as ink, matching the convention
    /// that a laser burns the dark parts of an image.
    pub threshold: u8,
    /// Treat light pixels as ink instead.
    ///
    /// For artwork scanned or exported as white-on-black, which would otherwise
    /// trace the background and return one rectangle.
    pub invert: bool,
    /// Discard components smaller than this many pixels.
    ///
    /// Scans and JPEG artefacts leave isolated dark pixels. Without this every
    /// one becomes its own tiny closed contour, and the machine spends the job
    /// dabbing at noise.
    pub despeckle_px: usize,
    /// Polygon or curve fitting.
    pub mode: TraceMode,
    /// Corner sharpness, in degrees.
    ///
    /// Direction changes sharper than this stay corners; gentler ones are
    /// smoothed into the curve. Only used by [`TraceMode::Spline`].
    pub corner_threshold_deg: f64,
    /// Curve-fitting step length, in pixels. Larger is smoother and looser.
    pub segment_length: f64,
    /// Angle below which adjacent curves are spliced into one, in degrees.
    pub splice_threshold_deg: f64,
    /// Layer the traced outlines are placed on.
    ///
    /// Deliberately separate from the image's own layer: the image engraves and
    /// the outline cuts, which are different speeds and powers, and putting
    /// both on one layer would force the user to separate them by hand.
    pub layer: u8,
}

impl Default for TraceOptions {
    fn default() -> Self {
        Self {
            // Mid-grey. A scan of black ink on white paper sits far from this
            // in both directions, so it needs no adjustment for the common case.
            threshold: 128,
            invert: false,
            despeckle_px: 4,
            mode: TraceMode::default(),
            corner_threshold_deg: 60.0,
            segment_length: 4.0,
            splice_threshold_deg: 45.0,
            layer: 1,
        }
    }
}

impl TraceOptions {
    /// Clamp values that would make the tracer misbehave.
    ///
    /// These arrive from UI drag handles and saved projects, so they cannot be
    /// assumed sane. A zero or negative segment length makes the curve fitter
    /// iterate without converging.
    fn sanitized(&self) -> Self {
        let mut out = self.clone();
        out.corner_threshold_deg = out.corner_threshold_deg.clamp(0.0, 180.0);
        out.splice_threshold_deg = out.splice_threshold_deg.clamp(0.0, 180.0);
        out.segment_length = if out.segment_length.is_finite() {
            out.segment_length.clamp(0.5, 100.0)
        } else {
            4.0
        };
        out
    }
}

/// Iterations allowed to the curve fitter per boundary.
///
/// visioncortex's own default. Exposed as a constant rather than a setting
/// because it trades running time against a difference that is not visible in
/// a cut.
const MAX_FIT_ITERATIONS: usize = 10;

/// Trace a greyscale image into outlines placed within `area`.
///
/// Returns one [`BezPath`] per boundary — an outer contour or an interior hole.
/// Holes come back as separate paths rather than subpaths, which is what the
/// containment logic in `hburn-geom` expects to sort into a nesting tree.
///
/// Empty when the image is blank, entirely one tone, or every component was
/// smaller than the despeckle limit.
#[must_use]
pub fn trace_gray(gray: &GrayImage, area: Rect, options: &TraceOptions) -> Vec<BezPath> {
    let options = options.sanitized();

    if gray.is_empty() || area.width() <= 0.0 || area.height() <= 0.0 {
        return Vec::new();
    }

    let binary = to_binary(gray, options.threshold, options.invert);

    // `to_clusters(false)` uses 4-connectivity. Diagonal linking would join
    // shapes that touch only at a corner, which for artwork means two letters
    // becoming one contour that cannot be cut apart.
    let clusters = binary.to_clusters(false);

    let scale_x = area.width() / f64::from(gray.width);
    let scale_y = area.height() / f64::from(gray.height);

    let mut out = Vec::new();
    for cluster in clusters.iter() {
        if cluster.size() < options.despeckle_px {
            continue;
        }

        let compound = cluster.to_compound_path(
            match options.mode {
                TraceMode::Polygon => PathSimplifyMode::Polygon,
                TraceMode::Spline => PathSimplifyMode::Spline,
            },
            options.corner_threshold_deg.to_radians(),
            options.segment_length,
            MAX_FIT_ITERATIONS,
            options.splice_threshold_deg.to_radians(),
        );

        for element in compound.iter() {
            let path = match element {
                CompoundPathElement::PathI32(p) => from_points(
                    p.path.iter().map(|q| (f64::from(q.x), f64::from(q.y))),
                    area,
                    scale_x,
                    scale_y,
                ),
                CompoundPathElement::PathF64(p) => {
                    from_points(p.path.iter().map(|q| (q.x, q.y)), area, scale_x, scale_y)
                }
                CompoundPathElement::Spline(spline) => from_spline(spline, area, scale_x, scale_y),
            };
            if let Some(path) = path {
                out.push(path);
            }
        }
    }

    out
}

/// Threshold greyscale into ink and background.
fn to_binary(gray: &GrayImage, threshold: u8, invert: bool) -> BinaryImage {
    let mut binary = BinaryImage::new_w_h(gray.width as usize, gray.height as usize);

    for (i, &value) in gray.pixels.iter().enumerate() {
        // Dark is ink. `<=` so that a threshold of 0 still catches pure black,
        // which is what a user dragging the slider to its end expects.
        let ink = if invert {
            value > threshold
        } else {
            value <= threshold
        };
        if ink {
            binary.set_pixel_index(i, true);
        }
    }
    binary
}

/// Map a pixel-space point onto the bed.
fn to_bed(x: f64, y: f64, area: Rect, scale_x: f64, scale_y: f64) -> Point {
    // Image Y grows downward from the top edge; world Y grows upward.
    Point::new(area.x0 + x * scale_x, area.y1 - y * scale_y)
}

/// Build a closed polyline path, or `None` if there is not enough of one.
fn from_points(
    points: impl Iterator<Item = (f64, f64)>,
    area: Rect,
    scale_x: f64,
    scale_y: f64,
) -> Option<BezPath> {
    let mut path = BezPath::new();
    let mut started = false;
    let mut count = 0usize;

    for (x, y) in points {
        let p = to_bed(x, y, area, scale_x, scale_y);
        if started {
            path.line_to(p);
        } else {
            path.move_to(p);
            started = true;
        }
        count += 1;
    }

    // Two points enclose no area, so there is nothing to cut.
    if count < 3 {
        return None;
    }
    path.close_path();
    Some(path)
}

/// Build a path from fitted cubic curves.
fn from_spline(
    spline: &visioncortex::Spline,
    area: Rect,
    scale_x: f64,
    scale_y: f64,
) -> Option<BezPath> {
    let groups = spline.get_control_points();
    if groups.is_empty() {
        return None;
    }

    let map = |p: &PointF64| to_bed(p.x, p.y, area, scale_x, scale_y);
    let mut path = BezPath::new();
    let mut started = false;

    for group in groups {
        // Each group is one cubic: start, two controls, end.
        let [start, c1, c2, end] = group else {
            continue;
        };
        if !started {
            path.move_to(map(start));
            started = true;
        }
        path.curve_to(map(c1), map(c2), map(end));
    }

    if !started {
        return None;
    }
    path.close_path();
    Some(path)
}

/// Trace an image shape in the document, returning the outlines as shapes.
///
/// Deliberately does not touch the document. The caller decides how they are
/// added, which is what lets the UI put them on the undo stack as one edit —
/// tracing a detailed image can produce hundreds of contours, and undoing that
/// one contour at a time would be unusable.
///
/// # Errors
///
/// Returns [`ImportError::NoGeometry`] if `id` is not an image shape, or if
/// nothing survived thresholding and despeckling.
pub fn trace_shapes(
    doc: &Document,
    id: ShapeId,
    options: &TraceOptions,
) -> Result<Vec<Shape>, ImportError> {
    let shape = doc.get(id).ok_or(ImportError::NoGeometry)?;
    let (Some(image_id), Some(area)) = (shape.image_id(), shape.image_area()) else {
        return Err(ImportError::NoGeometry);
    };

    let data = doc.image(image_id).ok_or(ImportError::NoGeometry)?;
    let gray = GrayImage::new(data.width, data.height, data.pixels.clone())
        .ok_or(ImportError::NoGeometry)?;

    let paths = trace_gray(&gray, area, options);
    if paths.is_empty() {
        return Err(ImportError::NoGeometry);
    }

    let label = if shape.name.is_empty() {
        "trace".to_string()
    } else {
        format!("{} (traced)", shape.name)
    };

    Ok(paths
        .into_iter()
        .map(|path| {
            Shape::path(path)
                .with_layer(options.layer)
                .with_name(label.clone())
        })
        .collect())
}

/// Trace an image shape already in the document, adding the outlines beside it.
///
/// The image is left in place — tracing is additive, so the user can compare
/// the outlines against what they came from and retrace with a different
/// threshold without re-importing.
///
/// # Errors
///
/// Propagates the failures of [`trace_shapes`].
pub fn trace_image_shape(
    doc: &mut Document,
    id: ShapeId,
    options: &TraceOptions,
) -> Result<Vec<ShapeId>, ImportError> {
    let shapes = trace_shapes(doc, id, options)?;
    Ok(shapes.into_iter().map(|shape| doc.add(shape)).collect())
}

/// Import an image file directly as traced outlines, with no image shape kept.
///
/// # Errors
///
/// Propagates decode failures as [`ImportError::Image`], and returns
/// [`ImportError::NoGeometry`] when the image traced to nothing.
pub fn trace_raster(
    bytes: &[u8],
    name: &str,
    raster: &crate::RasterOptions,
    options: &TraceOptions,
) -> Result<Document, ImportError> {
    let mut doc = Document::new();
    let id = crate::add_image_to_document(&mut doc, bytes, name, raster)?;
    trace_image_shape(&mut doc, id, options)?;
    doc.remove(id);
    doc.prune_images();
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    // For `bounding_box`. Anonymous because `Shape` is already the document's
    // shape type here, and kurbo's trait is only needed for method resolution.
    use hburn_geom::Shape as _;

    /// A white image with a black rectangle in it, in pixel coordinates.
    fn with_black_rect(w: u32, h: u32, rect: (u32, u32, u32, u32)) -> GrayImage {
        let (x0, y0, x1, y1) = rect;
        let mut pixels = vec![255u8; (w * h) as usize];
        for y in y0..y1 {
            for x in x0..x1 {
                pixels[(y * w + x) as usize] = 0;
            }
        }
        GrayImage::new(w, h, pixels).expect("valid")
    }

    fn bed(w: f64, h: f64) -> Rect {
        Rect::new(0.0, 0.0, w, h)
    }

    #[test]
    fn a_solid_rectangle_traces_to_one_closed_contour() {
        let gray = with_black_rect(40, 40, (10, 10, 30, 30));
        let paths = trace_gray(
            &gray,
            bed(40.0, 40.0),
            &TraceOptions {
                mode: TraceMode::Polygon,
                ..Default::default()
            },
        );

        assert_eq!(paths.len(), 1, "one blob is one contour");
        assert!(
            paths[0].elements().len() >= 4,
            "a rectangle needs at least four elements"
        );
    }

    #[test]
    fn a_blank_image_traces_to_nothing() {
        let gray = GrayImage::new(16, 16, vec![255; 256]).expect("valid");
        assert!(trace_gray(&gray, bed(16.0, 16.0), &TraceOptions::default()).is_empty());
    }

    #[test]
    fn traced_geometry_lands_on_the_image_it_came_from() {
        // The whole point of the mapping: a shape covering pixels 10..30 of a
        // 40px image placed on a 40mm square must come back at 10..30mm. If
        // this drifts, the cut misses the engraving.
        let gray = with_black_rect(40, 40, (10, 10, 30, 30));
        let paths = trace_gray(
            &gray,
            bed(40.0, 40.0),
            &TraceOptions {
                mode: TraceMode::Polygon,
                ..Default::default()
            },
        );

        let bounds = paths[0].bounding_box();
        assert!((bounds.x0 - 10.0).abs() < 0.6, "x0 was {}", bounds.x0);
        assert!((bounds.x1 - 30.0).abs() < 0.6, "x1 was {}", bounds.x1);
        // Y is flipped: image rows 10..30 from the top of a 40mm square are
        // 10..30mm from the bottom too, but only because the rect is centred.
        assert!((bounds.y0 - 10.0).abs() < 0.6, "y0 was {}", bounds.y0);
        assert!((bounds.y1 - 30.0).abs() < 0.6, "y1 was {}", bounds.y1);
    }

    #[test]
    fn the_y_axis_is_flipped_not_merely_scaled() {
        // A bar across the TOP rows of the image must come back at the TOP of
        // the placement rect — high world Y. Getting this backwards is the
        // classic raster-to-vector bug and a centred fixture cannot catch it.
        let gray = with_black_rect(40, 40, (0, 0, 40, 8));
        let paths = trace_gray(
            &gray,
            bed(40.0, 40.0),
            &TraceOptions {
                mode: TraceMode::Polygon,
                ..Default::default()
            },
        );

        let bounds = paths[0].bounding_box();
        assert!(
            bounds.y1 > 39.0,
            "top image rows should map to the top of the bed rect, got {bounds:?}"
        );
        assert!(
            bounds.y0 > 30.0,
            "the bar should not extend to the bottom, got {bounds:?}"
        );
    }

    #[test]
    fn a_hole_is_traced_as_its_own_contour() {
        // A ring: black square with a white square punched out. Both the outer
        // boundary and the hole must be cut, or the middle never drops out.
        let mut gray = with_black_rect(60, 60, (10, 10, 50, 50));
        for y in 20..40 {
            for x in 20..40 {
                gray.pixels[(y * 60 + x) as usize] = 255;
            }
        }

        let paths = trace_gray(
            &gray,
            bed(60.0, 60.0),
            &TraceOptions {
                mode: TraceMode::Polygon,
                ..Default::default()
            },
        );

        assert_eq!(paths.len(), 2, "outer boundary plus the hole");
    }

    #[test]
    fn separate_blobs_become_separate_contours() {
        let mut gray = with_black_rect(60, 20, (2, 5, 12, 15));
        for y in 5..15 {
            for x in 40..50 {
                gray.pixels[(y * 60 + x) as usize] = 0;
            }
        }

        let paths = trace_gray(&gray, bed(60.0, 20.0), &TraceOptions::default());
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn specks_below_the_limit_are_dropped() {
        // One real shape and one 3x3 scanner speck. Polygon mode so the result
        // depends only on despeckling: curve fitting rejects very small blobs
        // on its own, which would mask the setting under test.
        let mut gray = with_black_rect(40, 40, (5, 5, 25, 25));
        for y in 34..37 {
            for x in 34..37 {
                gray.pixels[(y * 40 + x) as usize] = 0;
            }
        }

        let options = |despeckle_px| TraceOptions {
            despeckle_px,
            mode: TraceMode::Polygon,
            ..Default::default()
        };

        let kept = trace_gray(&gray, bed(40.0, 40.0), &options(16));
        assert_eq!(kept.len(), 1, "a 9-pixel speck should be dropped at 16");

        let all = trace_gray(&gray, bed(40.0, 40.0), &options(0));
        assert_eq!(all.len(), 2, "with despeckle off the speck is kept");
    }

    #[test]
    fn invert_traces_light_artwork_on_a_dark_ground() {
        // White square on black. Without invert this traces the background.
        let mut pixels = vec![0u8; 40 * 40];
        for y in 10..30 {
            for x in 10..30 {
                pixels[y * 40 + x] = 255;
            }
        }
        let gray = GrayImage::new(40, 40, pixels).expect("valid");

        let paths = trace_gray(
            &gray,
            bed(40.0, 40.0),
            &TraceOptions {
                invert: true,
                mode: TraceMode::Polygon,
                ..Default::default()
            },
        );

        assert_eq!(paths.len(), 1);
        let bounds = paths[0].bounding_box();
        assert!((bounds.x0 - 10.0).abs() < 0.6, "got {bounds:?}");
        assert!((bounds.x1 - 30.0).abs() < 0.6, "got {bounds:?}");
    }

    #[test]
    fn spline_mode_produces_curves_rather_than_only_lines() {
        // A disc, which is where polygon output is visibly wrong.
        let mut pixels = vec![255u8; 60 * 60];
        for y in 0..60i32 {
            for x in 0..60i32 {
                if (x - 30).pow(2) + (y - 30).pow(2) < 20 * 20 {
                    pixels[(y * 60 + x) as usize] = 0;
                }
            }
        }
        let gray = GrayImage::new(60, 60, pixels).expect("valid");

        let paths = trace_gray(
            &gray,
            bed(60.0, 60.0),
            &TraceOptions {
                mode: TraceMode::Spline,
                ..Default::default()
            },
        );

        assert!(!paths.is_empty());
        let curves = paths[0]
            .elements()
            .iter()
            .filter(|e| matches!(e, hburn_geom::PathEl::CurveTo(..)))
            .count();
        assert!(curves > 0, "spline mode should emit cubic segments");
    }

    #[test]
    fn traced_geometry_is_cuttable_end_to_end() {
        // Guards the seam between tracing and the rest of the pipeline. Curves
        // that look right on the canvas are still worthless if they flatten to
        // nothing at machine tolerance, and that failure is invisible until a
        // job generates an empty program.
        let gray = with_black_rect(60, 60, (10, 10, 50, 50));
        let data = hburn_doc::ImageData::new(60, 60, gray.pixels.clone(), "logo.png".into())
            .expect("valid");
        let mut doc = Document::new();
        let id = doc.add_image(data, bed(60.0, 60.0));

        let added = trace_image_shape(&mut doc, id, &TraceOptions::default()).expect("traces");
        for shape in &added {
            doc.layer_mut(doc.get(*shape).expect("shape").layer)
                .expect("layer")
                .output = true;
        }

        let contours: usize = added
            .iter()
            .map(|id| {
                let path = doc.get(*id).expect("shape").world_path();
                hburn_geom::flatten_bezpath(&path, hburn_geom::MACHINE_TOLERANCE_MM).len()
            })
            .sum();

        assert!(contours > 0, "nothing flattened to a cuttable contour");
        assert!(!doc.exceeds_bed(), "traced outlines landed off the bed");
    }

    #[test]
    fn tracing_a_shape_adds_outlines_and_keeps_the_image() {
        let gray = with_black_rect(40, 40, (10, 10, 30, 30));
        let data =
            hburn_doc::ImageData::new(gray.width, gray.height, gray.pixels, "logo.png".into())
                .expect("valid");

        let mut doc = Document::new();
        let id = doc.add_image(data, bed(40.0, 40.0));

        let added = trace_image_shape(&mut doc, id, &TraceOptions::default()).expect("traces");

        assert_eq!(added.len(), 1);
        assert_eq!(doc.len(), 2, "the image is kept alongside the outline");
        assert!(doc.get(id).expect("image still there").is_image());
        assert_eq!(
            doc.get(added[0]).expect("outline").name,
            "logo.png (traced)"
        );
    }

    #[test]
    fn outlines_go_on_their_own_layer() {
        // The image engraves and the outline cuts; same layer would mean one
        // set of speed and power for both.
        let gray = with_black_rect(40, 40, (10, 10, 30, 30));
        let data = hburn_doc::ImageData::new(gray.width, gray.height, gray.pixels, "a".into())
            .expect("valid");
        let mut doc = Document::new();
        let id = doc.add_image(data, bed(40.0, 40.0));

        let added = trace_image_shape(
            &mut doc,
            id,
            &TraceOptions {
                layer: 3,
                ..Default::default()
            },
        )
        .expect("traces");

        assert_eq!(doc.get(added[0]).expect("shape").layer, 3);
    }

    #[test]
    fn tracing_a_blank_image_is_an_error_not_an_empty_success() {
        // Silently adding nothing looks like the button is broken.
        let data =
            hburn_doc::ImageData::new(16, 16, vec![255; 256], "blank.png".into()).expect("valid");
        let mut doc = Document::new();
        let id = doc.add_image(data, bed(16.0, 16.0));

        assert!(matches!(
            trace_image_shape(&mut doc, id, &TraceOptions::default()),
            Err(ImportError::NoGeometry)
        ));
    }

    #[test]
    fn tracing_a_non_image_shape_is_rejected() {
        let mut doc = Document::new();
        let id = doc.add(Shape::path(BezPath::new()));
        assert!(matches!(
            trace_image_shape(&mut doc, id, &TraceOptions::default()),
            Err(ImportError::NoGeometry)
        ));
    }

    #[test]
    fn degenerate_options_do_not_hang_the_fitter() {
        let gray = with_black_rect(40, 40, (5, 5, 35, 35));
        let paths = trace_gray(
            &gray,
            bed(40.0, 40.0),
            &TraceOptions {
                segment_length: 0.0,
                corner_threshold_deg: -100.0,
                splice_threshold_deg: f64::NAN,
                ..Default::default()
            },
        );
        assert!(!paths.is_empty(), "clamped options should still trace");
    }

    #[test]
    fn a_zero_sized_placement_traces_to_nothing() {
        let gray = with_black_rect(40, 40, (10, 10, 30, 30));
        assert!(
            trace_gray(
                &gray,
                Rect::new(0.0, 0.0, 0.0, 0.0),
                &TraceOptions::default()
            )
            .is_empty()
        );
    }
}
