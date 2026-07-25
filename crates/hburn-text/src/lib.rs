//! Text as cut geometry.
//!
//! A laser needs contours, not pixels, so this goes to the font's own outlines
//! rather than rasterising anything. Three steps, in order:
//!
//! 1. **Find the font** — [`fontdb`] over the system's installed families.
//! 2. **Shape it** — [`rustybuzz`] turns a string into positioned glyph ids.
//!    Not a per-character loop: kerning, ligatures and mark placement are the
//!    difference between text that looks typeset and text that looks like it
//!    was assembled from stamps.
//! 3. **Outline it** — [`ttf_parser`] emits each glyph's curves, which are
//!    scaled from font units to millimetres and appended to one path.
//!
//! The result is a plain [`BezPath`], so everything downstream — fill, kerf,
//! containment, the optimizer — treats text exactly like any other artwork.

use hburn_geom::{Affine, BezPath, Point, Rect, Shape as _};
use serde::{Deserialize, Serialize};

mod outline;

pub use outline::glyph_outline;

/// A run of text, kept editable rather than converted to paths on creation.
///
/// Lowered to geometry only when it is drawn or cut, so the string, the font
/// and the size all stay changeable — the whole reason text is a distinct
/// geometry kind instead of a pile of contours.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextSpec {
    pub text: String,
    /// Font family name as the system reports it.
    pub family: String,
    /// Cap-to-baseline size in millimetres.
    ///
    /// Millimetres rather than points: this is going on material, and "12mm
    /// tall" is the question people actually ask.
    pub size_mm: f64,
    /// Extra space between glyphs, in millimetres. Negative tightens.
    pub letter_spacing: f64,
    /// Baseline-to-baseline distance, as a multiple of the size.
    pub line_spacing: f64,
    pub bold: bool,
    pub italic: bool,
}

impl Default for TextSpec {
    fn default() -> Self {
        Self {
            text: "Text".to_string(),
            family: String::new(),
            size_mm: 20.0,
            letter_spacing: 0.0,
            line_spacing: 1.2,
            bold: false,
            italic: false,
        }
    }
}

impl TextSpec {
    /// Guard against values that would produce a degenerate or enormous path.
    fn sanitized(&self) -> Self {
        let mut out = self.clone();
        // A non-finite or zero size scales every outline to a point or to NaN,
        // and the shape then has no bounds for the transform panel to show.
        if !out.size_mm.is_finite() || out.size_mm <= 0.01 {
            out.size_mm = 0.01;
        }
        if !out.letter_spacing.is_finite() {
            out.letter_spacing = 0.0;
        }
        if !out.line_spacing.is_finite() || out.line_spacing <= 0.0 {
            out.line_spacing = 1.2;
        }
        out
    }
}

/// The system's fonts, loaded once.
///
/// Enumerating and memory-mapping every installed font takes long enough to
/// drop frames, so this is built once and shared.
pub struct FontLibrary {
    db: fontdb::Database,
}

impl FontLibrary {
    /// A library with no fonts in it.
    ///
    /// For callers that must supply one but never shape text — most of the
    /// tools, and their tests. Scanning several hundred installed faces to then
    /// not use them is pure cost.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            db: fontdb::Database::new(),
        }
    }

    /// Load the system font list.
    #[must_use]
    pub fn system() -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        log::info!("loaded {} system font faces", db.len());
        Self { db }
    }

    /// Sorted, de-duplicated family names.
    #[must_use]
    pub fn families(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .db
            .faces()
            .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The family to use when the spec names one that is not installed.
    ///
    /// Opening someone else's project on a machine without their font should
    /// substitute and say so, not render nothing.
    #[must_use]
    pub fn fallback_family(&self) -> Option<String> {
        const PREFERRED: [&str; 5] = [
            "Arial",
            "Helvetica",
            "Segoe UI",
            "DejaVu Sans",
            "Liberation Sans",
        ];
        let families = self.families();
        PREFERRED
            .iter()
            .find(|name| families.iter().any(|f| f == *name))
            .map(|name| (*name).to_string())
            .or_else(|| families.first().cloned())
    }

    /// Resolve a family name to a face, falling back if it is missing.
    fn face_id(&self, spec: &TextSpec) -> Option<fontdb::ID> {
        let family = if spec.family.is_empty() {
            self.fallback_family()?
        } else {
            spec.family.clone()
        };

        let query = fontdb::Query {
            families: &[fontdb::Family::Name(&family), fontdb::Family::SansSerif],
            weight: if spec.bold {
                fontdb::Weight::BOLD
            } else {
                fontdb::Weight::NORMAL
            },
            style: if spec.italic {
                fontdb::Style::Italic
            } else {
                fontdb::Style::Normal
            },
            stretch: fontdb::Stretch::Normal,
        };
        self.db.query(&query)
    }

    /// Shape `spec` and return its outlines, with the baseline of the first
    /// line at the origin and text running right from x = 0.
    ///
    /// Returns an empty path for empty text or a font that cannot be loaded —
    /// never an error the caller has to handle mid-render, because the caller
    /// is a paint loop that has nowhere to put one.
    #[must_use]
    pub fn outline(&self, spec: &TextSpec) -> BezPath {
        let spec = spec.sanitized();
        if spec.text.trim().is_empty() {
            return BezPath::new();
        }
        let Some(id) = self.face_id(&spec) else {
            log::warn!("no font found for {:?}", spec.family);
            return BezPath::new();
        };

        let mut path = BezPath::new();
        self.db.with_face_data(id, |data, index| {
            outline::run(&mut path, data, index, &spec);
        });
        path
    }

    /// Outlines placed so the text's bounding box starts at `at`.
    ///
    /// The raw outline is positioned on the baseline, which means descenders
    /// hang below the origin. Placing by the visible box is what makes a click
    /// put the text where the pointer is.
    #[must_use]
    pub fn outline_at(&self, spec: &TextSpec, at: Point) -> BezPath {
        let mut path = self.outline(spec);
        if let Some(bounds) = non_empty_bounds(&path) {
            let shift = Affine::translate((at.x - bounds.x0, at.y - bounds.y0));
            path.apply_affine(shift);
        }
        path
    }
}

/// Bounding box of a path, or `None` if it has no geometry.
fn non_empty_bounds(path: &BezPath) -> Option<Rect> {
    (!path.is_empty()).then(|| path.bounding_box())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loading system fonts is slow, so every test shares one library.
    fn library() -> &'static FontLibrary {
        static LIBRARY: std::sync::OnceLock<FontLibrary> = std::sync::OnceLock::new();
        LIBRARY.get_or_init(FontLibrary::system)
    }

    fn spec(text: &str) -> TextSpec {
        TextSpec {
            text: text.to_string(),
            family: library().fallback_family().unwrap_or_default(),
            ..Default::default()
        }
    }

    #[test]
    fn the_system_has_fonts() {
        // Everything else here is meaningless if this fails, so it fails first
        // and says why rather than showing up as eight empty-path failures.
        assert!(
            !library().families().is_empty(),
            "no system fonts found; the rest of these tests cannot mean anything"
        );
    }

    #[test]
    fn text_produces_geometry() {
        let path = library().outline(&spec("Hamburgefonstiv"));
        assert!(!path.is_empty(), "no outline produced");
    }

    #[test]
    fn empty_text_produces_nothing() {
        assert!(library().outline(&spec("")).is_empty());
        assert!(library().outline(&spec("   ")).is_empty());
    }

    #[test]
    fn size_is_in_millimetres() {
        // The number in the panel has to mean something on the material.
        let mut s = spec("H");
        s.size_mm = 20.0;
        let height = library().outline(&s).bounding_box().height();
        // A capital H is cap height, which is a fraction of the em — but it
        // must scale linearly and land in a believable range.
        assert!(
            height > 5.0 && height < 20.0,
            "H is {height}mm at 20mm size"
        );

        s.size_mm = 40.0;
        let doubled = library().outline(&s).bounding_box().height();
        assert!(
            (doubled - height * 2.0).abs() < 0.1,
            "{height} then {doubled}"
        );
    }

    #[test]
    fn longer_text_is_wider() {
        let one = library().outline(&spec("I")).bounding_box().width();
        let many = library().outline(&spec("IIIIIIII")).bounding_box().width();
        assert!(many > one * 4.0, "{one} then {many}");
    }

    #[test]
    fn letter_spacing_stretches_the_run() {
        let mut s = spec("AVAVAV");
        let tight = library().outline(&s).bounding_box().width();
        s.letter_spacing = 2.0;
        let loose = library().outline(&s).bounding_box().width();
        assert!(loose > tight, "{tight} then {loose}");
    }

    #[test]
    fn newlines_stack_and_do_not_run_on() {
        let one = library().outline(&spec("AA")).bounding_box();
        let two = library().outline(&spec("AA\nAA")).bounding_box();

        assert!(two.height() > one.height() * 1.5, "lines did not stack");
        assert!(
            (two.width() - one.width()).abs() < 0.5,
            "second line ran on: {} vs {}",
            one.width(),
            two.width()
        );
    }

    #[test]
    fn placing_by_the_box_ignores_descenders() {
        // Baseline placement puts "g" partly above the click point, which is
        // not where anyone expects the text to land.
        let path = library().outline_at(&spec("gjpqy"), Point::new(10.0, 20.0));
        let b = path.bounding_box();
        assert!((b.x0 - 10.0).abs() < 1e-6, "{b:?}");
        assert!((b.y0 - 20.0).abs() < 1e-6, "{b:?}");
    }

    #[test]
    fn a_missing_font_falls_back_rather_than_vanishing() {
        // Opening someone else's project should substitute, not render nothing.
        let mut s = spec("Hello");
        s.family = "No Such Font Exists 12345".to_string();
        assert!(!library().outline(&s).is_empty(), "fell back to nothing");
    }

    #[test]
    fn a_degenerate_size_does_not_produce_nan() {
        for size in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            let mut s = spec("A");
            s.size_mm = size;
            let path = library().outline(&s);
            for el in path.elements() {
                if let Some(p) = el.end_point() {
                    assert!(p.x.is_finite() && p.y.is_finite(), "size {size} gave {p:?}");
                }
            }
        }
    }

    #[test]
    fn text_outlines_are_closed_contours() {
        // Open contours fill as nothing, so engraved text would come out blank.
        let path = library().outline(&spec("O"));
        let closes = path
            .elements()
            .iter()
            .filter(|e| matches!(e, hburn_geom::PathEl::ClosePath))
            .count();
        let moves = path
            .elements()
            .iter()
            .filter(|e| matches!(e, hburn_geom::PathEl::MoveTo(_)))
            .count();
        assert_eq!(closes, moves, "not every contour is closed");
        assert!(moves >= 2, "an O should have an outside and a hole");
    }
}
