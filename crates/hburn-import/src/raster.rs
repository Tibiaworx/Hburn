//! Raster image import.

use crate::ImportError;
use hburn_doc::{Document, ImageData};
use hburn_geom::Rect;
use hburn_raster::GrayImage;

/// Decode image bytes, using the file name only as a fallback hint.
///
/// Content is tried first, because extensions lie: files get renamed, and a
/// `.png` that is really a JPEG is common enough that refusing it would be
/// unhelpful when the decoder can read it perfectly well.
///
/// The extension is still needed as a second attempt. Targa carries no magic
/// number at all — there is nothing at the start of the file to recognise — so
/// sniffing cannot identify it and the name is the only clue available.
fn decode(bytes: &[u8], name: &str) -> Result<image::DynamicImage, ImportError> {
    if let Ok(format) = image::guess_format(bytes)
        && let Ok(decoded) = image::load_from_memory_with_format(bytes, format)
    {
        return Ok(decoded);
    }

    let extension = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    if let Some(format) = image::ImageFormat::from_extension(&extension) {
        return image::load_from_memory_with_format(bytes, format)
            .map_err(|e| ImportError::Image(e.to_string()));
    }

    // Neither route worked. Report the content-based error rather than
    // "unknown extension": the file is what it is regardless of its name.
    Err(ImportError::Image(
        image::load_from_memory(bytes).err().map_or_else(
            || "unrecognised image format".to_string(),
            |e| e.to_string(),
        ),
    ))
}

/// How to place an incoming image on the bed.
#[derive(Debug, Clone)]
pub struct RasterOptions {
    /// Resolution used to convert pixel dimensions to millimetres.
    ///
    /// This is the *placement* resolution, not the engraving resolution — the
    /// latter is the layer's scan interval and is set independently. A 300 dpi
    /// photo placed at 300 dpi comes in at its physical size.
    pub dpi: f64,
    /// Largest dimension in millimetres, if the natural size should be capped.
    ///
    /// A phone photo at 96 dpi is over a metre wide, which lands mostly off the
    /// bed. Fitting on import saves the user rescaling every single time.
    pub fit_within: Option<f64>,
    /// Layer to place the image on.
    pub layer: u8,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            dpi: 96.0,
            fit_within: Some(200.0),
            layer: 0,
        }
    }
}

/// Decode an image and add it to `doc` as a live image shape.
///
/// # Errors
///
/// Returns [`ImportError::Image`] if the file cannot be decoded, and
/// [`ImportError::NoGeometry`] for a zero-sized image.
pub fn add_image_to_document(
    doc: &mut Document,
    bytes: &[u8],
    name: &str,
    options: &RasterOptions,
) -> Result<hburn_doc::ShapeId, ImportError> {
    let decoded = decode(bytes, name)?;

    // Colour carries nothing a laser can use, and greyscale is a third of the
    // memory — worth converting once at the door rather than at every use.
    let gray = GrayImage::from_dynamic(&decoded);
    if gray.is_empty() {
        return Err(ImportError::NoGeometry);
    }

    let data = ImageData::new(gray.width, gray.height, gray.pixels, name.to_string())
        .ok_or(ImportError::NoGeometry)?;

    let (mut width, mut height) = data.natural_size_mm(options.dpi);
    if let Some(limit) = options.fit_within
        && limit > 0.0
        && (width > limit || height > limit)
    {
        let scale = limit / width.max(height);
        width *= scale;
        height *= scale;
    }

    // Place at the bed origin. The user positions it from there; dropping it
    // in the middle would leave half of it off a small bed.
    let area = Rect::new(0.0, 0.0, width, height);
    let id = doc.add_image(data, area);
    if let Some(shape) = doc.get_mut(id) {
        shape.layer = options.layer;
    }
    Ok(id)
}

/// Import an image file as a new single-shape document.
///
/// # Errors
///
/// Propagates decode failures from [`add_image_to_document`].
pub fn import_raster(
    bytes: &[u8],
    name: &str,
    options: &RasterOptions,
) -> Result<Document, ImportError> {
    let mut doc = Document::new();
    add_image_to_document(&mut doc, bytes, name, options)?;

    // Images need Image mode to do anything useful, so preselect it rather than
    // leaving the user with a layer that would generate nothing.
    if let Some(layer) = doc.layer_mut(options.layer) {
        layer.settings.mode = hburn_doc::LayerMode::Image;
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode a small PNG in memory.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut buffer = image::RgbImage::new(width, height);
        for (x, _, pixel) in buffer.enumerate_pixels_mut() {
            #[allow(clippy::cast_possible_truncation)]
            let v = (x * 255 / width.max(1)) as u8;
            *pixel = image::Rgb([v, v, v]);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(buffer)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encodes");
        out.into_inner()
    }

    #[test]
    fn a_png_imports_as_a_live_image_shape() {
        let doc =
            import_raster(&png(64, 32), "photo.png", &RasterOptions::default()).expect("imports");

        assert_eq!(doc.len(), 1);
        let shape = doc.iter().next().expect("shape").1;
        assert!(shape.is_image());
        assert_eq!(shape.name, "photo.png");

        let data = doc.image(shape.image_id().expect("image")).expect("pixels");
        assert_eq!((data.width, data.height), (64, 32));
    }

    #[test]
    fn placement_size_comes_from_pixel_count_and_dpi() {
        // 96 pixels at 96 dpi is one inch.
        let doc = import_raster(
            &png(96, 48),
            "a.png",
            &RasterOptions {
                dpi: 96.0,
                fit_within: None,
                layer: 0,
            },
        )
        .expect("imports");

        let area = doc
            .iter()
            .next()
            .expect("shape")
            .1
            .image_area()
            .expect("is image");
        assert!((area.width() - 25.4).abs() < 1e-6, "width {}", area.width());
        assert!(
            (area.height() - 12.7).abs() < 1e-6,
            "height {}",
            area.height()
        );
    }

    #[test]
    fn oversized_images_are_fitted_to_the_bed() {
        // A 4000px photo at 96 dpi is over a metre wide and would land almost
        // entirely off the bed.
        let doc = import_raster(
            &png(4000, 2000),
            "big.png",
            &RasterOptions {
                dpi: 96.0,
                fit_within: Some(200.0),
                layer: 0,
            },
        )
        .expect("imports");

        let area = doc
            .iter()
            .next()
            .expect("shape")
            .1
            .image_area()
            .expect("is image");
        assert!(area.width() <= 200.0 + 1e-6, "width {}", area.width());
        // Aspect must survive the fit.
        assert!(
            (area.width() / area.height() - 2.0).abs() < 1e-6,
            "aspect changed: {area:?}"
        );
    }

    #[test]
    fn small_images_are_not_scaled_up_by_the_fit() {
        let doc = import_raster(
            &png(96, 96),
            "small.png",
            &RasterOptions {
                dpi: 96.0,
                fit_within: Some(200.0),
                layer: 0,
            },
        )
        .expect("imports");

        let area = doc
            .iter()
            .next()
            .expect("shape")
            .1
            .image_area()
            .expect("is image");
        assert!((area.width() - 25.4).abs() < 1e-6, "was enlarged: {area:?}");
    }

    #[test]
    fn importing_preselects_image_mode() {
        // An image on a Line-mode layer generates nothing, which looks like a
        // bug rather than a setting.
        let doc = import_raster(&png(8, 8), "a.png", &RasterOptions::default()).expect("imports");
        assert_eq!(
            doc.layer(0).expect("layer").settings.mode,
            hburn_doc::LayerMode::Image
        );
    }

    #[test]
    fn a_corrupt_file_reports_a_decode_error() {
        let result = import_raster(b"not an image at all", "bad.png", &RasterOptions::default());
        assert!(matches!(result, Err(ImportError::Image(_))));
    }

    #[test]
    fn colour_is_reduced_to_greyscale_on_import() {
        let mut buffer = image::RgbImage::new(2, 1);
        buffer.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        buffer.put_pixel(1, 0, image::Rgb([0, 255, 0]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(buffer)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encodes");

        let doc = import_raster(&out.into_inner(), "rgb.png", &RasterOptions::default())
            .expect("imports");
        let shape = doc.iter().next().expect("shape").1;
        let data = doc.image(shape.image_id().expect("image")).expect("pixels");

        assert_eq!(data.pixels.len(), 2, "one byte per pixel, not three");
        assert!(
            data.pixels[1] > data.pixels[0],
            "green should read lighter than red"
        );
    }
}
