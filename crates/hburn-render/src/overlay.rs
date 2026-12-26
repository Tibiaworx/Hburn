//! Building canvas geometry from a document and from a toolpath.

use crate::LineBatch;
use hburn_doc::Document;
use hburn_geom::{MACHINE_TOLERANCE_MM, Point, Rect, flatten_bezpath, render_tolerance};
use hburn_toolpath::{Op, Toolpath};

/// Colour for travel moves: thin, red, unmistakably not a cut.
pub const TRAVEL_COLOR: [f32; 4] = [0.69, 0.05, 0.05, 0.55];

/// Colour of moves made at cutting speed with the laser off: the run-up at each
/// end of a scan line, and the blank stretches between burns.
///
/// Fainter than a rapid, because there is one at both ends of every line and at
/// full strength they would bury the engraving they surround.
pub const LEAD_COLOR: [f32; 4] = [0.69, 0.05, 0.05, 0.20];

/// Colour for the simulated head position marker.
pub const HEAD_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 0.9];

/// Opacity of a layer that will not be sent to the machine.
///
/// Faint enough to tell from one that will, and no fainter: a freshly imported
/// drawing is on such a layer, and at a third opacity a black one could not be
/// found on the bed at all.
const IDLE_LAYER_ALPHA: f32 = 0.7;

/// Smallest luminance gap between a drawn colour and the background.
///
/// Below this the line is technically drawn and practically invisible.
const MIN_CONTRAST: f32 = 0.19;

/// Perceived brightness of a linear RGB colour.
fn luminance(c: [f32; 4]) -> f32 {
    0.2126f32.mul_add(c[0], 0.7152f32.mul_add(c[1], 0.0722 * c[2]))
}

/// Nudge a colour until it can be seen against `background`, keeping its hue.
///
/// The alternative — swapping an unreadable colour for a fixed readable one —
/// makes the layer colour picker a liar: choose black, get blue. Mixing toward
/// white or away from it keeps the colour recognisably the one that was picked,
/// and because luminance is linear in the mix the amount needed is exact rather
/// than iterated.
#[must_use]
pub fn legible(color: [f32; 4], background: [f32; 4]) -> [f32; 4] {
    let backdrop = luminance(background);
    let l = luminance(color);
    if (l - backdrop).abs() >= MIN_CONTRAST {
        return color;
    }

    // Move away from the background, not toward a fixed end: on a mid-grey
    // backdrop either direction may be the one with room.
    let (target, toward_white) = if backdrop < 0.5 {
        (backdrop + MIN_CONTRAST, true)
    } else {
        (backdrop - MIN_CONTRAST, false)
    };

    let t = if toward_white {
        if l >= 1.0 {
            return color;
        }
        ((target - l) / (1.0 - l)).clamp(0.0, 1.0)
    } else {
        if l <= 0.0 {
            return color;
        }
        (1.0 - target / l).clamp(0.0, 1.0)
    };

    let mix = |c: f32| {
        if toward_white {
            (1.0 - c).mul_add(t, c)
        } else {
            c * (1.0 - t)
        }
    };
    [mix(color[0]), mix(color[1]), mix(color[2]), color[3]]
}

/// Append every visible shape in the document, coloured by its layer.
///
/// Flattening uses the *render* tolerance derived from the current zoom, not
/// the machine tolerance: at 10% zoom a curve needs a fraction of the segments,
/// and using the machine tolerance here would tessellate detail the display
/// cannot resolve.
pub fn build_document(
    batch: &mut LineBatch,
    doc: &Document,
    px_per_mm: f64,
    theme: &crate::CanvasTheme,
) {
    let tolerance = render_tolerance(px_per_mm);

    // Contours of filled layers, gathered as we go. Fill has to be computed per
    // *layer* rather than per shape: a letter O is an outer contour and an inner
    // one, and filling each on its own would fill in the hole.
    let mut filled: std::collections::BTreeMap<u8, Vec<hburn_geom::Polyline>> =
        std::collections::BTreeMap::new();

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
        let mut color = legible(layer.color, theme.background);
        if !layer.should_output() {
            color[3] *= IDLE_LAYER_ALPHA;
        }

        let contours = flatten_bezpath(&shape.world_path(), tolerance);
        for poly in &contours {
            batch.polyline(poly, color);
        }

        // Images already draw as textures; hatching them would say nothing the
        // picture does not.
        if matches!(
            layer.settings.mode,
            hburn_doc::LayerMode::Fill | hburn_doc::LayerMode::FillAndLine
        ) && !shape.is_image()
        {
            // Moved, not cloned: this runs for every filled shape every frame.
            filled.entry(shape.layer).or_default().extend(contours);
        }
    }

    for (index, contours) in filled {
        let Some(layer) = doc.layer(index) else {
            continue;
        };
        build_fill_hint(batch, &contours, layer, px_per_mm, theme);
    }
}

/// Shortest on-screen gap between hatch lines, in pixels.
///
/// Below this the hatch stops reading as separate lines and turns into a solid
/// wash — which would hide the outline it is meant to sit behind.
const HATCH_MIN_PX: f64 = 7.0;

/// Ceiling on hatch lines drawn for one layer.
///
/// A 300mm fill at a 0.1mm interval is 3000 lines *per layer*, rebuilt every
/// frame. The interval is coarsened until the count fits rather than the list
/// being truncated, because a half-drawn hatch would read as a half-filled
/// shape.
const MAX_HATCH_LINES: f64 = 600.0;

/// Draw a sparse hatch inside filled shapes, so Fill does not look like Line.
///
/// Deliberately *not* the real scan lines: at a 0.1mm interval those are far too
/// dense to draw or to see. This is an indication that the area will be swept,
/// drawn at the layer's fill angle so the direction and cross-hatching are
/// visible too. Zoom in far enough and the hint converges on the real spacing,
/// because the interval only ever coarsens.
fn build_fill_hint(
    batch: &mut LineBatch,
    contours: &[hburn_geom::Polyline],
    layer: &hburn_doc::Layer,
    px_per_mm: f64,
    theme: &crate::CanvasTheme,
) {
    if contours.is_empty() || px_per_mm <= 0.0 {
        return;
    }

    let settings = &layer.settings;
    let mut interval = settings.interval.max(HATCH_MIN_PX / px_per_mm);

    // Coarsen further if the shape is large enough that even that many lines
    // would swamp the frame.
    if let Some(extent) = contours_extent(contours) {
        let lines = extent / interval;
        if lines > MAX_HATCH_LINES {
            interval = extent / MAX_HATCH_LINES;
        }
    }

    let options = hburn_toolpath::FillOptions {
        interval,
        angle: settings.fill_angle,
        // No overscan: lead-ins are a machine concern, and drawing them here
        // would show the hatch spilling outside the shape.
        overscan: 0.0,
        bidirectional: settings.bidirectional,
        cross_hatch: settings.cross_hatch,
    };

    let mut color = legible(layer.color, theme.background);
    // Behind the outline rather than competing with it: the hatch says "this
    // area gets swept", the outline still says where the shape is.
    color[3] *= if layer.should_output() { 0.40 } else { 0.15 };

    for span in hburn_toolpath::generate_fill(contours, &options) {
        batch.line(span.start, span.end, color);
    }
}

/// Longest side of the contours' bounding box, or `None` if there is nothing.
fn contours_extent(contours: &[hburn_geom::Polyline]) -> Option<f64> {
    let mut bounds: Option<Rect> = None;
    for contour in contours {
        for p in &contour.points {
            let point = Rect::new(p.x, p.y, p.x, p.y);
            bounds = Some(bounds.map_or(point, |b: Rect| b.union(point)));
        }
    }
    bounds.map(|b| b.width().max(b.height()))
}

/// Colour for the job origin marker.
pub const ORIGIN_COLOR: [f32; 4] = [0.03, 0.79, 0.13, 0.95];

/// Half-size of the job origin marker, in screen pixels.
const ORIGIN_MARKER_PX: f64 = 11.0;

/// Mark the point of the job that will sit on the machine's zero.
///
/// Drawn as a crosshair in a circle — a datum, deliberately unlike the square
/// selection handles and the crosshair-in-a-box move marker. Without it the
/// anchor setting is invisible until the job runs somewhere unexpected.
pub fn build_origin_marker(batch: &mut LineBatch, at: Point, px_per_mm: f64) {
    if px_per_mm <= 0.0 {
        return;
    }
    let half = ORIGIN_MARKER_PX / px_per_mm;
    batch.circle(at, half * 0.6, 24, ORIGIN_COLOR);
    // Arms reach past the circle, so the exact point is readable even where the
    // marker sits on top of artwork.
    batch.line(
        Point::new(at.x - half, at.y),
        Point::new(at.x + half, at.y),
        ORIGIN_COLOR,
    );
    batch.line(
        Point::new(at.x, at.y - half),
        Point::new(at.x, at.y + half),
        ORIGIN_COLOR,
    );
}

/// Append a toolpath: cuts in their layer colour, travels in red.
///
/// `up_to` limits how much of the path is drawn, which drives the preview
/// scrubber. `None` draws all of it.
/// Draw a generated job, returning the simulated head position.
///
/// `start` is where the head sits before the first move, when that is known.
/// In the relative origin modes it is the job's anchor: the operator zeroed
/// there, so the machine genuinely begins from it. In absolute mode it is
/// `None` — the head is wherever it was left.
///
/// This used to assume the bed's corner unconditionally and draw a long travel
/// in from it, which read as the job starting from the bottom-left however the
/// origin was configured. A guessed travel is worse than no travel: it is the
/// one line on the canvas that does not correspond to anything the machine
/// will do.
pub fn build_toolpath(
    batch: &mut LineBatch,
    toolpath: &Toolpath,
    doc: &Document,
    up_to: Option<usize>,
    show_travels: bool,
    theme: &crate::CanvasTheme,
    // Where the head sits before the first move, if that is known. See the
    // note on this function.
    start: Option<Point>,
) -> Option<Point> {
    let limit = up_to.unwrap_or(toolpath.ops.len()).min(toolpath.ops.len());
    // Where the head is before the job's first move. `None` means unknown, and
    // the leading travel is then not drawn at all rather than invented.
    let mut head = start;
    let mut color = [0.9, 0.9, 0.9, 1.0];
    // Held back until every travel is down, so burns are always on top. In job
    // order, the run-ups to each letter's scan lines would bury the lettering.
    let mut burns: Vec<(Point, Point, [f32; 4])> = Vec::new();

    for op in toolpath.ops.iter().take(limit) {
        match op {
            Op::LayerMark { layer, .. } => {
                if let Some(l) = doc.layer(*layer) {
                    color = legible(l.color, theme.background);
                }
            }
            Op::Rapid { to } => {
                if let Some(from) = head
                    && show_travels
                {
                    batch.line(from, *to, TRAVEL_COLOR);
                }
                head = Some(*to);
            }
            Op::Cut { to, .. } => {
                // Not every cut move burns. Drawn alike, the gap between two
                // engraved shapes looks burned straight across.
                if let Some(from) = head {
                    if op.is_burning() {
                        burns.push((from, *to, color));
                    } else if show_travels {
                        batch.line(from, *to, LEAD_COLOR);
                    }
                }
                head = Some(*to);
            }
            Op::Arc { to, .. } => {
                // Arcs are flattened upstream today; drawn as a chord if one
                // ever reaches here so nothing silently disappears.
                if let Some(from) = head {
                    burns.push((from, *to, color));
                }
                head = Some(*to);
            }
            Op::SetLaser { .. } | Op::Dwell { .. } | Op::ZMove { .. } | Op::AirAssist { .. } => {}
        }
    }

    for (from, to, color) in burns {
        batch.line(from, to, color);
    }

    (limit > 0).then_some(head).flatten()
}

/// Colour for the selection box and its handles.
pub const SELECTION_COLOR: [f32; 4] = [0.03, 0.32, 1.00, 0.95];

/// Colour for the rubber-band rectangle.
pub const BAND_COLOR: [f32; 4] = [0.03, 0.32, 1.00, 0.55];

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
pub const GUIDE_COLOR: [f32; 4] = [1.00, 0.10, 0.52, 0.80];

/// Geometry a dialog is proposing but has not added to the document.
///
/// Amber rather than the selection blue, because this is not selected and not
/// yet real — mistaking a proposal for something already in the document is
/// how a trace gets added twice.
pub const GHOST_COLOR: [f32; 4] = [1.00, 0.45, 0.03, 0.90];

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
    use crate::CanvasTheme;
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
        build_document(&mut batch, &doc_with_square(), 4.0, &CanvasTheme::dark());
        assert_eq!(batch.len(), 8, "4 sides of a square");
    }

    #[test]
    fn moves_with_the_laser_off_are_not_drawn_as_burns() {
        // Two engraved squares on one scan line, run up to, crossed between and
        // run out of at zero power.
        let at = |x: f64| Point::new(x, 5.0);
        let cut = |x: f64, power: f64| Op::Cut {
            to: at(x),
            feed: 1000.0,
            power,
        };
        let mut toolpath = Toolpath::new();
        for op in [
            Op::LayerMark {
                layer: 0,
                name: String::new(),
            },
            Op::Rapid { to: at(8.0) },
            cut(10.0, 0.0),
            cut(20.0, 0.5),
            cut(30.0, 0.0),
            cut(40.0, 0.5),
            cut(42.0, 0.0),
        ] {
            toolpath.push(op);
        }

        let draw = |travels: bool| {
            let mut batch = LineBatch::new();
            let head = build_toolpath(
                &mut batch,
                &toolpath,
                &Document::new(),
                None,
                travels,
                &CanvasTheme::dark(),
                None,
            );
            assert_eq!(head, Some(at(42.0)), "head position must not depend on it");
            batch
        };

        let burns: Vec<f32> = draw(false).vertices.iter().map(|v| v.position[0]).collect();
        assert_eq!(burns, [10.0, 20.0, 30.0, 40.0], "only the squares burn");

        let with_travels = draw(true);
        let leads = with_travels
            .vertices
            .iter()
            .filter(|v| v.color == LEAD_COLOR)
            .count();
        assert_eq!(leads, 3 * 2, "run-up, gap and run-out");
        assert!(
            with_travels.vertices[..leads]
                .iter()
                .all(|v| v.color == LEAD_COLOR),
            "burns must be drawn over travel"
        );
    }

    #[test]
    fn hidden_shapes_and_layers_are_not_drawn() {
        let mut doc = doc_with_square();
        let id = doc.order[0];
        doc.get_mut(id).expect("shape").visible = false;

        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc, 4.0, &CanvasTheme::dark());
        assert!(batch.is_empty());

        doc.get_mut(id).expect("shape").visible = true;
        doc.layer_mut(0).expect("layer").visible = false;
        batch.clear();
        build_document(&mut batch, &doc, 4.0, &CanvasTheme::dark());
        assert!(batch.is_empty());
    }

    #[test]
    fn non_output_layers_are_dimmed_not_hidden() {
        // The user still needs to see the geometry; they need to be able to
        // tell at a glance that it will not be cut.
        let mut doc = doc_with_square();
        doc.layer_mut(0).expect("layer").output = false;

        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc, 4.0, &CanvasTheme::dark());
        assert_eq!(batch.len(), 8, "geometry should still be visible");
        assert!(batch.vertices[0].color[3] < 1.0, "should be dimmed");
    }

    /// Set a layer's mode, so a test can compare Line against Fill.
    fn set_mode(doc: &mut Document, index: u8, mode: hburn_doc::LayerMode) {
        doc.layer_mut(index).expect("layer").settings.mode = mode;
    }

    #[test]
    fn a_filled_layer_is_hatched_and_a_line_layer_is_not() {
        // The whole point: Fill and Line must not look identical on the canvas.
        let mut doc = doc_with_square();

        let mut line = LineBatch::new();
        build_document(&mut line, &doc, 4.0, &CanvasTheme::dark());

        set_mode(&mut doc, 0, hburn_doc::LayerMode::Fill);
        let mut fill = LineBatch::new();
        build_document(&mut fill, &doc, 4.0, &CanvasTheme::dark());

        assert!(
            fill.len() > line.len(),
            "fill drew {} vertices, line drew {}",
            fill.len(),
            line.len()
        );
    }

    #[test]
    fn fill_and_line_is_hatched_too() {
        let mut doc = doc_with_square();
        let mut line = LineBatch::new();
        build_document(&mut line, &doc, 4.0, &CanvasTheme::dark());

        set_mode(&mut doc, 0, hburn_doc::LayerMode::FillAndLine);
        let mut fill = LineBatch::new();
        build_document(&mut fill, &doc, 4.0, &CanvasTheme::dark());

        assert!(fill.len() > line.len());
    }

    #[test]
    fn a_hole_is_not_hatched() {
        // The reason the hatch is computed per layer rather than per shape. A
        // letter O is two contours; filling each on its own fills in the hole,
        // and the preview would then be lying about what gets burned.
        let mut doc = Document::new();
        doc.add(Shape::path(
            hburn_geom::Circle::new(Point::new(50.0, 50.0), 20.0).to_path(MACHINE_TOLERANCE_MM),
        ));
        doc.add(Shape::path(
            hburn_geom::Circle::new(Point::new(50.0, 50.0), 10.0).to_path(MACHINE_TOLERANCE_MM),
        ));
        doc.layer_mut(0).expect("layer 0").output = true;
        set_mode(&mut doc, 0, hburn_doc::LayerMode::Fill);

        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc, 4.0, &CanvasTheme::dark());

        // Scan the row through the centre: any hatch segment crossing the
        // middle of the hole means the hole got filled.
        let crossing_the_hole = batch
            .vertices
            .chunks_exact(2)
            .filter(|pair| {
                let (a, b) = (pair[0].position, pair[1].position);
                // Horizontal segments only — the outline's own verticals are
                // not hatch.
                (a[1] - b[1]).abs() < 0.01
                    && (a[1] - 50.0).abs() < 2.0
                    && a[0].min(b[0]) < 48.0
                    && a[0].max(b[0]) > 52.0
            })
            .count();

        assert_eq!(crossing_the_hole, 0, "hatched straight through the hole");
    }

    #[test]
    fn the_hatch_stays_bounded_when_zoomed_out() {
        // A 0.1mm interval over 300mm is 3000 lines per layer, every frame.
        let mut doc = Document::new();
        doc.add(Shape::path(
            Rect::new(0.0, 0.0, 300.0, 300.0).to_path(MACHINE_TOLERANCE_MM),
        ));
        doc.layer_mut(0).expect("layer 0").output = true;
        set_mode(&mut doc, 0, hburn_doc::LayerMode::Fill);
        doc.layer_mut(0).expect("layer").settings.interval = 0.1;

        let mut batch = LineBatch::new();
        build_document(&mut batch, &doc, 0.5, &CanvasTheme::dark());

        // Two vertices per line, plus the square's own 8.
        let lines = (batch.len() - 8) / 2;
        assert!(
            lines <= MAX_HATCH_LINES as usize,
            "{lines} hatch lines is too many to draw every frame"
        );
        assert!(lines > 0, "no hatch at all");
    }

    #[test]
    fn zooming_in_never_coarsens_the_hatch() {
        // The hint converges on the real spacing rather than drifting away
        // from it, so what you see at high zoom is what will be burned.
        let mut doc = doc_with_square();
        set_mode(&mut doc, 0, hburn_doc::LayerMode::Fill);

        let mut far = LineBatch::new();
        build_document(&mut far, &doc, 1.0, &CanvasTheme::dark());
        let mut near = LineBatch::new();
        build_document(&mut near, &doc, 20.0, &CanvasTheme::dark());

        assert!(
            near.len() >= far.len(),
            "zooming in drew fewer hatch lines: {} vs {}",
            near.len(),
            far.len()
        );
    }

    #[test]
    fn a_readable_colour_is_left_alone() {
        let red = [0.8, 0.1, 0.1, 1.0];
        assert_eq!(legible(red, [0.05, 0.05, 0.06, 1.0]), red);
    }

    #[test]
    fn black_becomes_visible_on_a_dark_background() {
        // Layer 0 defaults to black, and the dark theme's bed is near-black.
        let dark = [0.05, 0.05, 0.06, 1.0];
        let fixed = legible([0.0, 0.0, 0.0, 1.0], dark);
        assert!(
            (luminance(fixed) - luminance(dark)).abs() >= MIN_CONTRAST - 1e-4,
            "still invisible: {fixed:?}"
        );
    }

    #[test]
    fn white_becomes_visible_on_a_light_background() {
        let light = [0.98, 0.98, 0.98, 1.0];
        let fixed = legible([1.0, 1.0, 1.0, 1.0], light);
        assert!(
            (luminance(fixed) - luminance(light)).abs() >= MIN_CONTRAST - 1e-4,
            "still invisible: {fixed:?}"
        );
    }

    #[test]
    fn a_corrected_colour_keeps_its_hue() {
        // The alternative — substituting a fixed readable colour — makes the
        // layer colour picker a liar: choose dark red, get blue.
        let dark_red = [0.10, 0.0, 0.0, 1.0];
        let fixed = legible(dark_red, [0.03, 0.03, 0.03, 1.0]);

        assert!(fixed[0] > fixed[1] && fixed[0] > fixed[2], "{fixed:?}");
        assert!(
            fixed[1] < 0.35 && fixed[2] < 0.35,
            "washed out to grey: {fixed:?}"
        );
    }

    #[test]
    fn alpha_survives_the_contrast_fix() {
        let fixed = legible([0.0, 0.0, 0.0, 0.35], [0.05, 0.05, 0.06, 1.0]);
        assert!((fixed[3] - 0.35).abs() < 1e-6, "{fixed:?}");
    }

    #[test]
    fn zoom_controls_how_finely_curves_are_drawn() {
        let mut doc = Document::new();
        doc.add(Shape::path(
            hburn_geom::Circle::new(Point::new(50.0, 50.0), 25.0).to_path(MACHINE_TOLERANCE_MM),
        ));
        doc.layer_mut(0).expect("layer 0").output = true;

        let mut zoomed_out = LineBatch::new();
        build_document(&mut zoomed_out, &doc, 0.3, &CanvasTheme::dark());
        let mut zoomed_in = LineBatch::new();
        build_document(&mut zoomed_in, &doc, 60.0, &CanvasTheme::dark());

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
        // A known start, because a single square's only travel is the leading
        // one and there would otherwise be no travel to tell apart from a cut.
        build_toolpath(
            &mut batch,
            &tp,
            &doc,
            None,
            true,
            &CanvasTheme::dark(),
            Some(Point::new(0.0, 0.0)),
        );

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
    fn an_unknown_start_draws_no_leading_travel() {
        // In absolute mode the head is wherever it was left. Drawing a travel
        // in from the bed's corner is the one line on the canvas that
        // corresponds to nothing the machine will do — and it read as the job
        // starting from the bottom-left whatever the origin was set to.
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut batch = LineBatch::new();
        build_toolpath(
            &mut batch,
            &tp,
            &doc,
            None,
            true,
            &CanvasTheme::dark(),
            None,
        );

        let travels = batch
            .vertices
            .chunks_exact(2)
            .filter(|s| s[0].color == TRAVEL_COLOR)
            .count();
        assert_eq!(travels, 0, "invented a travel from an assumed position");
    }

    #[test]
    fn a_known_start_draws_the_leading_travel_from_it() {
        // The relative modes: the operator zeroed at the anchor, so the machine
        // genuinely begins there and the travel is real.
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");
        let anchor = Point::new(5.0, 7.0);

        let mut batch = LineBatch::new();
        build_toolpath(
            &mut batch,
            &tp,
            &doc,
            None,
            true,
            &CanvasTheme::dark(),
            Some(anchor),
        );

        let first = batch
            .vertices
            .chunks_exact(2)
            .find(|s| s[0].color == TRAVEL_COLOR)
            .expect("a travel should be drawn");
        assert!(
            (f64::from(first[0].position[0]) - anchor.x).abs() < 1e-3
                && (f64::from(first[0].position[1]) - anchor.y).abs() < 1e-3,
            "travel started at {:?}, not the anchor {anchor:?}",
            first[0].position
        );
    }

    #[test]
    fn travels_can_be_hidden() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let mut batch = LineBatch::new();
        build_toolpath(
            &mut batch,
            &tp,
            &doc,
            None,
            false,
            &CanvasTheme::dark(),
            None,
        );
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
        build_toolpath(&mut full, &tp, &doc, None, true, &CanvasTheme::dark(), None);
        let mut partial = LineBatch::new();
        build_toolpath(
            &mut partial,
            &tp,
            &doc,
            Some(tp.ops.len() / 2),
            true,
            &CanvasTheme::dark(),
            None,
        );

        assert!(partial.len() < full.len());
        assert!(!partial.is_empty());
    }

    #[test]
    fn scrubbing_returns_the_simulated_head_position() {
        let doc = doc_with_square();
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let head = build_toolpath(
            &mut LineBatch::new(),
            &tp,
            &doc,
            None,
            true,
            &CanvasTheme::dark(),
            None,
        )
        .expect("head position");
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
        build_toolpath(
            &mut batch,
            &tp,
            &doc,
            None,
            false,
            &CanvasTheme::dark(),
            None,
        );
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
        assert_eq!(
            build_toolpath(
                &mut batch,
                &tp,
                &doc,
                None,
                true,
                &CanvasTheme::dark(),
                None
            ),
            None
        );
        build_job_bounds(&mut batch, &tp, [1.0, 1.0, 0.0, 1.0]);
        assert!(batch.is_empty());
    }
}
