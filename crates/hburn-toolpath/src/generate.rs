//! Document to toolpath: resolve, order, emit.

use crate::ir::{LaserMode, Op, Toolpath};
use hburn_doc::{Document, LayerMode};
use hburn_geom::{ContainmentTree, MACHINE_TOLERANCE_MM, Point, Polyline, flatten_bezpath};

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

    for (layer_index, shape_ids) in layers {
        let Some(layer) = doc.layer(layer_index) else {
            continue;
        };
        let mut settings = layer.settings.clone();
        settings.sanitize();

        if settings.mode != LayerMode::Line {
            return Err(ToolpathError::UnsupportedMode {
                layer: layer_index,
                mode: settings.mode.label(),
            });
        }

        // Flatten every shape on this layer to world-space polylines.
        let mut contours: Vec<Polyline> = Vec::new();
        for id in shape_ids {
            let Some(shape) = doc.get(id) else { continue };
            contours.extend(flatten_bezpath(&shape.world_path(), MACHINE_TOLERANCE_MM));
        }
        contours.retain(|c| c.len() >= 2);
        if contours.is_empty() {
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
        // GRBL's laser mode ($32=1), where G0 forces the laser off. That is not
        // a blind assumption: GRBL *rejects* M4 outright when laser mode is
        // disabled, so a misconfigured machine fails at the first M4 instead of
        // dragging a lit beam across the workpiece during travels.
        toolpath.push(Op::SetLaser {
            on: true,
            mode: laser_mode,
        });

        let order = order_contours(&contours, head, opts);

        for pass in 0..settings.passes {
            if settings.z_step != 0.0 || settings.z_offset != 0.0 {
                let z = settings.z_offset + settings.z_step * f64::from(pass);
                toolpath.push(Op::ZMove { z });
            }

            for &index in &order {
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
        }

        toolpath.push(Op::SetLaser {
            on: false,
            mode: laser_mode,
        });
    }

    if air_on {
        toolpath.push(Op::AirAssist { on: false });
    }

    if toolpath.ops.iter().all(|op| !op.is_cut()) {
        return Err(ToolpathError::NothingToCut);
    }

    toolpath.origin = Some(Point::new(0.0, 0.0));
    Ok(toolpath)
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
        doc.layer_mut(0).expect("layer 0").settings.mode = LayerMode::Fill;

        assert_eq!(
            generate(&doc, &GenerateOptions::default()),
            Err(ToolpathError::UnsupportedMode {
                layer: 0,
                mode: "Fill"
            })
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
