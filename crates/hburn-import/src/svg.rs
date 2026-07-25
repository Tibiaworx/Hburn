//! SVG import.
//!
//! Parsing goes through [`usvg`], which resolves references, styles, units,
//! `viewBox` and nested transforms into a flat typed tree. Hand-parsing SVG to
//! avoid the dependency would mean reimplementing all of that, badly.

use crate::ImportError;
use hburn_doc::{Document, Shape};
use hburn_geom::{Affine, BezPath, Point};
use std::collections::HashMap;

/// Millimetres per CSS inch. SVG user units are CSS pixels at 96 dpi.
const MM_PER_INCH: f64 = 25.4;

/// Default rendering resolution assumed for unitless SVG coordinates.
///
/// 96 dpi is the CSS reference and what Inkscape 1.x and modern browsers use.
/// Older Inkscape files authored at 90 dpi import ~6.7% too small; the option
/// exists so that can be corrected without editing the file.
pub const DEFAULT_DPI: f32 = 96.0;

/// How to interpret an incoming SVG.
#[derive(Debug, Clone)]
pub struct SvgOptions {
    /// Resolution used to convert unitless user units to millimetres.
    pub dpi: f32,
    /// Put each distinct stroke/fill colour on its own layer.
    ///
    /// Colour-per-operation is the standard workflow — red for cuts, blue for
    /// scores — so honouring it on import saves reassigning every shape by
    /// hand. Colours are assigned to layers in order of first appearance.
    pub colors_to_layers: bool,
    /// Move the imported artwork so its lower-left corner sits at the origin.
    pub move_to_origin: bool,
}

impl Default for SvgOptions {
    fn default() -> Self {
        Self {
            dpi: DEFAULT_DPI,
            colors_to_layers: true,
            move_to_origin: false,
        }
    }
}

/// Parse SVG source into a new document.
///
/// # Errors
///
/// Returns [`ImportError::Svg`] if the document cannot be parsed, and
/// [`ImportError::NoGeometry`] if it parsed but contained no usable paths —
/// which is a distinct and more actionable failure than "invalid file".
pub fn import_svg_str(source: &str, opts: &SvgOptions) -> Result<Document, ImportError> {
    let mut usvg_opts = usvg::Options {
        dpi: if opts.dpi.is_finite() && opts.dpi > 0.0 {
            opts.dpi
        } else {
            DEFAULT_DPI
        },
        ..Default::default()
    };
    // Text is converted to outlines in M6; without a font database usvg simply
    // drops text nodes, which is better than emitting garbage geometry.
    usvg_opts.fontdb_mut().load_system_fonts();

    let tree =
        usvg::Tree::from_str(source, &usvg_opts).map_err(|e| ImportError::Svg(e.to_string()))?;

    let scale = f64::from(MM_PER_INCH as f32 / usvg_opts.dpi);
    let height_mm = f64::from(tree.size().height()) * scale;

    // SVG is Y-down with the origin at the top-left of the viewport; Hburn is
    // Y-up with the origin at the bed's front-left. Scale to millimetres and
    // flip Y about the document height in one transform.
    let to_bed = Affine::new([scale, 0.0, 0.0, -scale, 0.0, height_mm]);

    let mut doc = Document::new();
    let mut palette: HashMap<u32, u8> = HashMap::new();

    collect(tree.root(), to_bed, opts, &mut doc, &mut palette);

    if doc.is_empty() {
        return Err(ImportError::NoGeometry);
    }

    // Give every layer that received geometry a sensible starting state. The
    // colour is carried over so the canvas looks like the source file.
    for (&rgb, &layer_index) in &palette {
        if let Some(layer) = doc.layer_mut(layer_index) {
            layer.color = [
                f32::from(u8::try_from((rgb >> 16) & 0xFF).unwrap_or(0)) / 255.0,
                f32::from(u8::try_from((rgb >> 8) & 0xFF).unwrap_or(0)) / 255.0,
                f32::from(u8::try_from(rgb & 0xFF).unwrap_or(0)) / 255.0,
                1.0,
            ];
        }
    }

    if opts.move_to_origin {
        doc.translate_to(Point::new(0.0, 0.0));
    }

    Ok(doc)
}

/// Walk the resolved tree, emitting a shape per path.
fn collect(
    group: &usvg::Group,
    to_bed: Affine,
    opts: &SvgOptions,
    doc: &mut Document,
    palette: &mut HashMap<u32, u8>,
) {
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect(child, to_bed, opts, doc, palette),

            usvg::Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }
                // `Path::data()` is in the node's *local* coordinates despite
                // what usvg's doc comment suggests — verified by the nested
                // -transform and mm-sizing tests below, which both fail if the
                // node transform is skipped. `abs_transform()` carries the whole
                // ancestor chain including the root viewBox-to-size scale, which
                // is what converts user units into the document's real size.
                let node = to_bed * to_affine(path.abs_transform());
                let Some(bez) = convert_path(path.data(), node) else {
                    continue;
                };

                let layer = if opts.colors_to_layers {
                    assign_layer(path, palette)
                } else {
                    0
                };

                let name = if path.id().is_empty() {
                    String::new()
                } else {
                    path.id().to_string()
                };
                doc.add(Shape::path(bez).with_layer(layer).with_name(name));
            }

            // Raster images arrive in M2 and text outlines in M6. Logged rather
            // than silently dropped, so a user whose artwork half-imported can
            // see why.
            usvg::Node::Image(_) => log::warn!("SVG image element skipped (not implemented)"),
            usvg::Node::Text(_) => log::warn!("SVG text element skipped (not implemented)"),
        }
    }
}

/// Map a path's colour to a layer index, allocating a new layer per colour.
fn assign_layer(path: &usvg::Path, palette: &mut HashMap<u32, u8>) -> u8 {
    // Prefer stroke: for laser work an outline is what will be cut, and a fill
    // colour is usually incidental to how the artwork was drawn.
    let rgb = path
        .stroke()
        .and_then(|s| paint_rgb(s.paint()))
        .or_else(|| path.fill().and_then(|f| paint_rgb(f.paint())))
        .unwrap_or(0);

    let next = u8::try_from(palette.len()).unwrap_or(u8::MAX);
    *palette.entry(rgb).or_insert_with(|| {
        // Wrap rather than overflow past the 30 cut layers. A file with more
        // than 30 colours reuses layers, which is better than refusing to open.
        next % u8::try_from(hburn_doc::CUT_LAYER_COUNT).unwrap_or(30)
    })
}

/// Packed `0xRRGGBB` for a solid paint, or `None` for gradients and patterns.
fn paint_rgb(paint: &usvg::Paint) -> Option<u32> {
    match paint {
        usvg::Paint::Color(c) => {
            Some((u32::from(c.red) << 16) | (u32::from(c.green) << 8) | u32::from(c.blue))
        }
        _ => None,
    }
}

/// Convert a usvg transform to a kurbo one.
///
/// usvg: `x' = sx·x + kx·y + tx`, `y' = ky·x + sy·y + ty`.
/// kurbo `Affine::new([a,b,c,d,e,f])`: `x' = a·x + c·y + e`, `y' = b·x + d·y + f`.
/// The middle two are therefore swapped, not copied straight across.
fn to_affine(t: usvg::Transform) -> Affine {
    Affine::new([
        f64::from(t.sx),
        f64::from(t.ky),
        f64::from(t.kx),
        f64::from(t.sy),
        f64::from(t.tx),
        f64::from(t.ty),
    ])
}

/// Convert a tiny-skia path to a kurbo [`BezPath`], applying `transform`.
fn convert_path(path: &usvg::tiny_skia_path::Path, transform: Affine) -> Option<BezPath> {
    let mut out = BezPath::new();
    let mut any = false;

    let map = |p: usvg::tiny_skia_path::Point| -> Point {
        transform * Point::new(f64::from(p.x), f64::from(p.y))
    };

    for segment in path.segments() {
        match segment {
            usvg::tiny_skia_path::PathSegment::MoveTo(p) => {
                out.move_to(map(p));
                any = true;
            }
            usvg::tiny_skia_path::PathSegment::LineTo(p) => out.line_to(map(p)),
            usvg::tiny_skia_path::PathSegment::QuadTo(c, p) => out.quad_to(map(c), map(p)),
            usvg::tiny_skia_path::PathSegment::CubicTo(c1, c2, p) => {
                out.curve_to(map(c1), map(c2), map(p));
            }
            usvg::tiny_skia_path::PathSegment::Close => out.close_path(),
        }
    }

    any.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 100x80mm document containing a 50x40mm rectangle at (10,10) from the
    /// SVG top-left.
    const RECT_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg"
         width="100mm" height="80mm" viewBox="0 0 100 80">
        <rect x="10" y="10" width="50" height="40" fill="none" stroke="#ff0000"/>
    </svg>"##;

    #[test]
    fn a_100mm_wide_svg_imports_as_100mm() {
        // The property that matters most: something drawn 50mm wide in Inkscape
        // must be 50mm on the bed. Every unit bug shows up here.
        let doc = import_svg_str(RECT_SVG, &SvgOptions::default()).expect("imports");
        let bounds = doc.bounds().expect("has bounds");

        assert!(
            (bounds.width() - 50.0).abs() < 0.01,
            "width {}mm, expected 50mm",
            bounds.width()
        );
        assert!(
            (bounds.height() - 40.0).abs() < 0.01,
            "height {}mm, expected 40mm",
            bounds.height()
        );
    }

    #[test]
    fn y_axis_is_flipped_from_svg_to_bed_coordinates() {
        // SVG measures Y down from the top; the bed measures Y up from the
        // front. A rect 10mm below the SVG top must land 30mm above the bed
        // origin: 80 (doc height) - 10 (offset) - 40 (rect height).
        let doc = import_svg_str(RECT_SVG, &SvgOptions::default()).expect("imports");
        let b = doc.bounds().expect("has bounds");

        assert!((b.x0 - 10.0).abs() < 0.01, "x0 {}", b.x0);
        assert!((b.y0 - 30.0).abs() < 0.01, "y0 {} should be 80-10-40", b.y0);
    }

    #[test]
    fn unitless_coordinates_use_the_dpi_setting() {
        // No unit suffix: 96 user units is one inch, i.e. 25.4mm.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96">
            <rect x="0" y="0" width="96" height="96" fill="none" stroke="#000"/>
        </svg>"##;
        let doc = import_svg_str(svg, &SvgOptions::default()).expect("imports");
        let b = doc.bounds().expect("has bounds");
        assert!((b.width() - 25.4).abs() < 0.01, "width {}mm", b.width());
    }

    #[test]
    fn a_lower_dpi_scales_the_artwork_up() {
        // Legacy Inkscape files authored at 90dpi come in ~6.7% small at 96dpi.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="90">
            <rect x="0" y="0" width="90" height="90" fill="none" stroke="#000"/>
        </svg>"##;
        let doc = import_svg_str(
            svg,
            &SvgOptions {
                dpi: 90.0,
                ..Default::default()
            },
        )
        .expect("imports");
        let b = doc.bounds().expect("has bounds");
        assert!((b.width() - 25.4).abs() < 0.01, "width {}mm", b.width());
    }

    #[test]
    fn nested_transforms_are_not_applied_twice() {
        // usvg resolves transforms into the path data. Applying abs_transform
        // again would place this rect at 40,40 instead of 20,20.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"
             width="100mm" height="100mm" viewBox="0 0 100 100">
            <g transform="translate(10,10)">
                <g transform="translate(10,10)">
                    <rect x="0" y="0" width="20" height="20" fill="none" stroke="#000"/>
                </g>
            </g>
        </svg>"##;
        let doc = import_svg_str(svg, &SvgOptions::default()).expect("imports");
        let b = doc.bounds().expect("has bounds");

        assert!(
            (b.x0 - 20.0).abs() < 0.01,
            "x0 {} (double-transform?)",
            b.x0
        );
        assert!((b.width() - 20.0).abs() < 0.01, "width {}", b.width());
    }

    #[test]
    fn distinct_colors_land_on_distinct_layers() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"
             width="100mm" height="100mm" viewBox="0 0 100 100">
            <rect x="0"  y="0" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="0" width="10" height="10" fill="none" stroke="#0000ff"/>
            <rect x="40" y="0" width="10" height="10" fill="none" stroke="#ff0000"/>
        </svg>"##;
        let doc = import_svg_str(svg, &SvgOptions::default()).expect("imports");

        let layers: Vec<u8> = doc.iter().map(|(_, s)| s.layer).collect();
        assert_eq!(layers.len(), 3);
        assert_eq!(layers[0], layers[2], "same colour, same layer");
        assert_ne!(layers[0], layers[1], "different colour, different layer");
    }

    #[test]
    fn color_mapping_can_be_disabled() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"
             width="100mm" height="100mm" viewBox="0 0 100 100">
            <rect x="0"  y="0" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="0" width="10" height="10" fill="none" stroke="#0000ff"/>
        </svg>"##;
        let doc = import_svg_str(
            svg,
            &SvgOptions {
                colors_to_layers: false,
                ..Default::default()
            },
        )
        .expect("imports");
        assert!(doc.iter().all(|(_, s)| s.layer == 0));
    }

    #[test]
    fn curves_survive_import() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"
             width="100mm" height="100mm" viewBox="0 0 100 100">
            <circle cx="50" cy="50" r="25" fill="none" stroke="#000"/>
        </svg>"##;
        let doc = import_svg_str(svg, &SvgOptions::default()).expect("imports");
        let b = doc.bounds().expect("has bounds");
        assert!(
            (b.width() - 50.0).abs() < 0.1,
            "circle width {}mm",
            b.width()
        );
    }

    #[test]
    fn move_to_origin_shifts_artwork_to_the_bed_corner() {
        let doc = import_svg_str(
            RECT_SVG,
            &SvgOptions {
                move_to_origin: true,
                ..Default::default()
            },
        )
        .expect("imports");
        let b = doc.bounds().expect("has bounds");
        assert!(b.x0.abs() < 1e-6 && b.y0.abs() < 1e-6, "got {b:?}");
    }

    #[test]
    fn an_svg_with_no_geometry_is_a_distinct_error() {
        // "Valid file, nothing to cut" is far more actionable than "parse
        // error", so the two must not be conflated.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm"></svg>"##;
        assert!(matches!(
            import_svg_str(svg, &SvgOptions::default()),
            Err(ImportError::NoGeometry)
        ));
    }

    #[test]
    fn malformed_svg_reports_a_parse_error() {
        assert!(matches!(
            import_svg_str("this is not svg", &SvgOptions::default()),
            Err(ImportError::Svg(_))
        ));
    }

    #[test]
    fn imported_geometry_is_cuttable_end_to_end() {
        // Guards the seam between import and the rest of the pipeline: an
        // imported document must produce a toolpath without further fixing up.
        let mut doc = import_svg_str(RECT_SVG, &SvgOptions::default()).expect("imports");
        let layer_index = doc.iter().next().expect("has a shape").1.layer;
        doc.layer_mut(layer_index).expect("layer").output = true;

        let contours: usize = doc
            .iter()
            .map(|(_, s)| {
                hburn_geom::flatten_bezpath(&s.world_path(), hburn_geom::MACHINE_TOLERANCE_MM).len()
            })
            .sum();
        assert!(contours > 0, "nothing flattened to a cuttable contour");
        assert!(!doc.exceeds_bed());
    }

    #[test]
    fn hidden_paths_are_skipped() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"
             width="100mm" height="100mm" viewBox="0 0 100 100">
            <rect x="0" y="0" width="10" height="10" fill="none" stroke="#000"/>
            <rect x="20" y="0" width="10" height="10" fill="none" stroke="#000" display="none"/>
        </svg>"##;
        let doc = import_svg_str(svg, &SvgOptions::default()).expect("imports");
        assert_eq!(doc.len(), 1, "a display:none path must not be cut");
    }
}
