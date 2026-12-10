//! Decoding at the size drawn (`pimble_image::decode_reduced`): the size is
//! the one asked for, the pixels are what decoding at full size and
//! averaging down would give, the stored orientation is kept and reported,
//! and full size is still full size.

mod common;

use common::*;
use image::metadata::Orientation;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use pimble_image::{decode_reduced, header, preview, reduced_size, Reduced};

const REDUCTIONS: [u32; 7] = [1, 2, 4, 8, 16, 32, 64];

fn sized(reduced: &Reduced) -> (u32, u32) {
    reduced.image.dimensions()
}

#[test]
fn a_jpeg_is_decoded_at_each_reduction_asked_odd_sizes_rounded_up() {
    let bytes = jpeg(&ramp(1001, 751, |_, _| 255));
    for r in REDUCTIONS {
        let reduced = decode_reduced(&bytes, r).unwrap();
        assert_eq!(reduced.full, (1001, 751), "1/{r} keeps the full size");
        assert_eq!(sized(&reduced), reduced_size((1001, 751), r), "1/{r}");
    }
    // Not a power of two: the next one up.
    assert_eq!(sized(&decode_reduced(&bytes, 3).unwrap()), reduced_size((1001, 751), 4));
}

#[test]
fn a_jpeg_scaled_in_the_dct_looks_like_one_decoded_whole_and_averaged() {
    let bytes = jpeg(&ramp(1600, 1200, |_, _| 255));
    for r in [2, 4, 8, 16] {
        let scaled = decode_reduced(&bytes, r).unwrap().image;
        let diff = mean_difference(&scaled, &full_then_averaged(&bytes, r));
        assert!(diff < 2.0, "1/{r}: mean difference {diff}");
    }
}

#[test]
fn a_gray_jpeg_comes_out_gray_and_opaque() {
    let bytes = gray_jpeg(&ramp(800, 600, |_, _| 255));
    let reduced = decode_reduced(&bytes, 4).unwrap();
    assert_eq!(sized(&reduced), (200, 150));
    assert!(reduced.image.pixels().all(|p| p[0] == p[1] && p[1] == p[2] && p[3] == 255));
    assert!(mean_difference(&reduced.image, &full_then_averaged(&bytes, 4)) < 2.0);
}

#[test]
fn a_png_is_read_a_row_at_a_time_into_the_size_asked() {
    let picture = ramp(1001, 751, |_, _| 255);
    let kinds = [
        DynamicImage::ImageRgba8(picture.clone()),
        DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(picture.clone()).to_rgb8()),
        DynamicImage::ImageLuma8(DynamicImage::ImageRgba8(picture.clone()).to_luma8()),
        DynamicImage::ImageLumaA8(DynamicImage::ImageRgba8(picture.clone()).to_luma_alpha8()),
        DynamicImage::ImageRgba16(DynamicImage::ImageRgba8(picture.clone()).to_rgba16()),
    ];
    for kind in kinds {
        let bytes = encoded(&kind, ImageFormat::Png);
        for r in REDUCTIONS {
            let reduced = decode_reduced(&bytes, r).unwrap();
            assert_eq!(reduced.full, (1001, 751));
            assert_eq!(sized(&reduced), reduced_size((1001, 751), r), "{:?} at 1/{r}", kind.color());
            let diff = mean_difference(&reduced.image, &full_then_averaged(&bytes, r));
            assert!(diff < 1.0, "{:?} at 1/{r}: mean difference {diff}", kind.color());
        }
    }
}

#[test]
fn a_transparent_pixel_s_color_does_not_bleed_into_its_neighbors() {
    // Each 2 x 2 block: one opaque green pixel, three clear red ones.
    let picture = RgbaImage::from_fn(64, 64, |x, y| if x % 2 == 0 && y % 2 == 0 { Rgba([0, 200, 0, 255]) } else { Rgba([255, 0, 0, 0]) });
    let reduced = decode_reduced(&png(&picture), 2).unwrap().image;
    assert_eq!(reduced.dimensions(), (32, 32));
    for p in reduced.pixels() {
        assert_eq!([p[0], p[1], p[2]], [0, 200, 0], "the color is the opaque pixel's");
        assert_eq!(p[3], 64, "a quarter covered");
    }
    // Wholly clear stays wholly clear.
    let clear = RgbaImage::from_pixel(16, 16, Rgba([255, 0, 0, 0]));
    assert!(decode_reduced(&png(&clear), 4).unwrap().image.pixels().all(|p| p[3] == 0));
}

#[test]
fn a_gif_or_webp_is_decoded_whole_and_averaged_to_the_size_asked() {
    let picture = DynamicImage::ImageRgba8(ramp(300, 200, |_, _| 255));
    for format in [ImageFormat::Gif, ImageFormat::WebP] {
        let bytes = encoded(&picture, format);
        let reduced = decode_reduced(&bytes, 4).unwrap();
        assert_eq!((reduced.full, sized(&reduced)), ((300, 200), (75, 50)), "{format:?}");
    }
}

#[test]
fn full_size_is_every_pixel_as_stored() {
    let picture = ramp(321, 123, |x, _| if x < 100 { 128 } else { 255 });
    let reduced = decode_reduced(&png(&picture), 1).unwrap();
    assert_eq!(reduced.image, picture);
    let bytes = jpeg(&ramp(640, 480, |_, _| 255));
    let reduced = decode_reduced(&bytes, 1).unwrap();
    assert_eq!(reduced.image, image::load_from_memory(&bytes).unwrap().into_rgba8());
}

#[test]
fn what_is_not_a_picture_is_an_error() {
    assert!(decode_reduced(b"not a picture", 4).is_err());
    let mut broken = jpeg(&ramp(400, 300, |_, _| 255));
    broken.truncate(broken.len() / 3);
    // A cut-off JPEG decodes what it has or fails; it never panics.
    let _ = decode_reduced(&broken, 4);
}

#[test]
fn the_stored_orientation_is_kept_and_reported() {
    let bytes = with_orientation_6(&jpeg(&ramp(800, 400, |_, _| 255)));
    let head = header(&bytes).unwrap();
    assert_eq!(head.size, (800, 400));
    assert_eq!(head.orientation, Orientation::Rotate90);
    assert_eq!(head.upright_size(), (400, 800));
    // Decoded as stored, at the scale asked, as a full decode is.
    let reduced = decode_reduced(&bytes, 4).unwrap();
    assert_eq!((reduced.full, sized(&reduced)), ((800, 400), (200, 100)));
    // A preview turns it upright, from the scaled decode.
    let shown = image::load_from_memory(&preview(&bytes, 200).unwrap()).unwrap();
    assert_eq!((shown.width(), shown.height()), (200, 400));
}

#[test]
fn a_preview_is_made_from_a_decode_no_smaller_than_shown() {
    // 1/4 of 4000 is 1000: at least the 900 shown, then averaged to 900.
    let bytes = jpeg(&ramp(4000, 3000, |_, _| 255));
    let shown = image::load_from_memory(&preview(&bytes, 900).unwrap()).unwrap().into_rgba8();
    assert_eq!(shown.dimensions(), (900, 675));
    let whole = image::load_from_memory(&bytes).unwrap().thumbnail_exact(900, 675).into_rgba8();
    assert!(mean_difference(&shown, &whole) < 3.0);
}
