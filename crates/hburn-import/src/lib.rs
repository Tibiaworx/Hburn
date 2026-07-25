//! Artwork import for Hburn.
//!
//! Each format lowers into [`hburn_doc`] shapes in bed coordinates —
//! millimetres, Y-up, origin at the bed's front-left — so that everything
//! downstream is unit- and orientation-agnostic.
//!
//! | Format          | Backing crate | Status                                  |
//! |-----------------|---------------|-----------------------------------------|
//! | SVG             | `usvg`        | done                                    |
//! | DXF             | `dxf`         | M2                                      |
//! | PNG/JPG/BMP/GIF | `image`       | M2; stays live, lowered at cut time     |
//! | `.lbrn`/`.lbrn2`| `quick-xml`   | M2 — LightBurn interop                  |
//!
//! Bitmap tracing via `vtracer` arrives in M6.

pub mod svg;

pub use svg::{DEFAULT_DPI, SvgOptions, import_svg_str};

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("could not parse SVG: {0}")]
    Svg(String),
    #[error("the file parsed successfully but contains no usable geometry")]
    NoGeometry,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported file type: {0}")]
    UnsupportedFormat(String),
}

/// Import any supported file, dispatching on extension.
///
/// # Errors
///
/// Returns [`ImportError::UnsupportedFormat`] for extensions this build cannot
/// read, plus any error from the format-specific importer.
pub fn import_file(
    path: &std::path::Path,
    svg_options: &SvgOptions,
) -> Result<hburn_doc::Document, ImportError> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match extension.as_str() {
        "svg" => {
            let source = std::fs::read_to_string(path)?;
            import_svg_str(&source, svg_options)
        }
        other => Err(ImportError::UnsupportedFormat(other.to_string())),
    }
}
