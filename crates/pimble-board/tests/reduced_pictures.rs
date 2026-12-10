//! Pictures held at the size drawn (docs/IMAGE_MARKUP_CONTRACT.md,
//! "Pictures held at the size drawn"): a picture shown small is decoded
//! smaller, keeps its full size for layout, draws the same as at full
//! detail where it is sharp enough, and a view asks for the detail it draws.

use std::collections::HashMap;
use std::sync::Arc;

use pimble_board::*;

const T: &str = "2026-12-09T10:00:00.000Z";
const SRC: &str = "pimble-blob:00000000-0000-0000-0000-000000000001/aaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A `w` × `h` picture: its left half red, its right half blue.
fn halves(w: u32, h: u32) -> Vec<u8> {
    (0..w * h).flat_map(|i| if i % w < w / 2 { [220, 30, 30, 255] } else { [30, 40, 220, 255] }).collect()
}

fn png(w: u32, h: u32) -> Vec<u8> {
    RgbaImage { width: w, height: h, data: halves(w, h) }.encode_png().unwrap()
}

fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    [img.data[i], img.data[i + 1], img.data[i + 2], img.data[i + 3]]
}

/// A board holding one picture element of `src`, `px_w` × `px_h` pixels,
/// over `rect`.
fn board_with_picture(rect: Rect, px_w: u32, px_h: u32) -> BoardSnapshot {
    let board = Board::standalone();
    board.create(Stamp::new(None, T)).unwrap();
    let picture = PictureGeom { rect, src: SRC.into(), px_w, px_h, crop: None };
    board.add_element(Stamp::new(None, T), NewElement::new(Kind::Picture, Geom::Picture(picture))).unwrap();
    board.snapshot()
}

#[test]
fn the_reduction_is_the_coarsest_that_stays_sharp() {
    assert_eq!(reduction_for(1.0), 1);
    assert_eq!(reduction_for(0.5), 1, "half size still needs full detail to stay sharp");
    assert_eq!(reduction_for(0.49), 2);
    assert_eq!(reduction_for(0.25), 4);
    assert_eq!(reduction_for(0.2), 4);
    assert_eq!(reduction_for(0.0001), MAX_REDUCTION);
    assert_eq!(reduction_for(f32::INFINITY), 1, "an unknown size asks for every pixel");
    assert_eq!(reduction_for(f32::NAN), 1);
    assert_eq!(reduction_for(0.0), 1);
}

#[test]
fn a_reduced_decode_keeps_the_full_size_and_holds_less() {
    let bytes = png(400, 300);
    let full = Picture::decode(&bytes).unwrap();
    let small = Picture::decode_reduced(&bytes, 4).unwrap();
    assert_eq!((small.width(), small.height()), (400, 300), "laid out at its own size");
    assert_eq!(small.reduction(), 4);
    assert_eq!(full.reduction(), 1);
    assert_eq!(small.bytes_held(), 100 * 75 * 4);
    assert!(small.bytes_held() * 16 <= full.bytes_held());

    assert!(small.is_enough_for(0.25));
    assert!(!small.is_enough_for(0.5));
    assert!(full.is_enough_for(8.0));

    // Not a power of two: rounded up, and never past the cap.
    assert_eq!(Picture::decode_reduced(&bytes, 3).unwrap().reduction(), 4);
    assert_eq!(Picture::decode_reduced(&bytes, 1000).unwrap().reduction(), MAX_REDUCTION);
}

#[test]
fn reducing_a_held_picture_only_ever_goes_coarser() {
    let full = Picture::decode(&png(256, 128)).unwrap();
    let half = full.reduced(2).unwrap();
    assert_eq!((half.width(), half.height(), half.reduction()), (256, 128, 2));
    assert_eq!(half.bytes_held(), 128 * 64 * 4);
    let eighth = half.reduced(8).unwrap();
    assert_eq!((eighth.reduction(), eighth.bytes_held()), (8, 32 * 16 * 4));
    assert!(eighth.reduced(8).is_none(), "already that coarse");
    assert!(eighth.reduced(2).is_none(), "never finer than it is held");
}

/// An odd-sized picture made coarser from what is held keeps its last
/// column and row, as a reduced decode does: the two hold the same pixels.
#[test]
fn a_picture_made_coarser_keeps_its_last_column_and_row() {
    for (w, h) in [(5, 3), (1, 9), (257, 129)] {
        let bytes = png(w, h);
        let full = Picture::decode(&bytes).unwrap();
        for r in [2, 4, 8] {
            let held = full.reduced(r).unwrap();
            let decoded = Picture::decode_reduced(&bytes, r).unwrap();
            assert_eq!(held.bytes_held(), decoded.bytes_held(), "{w}x{h} at 1/{r}");
            assert_eq!(held.bytes_held(), (w.div_ceil(r) * h.div_ceil(r) * 4) as usize, "{w}x{h} at 1/{r}");
        }
    }
}

/// Drawn at a quarter of its size, a picture held at a quarter draws what the
/// full one draws: the same colors on each side, to within rounding.
#[test]
fn a_reduced_picture_draws_like_the_full_one_where_it_is_enough() {
    let bytes = png(800, 400);
    let snapshot = board_with_picture(Rect::new(0.0, 0.0, 800.0, 400.0), 800, 400);
    let full: HashMap<String, Arc<Picture>> = HashMap::from([(SRC.to_string(), Arc::new(Picture::decode(&bytes).unwrap()))]);
    let quarter: HashMap<String, Arc<Picture>> =
        HashMap::from([(SRC.to_string(), Arc::new(Picture::decode_reduced(&bytes, 4).unwrap()))]);
    let a = render_extent(&snapshot, &full, 0.25).unwrap().image;
    let b = render_extent(&snapshot, &quarter, 0.25).unwrap().image;
    assert_eq!((a.width, a.height), (b.width, b.height));
    assert_eq!((a.width, a.height), (200, 100), "a quarter of 800 × 400");
    for (x, y) in [(10, 50), (60, 20), (140, 80), (190, 50)] {
        let (pa, pb) = (px(&a, x, y), px(&b, x, y));
        for c in 0..4 {
            assert!(pa[c].abs_diff(pb[c]) <= 2, "at ({x}, {y}): {pa:?} against {pb:?}");
        }
    }
    // The left is red and the right blue, so the picture is placed, not
    // stretched from one corner.
    assert!(px(&b, 20, 50)[0] > 200 && px(&b, 180, 50)[2] > 200);
}

/// A view asks for the detail each picture is drawn at: zoomed out, a
/// coarse one; at its own size, all of it; off screen, no more than
/// [`OFF_SCREEN_SIDE`] pixels on a side.
#[test]
fn a_view_needs_the_detail_it_draws() {
    let snapshot = board_with_picture(Rect::new(0.0, 0.0, 4000.0, 3000.0), 4000, 3000);
    assert_eq!(picture_needs(&snapshot, 1.0, None).shown.get(SRC), Some(&1));
    assert_eq!(picture_needs(&snapshot, 0.1, None).shown.get(SRC), Some(&8));
    assert_eq!(picture_needs(&snapshot, 0.3, None).shown.get(SRC), Some(&2));

    // Shown at its own size but off screen: kept at 1024 pixels at most, and
    // apart from what is on screen.
    let away = Rect::new(10_000.0, 10_000.0, 100.0, 100.0);
    let needs = picture_needs(&snapshot, 1.0, Some(&away));
    assert_eq!((needs.shown.get(SRC), needs.off_screen.get(SRC)), (None, Some(&4)));
    let near = Rect::new(100.0, 100.0, 100.0, 100.0);
    let needs = picture_needs(&snapshot, 1.0, Some(&near));
    assert_eq!((needs.shown.get(SRC), needs.off_screen.get(SRC)), (Some(&1), None));
    // Off screen and zoomed out further than that: no finer than drawn.
    let needs = picture_needs(&snapshot, 0.01, Some(&away));
    assert_eq!(needs.off_screen.get(SRC), Some(&64));

    // A picture shown larger than its pixels asks for all of them.
    let small = board_with_picture(Rect::new(0.0, 0.0, 400.0, 300.0), 100, 75);
    assert_eq!(picture_needs(&small, 1.0, None).shown.get(SRC), Some(&1));
}

/// The source a view draws from is asked for the detail drawn, and a source
/// that holds only full pictures answers with them (the default).
#[test]
fn a_picture_element_asks_for_the_detail_it_is_drawn_at() {
    struct Recording(std::sync::Mutex<Vec<f32>>, Arc<Picture>);
    impl PictureSource for Recording {
        fn picture(&self, _src: &str) -> Option<Arc<Picture>> {
            Some(self.1.clone())
        }
        fn picture_for(&self, _src: &str, scale: f32) -> Option<Arc<Picture>> {
            self.0.lock().unwrap().push(scale);
            Some(self.1.clone())
        }
    }
    let snapshot = board_with_picture(Rect::new(0.0, 0.0, 800.0, 400.0), 800, 400);
    let source = Recording(Default::default(), Arc::new(Picture::decode(&png(800, 400)).unwrap()));
    render_extent(&snapshot, &source, 0.25).unwrap();
    let asked = source.0.lock().unwrap().clone();
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|s| (s - 0.25).abs() < 1e-4), "{asked:?}");
}

/// A JPEG, `w` × `h`, its left half red and its right half blue.
fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let rgb: Vec<u8> = halves(w, h).as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95).encode(&rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();
    out
}

/// A photo shown small is decoded small (a JPEG scaled in its DCT), at the
/// size each reduction asks, and full detail is still every pixel.
#[test]
fn a_photo_is_decoded_at_the_size_it_is_held() {
    let bytes = jpeg(1001, 601);
    for r in [1, 2, 4, 8, 16, 64] {
        let picture = Picture::decode_reduced(&bytes, r).unwrap();
        assert_eq!((picture.width(), picture.height(), picture.reduction()), (1001, 601, r));
        assert_eq!(picture.bytes_held(), (1001usize.div_ceil(r as usize)) * (601usize.div_ceil(r as usize)) * 4, "1/{r}");
    }
    assert_eq!(Picture::decode(&bytes).unwrap().bytes_held(), 1001 * 601 * 4, "full detail is every pixel");
}

/// A board's picture keeps the orientation it is stored with, as it always
/// has: a photo whose EXIF says to turn it is laid out and held unturned,
/// at every reduction.
#[test]
fn a_picture_keeps_its_stored_orientation_at_every_reduction() {
    let plain = jpeg(800, 400);
    let mut turned = plain[..2].to_vec();
    turned.extend_from_slice(&[
        0xFF, 0xE1, 0x00, 0x22, b'E', b'x', b'i', b'f', 0, 0, b'M', b'M', 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08, 0x00, 0x01, 0x01, 0x12, 0x00, 0x03, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);
    turned.extend_from_slice(&plain[2..]);
    assert_eq!(picture_size(&turned), Some((800, 400)));
    for r in [1, 4] {
        let picture = Picture::decode_reduced(&turned, r).unwrap();
        assert_eq!((picture.width(), picture.height()), (800, 400), "1/{r}");
        assert_eq!(picture.bytes_held(), (800 / r * 400 / r * 4) as usize);
    }
}

/// A picture's size is read from its header, without decoding it.
#[test]
fn a_picture_size_is_read_from_its_header() {
    assert_eq!(picture_size(&png(300, 200)), Some((300, 200)));
    assert_eq!(picture_size(&jpeg(1001, 601)), Some((1001, 601)));
    assert_eq!(picture_size(b"not a picture"), None);
}

/// A held pixel spans exactly `reduction` of the picture's own: a picture
/// whose side is not a multiple of it is drawn where it is, not stretched
/// by the part pixel at its edge. 1001 wide, red up to 960 and blue after,
/// held at 1/64 (16 pixels, the last spanning 41) and drawn at 1/64: the
/// fifteenth output pixel is all red.
#[test]
fn a_held_pixel_spans_exactly_its_reduction() {
    let (w, h) = (1001u32, 256u32);
    let data: Vec<u8> = (0..w * h).flat_map(|i| if i % w < 960 { [220, 30, 30, 255] } else { [30, 40, 220, 255] }).collect();
    let bytes = RgbaImage { width: w, height: h, data }.encode_png().unwrap();
    let snapshot = board_with_picture(Rect::new(0.0, 0.0, w as f32, h as f32), w, h);
    let held: HashMap<String, Arc<Picture>> = HashMap::from([(SRC.to_string(), Arc::new(Picture::decode_reduced(&bytes, 64).unwrap()))]);
    let out = render_extent(&snapshot, &held, 1.0 / 64.0).unwrap().image;
    let red = px(&out, 14, 2);
    assert!(red[0] > 200 && red[2] < 40, "all red: {red:?}");
    let blue = px(&out, 15, 2);
    assert!(blue[2] > 150, "blue past 960: {blue:?}");
}
