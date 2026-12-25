//! Arc fitting, checked the way the controller will see it.
//!
//! Each test posts the same job twice — with arcs and with plain lines — then
//! replays both programs the way GRBL does: `G2`/`G3` centres measured from the
//! position actually written, and GRBL's own start/end radius check applied.
//! The arc program must pass that check on every arc and trace the same cut as
//! the line program, to within the fitting tolerance.

use hburn_doc::{Document, Shape};
use hburn_geom::{BezPath, Circle, Ellipse, MACHINE_TOLERANCE_MM, Point, Rect, Shape as _};
use hburn_import::SvgOptions;
use hburn_post::arcfit::ARC_TOLERANCE_MM;
use hburn_post::{DeviceProfile, GrblPost, PostProcessor};
use hburn_toolpath::{GenerateOptions, generate};
use std::collections::HashMap;

fn document(paths: Vec<BezPath>) -> Document {
    let mut doc = Document::new();
    for path in paths {
        doc.add(Shape::path(path));
    }
    let layer = doc.layer_mut(0).expect("layer 0");
    layer.output = true;
    layer.settings.speed = 6000.0;
    layer.settings.max_power = 0.3;
    doc
}

fn post(doc: &Document, fit_arcs: bool) -> String {
    let toolpath = generate(doc, &GenerateOptions::default()).expect("toolpath generates");
    let profile = DeviceProfile {
        fit_arcs,
        ..DeviceProfile::grbl_default()
    };
    GrblPost.post(&toolpath, &profile)
}

/// What a replayed program cut, and what the controller would have refused.
struct Replay {
    /// Every cutting move as a short straight piece, arcs finely subdivided.
    pieces: Vec<(Point, Point)>,
    arcs: usize,
    /// Arcs GRBL would reject with error:33.
    rejected: Vec<String>,
    lines: usize,
}

fn replay(gcode: &str) -> Replay {
    let mut out = Replay {
        pieces: Vec::new(),
        arcs: 0,
        rejected: Vec::new(),
        lines: 0,
    };
    let mut at = Point::ORIGIN;
    let mut motion = "G0";
    for line in gcode
        .lines()
        .filter(|l| !l.starts_with(';') && !l.is_empty())
    {
        out.lines += 1;
        let (mut x, mut y, mut i, mut j) = (None, None, 0.0, 0.0);
        for word in line.split_whitespace() {
            let (letter, value) = word.split_at(1);
            match (letter, value.parse::<f64>()) {
                ("G", _) if ["0", "1", "2", "3"].contains(&value) => {
                    motion = ["G0", "G1", "G2", "G3"][value.parse::<usize>().unwrap()];
                }
                ("X", Ok(v)) => x = Some(v),
                ("Y", Ok(v)) => y = Some(v),
                ("I", Ok(v)) => i = v,
                ("J", Ok(v)) => j = v,
                _ => {}
            }
        }
        if x.is_none() && y.is_none() {
            continue;
        }
        let to = Point::new(x.unwrap_or(at.x), y.unwrap_or(at.y));
        match motion {
            "G1" => out.pieces.push((at, to)),
            "G2" | "G3" => {
                out.arcs += 1;
                let center = Point::new(at.x + i, at.y + j);
                let (r0, r1) = (center.distance(at), center.distance(to));
                // grbl/gcode.c: error:33 when both limits are exceeded.
                let delta = (r0 - r1).abs();
                if delta > 0.005 && delta > 0.001 * r0 {
                    out.rejected.push(format!("{line}: radii {r0} vs {r1}"));
                }
                let a0 = (at - center).atan2();
                let mut a1 = (to - center).atan2();
                if motion == "G2" {
                    while a1 >= a0 {
                        a1 -= std::f64::consts::TAU;
                    }
                } else {
                    while a1 <= a0 {
                        a1 += std::f64::consts::TAU;
                    }
                }
                let steps = ((a1 - a0).abs() * r0 / 0.05).ceil().max(4.0) as u32;
                let mut prev = at;
                for k in 1..=steps {
                    let t = a0 + (a1 - a0) * f64::from(k) / f64::from(steps);
                    let p = if k == steps {
                        to
                    } else {
                        center + hburn_geom::Vec2::new(t.cos(), t.sin()) * r0
                    };
                    out.pieces.push((prev, p));
                    prev = p;
                }
            }
            _ => {}
        }
        at = to;
    }
    out
}

/// Nearest-piece lookup over a 1 mm grid, so large files stay fast.
struct Index<'a> {
    pieces: &'a [(Point, Point)],
    cells: HashMap<(i64, i64), Vec<usize>>,
}

impl<'a> Index<'a> {
    fn new(pieces: &'a [(Point, Point)]) -> Self {
        let mut cells: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
        for (n, (a, b)) in pieces.iter().enumerate() {
            let pad = 0.1;
            let (x0, x1) = (a.x.min(b.x) - pad, a.x.max(b.x) + pad);
            let (y0, y1) = (a.y.min(b.y) - pad, a.y.max(b.y) + pad);
            for cx in x0.floor() as i64..=x1.floor() as i64 {
                for cy in y0.floor() as i64..=y1.floor() as i64 {
                    cells.entry((cx, cy)).or_default().push(n);
                }
            }
        }
        Self { pieces, cells }
    }

    fn distance(&self, p: Point) -> f64 {
        let cell = (p.x.floor() as i64, p.y.floor() as i64);
        self.cells.get(&cell).map_or(f64::INFINITY, |list| {
            list.iter()
                .map(|&n| {
                    let (a, b) = self.pieces[n];
                    hburn_geom::distance_to_segment(p, a, b)
                })
                .fold(f64::INFINITY, f64::min)
        })
    }
}

/// Points along every piece, no more than 0.1 mm apart.
fn dense(pieces: &[(Point, Point)]) -> impl Iterator<Item = Point> + '_ {
    pieces.iter().flat_map(|&(a, b)| {
        let n = (a.distance(b) / 0.1).ceil().max(1.0) as u32;
        (0..=n).map(move |k| a.lerp(b, f64::from(k) / f64::from(n)))
    })
}

/// Fit with arcs and without, and check the two cut the same thing.
fn assert_same_cut(name: &str, doc: &Document) -> (Replay, Replay) {
    let with = replay(&post(doc, true));
    let without = replay(&post(doc, false));
    assert!(
        with.rejected.is_empty(),
        "{name}: GRBL would reject {:?}",
        with.rejected
    );

    // Both ways round, so nothing is added and nothing is dropped. The extra
    // micron covers the three-decimal rounding of the written coordinates.
    let limit = ARC_TOLERANCE_MM + 0.001;
    for (label, from, to) in [("arcs", &with, &without), ("lines", &without, &with)] {
        let index = Index::new(&to.pieces);
        let worst = dense(&from.pieces)
            .map(|p| index.distance(p))
            .fold(0.0, f64::max);
        assert!(
            worst <= limit,
            "{name}: {label} program strays {worst} mm from the other"
        );
    }
    (with, without)
}

#[test]
fn circles_become_arcs_and_cut_the_same_shape() {
    let doc = document(vec![
        Circle::new((20.0, 20.0), 1.0).to_path(MACHINE_TOLERANCE_MM),
        Circle::new((40.0, 20.0), 5.0).to_path(MACHINE_TOLERANCE_MM),
        Circle::new((100.0, 100.0), 60.0).to_path(MACHINE_TOLERANCE_MM),
    ]);
    let (with, without) = assert_same_cut("circles", &doc);
    assert!(with.arcs >= 6, "expected arcs, got {}", with.arcs);
    assert!(
        with.lines * 10 < without.lines,
        "arcs should cut the program size: {} vs {} lines",
        with.lines,
        without.lines
    );
}

#[test]
fn ellipses_and_rounded_shapes_are_reproduced_within_tolerance() {
    // Not circles anywhere, so every arc is an approximation and the stray
    // check is doing real work.
    let doc = document(vec![
        Ellipse::new((50.0, 50.0), (30.0, 8.0), 0.4).to_path(MACHINE_TOLERANCE_MM),
        kurbo::RoundedRect::new(10.0, 70.0, 60.0, 90.0, 6.0).to_path(MACHINE_TOLERANCE_MM),
        Rect::new(70.0, 70.0, 90.0, 90.0).to_path(MACHINE_TOLERANCE_MM),
    ]);
    let (with, without) = assert_same_cut("ellipse", &doc);
    assert!(
        with.lines < without.lines / 3,
        "{} vs {}",
        with.lines,
        without.lines
    );
}

#[test]
fn real_artwork_is_reproduced_within_tolerance() {
    let dir = std::path::Path::new("../../test art");
    let Ok(entries) = std::fs::read_dir(dir) else {
        eprintln!("no fixtures in {}; skipping", dir.display());
        return;
    };
    for path in entries.filter_map(Result::ok).map(|e| e.path()) {
        if path.extension().and_then(|e| e.to_str()) != Some("svg") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("readable fixture");
        let mut doc =
            hburn_import::import_svg_str(&source, &SvgOptions::default()).expect("fixture imports");
        let used: Vec<u8> = doc.iter().map(|(_, s)| s.layer).collect();
        for index in used {
            if let Some(layer) = doc.layer_mut(index) {
                layer.output = true;
            }
        }
        let (with, without) = assert_same_cut(&path.display().to_string(), &doc);
        eprintln!(
            "{}: {} lines with arcs, {} without",
            path.display(),
            with.lines,
            without.lines
        );
    }
}

#[test]
fn coarse_output_falls_back_to_lines() {
    // Two decimals can round an arc's ends far enough apart that GRBL rejects
    // it, so the post must not emit arcs at that precision.
    let doc = document(vec![
        Circle::new((20.0, 20.0), 1.0).to_path(MACHINE_TOLERANCE_MM),
    ]);
    let toolpath = generate(&doc, &GenerateOptions::default()).expect("toolpath generates");
    let profile = DeviceProfile {
        decimals: 2,
        ..DeviceProfile::grbl_default()
    };
    let gcode = GrblPost.post(&toolpath, &profile);
    let arcs = gcode
        .split_whitespace()
        .filter(|w| *w == "G2" || *w == "G3")
        .count();
    assert_eq!(arcs, 0, "{gcode}");
}

#[test]
fn arcs_survive_a_shifted_origin() {
    // With a user origin the post subtracts an offset from every coordinate;
    // I/J must be measured in the same shifted frame or every arc is wrong.
    let doc = document(vec![
        Circle::new((123.456, 78.9), 4.0).to_path(MACHINE_TOLERANCE_MM),
    ]);
    let toolpath = generate(&doc, &GenerateOptions::default()).expect("toolpath generates");
    let profile = DeviceProfile {
        start_from: hburn_post::StartFrom::UserOrigin,
        job_origin: hburn_post::JobOrigin::Center,
        ..DeviceProfile::grbl_default()
    };
    let r = replay(&GrblPost.post(&toolpath, &profile));
    assert!(r.arcs > 0 && r.rejected.is_empty(), "{:?}", r.rejected);
    // Centred on the job: the circle is now around the origin.
    for (a, _) in &r.pieces {
        assert!((a.distance(Point::ORIGIN) - 4.0).abs() < 0.03, "{a:?}");
    }
}

#[test]
fn profiles_saved_before_arcs_existed_turn_them_on() {
    // A profile saved by an older build has no `fit_arcs` field.
    let mut value = serde_json::to_value(DeviceProfile::grbl_default()).unwrap();
    value.as_object_mut().unwrap().remove("fit_arcs");
    let loaded: DeviceProfile = serde_json::from_value(value).unwrap();
    assert!(loaded.fit_arcs);
}
