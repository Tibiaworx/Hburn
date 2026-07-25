//! Building canvas geometry from a document and from a toolpath.

use crate::LineBatch;
use hburn_doc::Document;
use hburn_geom::{MACHINE_TOLERANCE_MM, Point, Rect, flatten_bezpath, render_tolerance};
use hburn_toolpath::{Op, Toolpath};

/// Colour for travel moves: thin, red, unmistakably not a cut.
pub const TRAVEL_COLOR: [f32; 4] = [0.85, 0.25, 0.25, 0.55];

/// Colour for the simulated head position marker.
pub const HEAD_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 0.9];

/// Append every visible shape in the document, coloured by its layer.
///
/// Flattening uses the *render* tolerance derived from the current zoom, not
/// the machine tolerance: at 10% zoom a curve needs a fraction of the segments,
/// and using the machine tolerance here would tessellate detail the display
/// cannot resolve.
pub fn build_document(batch: &mut LineBatch, doc: &Document, px_per_mm: f64) {
    let tolerance = render_tolerance(px_per_mm);

    for (_, shape) in doc.iter() {
        if !shape.visible {
            continue;
        }
        let Some(layer) = doc.layer(shape.layer) else {
            continue;
        };
        if !layer.visible {
            continue;
        }

        // Dim layers that will not be sent to the machine, so what is armed to
        // cut is obvious at a glance.
        let mut color = layer.color;
        if !layer.should_output() {
            color[3] *= 0.35;
        }

        for poly in flatten_bezpath(&shape.world_path(), tolerance) {
            batch.polyline(&poly, color);
        }
    }
}

/// Append a toolpath: cuts in their layer colour, travels in red.
///
/// `up_to` limits how much of the path is drawn, which drives the preview
/// scrubber. `None` draws all of it.
pub fn build_toolpath(
    batch: &mut LineBatch,
    toolpath: &Toolpath,
    doc: &Document,
    up_to: Option<usize>,
    show_travels: bool,
) -> Option<Point> {
    let limit = up_to.unwrap_or(toolpath.ops.len()).min(toolpath.ops.len());
    let mut head = Point::new(0.0, 0.0);
    let mut color = [0.9, 0.9, 0.9, 1.0];

    for op in toolpath.ops.iter().take(limit) {
        match op {
            Op::LayerMark { layer, .. } => {
                if let Some(l) = doc.layer(*layer) {
                    color = l.color;
                    // Cut lines must read clearly against the bed even when the
                    // layer colour is near-black, which layer 0 is by default.
                    if color[0] + color[1] + color[2] < 0.4 {
                        color = [0.30, 0.65, 1.0, 1.0];
                    }
                }
            }
            Op::Rapid { to } => {
                if show_travels {
                    batch.line(head, *to, TRAVEL_COLOR);
                }
                head = *to;
            }
            Op::Cut { to, .. } => {
                batch.line(head, *to, color);
                head = *to;
            }
            Op::Arc { to, .. } => {
                // Arcs are flattened upstream today; drawn as a chord if one
                // ever reaches here so nothing silently disappears.
                batch.line(head, *to, color);
                head = *to;
            }
            Op::SetLaser { .. } | Op::Dwell { .. } | Op::ZMove { .. } | Op::AirAssist { .. } => {}
        }
    }

    (limit > 0).then_some(head)
}

/// Colour for the selection box and its handles.
pub const SELECTION_COLOR: [f32; 4] = [0.20, 0.60, 1.00, 0.95];

/// Colour for the rubber-band rectangle.
pub const BAND_COLOR: [f32; 4] = [0.20, 0.60, 1.00, 0.55];

/// Half-width of a transform handle, in screen pixels.
const HANDLE_HALF_PX: f64 = 4.0;

/// Draw the selection box, its eight scale handles and the rotate handle.
///
/// Handles are sized in *screen* pixels rather than millimetres, so they stay
/// grabbable at any zoom instead of vanishing when you zoom out or swallowing
/// the shape when you zoom in.
pub fn build_selection(
    batch: &mut LineBatch,
    bounds: Rect,
    px_per_mm: f64,
    rotate_offset_px: f64,
    handle_positions: &[Point],
) {
    if px_per_mm <= 0.0 {
        return;
    }
    batch.rect(bounds, SELECTION_COLOR);

    // A stem joining the rotate handle to the box, so it reads as attached
    // rather than as a stray dot floating above the selection.
    let offset = rotate_offset_px / px_per_mm;
    let top = Point::new(bounds.center().x, bounds.y1);
    batch.line(top, Point::new(top.x, top.y + offset), SELECTION_COLOR);

    let half = HANDLE_HALF_PX / px_per_mm;
    for p in handle_positions {
        batch.rect(
            Rect::new(p.x - half, p.y - half, p.x + half, p.y + half),
            SELECTION_COLOR,
        );
    }
}

/// Draw the rubber-band selection rectangle.
pub fn build_band(batch: &mut LineBatch, rect: Rect) {
    batch.rect(rect, BAND_COLOR);
}

/// Colour for snap guides.
///
/// Deliberately not the selection blue: a guide is a transient hint about
/// something the shape has latched onto, not part of the selection itself.
pub const GUIDE_COLOR: [f32; 4] = [1.00, 0.35, 0.75, 0.80];

/// Draw the alignment guides for a drag that has latched onto a target.
///
/// Without these a snap is indistinguishable from a jerky mouse — the user
/// needs to see *why* the shape stopped where it did.
pub fn build_guides(batch: &mut LineBatch, guides: &[(Point, Point)]) {
    for &(from, to) in guides {
        batch.line(from, to, GUIDE_COLOR);
    }
}

/// Half-width of the move marker, in screen pixels.
///
/// Larger than a scale handle: it is the control reached for most often, and
/// the whole point of it is being an easy target.
const MOVE_MARKER_HALF_PX: f64 = 9.0;

/// Draw the move marker at the selection's centre.
///
/// A crosshair inside a box, so it reads as "drag from here" and cannot be
/// mistaken for one of the square scale handles.
pub fn build_move_marker(batch: &mut LineBatch, at: Point, px_per_mm: f64) {
    if px_per_mm <= 0.0 {
        return;
    }
    let half = MOVE_MARKER_HALF_PX / px_per_mm;
    batch.rect(
        Rect::new(at.x - half, at.y - half, at.x + half, at.y + half),
        SELECTION_COLOR,
    );
    // Arms stop short of the box so the shape reads as a crosshair rather than
    // as a divided square.
    batch.cross(at, half * 0.6, SELECTION_COLOR);
}

/// Append a crosshair marking the simulated head position.
pub fn build_head_marker(batch: &mut LineBatch, at: Point, px_per_mm: f64) {
    // Sized in screen pixels so it stays visible at any zoom.
    let arm = 8.0 / px_per_mm.max(f64::EPSILON);
    batch.cross(at, arm, HEAD_COLOR);
}

/// Append a dashed rectangle showing where the job will run.
///
/// Shown before starting a job so the operator can confirm the work is where
/// they think it is — the software equivalent of framing.
pub fn build_job_bounds(batch: &mut LineBatch, toolpath: &Toolpath, color: [f32; 4]) {
    let Some(bounds) = toolpath.bounds() else {
        return;
    };
    // Degenerate bounds (a single point job) would render as nothing.
    if bounds.width() < MACHINE_TOLERANCE_MM || bounds.height() < MACHINE_TOLERANCE_MM {
        return;
    }
    batch.rect(bounds, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::Shape;
    use hburn_geom::Shape as _;
    use hburn_toolpath::{GenerateOptions, generate};

    fn doc_with_square() -> Document {
        let mut doc = Document::new();
        doc.add(Shape::path(
            Rect::new(10.0, 10.0, 30.0, 30.0).to_path(MACHINE_TOLERANCE_MM),
        ));
        doc.layer_mut(0).expect("layer 0").output = true;
        doc
    }

    #[test]
    fn document_geometry_is_emitted() {
        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc_with_square(), 4.0);
        assert_eq!(batch.len(), 8, "4 sides of a square");
    }

    #[test]
    fn hidden_shapes_and_layers_are_not_drawn() {
        let mut doc = doc_with_square();
        let id = doc.order[0];
        doc.get_mut(id).expect("shape").visible = false;

        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc, 4.0);
        assert!(batch.is_empty());

        doc.get_mut(id).expect("shape").visible = true;
        doc.layer_mut(0).expect("layer").visible = false;
        batch.clear();
        build_document(&mut batch, &doc, 4.0);
        assert!(batch.is_empty());
    }

    #[test]
    fn non_output_layers_are_dimmed_not_hidden() {
        // The user still needs to see the geometry; they need to be able to
        // tell at a glance that it will not be cut.
        let mut doc = doc_with_square();
        doc.layer_mut(0).expect("layer").output = false;

        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc, 4.0);
        assert_eq!(batch.len(), 8, "geometry should still be visible");
        assert!(batch.vertices[0].color[3] < 1.0, "should be dimmed");
    }

    #[test]
    fn zoom_controls_how_finely_curves_are_drawn() {
        let mut doc = Document::new();
        doc.add(Shape::path(
            hburn_geom::Circle::new(Point::new(50.0, 50.0), 25.0).to_path(MACHINE_TOLERANCE_MM),
        ));
        doc.layer_mut(0).expect("layer 0").output = true;

        let mut zoomed_out = LineBatch::new();
        build_document(&mut zoomed_out, &doc, 0.3);
        let mut zoomed_in = LineBatch::new();
        build_document(&mut zoomed_in, &doc, 60.0);

        assert!(
            zoomed_in.len() > zoomed_out.len(),
            "in {} vs out {}",
            zoomed_in.len(),
            zoomed_out.len()
        );
    }

    #[test]
    fn toolpath_separates_cuts_from_travels_by_colour() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut batch = LineBatch::new();
        build_toolpath(&mut batch, &tp, &doc, None, true);

        let travels = batch
            .vertices
            .chunks_exact(2)
            .filter(|s| s[0].color == TRAVEL_COLOR)
            .count();
        let cuts = batch
            .vertices
            .chunks_exact(2)
            .filter(|s| s[0].color != TRAVEL_COLOR)
            .count();

        assert!(travels > 0, "no travel moves drawn");
        assert_eq!(cuts, 4, "square should be 4 cut segments");
    }

    #[test]
    fn travels_can_be_hidden() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut batch = LineBatch::new();
        build_toolpath(&mut batch, &tp, &doc, None, false);
        assert!(
            batch
                .vertices
                .chunks_exact(2)
                .all(|s| s[0].color != TRAVEL_COLOR)
        );
    }

    #[test]
    fn scrubbing_draws_a_prefix_of_the_path() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut full = LineBatch::new();
        build_toolpath(&mut full, &tp, &doc, None, true);
        let mut partial = LineBatch::new();
        build_toolpath(&mut partial, &tp, &doc, Some(tp.ops.len() / 2), true);

        assert!(partial.len() < full.len());
        assert!(!partial.is_empty());
    }

    #[test]
    fn scrubbing_returns_the_simulated_head_position() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let head =
            build_toolpath(&mut LineBatch::new(), &tp, &doc, None, true).expect("head position");
        // The square closes, so the head ends where cutting began.
        assert!(
            (head.x - 10.0).abs() < 1e-6 || (head.x - 30.0).abs() < 1e-6,
            "head at {head:?}"
        );
    }

    #[test]
    fn dark_layer_colours_are_lifted_so_cuts_stay_visible() {
        // Layer 0 is black by default, which would vanish against the bed.
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut batch = LineBatch::new();
        build_toolpath(&mut batch, &tp, &doc, None, false);
        let c = batch.vertices[0].color;
        assert!(
            c[0] + c[1] + c[2] > 0.4,
            "cut colour {c:?} is too dark to see"
        );
    }

    #[test]
    fn job_bounds_are_drawn_for_framing() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut batch = LineBatch::new();
        build_job_bounds(&mut batch, &tp, [1.0, 1.0, 0.0, 1.0]);
        assert_eq!(batch.len(), 8);
    }

    #[test]
    fn an_empty_toolpath_draws_nothing_and_does_not_panic() {
        let doc = Document::new();
        let tp = Toolpath::new();
        let mut batch = LineBatch::new();
        assert_eq!(build_toolpath(&mut batch, &tp, &doc, None, true), None);
        build_job_bounds(&mut batch, &tp, [1.0, 1.0, 0.0, 1.0]);
        assert!(batch.is_empty());
    }
}
