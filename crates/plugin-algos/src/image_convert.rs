//! Converting an image to another format: PNG, JPEG, WebP, BMP or TIFF.
//!
//! Decoding goes through [`decode_upright`], at full size: the content decides what the file is,
//! EXIF orientation is applied, and the decode cap keeps tiny files from expanding into huge
//! images. An animated GIF converts its first frame; 16-bit channels come out 8-bit.
//!
//! Each output is fully encoded in memory, written beside the source as `name.ext.partial`, and
//! renamed only once complete: a failure never leaves a half-written image under its real name.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use image::codecs::bmp::BmpEncoder;
use image::codecs::ico::IcoEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::codecs::tiff::TiffEncoder;
use image::codecs::webp::WebPEncoder;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder as _, ImageEncoder as _, ImageReader, Limits,
    RgbImage, RgbaImage,
};

/// Image formats [`convert`] reads (the `image` crate's decoders), for the context menu's cheap
/// name check; what a file really is comes from its content.
pub const CONVERTIBLE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "tif", "tiff",
];

/// Whether a file name looks like an image [`convert`] can read.
pub fn can_convert_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            CONVERTIBLE_EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

/// A format the menu offers to write, with the extension its files get.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertFormat {
    /// Lossless RGBA PNG.
    Png,
    /// JPEG at quality 90, transparency flattened on white.
    Jpeg,
    /// Lossless WebP (VP8L).
    WebP,
    /// 32-bit BMP, alpha kept.
    Bmp,
    /// 8-bit-channel TIFF, alpha kept.
    Tiff,
    /// An icon: shrunk to at most 256×256, padded to a transparent square.
    Ico,
}

impl ConvertFormat {
    /// Every target the menu can offer, in its order.
    pub const ALL: [Self; 6] = [
        Self::Png,
        Self::Jpeg,
        Self::WebP,
        Self::Bmp,
        Self::Tiff,
        Self::Ico,
    ];

    /// Extension of files written in this format (`JPEG`'s is `jpg`, as Windows writes it).
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Ico => "ico",
        }
    }

    /// Whether a file with this extension already is this format: `jpg`, `jpeg` and `jfif` are
    /// one format, as are `tif` and `tiff`; case is ignored.
    pub fn matches_extension(self, extension: &str) -> bool {
        let same = |known: &str| extension.eq_ignore_ascii_case(known);
        match self {
            Self::Jpeg => ["jpg", "jpeg", "jfif"].iter().any(|ext| same(ext)),
            Self::Tiff => ["tif", "tiff"].iter().any(|ext| same(ext)),
            Self::Ico => same("ico"),
            _ => same(self.extension()),
        }
    }
}

/// Quality JPEG output is written at: high enough to keep detail, small enough to be worth
/// converting to.
const JPEG_QUALITY: u8 = 90;

/// Progress passed to [`ConvertOptions::progress`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConvertProgress {
    /// Sources attempted so far (converted or failed).
    pub files: u64,
    /// Sources given.
    pub total: u64,
    /// Bytes of sources attempted so far.
    pub done: u64,
    /// Bytes of all sources, when they could be measured.
    pub total_bytes: u64,
}

/// Result of [`convert`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConvertSummary {
    /// Images written.
    pub converted: u64,
    /// Images the decoder or encoder rejected; the rest still convert.
    pub failed: u64,
    /// Stopped by `cancel` before the next image.
    pub cancelled: bool,
    /// The files written, in the order they were given.
    pub outputs: Vec<PathBuf>,
    /// The first failure, as "name: message", for a readable report.
    pub first_error: Option<String>,
}

/// Why nothing was converted.
///
/// Cancellation is not an error: it is reported through [`ConvertSummary::cancelled`].
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// No files were given.
    #[error("Nothing to convert")]
    Empty,
    /// Every file failed; the first failure is kept for the message.
    #[error("No image could be converted: {error}")]
    NothingConverted {
        /// The first failure, as "name: message".
        error: String,
    },
}

/// Callbacks and cancellation for [`convert`].
pub struct ConvertOptions<'a> {
    /// Set from another thread to stop before the next image.
    pub cancel: &'a AtomicBool,
    /// Called before the first image and after each one.
    pub progress: &'a dyn Fn(ConvertProgress),
}

/// Converts each `(source, destination)` pair to `format`, writing every destination as a new
/// file and leaving the sources as they are.
///
/// - The caller picks the destinations (unique names): an existing destination fails that image,
///   nothing is overwritten.
/// - An image that cannot be read or written is counted in `failed` and the rest still convert.
/// - Writes `destination`'s `.partial` neighbour and renames it on success; a failure removes it.
pub fn convert(
    plan: &[(PathBuf, PathBuf)],
    format: ConvertFormat,
    opts: &ConvertOptions<'_>,
) -> Result<ConvertSummary, ConvertError> {
    if plan.is_empty() {
        return Err(ConvertError::Empty);
    }
    let total = plan.len() as u64;
    let sizes: Vec<u64> = plan
        .iter()
        .map(|(source, _)| fs::metadata(source).map_or(0, |meta| meta.len()))
        .collect();
    let total_bytes: u64 = sizes.iter().sum();
    (opts.progress)(ConvertProgress {
        files: 0,
        total,
        done: 0,
        total_bytes,
    });
    let mut summary = ConvertSummary::default();
    let mut done = 0u64;
    for (ix, ((source, dest), size)) in plan.iter().zip(&sizes).enumerate() {
        if opts.cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        if let Err(error) = convert_one(source, dest, format) {
            summary.failed += 1;
            summary.first_error.get_or_insert(error);
        } else {
            summary.converted += 1;
            summary.outputs.push(dest.clone());
        }
        done += size;
        (opts.progress)(ConvertProgress {
            files: ix as u64 + 1,
            total,
            done,
            total_bytes,
        });
    }
    if summary.converted == 0 && summary.failed > 0 && !summary.cancelled {
        return Err(ConvertError::NothingConverted {
            error: summary.first_error.unwrap_or_default(),
        });
    }
    Ok(summary)
}

/// Converts one image held in memory: decoded upright at full size and encoded in `format`.
///
/// This is the shared algorithm behind the desktop command and the official WASM plugin; the
/// error text is ready to show to the user.
pub fn convert_bytes(bytes: &[u8], format: ConvertFormat) -> Result<Vec<u8>, String> {
    let rgba = decode_upright(bytes)?;
    encode(&rgba, format).map_err(|e| format!("could not encode image: {e}"))
}

/// Decodes `bytes` at full size with EXIF orientation applied and 16-bit channels reduced to 8.
fn decode_upright(bytes: &[u8]) -> Result<RgbaImage, String> {
    const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("could not read image header: {e}"))?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("not a readable image: {e}"))?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("could not decode image pixels: {e}"))?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Ok(image.to_rgba8())
}

/// One image: read, decoded upright at full size, encoded, written aside and renamed into place.
/// The error is the user-facing text, with the file's name in front where it helps.
fn convert_one(source: &Path, dest: &Path, format: ConvertFormat) -> Result<(), String> {
    let name = source.file_name().map_or_else(
        || source.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    let bytes = fs::read(source)
        .map_err(|e| format!("{name}: couldn't read the file: {e}"))?;
    let data = convert_bytes(&bytes, format).map_err(|e| format!("{name}: {e}"))?;
    let partial = dest.with_extension(format!("{}.partial", format.extension()));
    fs::write(&partial, &data).map_err(|e| {
        let _ = fs::remove_file(&partial);
        format!("{name}: couldn't write the image: {e}")
    })?;
    // Something else may have made the name while this one was being encoded.
    if dest.exists() {
        let _ = fs::remove_file(&partial);
        return Err(format!("{} already exists", dest.display()));
    }
    fs::rename(&partial, dest).map_err(|e| {
        let _ = fs::remove_file(&partial);
        format!("{name}: couldn't write the image: {e}")
    })?;
    Ok(())
}

/// The RGBA image as `format`'s bytes. JPEG has no alpha: transparency is flattened on white.
fn encode(rgba: &RgbaImage, format: ConvertFormat) -> image::ImageResult<Vec<u8>> {
    let (width, height) = rgba.dimensions();
    let mut out = Vec::new();
    match format {
        ConvertFormat::Png => {
            PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilterType::Adaptive)
                .write_image(rgba.as_raw(), width, height, ExtendedColorType::Rgba8)?;
        }
        ConvertFormat::Jpeg => {
            let rgb = flatten_on_white(rgba);
            JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY).write_image(
                rgb.as_raw(),
                width,
                height,
                ExtendedColorType::Rgb8,
            )?;
        }
        ConvertFormat::WebP => {
            WebPEncoder::new_lossless(&mut out).write_image(
                rgba.as_raw(),
                width,
                height,
                ExtendedColorType::Rgba8,
            )?;
        }
        ConvertFormat::Bmp => {
            BmpEncoder::new(&mut out).write_image(
                rgba.as_raw(),
                width,
                height,
                ExtendedColorType::Rgba8,
            )?;
        }
        ConvertFormat::Tiff => {
            TiffEncoder::new(Cursor::new(&mut out)).write_image(
                rgba.as_raw(),
                width,
                height,
                ExtendedColorType::Rgba8,
            )?;
        }
        ConvertFormat::Ico => {
            let square = ico_square(rgba);
            let (side, _) = square.dimensions();
            IcoEncoder::new(&mut out).write_image(
                square.as_raw(),
                side,
                side,
                ExtendedColorType::Rgba8,
            )?;
        }
    }
    Ok(out)
}

/// The longest side of an icon's one frame, as the ICO format stores it.
const ICO_MAX_SIDE: u32 = 256;

/// The image as an icon frame: shrunk to fit [`ICO_MAX_SIDE`] without distortion (never
/// enlarged), then centred on a transparent square, as icons are square.
fn ico_square(rgba: &RgbaImage) -> RgbaImage {
    let (width, height) = rgba.dimensions();
    let longest = width.max(height);
    let fitted = if longest > ICO_MAX_SIDE {
        let scale = f64::from(ICO_MAX_SIDE) / f64::from(longest);
        let fit = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
        image::imageops::resize(
            rgba,
            fit(width),
            fit(height),
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        rgba.clone()
    };
    let (fit_width, fit_height) = fitted.dimensions();
    let side = fit_width.max(fit_height);
    if fit_width == fit_height {
        return fitted;
    }
    let mut square = RgbaImage::new(side, side);
    image::imageops::replace(
        &mut square,
        &fitted,
        i64::from((side - fit_width) / 2),
        i64::from((side - fit_height) / 2),
    );
    square
}

/// RGB with transparency composited on white, as JPEG has no alpha channel.
fn flatten_on_white(rgba: &RgbaImage) -> RgbImage {
    let (width, height) = rgba.dimensions();
    let mut flattened = RgbImage::new(width, height);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = f32::from(pixel[3]) / 255.0;
        let mix = |channel: u8| (f32::from(channel) * alpha + 255.0 * (1.0 - alpha)).round() as u8;
        flattened.put_pixel(
            x,
            y,
            image::Rgb([mix(pixel[0]), mix(pixel[1]), mix(pixel[2])]),
        );
    }
    flattened
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, ImageReader, Rgba};
    use tempfile::TempDir;

    /// A `%TEMP%\arke-convert-*` folder.
    fn sandbox() -> TempDir {
        tempfile::Builder::new()
            .prefix("arke-convert-")
            .tempdir()
            .unwrap()
    }

    /// A PNG of `w`×`h` in `color`.
    fn png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, Rgba(color));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn options<'a>(
        cancel: &'a AtomicBool,
        progress: &'a dyn Fn(ConvertProgress),
    ) -> ConvertOptions<'a> {
        ConvertOptions { cancel, progress }
    }

    /// Converts `source` to `format` in `dir`, returning the bytes written.
    fn convert_single(
        dir: &Path,
        source_name: &str,
        source: &[u8],
        format: ConvertFormat,
    ) -> Vec<u8> {
        let source_path = dir.join(source_name);
        fs::write(&source_path, source).unwrap();
        let dest = dir.join(format!("out.{}", format.extension()));
        let cancel = AtomicBool::new(false);
        let summary = convert(
            &[(source_path, dest.clone())],
            format,
            &options(&cancel, &|_| {}),
        )
        .unwrap();
        assert_eq!(summary.converted, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.outputs.len(), 1);
        assert_eq!(summary.outputs[0], dest);
        assert!(
            !dest
                .with_extension(format!("{}.partial", format.extension()))
                .exists()
        );
        fs::read(dest).unwrap()
    }

    #[test]
    fn every_target_format_is_written_and_reads_back() {
        let guard = sandbox();
        let dir = guard.path();
        for format in [
            ConvertFormat::Png,
            ConvertFormat::Jpeg,
            ConvertFormat::WebP,
            ConvertFormat::Bmp,
            ConvertFormat::Tiff,
        ] {
            let bytes = convert_single(dir, "photo.png", &png(7, 5, [10, 20, 30, 255]), format);
            let reader = ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .unwrap();
            let sniffed = reader.format().unwrap();
            let expected = match format {
                ConvertFormat::Png => ImageFormat::Png,
                ConvertFormat::Jpeg => ImageFormat::Jpeg,
                ConvertFormat::WebP => ImageFormat::WebP,
                ConvertFormat::Bmp => ImageFormat::Bmp,
                ConvertFormat::Tiff => ImageFormat::Tiff,
                ConvertFormat::Ico => ImageFormat::Ico,
            };
            assert_eq!(sniffed, expected, "{format:?}");
            let image = reader.decode().unwrap();
            assert_eq!((image.width(), image.height()), (7, 5), "{format:?}");
            let pixel = image.to_rgba8().get_pixel(0, 0).0;
            for (got, want) in pixel.iter().zip([10u8, 20, 30]) {
                assert!(
                    i16::from(*got).abs_diff(i16::from(want)) <= 12,
                    "{format:?}: {pixel:?}"
                );
            }
        }
    }

    #[test]
    fn an_icon_is_a_transparent_square() {
        let guard = sandbox();
        let dir = guard.path();
        let bytes = convert_single(
            dir,
            "photo.png",
            &png(9, 5, [10, 20, 30, 255]),
            ConvertFormat::Ico,
        );
        let reader = ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .unwrap();
        assert_eq!(reader.format(), Some(ImageFormat::Ico));
        let image = reader.decode().unwrap();
        assert_eq!(
            (image.width(), image.height()),
            (9, 9),
            "square, not enlarged"
        );
        let rgba = image.to_rgba8();
        // 9×5 centred: two transparent rows above and below.
        assert_eq!(rgba.get_pixel(4, 0).0[3], 0, "padding is transparent");
        let pixel = rgba.get_pixel(4, 2).0;
        for (got, want) in pixel.iter().zip([10u8, 20, 30, 255]) {
            assert!(i16::from(*got).abs_diff(i16::from(want)) <= 12, "{pixel:?}");
        }
    }

    #[test]
    fn a_large_image_shrinks_to_the_icon_limit() {
        let guard = sandbox();
        let dir = guard.path();
        let bytes = convert_single(
            dir,
            "big.png",
            &png(400, 200, [200, 10, 10, 255]),
            ConvertFormat::Ico,
        );
        let image = image::load_from_memory(&bytes).unwrap();
        assert_eq!((image.width(), image.height()), (256, 256));
        let rgba = image.to_rgba8();
        // 400×200 becomes 256×128, centred: transparent above and below.
        assert_eq!(rgba.get_pixel(128, 0).0[3], 0);
        assert_eq!(rgba.get_pixel(128, 127).0[3], 255);
    }

    #[test]
    fn jpeg_flattens_transparency_on_white() {
        let guard = sandbox();
        let dir = guard.path();
        let bytes = convert_single(
            dir,
            "clear.png",
            &png(4, 4, [0, 0, 0, 0]),
            ConvertFormat::Jpeg,
        );
        let image = image::load_from_memory(&bytes).unwrap().to_rgb8();
        let pixel = image.get_pixel(1, 1).0;
        assert!(pixel.iter().all(|c| *c > 240), "{pixel:?}");
    }

    #[test]
    fn a_tiny_transparent_png_converted_to_png_keeps_alpha() {
        let guard = sandbox();
        let dir = guard.path();
        let bytes = convert_single(
            dir,
            "clear.png",
            &png(2, 2, [0, 0, 0, 0]),
            ConvertFormat::Png,
        );
        let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(image.get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn the_exif_orientation_is_applied() {
        // Landscape pixels tagged "rotate 90": the upright image is portrait.
        let guard = sandbox();
        let dir = guard.path();
        let source = dir.join("photo.jpg");
        fs::write(&source, exif_rotated_jpeg()).unwrap();
        let dest = dir.join("out.png");
        let cancel = AtomicBool::new(false);
        convert(
            &[(source, dest.clone())],
            ConvertFormat::Png,
            &options(&cancel, &|_| {}),
        )
        .unwrap();
        let image = image::open(&dest).unwrap();
        assert_eq!((image.width(), image.height()), (20, 40));
    }

    /// A 40×20 solid JPEG with EXIF orientation 6 (rotate 90 clockwise).
    fn exif_rotated_jpeg() -> Vec<u8> {
        use image::codecs::jpeg::JpegEncoder;
        let img = image::RgbImage::from_pixel(40, 20, image::Rgb([200, 30, 30]));
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg).encode_image(&img).unwrap();
        // APP1 with a little-endian TIFF holding only IFD0's orientation.
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&6u16.to_le_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend(app1);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn a_broken_image_fails_without_leftovers() {
        let guard = sandbox();
        let dir = guard.path();
        let source = dir.join("broken.png");
        fs::write(&source, b"not a picture").unwrap();
        let dest = dir.join("broken.jpg");
        let cancel = AtomicBool::new(false);
        let result = convert(
            &[(source, dest.clone())],
            ConvertFormat::Jpeg,
            &options(&cancel, &|_| {}),
        );
        let Err(ConvertError::NothingConverted { error }) = result else {
            panic!("expected nothing converted, got {result:?}");
        };
        assert!(error.contains("broken.png"), "{error}");
        assert!(!dest.exists());
        assert!(!dir.join("broken.jpg.partial").exists());
    }

    #[test]
    fn an_existing_destination_is_not_overwritten() {
        let guard = sandbox();
        let dir = guard.path();
        let source = dir.join("a.png");
        fs::write(&source, png(2, 2, [1, 2, 3, 255])).unwrap();
        let dest = dir.join("a.jpg");
        fs::write(&dest, b"old").unwrap();
        let cancel = AtomicBool::new(false);
        let result = convert(
            &[(source, dest.clone())],
            ConvertFormat::Jpeg,
            &options(&cancel, &|_| {}),
        );
        assert!(matches!(result, Err(ConvertError::NothingConverted { .. })));
        assert_eq!(fs::read(&dest).unwrap(), b"old");
    }

    #[test]
    fn cancelling_before_the_first_image_writes_nothing() {
        let guard = sandbox();
        let dir = guard.path();
        let source = dir.join("a.png");
        fs::write(&source, png(2, 2, [1, 2, 3, 255])).unwrap();
        let dest = dir.join("a.jpg");
        let cancel = AtomicBool::new(true);
        let summary = convert(
            &[(source, dest.clone())],
            ConvertFormat::Jpeg,
            &options(&cancel, &|_| {}),
        )
        .unwrap();
        assert!(summary.cancelled);
        assert_eq!(summary.converted, 0);
        assert!(summary.outputs.is_empty());
        assert!(!dest.exists());
    }

    #[test]
    fn one_failure_does_not_stop_the_rest() {
        let guard = sandbox();
        let dir = guard.path();
        let good = dir.join("good.png");
        fs::write(&good, png(3, 3, [9, 9, 9, 255])).unwrap();
        let bad = dir.join("bad.png");
        fs::write(&bad, b"junk").unwrap();
        let good_dest = dir.join("good.jpg");
        let bad_dest = dir.join("bad.jpg");
        let cancel = AtomicBool::new(false);
        let summary = convert(
            &[(bad, bad_dest.clone()), (good, good_dest.clone())],
            ConvertFormat::Jpeg,
            &options(&cancel, &|_| {}),
        )
        .unwrap();
        assert_eq!(summary.converted, 1);
        assert_eq!(summary.failed, 1);
        assert!(summary.first_error.is_some_and(|e| e.contains("bad.png")));
        assert!(good_dest.is_file());
        assert!(!bad_dest.exists());
    }

    #[test]
    fn the_progress_ends_with_every_source_counted() {
        let guard = sandbox();
        let dir = guard.path();
        let a = dir.join("a.png");
        fs::write(&a, png(2, 2, [1, 1, 1, 255])).unwrap();
        let b = dir.join("b.png");
        fs::write(&b, png(2, 2, [2, 2, 2, 255])).unwrap();
        let cancel = AtomicBool::new(false);
        let seen = std::cell::RefCell::new(Vec::new());
        let plan = [(a, dir.join("a.jpg")), (b, dir.join("b.jpg"))];
        convert(
            &plan,
            ConvertFormat::Jpeg,
            &options(&cancel, &|p| seen.borrow_mut().push(p)),
        )
        .unwrap();
        let seen = seen.into_inner();
        assert_eq!(seen.first().unwrap().files, 0);
        assert_eq!(seen.last().unwrap().files, 2);
        assert_eq!(seen.last().unwrap().total, 2);
        assert!(seen.last().unwrap().done <= seen.last().unwrap().total_bytes);
    }

    #[test]
    fn formats_match_their_extension_families() {
        assert!(ConvertFormat::Jpeg.matches_extension("JPG"));
        assert!(ConvertFormat::Jpeg.matches_extension("jpeg"));
        assert!(ConvertFormat::Jpeg.matches_extension("jfif"));
        assert!(!ConvertFormat::Jpeg.matches_extension("png"));
        assert!(ConvertFormat::Tiff.matches_extension("tif"));
        assert!(ConvertFormat::Tiff.matches_extension("TIFF"));
        assert!(ConvertFormat::Png.matches_extension("PNG"));
        assert!(!ConvertFormat::Png.matches_extension("webp"));
        assert!(ConvertFormat::WebP.matches_extension("webp"));
        assert!(ConvertFormat::Bmp.matches_extension("bmp"));
        assert!(ConvertFormat::Ico.matches_extension("ICO"));
        assert!(!ConvertFormat::Ico.matches_extension("png"));
    }

    #[test]
    fn convertible_names_are_the_formats_arke_decodes() {
        for name in [
            "a.png", "A.JPG", "b.jpeg", "c.jfif", "d.gif", "e.BMP", "f.webp", "g.tif", "h.TIFF",
        ] {
            assert!(can_convert_name(name), "{name}");
        }
        for name in [
            "a.svg", "b.heic", "c.psd", "d.raw", "e.txt", "noext", "icon.ico",
        ] {
            assert!(!can_convert_name(name), "{name}");
        }
    }
}
