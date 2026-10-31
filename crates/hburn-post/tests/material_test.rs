//! A material test card, posted to G-code.
//!
//! The card's whole value rests on one thing: the power written on a square is
//! the power that burned it. That crosses two crates — the card is built as a
//! normalised toolpath, and only the post-processor turns 40% into `S400` —
//! so it is checked here, at the far end, rather than trusted.

use hburn_post::{DeviceProfile, GrblPost, PostProcessor};
use hburn_toolpath::{MaterialTest, Sweep, TestMode, material_test};

fn card() -> MaterialTest {
    MaterialTest {
        mode: TestMode::Line,
        speed: Sweep {
            min: 1000.0,
            max: 2000.0,
            steps: 2,
        },
        power: Sweep {
            min: 0.1,
            max: 0.5,
            steps: 5,
        },
        labels: None,
        ..MaterialTest::default()
    }
}

/// Every `S` value the program sets, in order of first appearance.
fn s_values(gcode: &str) -> Vec<u32> {
    let mut seen = Vec::new();
    for line in gcode.lines().filter(|l| !l.starts_with(';')) {
        for word in line.split_whitespace() {
            if let Some(v) = word.strip_prefix('S').and_then(|v| v.parse::<f64>().ok()) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let v = v.round() as u32;
                if v > 0 && !seen.contains(&v) {
                    seen.push(v);
                }
            }
        }
    }
    seen
}

#[test]
fn each_row_reaches_the_machine_at_its_labelled_power() {
    let built = material_test::build(&card(), None).expect("builds");
    let gcode = GrblPost.post(&built.toolpath, &DeviceProfile::grbl_default());

    // $30 = 1000 on the stock profile, so 10%..50% is S100..S500.
    assert_eq!(s_values(&gcode), vec![100, 200, 300, 400, 500]);
}

#[test]
fn power_is_scaled_to_the_machines_own_maximum() {
    // A board set to $30=255 must see 50% as S128, not S500 — which it would
    // clip to full power, burning every square on the card the same.
    let built = material_test::build(&card(), None).expect("builds");
    let mut profile = DeviceProfile::grbl_default();
    profile.max_spindle_value = 255.0;
    let gcode = GrblPost.post(&built.toolpath, &profile);

    let values = s_values(&gcode);
    assert_eq!(values.first(), Some(&26), "10% of 255, rounded");
    assert_eq!(values.last(), Some(&128), "50% of 255, rounded");
    assert!(values.iter().all(|&s| s <= 255), "{values:?} exceeds $30");
}

#[test]
fn each_column_reaches_the_machine_at_its_labelled_speed() {
    let built = material_test::build(&card(), None).expect("builds");
    let gcode = GrblPost.post(&built.toolpath, &DeviceProfile::grbl_default());
    assert!(gcode.contains("F1000"), "slow column missing");
    assert!(gcode.contains("F2000"), "fast column missing");
}
