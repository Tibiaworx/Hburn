//! Which image formats actually import, exercised through the public entry
//! points rather than against `image` directly.
//!
//! The point is not to re-test the decoders. It is that the *dispatch* in front
//! of them accepts what they can read: the extension list, the content
//! sniffing, and the fallback between them have all been wrong at some point
//! and none of it is visible from a unit test of a single decoder.

use hburn_import::{RasterOptions, SvgOptions, import_file, import_raster};
use image::{DynamicImage, ImageFormat, RgbImage};
use std::io::Cursor;

/// A small greyscale ramp, distinctive enough to tell "decoded" from "blank".
fn sample() -> DynamicImage {
    let mut buffer = RgbImage::new(64, 32);
    for (x, _, pixel) in buffer.enumerate_pixels_mut() {
        #[allow(clippy::cast_possible_truncation)]
        let v = (x * 4) as u8;
        *pixel = image::Rgb([v, v, v]);
    }
    DynamicImage::ImageRgb8(buffer)
}

fn encode(format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    sample().write_to(&mut out, format).expect("encodes");
    out.into_inner()
}

/// Write bytes to a temporary file with the given name, and import it.
fn import_named(
    bytes: &[u8],
    name: &str,
) -> Result<hburn_doc::Document, hburn_import::ImportError> {
    let dir = std::env::temp_dir().join(format!("hburn-fmt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write");
    let result = import_file(&path, &SvgOptions::default(), &RasterOptions::default());
    let _ = std::fs::remove_file(&path);
    result
}

fn assert_imports(bytes: &[u8], name: &str) {
    let doc = import_named(bytes, name).unwrap_or_else(|e| panic!("{name} should import: {e}"));
    assert_eq!(doc.len(), 1, "{name} should produce one shape");
    let shape = doc.iter().next().expect("shape").1;
    assert!(shape.is_image(), "{name} should be an image shape");
}

#[test]
fn the_formats_the_dialog_offers_all_import() {
    for (format, name) in [
        (ImageFormat::Png, "a.png"),
        (ImageFormat::Jpeg, "a.jpg"),
        (ImageFormat::Bmp, "a.bmp"),
        (ImageFormat::Gif, "a.gif"),
        (ImageFormat::Tiff, "a.tif"),
        (ImageFormat::Tga, "a.tga"),
        (ImageFormat::Qoi, "a.qoi"),
        (ImageFormat::Pnm, "a.ppm"),
    ] {
        assert_imports(&encode(format), name);
    }
}

#[test]
fn ico_is_kept_out_of_the_dialog_because_image_cannot_round_trip_it() {
    // Pinning the reason, not the behaviour we want. `image`'s ICO decoder
    // refuses PNG-in-ICO that is not RGBA — including what its own encoder
    // produces. If a future `image` fixes this, this test fails and ICO can go
    // back into the list.
    let bytes = encode(ImageFormat::Ico);
    assert!(
        image::load_from_memory(&bytes).is_err(),
        "image can now round-trip ICO; add \"ico\" back to RASTER_EXTENSIONS"
    );
    assert!(!hburn_import::RASTER_EXTENSIONS.contains(&"ico"));
}

#[test]
fn webp_imports_both_lossy_and_lossless() {
    // The reason these are committed fixtures: `image` decodes WebP but cannot
    // encode it, so there is no way to generate them in the test. Lossy (VP8)
    // and lossless (VP8L) are separate decoders and have to be covered
    // separately.
    for name in ["gradient-lossy.webp", "gradient-lossless.webp"] {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .expect("fixture present");
        assert_imports(&bytes, name);
    }
}

#[test]
fn targa_imports_even_though_it_cannot_be_sniffed() {
    // Targa has no magic number, so content detection cannot identify it and
    // the extension is the only available hint. This is the case that a
    // sniff-only implementation silently gets wrong.
    let bytes = encode(ImageFormat::Tga);
    assert!(
        image::guess_format(&bytes).is_err(),
        "precondition: TGA is not sniffable — if this starts passing, the \
         extension fallback is no longer the thing under test"
    );
    assert_imports(&bytes, "a.tga");
}

#[test]
fn a_mislabelled_file_imports_on_its_contents() {
    // Renaming happens constantly. The decoder can read this perfectly well,
    // so refusing it because the suffix disagrees would be unhelpful.
    assert_imports(&encode(ImageFormat::Jpeg), "actually-a-jpeg.png");
}

#[test]
fn a_file_with_no_extension_is_identified_by_content() {
    assert_imports(&encode(ImageFormat::Png), "screenshot");
}

#[test]
fn an_unknown_extension_still_imports_a_real_image() {
    assert_imports(&encode(ImageFormat::Png), "artwork.dat");
}

#[test]
fn svg_is_recognised_without_its_extension() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm">
        <rect x="1" y="1" width="5" height="5" fill="none" stroke="black"/>
    </svg>"#;
    let doc = import_named(svg.as_bytes(), "drawing.txt").expect("imports as SVG");
    assert_eq!(doc.len(), 1);
    assert!(
        !doc.iter().next().expect("shape").1.is_image(),
        "should be vector geometry, not a bitmap"
    );
}

#[test]
fn a_file_that_is_not_artwork_is_refused() {
    let result = import_named(b"#!/bin/sh\necho hello\n", "script.sh");
    assert!(
        matches!(result, Err(hburn_import::ImportError::UnsupportedFormat(_))),
        "got {result:?}"
    );
}

#[test]
fn a_truncated_image_reports_a_decode_error_not_a_format_error() {
    // Half a PNG is a damaged file, which is a different problem from an
    // unsupported one and should read differently to the user.
    let bytes = encode(ImageFormat::Png);
    let half = &bytes[..bytes.len() / 2];
    let result = import_raster(half, "broken.png", &RasterOptions::default());
    assert!(
        matches!(result, Err(hburn_import::ImportError::Image(_))),
        "got {result:?}"
    );
}

#[test]
fn every_raster_extension_in_the_dialog_is_one_image_knows() {
    // A typo in the list would show the user a filter that hides their file
    // while claiming to match it.
    let unknown: Vec<&&str> = hburn_import::RASTER_EXTENSIONS
        .iter()
        .filter(|ext| ImageFormat::from_extension(ext).is_none())
        .collect();
    assert!(
        unknown.is_empty(),
        "offered in the file dialog but `image` does not know them: {unknown:?}"
    );
}

#[test]
fn the_dialog_list_is_the_raster_list_plus_svg() {
    // These are two constants that have to agree; they drift otherwise.
    let mut expected: Vec<&str> = vec!["svg"];
    expected.extend_from_slice(hburn_import::RASTER_EXTENSIONS);
    assert_eq!(hburn_import::SUPPORTED_EXTENSIONS, expected.as_slice());
}
