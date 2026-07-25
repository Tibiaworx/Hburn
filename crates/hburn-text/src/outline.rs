//! Shaping a string and collecting the glyph outlines it resolves to.

use crate::TextSpec;
use hburn_geom::{BezPath, Point};

/// Shape and outline every line of `spec`, appending into `path`.
///
/// The first line's baseline sits at y = 0 and subsequent lines run *downward*,
/// which in this Y-up world means decreasing y — the same direction they run on
/// a page, however the axes are labelled.
pub fn run(path: &mut BezPath, data: &[u8], index: u32, spec: &TextSpec) {
    let Some(face) = rustybuzz::Face::from_slice(data, index) else {
        log::warn!("font data could not be parsed");
        return;
    };
    let Ok(outliner) = ttf_parser::Face::parse(data, index) else {
        log::warn!("font outlines could not be parsed");
        return;
    };

    // Font units are integers on an em grid; everything below is scaled by this
    // once, so no other code has to know what an em is.
    let units_per_em = f64::from(face.units_per_em());
    if units_per_em <= 0.0 {
        return;
    }
    let scale = spec.size_mm / units_per_em;
    let line_height = spec.size_mm * spec.line_spacing;

    for (line_number, line) in spec.text.lines().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let baseline = -(line_number as f64) * line_height;
        outline_line(path, &face, &outliner, line, spec, scale, baseline);
    }
}

/// Shape one line and append its glyphs.
fn outline_line(
    path: &mut BezPath,
    face: &rustybuzz::Face<'_>,
    outliner: &ttf_parser::Face<'_>,
    line: &str,
    spec: &TextSpec,
    scale: f64,
    baseline: f64,
) {
    if line.is_empty() {
        return;
    }

    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(line);
    // Infers direction and script from the text itself, which is what makes
    // this work for anything beyond Latin without a special case per script.
    buffer.guess_segment_properties();
    let shaped = rustybuzz::shape(face, &[], buffer);

    let mut pen_x = 0.0_f64;
    for (info, position) in shaped
        .glyph_infos()
        .iter()
        .zip(shaped.glyph_positions().iter())
    {
        let glyph = ttf_parser::GlyphId(
            u16::try_from(info.glyph_id).expect("shaper returns 16-bit glyph ids"),
        );

        // Offsets position marks relative to their base glyph — accents land on
        // the letter rather than beside it.
        let origin = Point::new(
            pen_x + f64::from(position.x_offset) * scale,
            baseline + f64::from(position.y_offset) * scale,
        );
        glyph_outline(path, outliner, glyph, origin, scale);

        pen_x += f64::from(position.x_advance) * scale + spec.letter_spacing;
    }
}

/// Append one glyph's contours at `origin`.
///
/// Returns whether the glyph had any outline: spaces and control characters
/// legitimately have none.
pub fn glyph_outline(
    path: &mut BezPath,
    face: &ttf_parser::Face<'_>,
    glyph: ttf_parser::GlyphId,
    origin: Point,
    scale: f64,
) -> bool {
    let mut builder = Builder {
        path,
        origin,
        scale,
        open: false,
    };
    let outlined = face.outline_glyph(glyph, &mut builder).is_some();
    // A font can leave a contour unterminated; downstream an open contour
    // fills as nothing, so text would engrave blank.
    builder.finish();
    outlined
}

/// Turns `ttf_parser`'s callbacks into a [`BezPath`].
///
/// Font coordinates are Y-up, the same as the world here, so only a scale and a
/// translation are needed — no flip.
struct Builder<'a> {
    path: &'a mut BezPath,
    origin: Point,
    scale: f64,
    open: bool,
}

impl Builder<'_> {
    fn point(&self, x: f32, y: f32) -> Point {
        Point::new(
            f64::from(x).mul_add(self.scale, self.origin.x),
            f64::from(y).mul_add(self.scale, self.origin.y),
        )
    }

    fn finish(&mut self) {
        if self.open {
            self.path.close_path();
            self.open = false;
        }
    }
}

impl ttf_parser::OutlineBuilder for Builder<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        // A new contour implicitly ends the previous one.
        self.finish();
        self.path.move_to(self.point(x, y));
        self.open = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.point(x, y));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        // TrueType outlines are quadratic; kurbo keeps them as quads rather
        // than promoting to cubics, so nothing is approximated here.
        self.path.quad_to(self.point(x1, y1), self.point(x, y));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.path
            .curve_to(self.point(x1, y1), self.point(x2, y2), self.point(x, y));
    }

    fn close(&mut self) {
        self.path.close_path();
        self.open = false;
    }
}
