//! Pictures for the reduced-decode tests.

#![allow(dead_code)]

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

/// A smooth picture: color ramps across and down, so any two fair ways of
/// making it smaller agree to within a few levels.
pub fn ramp(w: u32, h: u32, alpha: impl Fn(u32, u32) -> u8) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| Rgba([(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, ((x + y) * 127 / (w + h).max(1)) as u8, alpha(x, y)]))
}

pub fn jpeg(picture: &RgbaImage) -> Vec<u8> {
    let rgb = DynamicImage::ImageRgba8(picture.clone()).to_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 95).encode_image(&rgb).unwrap();
    out
}

pub fn gray_jpeg(picture: &RgbaImage) -> Vec<u8> {
    let luma = DynamicImage::ImageRgba8(picture.clone()).to_luma8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 95).encode_image(&luma).unwrap();
    out
}

pub fn encoded(picture: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Vec::new();
    picture.write_to(&mut Cursor::new(&mut out), format).unwrap();
    out
}

pub fn png(picture: &RgbaImage) -> Vec<u8> {
    encoded(&DynamicImage::ImageRgba8(picture.clone()), ImageFormat::Png)
}

/// `jpeg` with an EXIF segment saying "turn 90 degrees clockwise to view"
/// (orientation 6) right after its start.
pub fn with_orientation_6(jpeg: &[u8]) -> Vec<u8> {
    let exif: &[u8] = &[
        0xFF, 0xE1, 0x00, 0x22, b'E', b'x', b'i', b'f', 0, 0, // APP1, length 34, "Exif\0\0"
        b'M', b'M', 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08, // big-endian TIFF, IFD at 8
        0x00, 0x01, // one entry
        0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00, 0x00, // Orientation = 6
        0x00, 0x00, 0x00, 0x00, // no next IFD
    ];
    let mut bytes = jpeg[..2].to_vec();
    bytes.extend_from_slice(exif);
    bytes.extend_from_slice(&jpeg[2..]);
    bytes
}

/// The mean difference, per channel and pixel, of two pictures of one size.
pub fn mean_difference(a: &RgbaImage, b: &RgbaImage) -> f64 {
    assert_eq!(a.dimensions(), b.dimensions());
    let total: u64 = a.as_raw().iter().zip(b.as_raw()).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64).sum();
    total as f64 / a.as_raw().len() as f64
}

/// `bytes` decoded at full size and averaged down `r` times, reduced pixel
/// `i` the plain mean of the picture's pixels `i * r` to `(i + 1) * r` on
/// each side: what a reduced decode of an opaque picture must look like.
pub fn full_then_averaged(bytes: &[u8], r: u32) -> RgbaImage {
    let full = image::load_from_memory(bytes).unwrap().into_rgba8();
    let (w, h) = pimble_image::reduced_size(full.dimensions(), r);
    RgbaImage::from_fn(w, h, |x, y| {
        let mut sum = [0u64; 4];
        let mut n = 0u64;
        for sy in y * r..((y + 1) * r).min(full.height()) {
            for sx in x * r..((x + 1) * r).min(full.width()) {
                let p = full.get_pixel(sx, sy);
                for c in 0..4 {
                    sum[c] += p[c] as u64;
                }
                n += 1;
            }
        }
        Rgba(sum.map(|v| ((v + n / 2) / n) as u8))
    })
}
