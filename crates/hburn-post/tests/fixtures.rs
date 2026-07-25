//! The whole pipeline over real artwork.
//!
//! The synthetic tests elsewhere check specific behaviours against geometry
//! constructed to exercise them. These run genuine files — the kind of thing a
//! user actually opens — end to end. Real files carry the awkwardness that made
//! them worth keeping: compound paths, Inkscape's page-relative coordinates,
//! artwork that does not fit the bed.
//!
//! Fixtures live in `test art/` at the repository root. The tests skip rather
//! than fail if it is absent, so a checkout without it still passes.

use hburn_doc::Document;
use hburn_import::SvgOptions;
use hburn_post::{DeviceProfile, GrblPost, PostProcessor};
use hburn_toolpath::{GenerateOptions, generate};

/// Repository-root-relative path to the fixture directory.
fn fixture_dir() -> std::path::PathBuf {
    // Tests run with the crate root as the working directory.
    std::path::Path::new("../../test art").to_path_buf()
}

/// Every `.svg` fixture, or empty if the directory is absent.
fn svg_fixtures() -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(fixture_dir()) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
        })
        .collect();
    // Directory order is unspecified; sort so failures name a stable file.
    paths.sort();
    paths
}

fn import(path: &std::path::Path) -> Document {
    let source =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    hburn_import::import_svg_str(&source, &SvgOptions::default())
        .unwrap_or_else(|e| panic!("importing {}: {e}", path.display()))
}

/// Enable every layer that holds geometry.
fn enable_all_layers(doc: &mut Document) {
    let used: Vec<u8> = {
        let mut seen: Vec<u8> = doc.iter().map(|(_, s)| s.layer).collect();
        seen.sort_unstable();
        seen.dedup();
        seen
    };
    for index in used {
        if let Some(layer) = doc.layer_mut(index) {
            layer.output = true;
        }
    }
}

#[test]
fn every_svg_fixture_imports_with_finite_geometry() {
    let fixtures = svg_fixtures();
    if fixtures.is_empty() {
        eprintln!("no fixtures in {}; skipping", fixture_dir().display());
        return;
    }

    for path in fixtures {
        let doc = import(&path);
        let name = path.display();

        assert!(!doc.is_empty(), "{name} imported no shapes");

        let bounds = doc
            .bounds()
            .unwrap_or_else(|| panic!("{name} has no bounds"));
        assert!(
            bounds.x0.is_finite()
                && bounds.y0.is_finite()
                && bounds.x1.is_finite()
                && bounds.y1.is_finite(),
            "{name} produced non-finite bounds {bounds:?}"
        );
        assert!(
            bounds.width() > 0.0 && bounds.height() > 0.0,
            "{name} imported with zero extent"
        );
        // Nothing sane is a kilometre across; that would mean a unit error.
        assert!(
            bounds.width() < 10_000.0 && bounds.height() < 10_000.0,
            "{name} is {:.0}x{:.0}mm — unit conversion is wrong",
            bounds.width(),
            bounds.height()
        );
    }
}

#[test]
fn every_svg_fixture_posts_to_gcode() {
    let fixtures = svg_fixtures();
    if fixtures.is_empty() {
        return;
    }

    for path in fixtures {
        let name = path.display();
        let mut doc = import(&path);
        enable_all_layers(&mut doc);

        let toolpath = generate(&doc, &GenerateOptions::default())
            .unwrap_or_else(|e| panic!("{name} generated no toolpath: {e}"));
        assert!(toolpath.cut_distance() > 0.0, "{name} burns nothing");

        let gcode = GrblPost.post(&toolpath, &DeviceProfile::grbl_default());

        // Whatever the artwork, the safety envelope must hold.
        let body: Vec<&str> = gcode.lines().filter(|l| !l.starts_with(';')).collect();
        assert_eq!(body[0], "G90", "{name}: must set absolute mode first");
        assert_eq!(body[1], "G21", "{name}: must set millimetres");
        assert!(
            body.iter().rev().take(3).any(|l| *l == "M5"),
            "{name}: program must end with the laser off"
        );
        assert!(
            !gcode.contains("NaN") && !gcode.contains("inf"),
            "{name}: emitted a non-finite coordinate"
        );
    }
}

#[test]
fn moving_to_the_bed_origin_brings_artwork_into_range() {
    // Inkscape places relative to its own page, so real files routinely land
    // partly in negative coordinates — which GRBL answers with a soft-limit
    // alarm mid-cut. This is the guarantee behind Edit > Move to bed origin.
    let fixtures = svg_fixtures();
    if fixtures.is_empty() {
        return;
    }

    for path in fixtures {
        let name = path.display();
        let mut doc = import(&path);
        doc.translate_to(hburn_geom::Point::new(0.0, 0.0));

        let bounds = doc
            .bounds()
            .unwrap_or_else(|| panic!("{name} has no bounds"));
        assert!(
            bounds.x0.abs() < 1e-6 && bounds.y0.abs() < 1e-6,
            "{name} did not land on the origin: {bounds:?}"
        );

        // Anything that fits the bed at all must now be fully on it.
        if bounds.width() <= doc.meta.bed_width && bounds.height() <= doc.meta.bed_height {
            assert!(
                !doc.exceeds_bed(),
                "{name} still overruns the bed after moving to the origin"
            );
        }
    }
}

#[test]
fn a_compound_path_becomes_separate_contours() {
    // The jack-o'-lantern is one Inkscape <path> holding the whole face. If
    // subpaths were merged rather than kept separate, the eyes and mouth would
    // be joined to each other by stray cuts across the design.
    let path = fixture_dir().join("jackolatern.svg");
    if !path.exists() {
        return;
    }

    let doc = import(&path);
    assert_eq!(doc.len(), 1, "expected a single compound path element");

    let contours: Vec<_> = doc
        .iter()
        .flat_map(|(_, shape)| {
            hburn_geom::flatten_bezpath(&shape.world_path(), hburn_geom::MACHINE_TOLERANCE_MM)
        })
        .collect();

    assert!(
        contours.len() >= 4,
        "expected at least four face features, got {}",
        contours.len()
    );
    assert!(
        contours.iter().all(|c| c.closed),
        "face features must be closed, or they cannot be filled"
    );

    // Disjoint features, not nested ones: there is no pumpkin outline here, so
    // nothing should be treated as a hole.
    let tree = hburn_geom::ContainmentTree::build(&contours);
    assert!(
        (0..contours.len()).all(|i| tree.depth(i) == 0),
        "face features should be disjoint, not nested"
    );
}
