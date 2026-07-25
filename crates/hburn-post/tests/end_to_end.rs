//! Document → toolpath → G-code, with no GUI and no hardware.
//!
//! This is the test that proves the vertical slice holds together. Everything
//! it exercises runs headless, which is the property the crate split exists to
//! guarantee.

use hburn_doc::{Document, Shape};
use hburn_geom::{BezPath, Circle, MACHINE_TOLERANCE_MM, Point, Rect, Shape as _};
use hburn_post::{DeviceProfile, GrblPost, PostProcessor};
use hburn_toolpath::{GenerateOptions, generate};

/// A 20mm calibration square at (10,10) on an enabled layer.
fn calibration_square() -> Document {
    let mut doc = Document::new();
    doc.add(Shape::path(
        Rect::new(10.0, 10.0, 30.0, 30.0).to_path(MACHINE_TOLERANCE_MM),
    ));
    let layer = doc.layer_mut(0).expect("layer 0");
    layer.output = true;
    layer.settings.speed = 900.0;
    layer.settings.max_power = 0.6;
    doc
}

fn gcode(doc: &Document) -> String {
    let toolpath = generate(doc, &GenerateOptions::default()).expect("toolpath generates");
    GrblPost.post(&toolpath, &DeviceProfile::grbl_default())
}

/// Extract every `X.. Y..` coordinate pair the program visits.
fn coordinates(gcode: &str) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let (mut x, mut y) = (0.0f64, 0.0f64);
    for line in gcode.lines() {
        if line.starts_with(';') {
            continue;
        }
        let mut moved = false;
        for word in line.split_whitespace() {
            let Some((axis, value)) = word.split_at_checked(1) else {
                continue;
            };
            let Ok(v) = value.parse::<f64>() else {
                continue;
            };
            match axis {
                "X" => {
                    x = v;
                    moved = true;
                }
                "Y" => {
                    y = v;
                    moved = true;
                }
                _ => {}
            }
        }
        if moved {
            out.push((x, y));
        }
    }
    out
}

#[test]
fn calibration_square_produces_runnable_gcode() {
    let out = gcode(&calibration_square());

    // Modal safety: absolute, metric, laser off, before anything moves.
    let header: Vec<&str> = out
        .lines()
        .filter(|l| !l.starts_with(';'))
        .take(3)
        .collect();
    assert_eq!(header, vec!["G90", "G21", "M5"]);

    // Dynamic power, and the S value scaled to the profile's $30=1000.
    assert!(out.contains("M4"), "expected dynamic power mode:\n{out}");
    assert!(out.contains("S600"), "0.6 of 1000 should be S600:\n{out}");
    assert!(out.contains("F900"), "expected the layer feed rate:\n{out}");

    // Laser is off at the end. A job that ends lit is a fire.
    assert!(
        out.trim_end().lines().rev().take(3).any(|l| l == "M5"),
        "job must end with the laser off:\n{out}"
    );
}

#[test]
fn geometry_survives_the_whole_pipeline_at_the_right_size() {
    // The end-to-end property that actually matters: a 20mm square drawn in the
    // document must still be 20mm by the time it reaches the machine. Any
    // unit slip, transform bug or tolerance error shows up right here.
    let out = gcode(&calibration_square());
    let coords = coordinates(&out);

    let xs: Vec<f64> = coords.iter().map(|(x, _)| *x).collect();
    let ys: Vec<f64> = coords.iter().map(|(_, y)| *y).collect();
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let max_y = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    assert!((min_x - 10.0).abs() < 1e-6, "min x {min_x}");
    assert!((max_x - 30.0).abs() < 1e-6, "max x {max_x}");
    assert!((min_y - 10.0).abs() < 1e-6, "min y {min_y}");
    assert!((max_y - 30.0).abs() < 1e-6, "max y {max_y}");
}

#[test]
fn circle_is_round_to_within_the_machine_tolerance() {
    let mut doc = Document::new();
    let r = 25.0;
    let centre = Point::new(100.0, 100.0);
    doc.add(Shape::path(
        Circle::new(centre, r).to_path(MACHINE_TOLERANCE_MM),
    ));
    let layer = doc.layer_mut(0).expect("layer 0");
    layer.output = true;

    let out = gcode(&doc);

    // Every emitted point must sit on the circle, within the flattening budget
    // plus the rounding introduced by 3-decimal coordinate formatting.
    let budget = 2.0 * MACHINE_TOLERANCE_MM + 0.001;
    for (x, y) in coordinates(&out) {
        let deviation = (((x - centre.x).powi(2) + (y - centre.y).powi(2)).sqrt() - r).abs();
        assert!(
            deviation <= budget,
            "point ({x},{y}) is {deviation}mm off the circle"
        );
    }
}

#[test]
fn multiple_layers_are_emitted_in_layer_order_with_their_own_settings() {
    let mut doc = Document::new();
    doc.add(
        Shape::path(Rect::new(0.0, 0.0, 10.0, 10.0).to_path(MACHINE_TOLERANCE_MM)).with_layer(0),
    );
    doc.add(
        Shape::path(Rect::new(50.0, 0.0, 60.0, 10.0).to_path(MACHINE_TOLERANCE_MM)).with_layer(1),
    );

    for (index, speed, power) in [(0u8, 500.0, 0.3), (1u8, 1500.0, 0.9)] {
        let layer = doc.layer_mut(index).expect("layer exists");
        layer.output = true;
        layer.settings.speed = speed;
        layer.settings.max_power = power;
    }

    let out = gcode(&doc);
    let layer0 = out.find("; layer 0").expect("layer 0 marked");
    let layer1 = out.find("; layer 1").expect("layer 1 marked");
    assert!(layer0 < layer1, "layers must be emitted in order");

    assert!(out.contains("F500") && out.contains("S300"));
    assert!(out.contains("F1500") && out.contains("S900"));
}

#[test]
fn an_empty_document_never_reaches_the_post_processor() {
    // Generation fails first, so there is no way to produce a G-code file that
    // homes and fires at nothing.
    let doc = Document::new();
    assert!(generate(&doc, &GenerateOptions::default()).is_err());
}

#[test]
fn profile_max_spindle_changes_the_output_for_the_same_document() {
    // The most common real-world misconfiguration: a job posted for $30=1000
    // sent to a board set to 255 runs everything clipped at full power.
    let doc = calibration_square();
    let toolpath = generate(&doc, &GenerateOptions::default()).expect("generates");

    let mut p1000 = DeviceProfile::grbl_default();
    p1000.max_spindle_value = 1000.0;
    let mut p255 = DeviceProfile::grbl_default();
    p255.max_spindle_value = 255.0;

    let a = GrblPost.post(&toolpath, &p1000);
    let b = GrblPost.post(&toolpath, &p255);

    assert!(a.contains("S600"));
    assert!(b.contains("S153"), "0.6 of 255 should be S153:\n{b}");
    assert_ne!(a, b);
}

#[test]
fn print_calibration_square_gcode() {
    // Not an assertion — this exists so the actual bytes that would go to a
    // machine are visible with `cargo test -- --nocapture`, and so a reviewer
    // can eyeball them without a laser attached.
    let out = gcode(&calibration_square());
    println!("\n--- 20mm calibration square, generic GRBL ---\n{out}");
    assert!(!out.is_empty());
}

#[test]
fn generated_program_stays_within_the_bed() {
    let doc = calibration_square();
    assert!(!doc.exceeds_bed());

    let mut oversized = Document::new();
    oversized.add(Shape::path(
        Rect::new(0.0, 0.0, 500.0, 500.0).to_path(MACHINE_TOLERANCE_MM),
    ));
    oversized.layer_mut(0).expect("layer 0").output = true;
    assert!(
        oversized.exceeds_bed(),
        "a job larger than the bed must be detectable before it runs"
    );
}

/// The toolpath a shape produces must not depend on how the shape got there —
/// a translated path and a pre-translated path must cut identically.
#[test]
fn transform_and_baked_geometry_agree() {
    let mut transformed = Document::new();
    let mut shape = Shape::path(BezPath::from_vec(
        Rect::new(0.0, 0.0, 20.0, 20.0)
            .to_path(MACHINE_TOLERANCE_MM)
            .elements()
            .to_vec(),
    ));
    shape.transform = hburn_geom::Affine::translate((10.0, 10.0));
    transformed.add(shape);
    transformed.layer_mut(0).expect("layer 0").output = true;

    let baked = calibration_square();

    assert_eq!(
        coordinates(&gcode(&transformed)),
        coordinates(&gcode(&baked))
    );
}
