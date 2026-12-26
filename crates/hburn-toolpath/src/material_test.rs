//! Material test cards.
//!
//! A grid of small squares, each burned at a different speed and power, so the
//! right settings for a new material can be read off by eye in one run instead
//! of found by trial and error one job at a time.
//!
//! Columns sweep speed and rows sweep power. Power labels sit to the left of
//! each row and speed labels under each column, so a burned card is readable
//! on its own once it is off the machine.
//!
//! # Built as a job, not as artwork
//!
//! The card is a [`Toolpath`] rather than shapes added to the document. Cut
//! settings live on layers and there are thirty of those, so a 6x6 card as
//! document shapes would not fit — and a material test is something run once
//! against scrap, not something to arrange alongside the real design.
//!
//! # Burn order
//!
//! Labels go first, then rows from the lowest power up. If a setting turns out
//! to be far too hot for the material, the operator sees it on an early, mild
//! row and can stop before the aggressive end of the card catches fire.

use crate::generate::emit_fill;
use crate::ir::{LaserMode, Op, Toolpath};
use hburn_doc::{CutSettings, FontLibrary, TextSpec};
use hburn_geom::{
    Affine, BezPath, MACHINE_TOLERANCE_MM, Point, Polyline, Rect, Shape as _, flatten_bezpath,
};

/// How each cell is burned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TestMode {
    /// Fill the square with scan lines — for finding engraving settings.
    #[default]
    Fill,
    /// Trace the square's outline — for finding settings that cut through.
    Line,
}

/// A range of values swept across one axis of the card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sweep {
    pub min: f64,
    pub max: f64,
    pub steps: u32,
}

impl Sweep {
    /// The values tested, evenly spaced from `min` to `max` inclusive.
    ///
    /// A single step tests `min` alone rather than dividing by zero.
    #[must_use]
    pub fn values(&self) -> Vec<f64> {
        if self.steps <= 1 {
            return vec![self.min];
        }
        let last = f64::from(self.steps - 1);
        (0..self.steps)
            .map(|i| self.min + (self.max - self.min) * f64::from(i) / last)
            .collect()
    }
}

/// Settings for the row and column labels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Labels {
    /// Text height, millimetres.
    pub size: f64,
    /// Engraving speed for the label text, mm/min.
    pub speed: f64,
    /// Engraving power for the label text, `0.0..=1.0`.
    pub power: f64,
}

/// Everything that defines a card.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialTest {
    pub mode: TestMode,
    /// Swept across the columns, mm/min.
    pub speed: Sweep,
    /// Swept up the rows, `0.0..=1.0`.
    pub power: Sweep,
    /// Side of each square, millimetres.
    pub cell_size: f64,
    /// Space between squares, millimetres.
    pub gap: f64,
    /// Scan-line spacing for [`TestMode::Fill`], millimetres.
    pub interval: f64,
    /// Times round each outline for [`TestMode::Line`].
    pub passes: u32,
    pub air_assist: bool,
    /// `None` for an unlabelled card.
    pub labels: Option<Labels>,
}

impl Default for MaterialTest {
    fn default() -> Self {
        Self {
            mode: TestMode::Fill,
            speed: Sweep {
                min: 1000.0,
                max: 3000.0,
                steps: 5,
            },
            power: Sweep {
                min: 0.1,
                max: 0.5,
                steps: 5,
            },
            cell_size: 5.0,
            gap: 1.5,
            interval: 0.1,
            passes: 1,
            air_assist: false,
            labels: Some(Labels {
                size: 2.5,
                speed: 3000.0,
                power: 0.1,
            }),
        }
    }
}

/// Most steps either axis may have.
///
/// Fifteen by fifteen is 225 cells — already far more than anyone reads off a
/// card. Above that the request is a typo, not a test.
pub const MAX_STEPS: u32 = 15;

/// Space between a label and the cells it names, millimetres.
const LABEL_GAP: f64 = 1.0;

/// Layer index the cells report as, for preview colour and job progress.
const CELL_LAYER: u8 = 0;
/// Layer index the labels report as, so the preview tells them apart.
const LABEL_LAYER: u8 = 1;

/// A built card.
#[derive(Debug, Clone)]
pub struct Card {
    pub toolpath: Toolpath,
    /// The burned area. Sits as near the origin as the run-up to its scan
    /// lines allows.
    pub footprint: Rect,
    /// Whether labels were drawn. False when they were asked for but no font
    /// could be found — the card still runs, it is just not self-describing.
    pub labelled: bool,
}

/// Why a card could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct MaterialTestError(String);

fn invalid(message: impl Into<String>) -> MaterialTestError {
    MaterialTestError(message.into())
}

fn check(test: &MaterialTest) -> Result<(), MaterialTestError> {
    for (name, sweep) in [("speed", test.speed), ("power", test.power)] {
        if sweep.steps == 0 || sweep.steps > MAX_STEPS {
            return Err(invalid(format!(
                "{name} needs between 1 and {MAX_STEPS} steps"
            )));
        }
        if !sweep.min.is_finite() || !sweep.max.is_finite() {
            return Err(invalid(format!("{name} range is not a number")));
        }
    }
    if test.speed.min <= 0.0 || test.speed.max <= 0.0 {
        return Err(invalid("speed must be above zero"));
    }
    for p in [test.power.min, test.power.max] {
        if !(0.0..=1.0).contains(&p) {
            return Err(invalid("power must be between 0% and 100%"));
        }
    }
    if !(1.0..=100.0).contains(&test.cell_size) {
        return Err(invalid("cell size must be between 1 and 100 mm"));
    }
    if !(0.0..=50.0).contains(&test.gap) {
        return Err(invalid("gap must be between 0 and 50 mm"));
    }
    if test.mode == TestMode::Fill && !(0.02..=2.0).contains(&test.interval) {
        return Err(invalid("interval must be between 0.02 and 2 mm"));
    }
    if test.mode == TestMode::Line && !(1..=20).contains(&test.passes) {
        return Err(invalid("passes must be between 1 and 20"));
    }
    if let Some(labels) = test.labels {
        if !(1.0..=20.0).contains(&labels.size) {
            return Err(invalid("label size must be between 1 and 20 mm"));
        }
        if !labels.speed.is_finite() || labels.speed <= 0.0 {
            return Err(invalid("label speed must be above zero"));
        }
        if !(0.0..=1.0).contains(&labels.power) {
            return Err(invalid("label power must be between 0% and 100%"));
        }
    }
    Ok(())
}

/// Power as a label: `40%`, or `12.5%` when it is not a whole percent.
fn power_label(power: f64) -> String {
    let percent = power * 100.0;
    if (percent - percent.round()).abs() < 1e-6 {
        format!("{percent:.0}%")
    } else {
        format!("{percent:.1}%")
    }
}

/// Speed as a label: whole mm/min.
fn speed_label(speed: f64) -> String {
    format!("{speed:.0}")
}

/// Shift `path` so its bounding box's lower-left corner sits at `at`.
fn place(mut path: BezPath, at: Point) -> BezPath {
    if !path.is_empty() {
        let b = path.bounding_box();
        path.apply_affine(Affine::translate((at.x - b.x0, at.y - b.y0)));
    }
    path
}

/// Build a material test card.
///
/// `fonts` is only consulted for labels; pass `None` for an unlabelled card,
/// or when no font library is available.
///
/// # Errors
///
/// Returns [`MaterialTestError`] for settings that would produce a meaningless
/// or dangerous card — a power over 100%, a zero speed, a grid too large to
/// read.
pub fn build(test: &MaterialTest, fonts: Option<&FontLibrary>) -> Result<Card, MaterialTestError> {
    check(test)?;

    let speeds = test.speed.values();
    let powers = test.power.values();

    // Shape every label first, at the origin, so the margins can be sized to
    // the widest one before anything is placed.
    let label_text = |text: String, size: f64| {
        fonts.map_or_else(BezPath::new, |fonts| {
            fonts.outline(&TextSpec {
                text,
                size_mm: size,
                ..TextSpec::default()
            })
        })
    };

    let (row_labels, column_labels): (Vec<BezPath>, Vec<BezPath>) = match test.labels {
        Some(labels) => (
            powers
                .iter()
                .map(|&p| label_text(power_label(p), labels.size))
                .collect(),
            speeds
                .iter()
                .map(|&s| {
                    // Turned to run up the page. Speeds are four or five digits
                    // and a column is a few millimetres wide; laid flat they
                    // would run into their neighbours.
                    let mut path = label_text(speed_label(s), labels.size);
                    path.apply_affine(Affine::rotate(std::f64::consts::FRAC_PI_2));
                    path
                })
                .collect(),
        ),
        None => (Vec::new(), Vec::new()),
    };

    let labelled = test.labels.is_some()
        && row_labels
            .iter()
            .chain(&column_labels)
            .all(|p| !p.is_empty());

    let widest = |paths: &[BezPath], horizontal: bool| {
        paths
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| {
                let b = p.bounding_box();
                if horizontal { b.width() } else { b.height() }
            })
            .fold(0.0_f64, f64::max)
    };

    let (left_margin, bottom_margin) = if labelled {
        (
            widest(&row_labels, true) + LABEL_GAP,
            widest(&column_labels, false) + LABEL_GAP,
        )
    } else {
        (0.0, 0.0)
    };

    let pitch = test.cell_size + test.gap;
    let cell_origin = |column: usize, row: usize| {
        #[allow(clippy::cast_precision_loss)]
        Point::new(
            left_margin + column as f64 * pitch,
            bottom_margin + row as f64 * pitch,
        )
    };

    let mut toolpath = Toolpath::new();
    let mut head = Point::new(0.0, 0.0);

    if labelled && let Some(labels) = test.labels {
        let mut placed: Vec<BezPath> = Vec::new();

        for (row, path) in row_labels.into_iter().enumerate() {
            let b = path.bounding_box();
            let cell = cell_origin(0, row);
            // Right-aligned against the grid, centred on the row.
            placed.push(place(
                path,
                Point::new(
                    left_margin - LABEL_GAP - b.width(),
                    cell.y + (test.cell_size - b.height()) / 2.0,
                ),
            ));
        }
        for (column, path) in column_labels.into_iter().enumerate() {
            let b = path.bounding_box();
            let cell = cell_origin(column, 0);
            // Top-aligned against the grid, centred on the column.
            placed.push(place(
                path,
                Point::new(
                    cell.x + (test.cell_size - b.width()) / 2.0,
                    bottom_margin - LABEL_GAP - b.height(),
                ),
            ));
        }

        toolpath.push(Op::LayerMark {
            layer: LABEL_LAYER,
            name: "material test labels".to_string(),
        });
        toolpath.push(Op::SetLaser {
            on: true,
            mode: LaserMode::Dynamic,
        });
        let settings = CutSettings {
            speed: labels.speed,
            max_power: labels.power,
            interval: test.interval.clamp(0.05, 0.2),
            ..CutSettings::default()
        };
        for path in &placed {
            // All of one label's contours together, so the counter of a 0 or
            // the hole in a % is left clear rather than filled in.
            let contours = flatten_bezpath(path, MACHINE_TOLERANCE_MM);
            head = emit_fill(&mut toolpath, &contours, &settings, head);
        }
        toolpath.push(Op::SetLaser {
            on: false,
            mode: LaserMode::Dynamic,
        });
    }

    if test.air_assist {
        toolpath.push(Op::AirAssist { on: true });
    }
    toolpath.push(Op::SetLaser {
        on: true,
        mode: LaserMode::Dynamic,
    });

    for (row, &power) in powers.iter().enumerate() {
        // One mark per row, so the job's progress reads "power 30%" rather
        // than a line number while the card is running.
        toolpath.push(Op::LayerMark {
            layer: CELL_LAYER,
            name: format!("power {}", power_label(power)),
        });

        for (column, &speed) in speeds.iter().enumerate() {
            let at = cell_origin(column, row);
            let square = Polyline::from_points(
                [
                    at,
                    Point::new(at.x + test.cell_size, at.y),
                    Point::new(at.x + test.cell_size, at.y + test.cell_size),
                    Point::new(at.x, at.y + test.cell_size),
                ],
                true,
            );

            match test.mode {
                TestMode::Fill => {
                    let settings = CutSettings {
                        speed,
                        max_power: power,
                        interval: test.interval,
                        ..CutSettings::default()
                    };
                    head = emit_fill(&mut toolpath, &[square], &settings, head);
                }
                TestMode::Line => {
                    toolpath.push(Op::Rapid { to: at });
                    for _ in 0..test.passes {
                        for &to in square.points.iter().skip(1).chain(std::iter::once(&at)) {
                            toolpath.push(Op::Cut {
                                to,
                                feed: speed,
                                power,
                            });
                        }
                    }
                    head = at;
                }
            }
        }
    }

    toolpath.push(Op::SetLaser {
        on: false,
        mode: LaserMode::Dynamic,
    });
    if test.air_assist {
        toolpath.push(Op::AirAssist { on: false });
    }
    // Scan lines run up from outside the shape they burn, which for the left
    // edge of the card is off the bed: X-2 on a machine that stops at X0.
    // Moving the whole card over leaves room for it.
    let shift = toolpath.bounds().map_or(Point::ZERO, |b| {
        Point::new((-b.x0).max(0.0), (-b.y0).max(0.0))
    });
    // A card is straight lines throughout, so there are no arcs to move.
    for op in &mut toolpath.ops {
        if let Op::Rapid { to } | Op::Cut { to, .. } = op {
            *to = Point::new(to.x + shift.x, to.y + shift.y);
        }
    }
    toolpath.origin = Some(Point::new(0.0, 0.0));

    #[allow(clippy::cast_precision_loss)]
    let footprint = Rect::new(
        shift.x,
        shift.y,
        shift.x + left_margin + speeds.len() as f64 * pitch - test.gap,
        shift.y + bottom_margin + powers.len() as f64 * pitch - test.gap,
    );

    Ok(Card {
        toolpath,
        footprint,
        labelled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small unlabelled card, for tests that do not care about text.
    fn plain(mode: TestMode) -> MaterialTest {
        MaterialTest {
            mode,
            speed: Sweep {
                min: 1000.0,
                max: 3000.0,
                steps: 3,
            },
            power: Sweep {
                min: 0.2,
                max: 0.6,
                steps: 3,
            },
            labels: None,
            ..MaterialTest::default()
        }
    }

    /// Burning cuts as `(endpoint, feed, power)`.
    fn burns(tp: &Toolpath) -> Vec<(Point, f64, f64)> {
        tp.ops
            .iter()
            .filter_map(|op| match op {
                Op::Cut { to, feed, power } if *power > 0.0 => Some((*to, *feed, *power)),
                _ => None,
            })
            .collect()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_sweep_spans_its_range_inclusively() {
        let sweep = Sweep {
            min: 0.1,
            max: 0.5,
            steps: 5,
        };
        let values = sweep.values();
        assert_eq!(values.len(), 5);
        for (got, want) in values.iter().zip([0.1, 0.2, 0.3, 0.4, 0.5]) {
            assert!(close(*got, want), "{values:?}");
        }
    }

    #[test]
    fn a_single_step_tests_the_minimum_alone() {
        // Not a division by zero, and not the midpoint.
        let sweep = Sweep {
            min: 0.3,
            max: 0.9,
            steps: 1,
        };
        assert_eq!(sweep.values(), vec![0.3]);
    }

    #[test]
    fn every_combination_is_burned_exactly_once_per_cell() {
        let test = plain(TestMode::Line);
        let card = build(&test, None).expect("builds");

        let mut seen: Vec<(i64, i64)> = burns(&card.toolpath)
            .iter()
            .map(|(_, feed, power)| (feed.round() as i64, (power * 1000.0).round() as i64))
            .collect();
        seen.sort_unstable();
        seen.dedup();

        let mut want = Vec::new();
        for s in test.speed.values() {
            for p in test.power.values() {
                want.push((s.round() as i64, (p * 1000.0).round() as i64));
            }
        }
        want.sort_unstable();
        assert_eq!(seen, want, "some speed/power pair is missing or extra");
    }

    #[test]
    fn each_cell_burns_inside_its_own_square() {
        // The property that makes a card readable. If a cell's settings leaked
        // into its neighbour, the square you picked would not be the setting
        // that burned it.
        let test = plain(TestMode::Fill);
        let card = build(&test, None).expect("builds");
        let pitch = test.cell_size + test.gap;

        for (to, feed, power) in burns(&card.toolpath) {
            let column = test
                .speed
                .values()
                .iter()
                .position(|s| close(*s, feed))
                .expect("feed is one of the swept speeds");
            let row = test
                .power
                .values()
                .iter()
                .position(|p| close(*p, power))
                .expect("power is one of the swept powers");

            #[allow(clippy::cast_precision_loss)]
            let (x0, y0) = (
                card.footprint.x0 + column as f64 * pitch,
                card.footprint.y0 + row as f64 * pitch,
            );
            let tolerance = 1e-6;
            assert!(
                to.x >= x0 - tolerance
                    && to.x <= x0 + test.cell_size + tolerance
                    && to.y >= y0 - tolerance
                    && to.y <= y0 + test.cell_size + tolerance,
                "{feed} mm/min at {power} burned at {to:?}, outside its cell at ({x0}, {y0})"
            );
        }
    }

    #[test]
    fn the_head_never_leaves_the_corner_of_the_bed() {
        // The run-up to each scan line reaches past the card's left edge. With
        // the card hard against X0 that asked for X-2, a limit alarm on any
        // machine that has limits.
        for mode in [TestMode::Fill, TestMode::Line] {
            let card = build(&plain(mode), None).expect("builds");
            let b = card.toolpath.bounds().expect("moves");
            assert!(b.x0 >= 0.0 && b.y0 >= 0.0, "{mode:?} reaches {b:?}");
        }
    }

    #[test]
    fn the_mildest_row_burns_first() {
        // A setting far too hot for the material shows up on an early, gentle
        // row, with the aggressive end of the card still unburned.
        let test = plain(TestMode::Fill);
        let card = build(&test, None).expect("builds");
        let first = burns(&card.toolpath)[0];
        assert!(close(first.2, test.power.min), "first burn at {}", first.2);
    }

    #[test]
    fn power_rises_up_the_card() {
        let test = plain(TestMode::Line);
        let card = build(&test, None).expect("builds");
        let lowest_y = |power: f64| {
            burns(&card.toolpath)
                .iter()
                .filter(|(_, _, p)| close(*p, power))
                .map(|(to, _, _)| to.y)
                .fold(f64::MAX, f64::min)
        };
        assert!(lowest_y(0.2) < lowest_y(0.4));
        assert!(lowest_y(0.4) < lowest_y(0.6));
    }

    #[test]
    fn line_mode_goes_round_each_square_once_per_pass() {
        let mut test = plain(TestMode::Line);
        test.passes = 3;
        let card = build(&test, None).expect("builds");
        // Nine cells, four sides, three passes.
        assert_eq!(burns(&card.toolpath).len(), 9 * 4 * 3);
    }

    #[test]
    fn the_card_ends_with_the_laser_off() {
        let card = build(&plain(TestMode::Fill), None).expect("builds");
        let last_laser = card.toolpath.ops.iter().rev().find_map(|op| match op {
            Op::SetLaser { on, .. } => Some(*on),
            _ => None,
        });
        assert_eq!(last_laser, Some(false));
    }

    #[test]
    fn air_assist_brackets_the_cells_when_asked() {
        let mut test = plain(TestMode::Fill);
        test.air_assist = true;
        let card = build(&test, None).expect("builds");
        let air: Vec<bool> = card
            .toolpath
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::AirAssist { on } => Some(*on),
                _ => None,
            })
            .collect();
        assert_eq!(air, vec![true, false]);
    }

    #[test]
    fn an_unlabelled_footprint_is_just_the_grid() {
        // Three 5mm cells with 1.5mm gaps: 3 * 6.5 - 1.5.
        let card = build(&plain(TestMode::Fill), None).expect("builds");
        assert!(close(card.footprint.width(), 18.0), "{:?}", card.footprint);
        assert!(close(card.footprint.height(), 18.0), "{:?}", card.footprint);
        assert!(!card.labelled);
    }

    #[test]
    fn labels_without_a_font_still_build_a_card() {
        // A machine with no usable font must still be able to run a test; the
        // card is just not self-describing.
        let mut test = plain(TestMode::Fill);
        test.labels = MaterialTest::default().labels;
        let card = build(&test, None).expect("builds");
        assert!(!card.labelled);
        assert!(!burns(&card.toolpath).is_empty());
    }

    #[test]
    fn nonsense_settings_are_refused() {
        let cases: Vec<(&str, MaterialTest)> = vec![
            ("zero steps", {
                let mut t = plain(TestMode::Fill);
                t.speed.steps = 0;
                t
            }),
            ("too many steps", {
                let mut t = plain(TestMode::Fill);
                t.power.steps = MAX_STEPS + 1;
                t
            }),
            ("power over 100%", {
                let mut t = plain(TestMode::Fill);
                t.power.max = 1.5;
                t
            }),
            ("zero speed", {
                let mut t = plain(TestMode::Fill);
                t.speed.min = 0.0;
                t
            }),
            ("NaN speed", {
                let mut t = plain(TestMode::Fill);
                t.speed.max = f64::NAN;
                t
            }),
            ("zero cell", {
                let mut t = plain(TestMode::Fill);
                t.cell_size = 0.0;
                t
            }),
            ("zero passes", {
                let mut t = plain(TestMode::Line);
                t.passes = 0;
                t
            }),
        ];
        for (name, test) in cases {
            assert!(build(&test, None).is_err(), "{name} was accepted");
        }
    }

    #[test]
    fn power_labels_read_as_percentages() {
        assert_eq!(power_label(0.4), "40%");
        assert_eq!(power_label(0.125), "12.5%");
        assert_eq!(power_label(1.0), "100%");
    }

    /// Labels need a real font, which a bare build machine may lack.
    fn system_fonts() -> Option<FontLibrary> {
        let fonts = FontLibrary::system();
        fonts.fallback_family().is_some().then_some(fonts)
    }

    #[test]
    fn labels_sit_beside_the_grid_not_on_it() {
        let Some(fonts) = system_fonts() else {
            eprintln!("no system font; skipping");
            return;
        };
        let test = MaterialTest {
            labels: MaterialTest::default().labels,
            ..plain(TestMode::Fill)
        };
        let card = build(&test, Some(&fonts)).expect("builds");
        assert!(
            card.labelled,
            "a font was available but no labels were drawn"
        );

        let label_power = test.labels.expect("labels").power;
        // Cells start where the margins end; every label burn must be left of
        // or below that corner.
        let grid_corner = burns(&card.toolpath)
            .iter()
            .filter(|(_, _, p)| {
                test.power.values().iter().any(|v| close(*v, *p)) && !close(*p, label_power)
            })
            .fold(Point::new(f64::MAX, f64::MAX), |acc, (to, _, _)| {
                Point::new(acc.x.min(to.x), acc.y.min(to.y))
            });

        for (to, _, power) in burns(&card.toolpath) {
            if close(power, label_power) {
                assert!(
                    to.x < grid_corner.x || to.y < grid_corner.y,
                    "label burn at {to:?} overlaps the grid starting at {grid_corner:?}"
                );
            }
        }
    }

    #[test]
    fn labels_burn_before_the_cells() {
        let Some(fonts) = system_fonts() else {
            eprintln!("no system font; skipping");
            return;
        };
        let mut test = plain(TestMode::Fill);
        test.labels = Some(Labels {
            size: 2.5,
            speed: 3000.0,
            power: 0.05,
        });
        let card = build(&test, Some(&fonts)).expect("builds");
        let first = burns(&card.toolpath)[0];
        assert!(close(first.2, 0.05), "first burn at power {}", first.2);
    }

    #[test]
    fn the_footprint_contains_everything_burned() {
        // The footprint is what the operator is told to leave room for. If a
        // label hung outside it, the card would run off the scrap.
        let fonts = system_fonts();
        let test = MaterialTest::default();
        let card = build(&test, fonts.as_ref()).expect("builds");
        let f = card.footprint;
        for (to, _, _) in burns(&card.toolpath) {
            assert!(
                to.x >= f.x0 - 1e-6
                    && to.x <= f.x1 + 1e-6
                    && to.y >= f.y0 - 1e-6
                    && to.y <= f.y1 + 1e-6,
                "{to:?} burned outside the footprint {f:?}"
            );
        }
    }
}
