//! Artwork import for Hburn.
//!
//! Each format lowers into [`hburn_doc`] shapes in bed coordinates —
//! millimetres, Y-up, origin at the bed's front-left — so that everything
//! downstream is unit- and orientation-agnostic.
//!
//! | Format           | Backing crate  | Status                                 |
//! |------------------|----------------|----------------------------------------|
//! | SVG              | `usvg`         | done                                   |
//! | DXF              | `dxf`          | M2                                     |
//! | Bitmaps          | `image`        | done; stays live, lowered at cut time   |
//! | `.lbrn`/`.lbrn2` | `quick-xml`    | M2 — LightBurn interop                 |
//! | Bitmap tracing   | `visioncortex` | done — see [`trace`]                   |
//!
//! Bitmaps are the formats in [`RASTER_EXTENSIONS`], and an unlisted file is
//! still identified by its contents — see [`import_file`].
//!
//! An imported bitmap can go two ways, which are not variants of each other:
//! engraved by putting its layer in `Image` mode, where `hburn-raster` sweeps
//! it and modulates power, or *traced* into outlines that get cut. [`trace`]
//! covers the difference.

pub mod raster;
pub mod svg;
pub mod trace;

pub use raster::{RasterOptions, add_image_to_document, import_raster};
pub use svg::{DEFAULT_DPI, SvgOptions, import_svg_str};
pub use trace::{
    TraceMode, TraceOptions, trace_gray, trace_image_shape, trace_raster, trace_shapes,
};

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("could not parse SVG: {0}")]
    Svg(String),
    #[error("could not decode image: {0}")]
    Image(String),
    #[error("the file parsed successfully but contains no usable geometry")]
    NoGeometry,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported file type: {0}")]
    UnsupportedFormat(String),
}

/// File extensions [`import_file`] can read, for file dialog filters.
///
/// This is the *dialog* list, not the limit of what can be opened: an unlisted
/// file still imports if its contents are recognised, so the list can stay
/// readable without turning away files that would work.
///
/// Deliberately absent:
///
/// - **AVIF** — `image`'s `avif` feature is encode-only. Decoding needs
///   `avif-native`, which links dav1d, a C library that would have to be
///   present on every build machine. Offering it in the dialog and then failing
///   at decode is worse than not offering it.
/// - **DDS** — only the DXT-compressed variants decode, and it is a game
///   texture format nobody exports artwork as.
/// - **ICO** — `image`'s ICO decoder rejects PNG-in-ICO unless it is RGBA, to
///   the point that it cannot read what `image`'s own ICO encoder writes. A
///   Windows icon is not laser artwork, so this is not worth working around.
///
/// None of the three is *blocked* — a file that decodes still imports through
/// the content-sniffing path. They are only kept out of the dialog's filter,
/// which is a promise that the format will work.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "svg", "png", "jpg", "jpeg", "jfif", "bmp", "gif", "webp", "tif", "tiff", "tga", "qoi", "pnm",
    "pbm", "pgm", "ppm", "pam",
];

/// The raster subset of [`SUPPORTED_EXTENSIONS`], for a bitmap-only filter.
pub const RASTER_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "bmp", "gif", "webp", "tif", "tiff", "tga", "qoi", "pnm", "pbm",
    "pgm", "ppm", "pam",
];

/// Whether these bytes look like SVG rather than a bitmap.
///
/// SVG has no magic number, so this looks for the root element within the
/// leading bytes — far enough in to clear an XML declaration, a byte-order
/// mark, a doctype or a comment, but not so far that it scans a whole file.
fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(head);
    text.contains("<svg") || (text.contains("<?xml") && text.contains("svg"))
}

/// Import any supported file, dispatching on extension and then on content.
///
/// An unrecognised extension is not refused outright. Artwork arrives with the
/// wrong suffix or none at all — downloaded, renamed, pulled off a camera — and
/// the decoders identify their own formats perfectly well, so the contents get
/// the final say. Only a file that no importer recognises is rejected.
///
/// # Errors
///
/// Returns [`ImportError::UnsupportedFormat`] when neither the extension nor
/// the contents identify a readable format, plus any error from the
/// format-specific importer.
pub fn import_file(
    path: &std::path::Path,
    svg_options: &SvgOptions,
    raster_options: &RasterOptions,
) -> Result<hburn_doc::Document, ImportError> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image")
        .to_string();

    // One read: the fallback path needs the bytes anyway, and reading a large
    // image twice to decide what it is would be wasteful.
    let bytes = std::fs::read(path)?;

    match extension.as_str() {
        "svg" => import_svg_str(&String::from_utf8_lossy(&bytes), svg_options),
        ext if RASTER_EXTENSIONS.contains(&ext) => import_raster(&bytes, &name, raster_options),
        other => {
            if looks_like_svg(&bytes) {
                return import_svg_str(&String::from_utf8_lossy(&bytes), svg_options);
            }
            if image::guess_format(&bytes).is_ok() {
                return import_raster(&bytes, &name, raster_options);
            }
            Err(ImportError::UnsupportedFormat(other.to_string()))
        }
    }
}
