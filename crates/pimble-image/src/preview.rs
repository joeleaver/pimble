//! A picture at the size it is shown (docs/IMAGES_CONTRACT.md, "Showing"):
//! what a picture in text hands the renderer, which decodes whatever it is
//! given at full size and keeps it. A phone's photo shown in a column a
//! thousand pixels wide is a 50 MB decode at full size and a 4 MB one at the
//! column's; it is decoded at no more than twice the column's width
//! ([`crate::decode_reduced`]), never at full size first.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{DynamicImage, ImageEncoder};

use crate::{decode_reduced, header, reduction_keeping, has_transparency, JPEG_QUALITY};

/// `bytes` (a stored picture) made at most `max_width` pixels wide, its
/// height in proportion, turned upright by its EXIF orientation and keeping
/// its color profile, encoded as PNG when it has transparency, else as JPEG
/// at quality 90. `None` when the picture is that narrow already (show it as
/// it is) or cannot be read here (an AVIF: the renderer may read it).
pub fn preview(bytes: &[u8], max_width: u32) -> Option<Vec<u8>> {
    let header = header(bytes)?;
    let (width, height) = header.upright_size();
    let max_width = max_width.max(1);
    if width <= max_width {
        return None;
    }
    // Decoded at the coarsest power of two still at least as wide as shown;
    // at full size in the picture's own layout (three bytes a pixel for a
    // photo), not made RGBA first: that would be a second full-size copy.
    let mut upright = match reduction_keeping(width, max_width) {
        1 => image::load_from_memory(bytes).ok()?,
        r => DynamicImage::ImageRgba8(decode_reduced(bytes, r).ok()?.image),
    };
    upright.apply_orientation(header.orientation);
    let height = ((height as u64 * max_width as u64).div_ceil(width as u64)).max(1) as u32;
    // An area average: every pixel of the picture counts once.
    let small = upright.thumbnail_exact(max_width, height);
    drop(upright);
    encode(&small, header.icc).ok()
}

/// PNG for a picture with transparency, JPEG at quality 90 for one without,
/// carrying `icc` when the picture had a profile.
fn encode(picture: &DynamicImage, icc: Option<Vec<u8>>) -> Result<Vec<u8>, image::ImageError> {
    let mut out = Vec::new();
    if picture.color().has_alpha() && has_transparency(picture) {
        let rgba = picture.to_rgba8();
        let mut encoder = PngEncoder::new(&mut out);
        if let Some(icc) = icc {
            let _ = encoder.set_icc_profile(icc);
        }
        encoder.write_image(rgba.as_raw(), rgba.width(), rgba.height(), image::ExtendedColorType::Rgba8)?;
    } else {
        let rgb = picture.to_rgb8();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
        if let Some(icc) = icc {
            let _ = encoder.set_icc_profile(icc);
        }
        encoder.write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn png(picture: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        picture.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let picture = DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255]))).to_rgb8();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90).encode_image(&picture).unwrap();
        out
    }

    #[test]
    fn a_picture_no_wider_than_shown_is_shown_as_it_is() {
        assert_eq!(preview(&jpeg(800, 600), 800), None);
        assert_eq!(preview(&jpeg(800, 600), 2000), None);
    }

    #[test]
    fn a_wide_photo_becomes_a_jpeg_as_wide_as_shown_in_proportion() {
        let small = preview(&jpeg(4000, 3000), 1000).unwrap();
        assert_eq!(image::guess_format(&small).unwrap(), ImageFormat::Jpeg);
        let decoded = image::load_from_memory(&small).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1000, 750));
    }

    #[test]
    fn a_wide_picture_with_transparency_stays_a_png_and_keeps_it() {
        let picture = RgbaImage::from_fn(600, 200, |x, _| Rgba([200, 10, 10, if x < 300 { 0 } else { 255 }]));
        let small = preview(&png(&picture), 300).unwrap();
        assert_eq!(image::guess_format(&small).unwrap(), ImageFormat::Png);
        let decoded = image::load_from_memory(&small).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (300, 100));
        assert_eq!(decoded.get_pixel(10, 50).0[3], 0);
        assert_eq!(decoded.get_pixel(290, 50).0[3], 255);
    }

    #[test]
    fn what_cannot_be_read_is_left_to_the_renderer() {
        assert_eq!(preview(b"not a picture", 100), None);
    }
}
