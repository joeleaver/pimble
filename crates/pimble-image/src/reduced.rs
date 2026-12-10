//! Decoding a picture at the size it is drawn at (docs/IMAGES_CONTRACT.md,
//! "Showing", and docs/IMAGE_MARKUP_CONTRACT.md, "Pictures held at the size
//! drawn"): a phone's 4000 x 3000 photo shown 800 pixels wide is decoded at
//! 1000 x 750, never at its full 48 MB first.
//!
//! How each kind gets there without the full-size pixels:
//! - **JPEG** (baseline or progressive, 8-bit, gray or color): the decoder
//!   scales in the DCT itself, to 1/2, 1/4 or 1/8 of each side
//!   (`jpeg-decoder`; `image`'s own JPEG decoder, zune-jpeg, cannot). A
//!   reduction past 8 is decoded at 1/8 and averaged down from there.
//! - **PNG** (not interlaced): read a row at a time, each row averaged into
//!   the smaller picture as it comes; nothing larger than one row and the
//!   result is held.
//! - **Everything else** (an interlaced PNG, a CMYK or 12-bit JPEG, GIF,
//!   WebP): decoded at full size, averaged down, and the full-size pixels let
//!   go of before this returns. Their codecs cannot do better.
//!
//! What comes out is the picture as stored: its EXIF orientation is not
//! applied here ([`Header::orientation`] says what it is).

use std::io::Cursor;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, ImageResult, RgbaImage};

/// What a picture's header says, read without decoding its pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    /// Its size as stored, in pixels (before its orientation is applied).
    pub size: (u32, u32),
    /// How it is turned to be viewed upright (its EXIF orientation).
    pub orientation: Orientation,
    /// Its color profile, when it has one.
    pub icc: Option<Vec<u8>>,
}

impl Header {
    /// Its size viewed upright: width and height swapped when its
    /// orientation turns it a quarter.
    pub fn upright_size(&self) -> (u32, u32) {
        let (w, h) = self.size;
        match self.orientation {
            Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH => (h, w),
            _ => (w, h),
        }
    }
}

/// The header of `bytes` (PNG, JPEG, GIF or WebP); `None` when it is not
/// one of those or cannot be read.
pub fn header(bytes: &[u8]) -> Option<Header> {
    let mut decoder = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.into_decoder().ok()?;
    let size = decoder.dimensions();
    let orientation = decoder.orientation().ok()?;
    let icc = decoder.icc_profile().ok().flatten();
    Some(Header { size, orientation, icc })
}

/// The pixel size stored in `bytes`, read from the header only.
pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()
}

/// The size of a picture of `full` pixels reduced `reduction` times on each
/// side: rounded up, so no pixel of the picture is left out.
pub fn reduced_size(full: (u32, u32), reduction: u32) -> (u32, u32) {
    let r = reduction.max(1);
    (full.0.div_ceil(r).max(1), full.1.div_ceil(r).max(1))
}

/// The coarsest power-of-two reduction of a side of `side` pixels that still
/// leaves at least `needed` of them (1 when even that is more than it has).
pub fn reduction_keeping(side: u32, needed: u32) -> u32 {
    let mut r = 1u32;
    while r < side && side.div_ceil(r * 2) >= needed.max(1) {
        r *= 2;
    }
    r
}

/// A picture decoded smaller than it is.
#[derive(Debug, Clone)]
pub struct Reduced {
    /// The picture's own size, in pixels.
    pub full: (u32, u32),
    /// The pixels, straight alpha, [`reduced_size`]`(full, reduction)`.
    pub image: RgbaImage,
}

/// `bytes` decoded `reduction` times smaller on each side (rounded up to a
/// power of two; 1 is full size): each pixel the average of the picture's
/// pixels it covers. The picture is never held at full size to get there
/// where its codec can avoid it (the module's notes say which can).
pub fn decode_reduced(bytes: &[u8], reduction: u32) -> ImageResult<Reduced> {
    let r = reduction.max(1).next_power_of_two();
    if r == 1 {
        let image = image::load_from_memory(bytes)?.into_rgba8();
        return Ok(Reduced { full: image.dimensions(), image });
    }
    let streamed = match image::guess_format(bytes) {
        Ok(ImageFormat::Jpeg) => jpeg_scaled(bytes, r),
        Ok(ImageFormat::Png) => png_streamed(bytes, r),
        _ => None,
    };
    match streamed {
        Some(reduced) => Ok(reduced),
        None => full_then_reduced(bytes, r),
    }
}

/// Decoded at full size and averaged down; the full size is let go of
/// before this returns.
fn full_then_reduced(bytes: &[u8], r: u32) -> ImageResult<Reduced> {
    let full_image = image::load_from_memory(bytes)?;
    let full = (full_image.width(), full_image.height());
    // Averaged from the samples as decoded, with no second full-size copy
    // except for a 16-bit or float picture, which is made RGBA first.
    let image = match &full_image {
        DynamicImage::ImageLuma8(p) => block_average(p.as_raw(), full, 1, r),
        DynamicImage::ImageLumaA8(p) => block_average(p.as_raw(), full, 2, r),
        DynamicImage::ImageRgb8(p) => block_average(p.as_raw(), full, 3, r),
        DynamicImage::ImageRgba8(p) => block_average(p.as_raw(), full, 4, r),
        other => block_average(other.to_rgba8().as_raw(), full, 4, r),
    };
    drop(full_image);
    image.map(|image| Reduced { full, image }).ok_or_else(|| {
        image::ImageError::Limits(image::error::LimitError::from_kind(image::error::LimitErrorKind::DimensionError))
    })
}

/// `pixels` (`size`, `channels` 8-bit samples a pixel) averaged into
/// [`reduced_size`]`(size, r)`, `r` x `r` pixels to one.
fn block_average(pixels: &[u8], size: (u32, u32), channels: usize, r: u32) -> Option<RgbaImage> {
    let (w, h) = reduced_size(size, r);
    let row_len = size.0 as usize * channels;
    let mut average = BoxAverage::new(size.0, w, r);
    let mut out: Vec<u8> = Vec::with_capacity(w as usize * h as usize * 4);
    for (y, row) in pixels.chunks_exact(row_len).take(size.1 as usize).enumerate() {
        average.add_row(row, channels);
        let y = y as u32 + 1;
        if y.is_multiple_of(r) || y == size.1 {
            average.emit(&mut out);
        }
    }
    RgbaImage::from_raw(w, h, out)
}

// ── JPEG: scaled in the DCT ─────────────────────────────────────────────

/// The frame header of a JPEG: its SOF marker, sample precision and
/// component count, read by walking the markers before it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct JpegFrame {
    marker: u8,
    precision: u8,
    components: u8,
}

fn jpeg_frame(bytes: &[u8]) -> Option<JpegFrame> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2usize;
    loop {
        // Fill bytes before a marker.
        while *bytes.get(at)? == 0xFF && *bytes.get(at + 1)? == 0xFF {
            at += 1;
        }
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        let len = u16::from_be_bytes([*bytes.get(at + 2)?, *bytes.get(at + 3)?]) as usize;
        // SOF0..SOF15, less DHT (C4), JPG (C8) and DAC (CC).
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            return Some(JpegFrame { marker, precision: *bytes.get(at + 4)?, components: *bytes.get(at + 9)? });
        }
        // Image data before a frame header: not a JPEG we read.
        if marker == 0xDA || len < 2 {
            return None;
        }
        at += 2 + len;
    }
}

/// `bytes`, a JPEG, decoded scaled in the DCT; `None` for a JPEG this way
/// does not read (CMYK, 12-bit, lossless, arithmetic-coded or broken),
/// which is decoded at full size instead.
fn jpeg_scaled(bytes: &[u8], r: u32) -> Option<Reduced> {
    // Baseline, extended or progressive Huffman, 8-bit, gray or YCbCr/RGB:
    // what `jpeg-decoder` decodes to L8 or RGB24 (its `info` panics on a
    // frame it would refuse, so the frame is checked here first).
    let frame = jpeg_frame(bytes)?;
    if !matches!(frame.marker, 0xC0..=0xC2) || frame.precision != 8 || !matches!(frame.components, 1 | 3) {
        return None;
    }
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let full = (u32::from(info.width), u32::from(info.height));
    // The DCT scales to 1/8 at most; the rest is averaged after.
    let step = r.min(8);
    let want = reduced_size(full, step);
    let got = decoder.scale(u16::try_from(want.0).ok()?, u16::try_from(want.1).ok()?).ok()?;
    if (u32::from(got.0), u32::from(got.1)) != want {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    let channels = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::L8 => 1,
        _ => return None,
    };
    // Past 1/8, the rest of the way averaged from the 1/8 pixels: 1/8 of
    // the picture's pixels span 8 of them, so blocks of `r / 8` of those
    // span `r`.
    let image = block_average(&pixels, want, channels, r / step)?;
    Some(Reduced { full, image })
}

// ── PNG: a row at a time ────────────────────────────────────────────────

/// `bytes`, a PNG, read a row at a time and averaged into the reduced
/// picture as the rows come; `None` for an interlaced one (its rows come in
/// seven passes over the whole picture), which is decoded at full size.
fn png_streamed(bytes: &[u8], r: u32) -> Option<Reduced> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.interlaced {
        return None;
    }
    let full = (info.width, info.height);
    let channels = match reader.output_color_type() {
        (png::ColorType::Grayscale, png::BitDepth::Eight) => 1,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => 2,
        (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        _ => return None,
    };
    let (w, h) = reduced_size(full, r);
    let mut average = BoxAverage::new(full.0, w, r);
    let mut out: Vec<u8> = Vec::with_capacity(w as usize * h as usize * 4);
    let mut y = 0u32;
    while let Some(row) = reader.next_row().ok()? {
        let data = row.data();
        if data.len() < full.0 as usize * channels {
            return None;
        }
        average.add_row(data, channels);
        y += 1;
        if y.is_multiple_of(r) || y == full.1 {
            average.emit(&mut out);
        }
    }
    if y != full.1 {
        return None;
    }
    Some(Reduced { full, image: RgbaImage::from_raw(w, h, out)? })
}

/// Sums of a band of `r` rows, per reduced column: reduced pixel `i` the
/// average of the picture's pixels `i * r` to `(i + 1) * r` on each side
/// (fewer at the right and bottom edges), as a JPEG scaled in the DCT and
/// the board's half-size copies are, colors weighted by their alpha so a transparent pixel's color
/// does not bleed into its neighbors.
struct BoxAverage {
    r: u32,
    full_width: u32,
    /// Per reduced column: alpha-weighted red, green, blue, alpha, pixels.
    sums: Vec<[u64; 5]>,
}

impl BoxAverage {
    fn new(full_width: u32, width: u32, r: u32) -> BoxAverage {
        BoxAverage { r, full_width, sums: vec![[0; 5]; width as usize] }
    }

    /// One row of `channels` 8-bit samples a pixel (gray, gray and alpha,
    /// RGB or RGBA).
    fn add_row(&mut self, data: &[u8], channels: usize) {
        for x in 0..self.full_width as usize {
            let p = &data[x * channels..x * channels + channels];
            let (rgb, a) = match channels {
                1 => ([p[0]; 3], 255),
                2 => ([p[0]; 3], p[1]),
                3 => ([p[0], p[1], p[2]], 255),
                _ => ([p[0], p[1], p[2]], p[3]),
            };
            let a = u64::from(a);
            let s = &mut self.sums[x / self.r as usize];
            s[0] += u64::from(rgb[0]) * a;
            s[1] += u64::from(rgb[1]) * a;
            s[2] += u64::from(rgb[2]) * a;
            s[3] += a;
            s[4] += 1;
        }
    }

    /// The band's reduced row, appended to `out` as straight-alpha RGBA;
    /// the sums start again.
    fn emit(&mut self, out: &mut Vec<u8>) {
        for s in &mut self.sums {
            let [r, g, b, a, n] = *s;
            if a == 0 || n == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let c = |v: u64| ((v + a / 2) / a) as u8;
                out.extend_from_slice(&[c(r), c(g), c(b), ((a + n / 2) / n) as u8]);
            }
            *s = [0; 5];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduction_keeping_leaves_at_least_what_is_needed() {
        assert_eq!(reduction_keeping(4000, 800), 4); // 1000 >= 800, 500 < 800
        assert_eq!(reduction_keeping(4000, 1000), 4);
        assert_eq!(reduction_keeping(4000, 1001), 2);
        assert_eq!(reduction_keeping(800, 800), 1);
        assert_eq!(reduction_keeping(100, 800), 1);
        assert_eq!(reduction_keeping(4000, 1), 4096);
    }

    #[test]
    fn a_jpeg_frame_is_found_past_its_other_segments() {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 1, 2];
        bytes.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x11, 8, 0, 10, 0, 20, 3]);
        assert_eq!(jpeg_frame(&bytes), Some(JpegFrame { marker: 0xC2, precision: 8, components: 3 }));
        assert_eq!(jpeg_frame(b"not a jpeg"), None);
        assert_eq!(jpeg_frame(&[0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02]), None);
    }
}
