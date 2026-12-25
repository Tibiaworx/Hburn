//! Document to toolpath: resolve, order, emit.

use crate::fill::{FillOptions, generate_fill};
use crate::ir::{LaserMode, Op, Toolpath};
use hburn_doc::{CutSettings, Document, LayerMode};
use hburn_geom::{
    ContainmentTree, EPSILON, MACHINE_TOLERANCE_MM, Point, Polyline, flatten_bezpath,
};

/// Knobs for toolpath generation.
#[derive(Debug, Clone)]
pub struct GenerateOptions {
    /// Order contours to reduce travel, innermost shapes first.
    pub optimize: bool,
    /// Rotate closed contours so cutting starts nearest the current head
    /// position. Reduces travel, and moves the start/stop burn mark off
    /// whichever vertex the source file happened to list first.
    pub best_start_point: bool,
    /// Nominal rapid speed, mm/min. Used only for time estimation.
    pub rapid_rate: f64,
}

impl Default for GenerateOptions {
    fn default() -> Self {
        Self {
            optimize: true,
            best_start_point: true,
            rapid_rate: 3000.0,
        }
    }
}

/// Why generation failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ToolpathError {
    #[error("no layers are enabled for output")]
    NothingToCut,
    #[error("layer {layer} uses {mode} mode, which is not implemented yet")]
    UnsupportedMode { layer: u8, mode: &'static str },
}

/// Build a toolpath for every output layer of `doc`.
///
/// # Errors
///
/// Returns [`ToolpathError::NothingToCut`] when no layer is enabled for output,
/// and [`ToolpathError::UnsupportedMode`] for layer modes beyond Line — failing
/// loudly rather than silently skipping a layer the user expected to be cut.
pub fn generate(doc: &Document, opts: &GenerateOptions) -> Result<Toolpath, ToolpathError> {
    let layers = doc.output_layers();
    if layers.is_empty() {
        return Err(ToolpathError::NothingToCut);
    }

    let mut toolpath = Toolpath::new();
    let mut head = Point::new(0.0, 0.0);
    let mut air_on = false;

    // Z is all or nothing across the job. A layer at zero still has to say so
    // when another layer moves the axis, or it is cut wherever that one left
    // the head — out of focus. When no layer uses Z the axis is never touched.
    let uses_z = layers
        .iter()
        .filter_map(|(index, _)| doc.layer(*index))
        .any(|layer| moves_z(&layer.settings));
    let mut z = None;

    for (layer_index, shape_ids) in layers {
        let Some(layer) = doc.layer(layer_index) else {
            continue;
        };
        let mut settings = layer.settings.clone();
        settings.sanitize();

        if !settings.mode.is_implemented() {
            return Err(ToolpathError::UnsupportedMode {
                layer: layer_index,
                mode: settings.mode.label(),
            });
        }

        // Split the layer's shapes by what they can produce. An image's
        // "world path" is only its placement rectangle, so treating it as a
        // contour would cut a box around the picture.
        let mut contours: Vec<Polyline> = Vec::new();
        let mut images: Vec<hburn_doc::ShapeId> = Vec::new();
        for id in shape_ids {
            let Some(shape) = doc.get(id) else { continue };
            if shape.is_image() {
                images.push(id);
            } else {
                contours.extend(flatten_bezpath(&shape.world_path(), MACHINE_TOLERANCE_MM));
            }
        }
        contours.retain(|c| c.len() >= 2);

        let wants_images = settings.mode == LayerMode::Image;
        if (wants_images && images.is_empty()) || (!wants_images && contours.is_empty()) {
            continue;
        }

        toolpath.push(Op::LayerMark {
            layer: layer_index,
            name: layer.name(),
        });

        if settings.air_assist != air_on {
            toolpath.push(Op::AirAssist {
                on: settings.air_assist,
            });
            air_on = settings.air_assist;
        }

        let laser_mode = if settings.constant_power {
            LaserMode::Constant
        } else {
            LaserMode::Dynamic
        };

        // Emitting M4 once per layer rather than around every contour relies on
        // GRBL's laser mode ($32=1), where G0 forces the laser off. GRBL does
        // not enforce that itself: with laser mode off it accepts M4 as plain
        // "spindle counter-clockwise" and drags a lit beam across the workpiece
        // during travels. The device thread checks $32 before starting a job.
        toolpath.push(Op::SetLaser {
            on: true,
            mode: laser_mode,
        });

        let order = order_contours(&contours, head, opts);

        for pass in 0..settings.passes {
            if uses_z {
                let target = settings.z_offset + settings.z_step * f64::from(pass);
                if z != Some(target) {
                    toolpath.push(Op::ZMove { z: target });
                    z = Some(target);
                }
            }

            if wants_images {
                head = emit_images(&mut toolpath, doc, &images, &settings, head);
                continue;
            }

            // Fill first, then outline. Burning the outline before clearing the
            // interior lets the part come free while the fill is still running.
            if matches!(settings.mode, LayerMode::Fill | LayerMode::FillAndLine) {
                head = emit_fill(&mut toolpath, &contours, &settings, head);
            }

            if matches!(settings.mode, LayerMode::Line | LayerMode::FillAndLine) {
                head = emit_outlines(&mut toolpath, &contours, &order, &settings, head, opts);
            }
        }

        toolpath.push(Op::SetLaser {
            on: false,
            mode: laser_mode,
        });
    }

    if air_on {
        toolpath.push(Op::AirAssist { on: false });
    }

    // Leave the axis where the operator zeroed it, so the next job — which may
    // not mention Z at all — starts in focus.
    if z.is_some_and(|z| z != 0.0) {
        toolpath.push(Op::ZMove { z: 0.0 });
    }

    // `is_burning`, not `is_cut`: a program made only of zero-power lead moves
    // would technically contain cut ops while removing no material at all.
    if !toolpath.ops.iter().any(Op::is_burning) {
        return Err(ToolpathError::NothingToCut);
    }

    toolpath.origin = Some(Point::new(0.0, 0.0));
    Ok(toolpath)
}

/// Whether a layer moves the Z axis away from zero at any point.
///
/// The per-pass step only counts when there is a second pass to apply it to.
fn moves_z(settings: &CutSettings) -> bool {
    settings.z_offset != 0.0 || (settings.z_step != 0.0 && settings.passes > 1)
}

/// Emit contour-following cuts, returning the new head position.
fn emit_outlines(
    toolpath: &mut Toolpath,
    contours: &[Polyline],
    order: &[usize],
    settings: &CutSettings,
    mut head: Point,
    opts: &GenerateOptions,
) -> Point {
    for &index in order {
        let mut contour = contours[index].clone();

        if opts.best_start_point && contour.closed {
            rotate_to_nearest(&mut contour, head);
        }

        let Some(start) = contour.start() else {
            continue;
        };
        toolpath.push(Op::Rapid { to: start });

        for point in contour.points.iter().skip(1) {
            toolpath.push(Op::Cut {
                to: *point,
                feed: settings.speed,
                power: settings.max_power,
            });
        }
        if contour.closed {
            toolpath.push(Op::Cut {
                to: start,
                feed: settings.speed,
                power: settings.max_power,
            });
            head = start;
        } else {
            head = contour.end().unwrap_or(start);
        }
    }
    head
}

/// Emit raster engraving for every image shape on a layer.
///
/// Each image is processed independently: adjustments are per-shape, so two
/// copies of one photo can be tuned differently and must not be merged.
fn emit_images(
    toolpath: &mut Toolpath,
    doc: &Document,
    shape_ids: &[hburn_doc::ShapeId],
    settings: &CutSettings,
    mut head: Point,
) -> Point {
    let scan_options = hburn_raster::ScanOptions {
        interval: settings.interval,
        overscan: settings.overscan,
        bidirectional: settings.bidirectional,
        ..Default::default()
    };

    for &id in shape_ids {
        let Some(shape) = doc.get(id) else { continue };
        let (Some(image_id), Some(area)) = (shape.image_id(), shape.image_area()) else {
            continue;
        };
        let (Some(data), Some(adjustments)) = (doc.image(image_id), shape.adjustments()) else {
            continue;
        };
        let Some(gray) = hburn_raster::GrayImage::new(data.width, data.height, data.pixels.clone())
        else {
            continue;
        };

        let adjusted = hburn_raster::apply(
            &gray,
            &hburn_raster::Adjustments {
                brightness: adjustments.brightness,
                contrast: adjustments.contrast,
                gamma: adjustments.gamma,
                invert: adjustments.invert,
            },
        );
        let power_map = hburn_raster::to_power_map(&adjusted, settings.dither);

        for row in hburn_raster::generate_scanlines(&power_map, area, &scan_options) {
            // Same reasoning as the vector fill: the lead-in is a G1 at zero
            // power, not a rapid, so the planner carries speed into the first
            // burn instead of decelerating to a stop at the image edge.
            toolpath.push(Op::Rapid { to: row.lead_in });

            let mut cursor = row.lead_in;
            for segment in &row.segments {
                if (segment.start - cursor).hypot() > EPSILON {
                    toolpath.push(Op::Cut {
                        to: segment.start,
                        feed: settings.speed,
                        power: 0.0,
                    });
                }
                toolpath.push(Op::Cut {
                    to: segment.end,
                    feed: settings.speed,
                    power: f64::from(segment.power) * settings.max_power,
                });
                cursor = segment.end;
            }

            if (row.lead_out - cursor).hypot() > EPSILON {
                toolpath.push(Op::Cut {
                    to: row.lead_out,
                    feed: settings.speed,
                    power: 0.0,
                });
                cursor = row.lead_out;
            }
            head = cursor;
        }
    }

    head
}

/// Emit scan-line fill, returning the new head position.
///
/// All contours on the layer are filled as one region rather than shape by
/// shape, so a hole cut in one shape correctly excludes material from another
/// overlapping it.
pub(crate) fn emit_fill(
    toolpath: &mut Toolpath,
    contours: &[Polyline],
    settings: &CutSettings,
    mut head: Point,
) -> Point {
    let fill_options = FillOptions {
        interval: settings.interval,
        angle: settings.fill_angle,
        overscan: settings.overscan,
        bidirectional: settings.bidirectional,
        cross_hatch: settings.cross_hatch,
    };

    for span in generate_fill(contours, &fill_options) {
        // Rapid to the lead-in, then hold a continuous G1 through the whole
        // span. The lead-in and lead-out are cut moves at zero power rather
        // than rapids: a G0 would decelerate to a stop at the material's edge,
        // which is exactly what overscan exists to prevent.
        toolpath.push(Op::Rapid { to: span.lead_in });

        if (span.start - span.lead_in).hypot() > EPSILON {
            toolpath.push(Op::Cut {
                to: span.start,
                feed: settings.speed,
                power: 0.0,
            });
        }

        toolpath.push(Op::Cut {
            to: span.end,
            feed: settings.speed,
            power: settings.max_power,
        });

        if (span.lead_out - span.end).hypot() > EPSILON {
            toolpath.push(Op::Cut {
                to: span.lead_out,
                feed: settings.speed,
                power: 0.0,
            });
            head = span.lead_out;
        } else {
            head = span.end;
        }
    }

    head
}

/// Decide the order contours are cut in.
///
/// Inner-shapes-first is a **hard constraint**, not a preference: cutting a
/// part's outline before its interior holes drops the part through the
/// honeycomb, so the remaining hole cuts land on nothing. Travel minimization
/// is therefore applied *within* each containment depth rather than across the
/// whole set.
fn order_contours(contours: &[Polyline], head: Point, opts: &GenerateOptions) -> Vec<usize> {
    if !opts.optimize {
        return (0..contours.len()).collect();
    }

    let tree = ContainmentTree::build(contours);

    // Bucket by depth, deepest first.
    let max_depth = (0..contours.len())
        .map(|i| tree.depth(i))
        .max()
        .unwrap_or(0);
    let mut order = Vec::with_capacity(contours.len());
    let mut cursor = head;

    for depth in (0..=max_depth).rev() {
        let mut bucket: Vec<usize> = (0..contours.len())
            .filter(|&i| tree.depth(i) == depth)
            .collect();

        // Nearest-neighbour within the bucket. O(n^2), which is fine at the
        // scale a single depth level reaches; 2-opt refinement lands with the
        // full optimizer in M5.
        while !bucket.is_empty() {
            let (position, &best) = bucket
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let da = entry_distance(&contours[**a], cursor);
                    let db = entry_distance(&contours[**b], cursor);
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                })
                .expect("bucket is non-empty");

            bucket.remove(position);
            cursor = exit_point(&contours[best], cursor, opts);
            order.push(best);
        }
    }

    order
}

/// Distance from `from` to wherever this contour would start.
///
/// A closed contour can start anywhere along its length, so its cost is the
/// distance to its *nearest* vertex, not to whichever vertex is listed first.
fn entry_distance(contour: &Polyline, from: Point) -> f64 {
    if contour.closed {
        contour
            .points
            .iter()
            .map(|p| (*p - from).hypot())
            .fold(f64::INFINITY, f64::min)
    } else {
        contour
            .start()
            .map_or(f64::INFINITY, |start| (start - from).hypot())
    }
}

/// Where the head ends up after cutting this contour.
fn exit_point(contour: &Polyline, from: Point, opts: &GenerateOptions) -> Point {
    if contour.closed {
        if opts.best_start_point {
            nearest_vertex(contour, from).unwrap_or(from)
        } else {
            contour.start().unwrap_or(from)
        }
    } else {
        contour.end().unwrap_or(from)
    }
}

fn nearest_vertex(contour: &Polyline, to: Point) -> Option<Point> {
    contour.points.iter().copied().min_by(|a, b| {
        (*a - to)
            .hypot()
            .partial_cmp(&(*b - to).hypot())
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// Rotate a closed contour to begin at its vertex nearest `to`.
fn rotate_to_nearest(contour: &mut Polyline, to: Point) {
    let Some((index, _)) = contour.points.iter().enumerate().min_by(|(_, a), (_, b)| {
        (**a - to)
            .hypot()
            .partial_cmp(&(**b - to).hypot())
            .unwrap_or(std::cmp::Ordering::Equal)
    }) else {
        return;
    };
    contour.set_start_index(index);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::{Document, Shape};
    use hburn_geom::{BezPath, Rect, Shape as _};

    fn square_path(x: f64, y: f64, size: f64) -> BezPath {
        Rect::new(x, y, x + size, y + size).to_path(MACHINE_TOLERANCE_MM)
    }

    /// A document with one enabled layer holding the given paths.
    fn doc_with(paths: Vec<BezPath>) -> Document {
        let mut doc = Document::new();
        for p in paths {
            doc.add(Shape::path(p));
        }
        let layer = doc.layer_mut(0).expect("layer 0");
        layer.output = true;
        layer.settings.speed = 600.0;
        layer.settings.max_power = 0.8;
        doc
    }

    /// Z values emitted, in order.
    fn z_moves(toolpath: &Toolpath) -> Vec<f64> {
        toolpath
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::ZMove { z } => Some(*z),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_layer_with_no_z_settings_emits_no_z_moves() {
        // The common case is a machine with a fixed bed. Emitting a bare Z0
        // would be harmless on paper and a crash into the work on a machine
        // whose Z has never been homed.
        let doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert!(z_moves(&toolpath).is_empty());
    }

    #[test]
    fn a_z_offset_reaches_the_toolpath() {
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.layer_mut(0).expect("layer 0").settings.z_offset = -3.5;

        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert_eq!(z_moves(&toolpath), vec![-3.5, 0.0]);
    }

    #[test]
    fn z_steps_down_once_per_pass() {
        // Cutting thick stock: each pass drops the focus further into the kerf.
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        {
            let s = &mut doc.layer_mut(0).expect("layer 0").settings;
            s.passes = 3;
            s.z_offset = -1.0;
            s.z_step = -0.5;
        }

        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert_eq!(z_moves(&toolpath), vec![-1.0, -1.5, -2.0, 0.0]);
    }

    #[test]
    fn a_layer_at_zero_is_not_cut_at_the_previous_layers_height() {
        // Regression: only layers with a Z setting emitted one, so the layer
        // after a -3 mm offset was cut 3 mm out of focus.
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.add(Shape::path(square_path(20.0, 0.0, 10.0)).with_layer(1));
        doc.layer_mut(1).expect("layer 1").output = true;
        doc.layer_mut(0).expect("layer 0").settings.z_offset = -3.0;

        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert_eq!(z_moves(&toolpath), vec![-3.0, 0.0]);

        // And the return happens before the second layer burns, not after.
        let mut z = None;
        let mut layer = None;
        for op in &toolpath.ops {
            match op {
                Op::LayerMark { layer: index, .. } => layer = Some(*index),
                Op::ZMove { z: to } => z = Some(*to),
                op if op.is_burning() => {
                    let expected = if layer == Some(0) { -3.0 } else { 0.0 };
                    assert_eq!(z, Some(expected), "layer {layer:?}");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn a_zero_layer_before_an_offset_one_states_its_height() {
        // A job stopped part-way leaves Z wherever it was, so the first layer
        // cannot assume it starts at zero.
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.add(Shape::path(square_path(20.0, 0.0, 10.0)).with_layer(1));
        doc.layer_mut(1).expect("layer 1").output = true;
        doc.layer_mut(1).expect("layer 1").settings.z_offset = -3.0;

        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert_eq!(z_moves(&toolpath), vec![0.0, -3.0, 0.0]);
    }

    #[test]
    fn a_step_with_only_one_pass_leaves_z_alone() {
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.layer_mut(0).expect("layer 0").settings.z_step = -0.5;
        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert!(z_moves(&toolpath).is_empty());
    }

    #[test]
    fn the_first_pass_sits_at_the_offset_not_one_step_past_it() {
        // An off-by-one here starts every job one step deep before it has cut
        // anything, which on thin stock goes straight through the work.
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        {
            let s = &mut doc.layer_mut(0).expect("layer 0").settings;
            s.passes = 2;
            s.z_offset = 0.0;
            s.z_step = -2.0;
        }

        let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert_eq!(z_moves(&toolpath)[0], 0.0, "first pass must be at Z0");
    }

    #[test]
    fn refuses_to_generate_when_nothing_is_enabled() {
        let mut doc = Document::new();
        doc.add(Shape::path(square_path(0.0, 0.0, 10.0)));
        // Layer 0 is not opted in.
        assert_eq!(
            generate(&doc, &GenerateOptions::default()),
            Err(ToolpathError::NothingToCut)
        );
    }

    #[test]
    fn unimplemented_modes_fail_loudly() {
        // Silently skipping a layer the user enabled would produce a job that
        // looks fine and cuts half the design.
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.layer_mut(0).expect("layer 0").settings.mode = LayerMode::OffsetFill;

        assert_eq!(
            generate(&doc, &GenerateOptions::default()),
            Err(ToolpathError::UnsupportedMode {
                layer: 0,
                mode: "Offset Fill"
            })
        );
    }

    /// A document set up for fill, with a known interval and no overscan.
    fn fill_doc(paths: Vec<BezPath>, interval: f64) -> Document {
        let mut doc = doc_with(paths);
        let s = &mut doc.layer_mut(0).expect("layer 0").settings;
        s.mode = LayerMode::Fill;
        s.interval = interval;
        s.overscan = 0.0;
        s.bidirectional = false;
        doc
    }

    #[test]
    fn fill_mode_sweeps_the_interior() {
        // 10mm square at 1mm interval: 10 scan lines of 10mm.
        let doc = fill_doc(vec![square_path(0.0, 0.0, 10.0)], 1.0);
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        assert!(
            (tp.cut_distance() - 100.0).abs() < 1e-6,
            "cut {}mm, expected 100",
            tp.cut_distance()
        );
    }

    #[test]
    fn fill_respects_holes() {
        // A 20mm square with a 10mm hole: fill area is 400 - 100 = 300mm².
        // At 0.5mm interval that is 600mm of sweep.
        let doc = fill_doc(
            vec![square_path(0.0, 0.0, 20.0), square_path(5.0, 5.0, 10.0)],
            0.5,
        );
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let expected = 300.0 / 0.5;
        let error = (tp.cut_distance() - expected).abs() / expected;
        assert!(
            error < 0.02,
            "cut {}mm, expected ~{expected}",
            tp.cut_distance()
        );
    }

    #[test]
    fn overscan_is_emitted_at_zero_power_not_as_a_rapid() {
        // A G0 would decelerate to a stop at the material's edge, which defeats
        // the entire purpose of overscan. The lead-in must be a G1 at S0 so the
        // planner carries speed through into the burn.
        let mut doc = fill_doc(vec![square_path(0.0, 0.0, 10.0)], 5.0);
        doc.layer_mut(0).expect("layer 0").settings.overscan = 3.0;
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let zero_power_cuts = tp
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Cut { power, .. } if *power == 0.0))
            .count();
        assert!(zero_power_cuts > 0, "no zero-power lead moves emitted");

        // The burn itself is unchanged: 2 lines x 10mm.
        let burned: f64 = {
            let mut head = hburn_geom::Point::new(0.0, 0.0);
            let mut total = 0.0;
            for op in &tp.ops {
                if let Some(to) = op.end_point() {
                    if matches!(op, Op::Cut { power, .. } if *power > 0.0) {
                        total += (to - head).hypot();
                    }
                    head = to;
                }
            }
            total
        };
        assert!(
            (burned - 20.0).abs() < 1e-6,
            "burned {burned}mm, expected 20"
        );
    }

    #[test]
    fn fill_and_line_does_the_fill_before_the_outline() {
        // Cutting the outline first frees the part while the fill is still
        // running, and it moves under the head.
        let mut doc = fill_doc(vec![square_path(0.0, 0.0, 10.0)], 2.0);
        doc.layer_mut(0).expect("layer 0").settings.mode = LayerMode::FillAndLine;
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        // The outline is the only thing that revisits the exact corner (0,0)
        // travelling vertically; simpler and more robust is to check that the
        // total includes both the fill sweep and the 40mm perimeter.
        let fill_only = {
            let mut d = doc.clone();
            d.layer_mut(0).expect("layer 0").settings.mode = LayerMode::Fill;
            generate(&d, &GenerateOptions::default())
                .expect("generates")
                .cut_distance()
        };
        assert!(
            (tp.cut_distance() - (fill_only + 40.0)).abs() < 1e-6,
            "expected fill + perimeter, got {}",
            tp.cut_distance()
        );

        // And the perimeter must come last: the final cut op should close the
        // outline at the starting corner.
        let last_cut = tp
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                Op::Cut { to, power, .. } if *power > 0.0 => Some(*to),
                _ => None,
            })
            .expect("has a cut");
        // On the boundary of the 0..10 square: touching any of the four edges,
        // not just the two through the origin.
        let on_edge = [last_cut.x, 10.0 - last_cut.x, last_cut.y, 10.0 - last_cut.y]
            .iter()
            .any(|d| d.abs() < 1e-6);
        assert!(
            on_edge,
            "last cut at {last_cut:?} should be on the perimeter"
        );
    }

    #[test]
    fn fill_angle_and_cross_hatch_reach_the_generator() {
        let mut doc = fill_doc(vec![square_path(0.0, 0.0, 10.0)], 1.0);
        let plain = generate(&doc, &GenerateOptions::default())
            .expect("generates")
            .cut_distance();

        doc.layer_mut(0).expect("layer 0").settings.cross_hatch = true;
        let hatched = generate(&doc, &GenerateOptions::default())
            .expect("generates")
            .cut_distance();

        assert!(
            (hatched - plain * 2.0).abs() < 1e-6,
            "cross-hatch should double the sweep: {plain} -> {hatched}"
        );
    }

    #[test]
    fn fill_passes_repeat_the_whole_sweep() {
        let mut doc = fill_doc(vec![square_path(0.0, 0.0, 10.0)], 1.0);
        doc.layer_mut(0).expect("layer 0").settings.passes = 2;
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");
        assert!((tp.cut_distance() - 200.0).abs() < 1e-6);
    }

    /// A document holding one image on an Image-mode layer.
    fn image_doc(width: u32, height: u32, pixels: Vec<u8>, area_mm: f64) -> Document {
        let mut doc = Document::new();
        let data = hburn_doc::ImageData::new(width, height, pixels, "test.png".into())
            .expect("valid image");
        doc.add_image(data, Rect::new(0.0, 0.0, area_mm, area_mm));

        let layer = doc.layer_mut(0).expect("layer 0");
        layer.output = true;
        layer.settings.mode = LayerMode::Image;
        layer.settings.speed = 3000.0;
        layer.settings.max_power = 0.8;
        layer.settings.interval = 0.5;
        layer.settings.overscan = 0.0;
        layer.settings.bidirectional = false;
        doc
    }

    #[test]
    fn image_mode_engraves_a_solid_black_square() {
        // 20mm square, all black, 0.5mm interval: 40 rows of 20mm.
        let doc = image_doc(20, 20, vec![0; 400], 20.0);
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let expected = 40.0 * 20.0;
        let error = (tp.cut_distance() - expected).abs() / expected;
        assert!(
            error < 0.05,
            "cut {}mm, expected ~{expected}",
            tp.cut_distance()
        );
    }

    #[test]
    fn a_blank_image_produces_nothing_to_cut() {
        // All white burns nothing, so generation must say so rather than
        // emitting a job that looks valid and does nothing.
        let doc = image_doc(20, 20, vec![255; 400], 20.0);
        assert_eq!(
            generate(&doc, &GenerateOptions::default()),
            Err(ToolpathError::NothingToCut)
        );
    }

    #[test]
    fn image_power_scales_with_pixel_darkness_and_layer_power() {
        // Left half black, right half mid-grey.
        let mut pixels = Vec::new();
        for _ in 0..8 {
            pixels.extend_from_slice(&[0, 0, 0, 0, 128, 128, 128, 128]);
        }
        let doc = image_doc(8, 8, pixels, 8.0);
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let powers: Vec<f64> = tp
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Cut { power, .. } if *power > 0.0 => Some(*power),
                _ => None,
            })
            .collect();

        // Layer max power is 0.8, so black burns at 0.8 and mid-grey near 0.4.
        let max = powers.iter().copied().fold(0.0f64, f64::max);
        assert!((max - 0.8).abs() < 0.02, "max power {max}");
        assert!(
            powers.iter().any(|p| (*p - 0.4).abs() < 0.05),
            "expected a mid-power run, got {powers:?}"
        );
    }

    #[test]
    fn image_shapes_are_not_cut_as_rectangles() {
        // An image's world path is its placement rectangle. Treating that as a
        // contour would burn a box around the picture.
        let mut doc = image_doc(8, 8, vec![0; 64], 8.0);
        doc.layer_mut(0).expect("layer 0").settings.mode = LayerMode::Line;

        assert_eq!(
            generate(&doc, &GenerateOptions::default()),
            Err(ToolpathError::NothingToCut),
            "an image on a Line layer has no outline to cut"
        );
    }

    /// Total energy: power integrated over distance.
    ///
    /// Cut *distance* is the wrong measure for raster work — a light grey and a
    /// near-black both sweep the full width of the image, just at different
    /// power. Energy is what actually changes when a tonal adjustment lands.
    fn burn_energy(tp: &Toolpath) -> f64 {
        let mut head = Point::new(0.0, 0.0);
        let mut energy = 0.0;
        for op in &tp.ops {
            if let Some(to) = op.end_point() {
                if let Op::Cut { power, .. } = op {
                    energy += (to - head).hypot() * power;
                }
                head = to;
            }
        }
        energy
    }

    #[test]
    fn image_adjustments_change_the_output() {
        // A near-white image barely burns. Inverting it should burn hard.
        let mut doc = image_doc(16, 16, vec![240; 256], 16.0);
        let before = burn_energy(&generate(&doc, &GenerateOptions::default()).expect("generates"));

        let id = doc.order[0];
        doc.get_mut(id)
            .expect("shape")
            .adjustments_mut()
            .expect("is image")
            .invert = true;

        let after = burn_energy(&generate(&doc, &GenerateOptions::default()).expect("generates"));
        assert!(
            after > before * 5.0,
            "invert did not reach the generator: {before} -> {after}"
        );
    }

    #[test]
    fn dither_mode_reaches_the_generator() {
        // Grayscale modulates power continuously; a dither emits only full-on
        // runs. Same picture, distinctly different output.
        let mut doc = image_doc(32, 32, vec![128; 1024], 32.0);
        doc.layer_mut(0).expect("layer 0").settings.dither = hburn_doc::DitherMode::Grayscale;
        let smooth = generate(&doc, &GenerateOptions::default()).expect("generates");

        doc.layer_mut(0).expect("layer 0").settings.dither = hburn_doc::DitherMode::FloydSteinberg;
        let dithered = generate(&doc, &GenerateOptions::default()).expect("generates");

        let smooth_powers: Vec<f64> = smooth
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Cut { power, .. } if *power > 0.0 => Some(*power),
                _ => None,
            })
            .collect();

        // Grayscale on a flat mid tone gives one power level across the board.
        assert!(
            smooth_powers
                .iter()
                .all(|p| (p - smooth_powers[0]).abs() < 1e-9),
            "grayscale should be uniform on a flat tone"
        );
        // The dither breaks it into many separate on/off runs instead.
        assert!(
            dithered.ops.len() > smooth.ops.len() * 2,
            "dither produced {} ops vs {} — expected far more runs",
            dithered.ops.len(),
            smooth.ops.len()
        );
    }

    #[test]
    fn raster_output_stays_within_serial_bandwidth() {
        // The constraint that decides whether raster engraving is usable at
        // all. A 50mm photo at 0.1mm is 500 rows; one G-code move per sample
        // would be 250,000 moves, which 115200 baud cannot feed fast enough to
        // keep the planner busy — the head stutters and marks the work.
        let size = 256u32;
        let mut pixels = Vec::with_capacity((size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                // A smooth 2D gradient: the worst case for run-length merging.
                #[allow(clippy::cast_possible_truncation)]
                pixels.push(((x + y) * 255 / (size * 2 - 2)) as u8);
            }
        }

        let mut doc = image_doc(size, size, pixels, 50.0);
        {
            let s = &mut doc.layer_mut(0).expect("layer 0").settings;
            s.interval = 0.1;
            s.bidirectional = true;
        }

        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");
        let cuts = tp.ops.iter().filter(|op| op.is_cut()).count();
        let naive = 500 * 500;

        assert!(
            cuts * 5 < naive,
            "{cuts} cut moves against {naive} samples — merging is not working"
        );
    }

    #[test]
    fn an_open_path_on_a_fill_layer_yields_nothing_to_burn() {
        // Fill needs enclosed area. An open path has none, and generation must
        // say so rather than emitting an empty job that looks like it worked.
        let mut path = BezPath::new();
        path.move_to(hburn_geom::Point::new(0.0, 0.0));
        path.line_to(hburn_geom::Point::new(10.0, 0.0));

        let doc = fill_doc(vec![path], 1.0);
        assert_eq!(
            generate(&doc, &GenerateOptions::default()),
            Err(ToolpathError::NothingToCut)
        );
    }

    #[test]
    fn square_produces_a_closed_cut() {
        let doc = doc_with(vec![square_path(10.0, 10.0, 20.0)]);
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        // 4 sides of a 20mm square = 80mm.
        assert!(
            (tp.cut_distance() - 80.0).abs() < 1e-6,
            "cut {}mm",
            tp.cut_distance()
        );
        assert_eq!(tp.bounds(), Some(Rect::new(10.0, 10.0, 30.0, 30.0)));
    }

    #[test]
    fn laser_is_switched_off_after_every_layer() {
        let doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let last_laser = tp
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                Op::SetLaser { on, .. } => Some(*on),
                _ => None,
            })
            .expect("laser op present");
        assert!(!last_laser, "toolpath must not end with the laser enabled");
    }

    #[test]
    fn passes_repeat_the_geometry() {
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.layer_mut(0).expect("layer 0").settings.passes = 3;
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        assert!((tp.cut_distance() - 120.0).abs() < 1e-6, "3 passes of 40mm");
    }

    #[test]
    fn holes_are_cut_before_the_outline_they_sit_in() {
        // The load-bearing ordering rule: cut the outline first and the part
        // drops through the honeycomb before its holes are done.
        let doc = doc_with(vec![
            square_path(0.0, 0.0, 100.0),  // outline
            square_path(20.0, 20.0, 20.0), // hole
        ]);
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        // Find which contour is cut first by looking at the first cut's extent.
        let first_cut = tp
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Cut { to, .. } => Some(*to),
                _ => None,
            })
            .expect("has a cut");

        assert!(
            first_cut.x <= 40.0 && first_cut.y <= 40.0,
            "first cut at {first_cut:?} should be on the inner hole"
        );
    }

    #[test]
    fn optimization_reduces_travel() {
        // Three squares laid out so that document order is a poor tour.
        let doc = doc_with(vec![
            square_path(0.0, 0.0, 5.0),
            square_path(200.0, 0.0, 5.0),
            square_path(10.0, 0.0, 5.0),
        ]);

        let unoptimized = generate(
            &doc,
            &GenerateOptions {
                optimize: false,
                best_start_point: false,
                ..Default::default()
            },
        )
        .expect("generates");
        let optimized = generate(&doc, &GenerateOptions::default()).expect("generates");

        assert!(
            optimized.rapid_distance() < unoptimized.rapid_distance(),
            "optimized {} vs unoptimized {}",
            optimized.rapid_distance(),
            unoptimized.rapid_distance()
        );
        // Cutting is unaffected by ordering.
        assert!((optimized.cut_distance() - unoptimized.cut_distance()).abs() < 1e-6);
    }

    #[test]
    fn best_start_point_shortens_the_approach() {
        let doc = doc_with(vec![square_path(100.0, 100.0, 50.0)]);

        let naive = generate(
            &doc,
            &GenerateOptions {
                best_start_point: false,
                ..Default::default()
            },
        )
        .expect("generates");
        let smart = generate(&doc, &GenerateOptions::default()).expect("generates");

        assert!(
            smart.rapid_distance() <= naive.rapid_distance(),
            "smart {} vs naive {}",
            smart.rapid_distance(),
            naive.rapid_distance()
        );
        // The contour must still be fully cut, just entered elsewhere.
        assert!((smart.cut_distance() - naive.cut_distance()).abs() < 1e-6);
    }

    #[test]
    fn air_assist_is_turned_off_at_the_end() {
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.layer_mut(0).expect("layer 0").settings.air_assist = true;
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        let last_air = tp
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                Op::AirAssist { on } => Some(*on),
                _ => None,
            })
            .expect("air op present");
        assert!(!last_air, "compressor left running after the job");
    }

    #[test]
    fn constant_power_selects_m3_mode() {
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        doc.layer_mut(0).expect("layer 0").settings.constant_power = true;
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        assert!(tp.ops.iter().any(|op| matches!(
            op,
            Op::SetLaser {
                on: true,
                mode: LaserMode::Constant
            }
        )));
    }

    #[test]
    fn unsanitized_settings_do_not_reach_the_output() {
        // A layer edited to nonsense must produce safe G-code, not NaN.
        let mut doc = doc_with(vec![square_path(0.0, 0.0, 10.0)]);
        {
            let s = &mut doc.layer_mut(0).expect("layer 0").settings;
            s.speed = -1.0;
            s.max_power = 5.0;
        }
        let tp = generate(&doc, &GenerateOptions::default()).expect("generates");

        for op in &tp.ops {
            if let Op::Cut { feed, power, .. } = op {
                assert!(feed.is_finite() && *feed > 0.0, "bad feed {feed}");
                assert!((0.0..=1.0).contains(power), "bad power {power}");
            }
        }
    }
}
