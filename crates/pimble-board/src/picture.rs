//! Pictures for the renderer: a decoded picture, held at full detail or
//! reduced to the size it is drawn at, its smaller copies, where the renderer
//! gets them ([`PictureSource`]), and drawing one into a pixmap.
//!
//! A picture keeps its full size whatever detail it is held at: crops, a
//! `pixels` operation's placement and every size a caller reads are in the
//! picture's own (full) pixels, and the drawing code maps the held pixels
//! over them. A photo shown at a column's width needs a tenth of its pixels,
//! and holding all of them is what made a note with two photos cost 120 MB
//! (docs/IMAGE_MARKUP_CONTRACT.md, "Pictures held at the size drawn").

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use tiny_skia::{FillRule, FilterQuality, Paint, Pattern, Pixmap, SpreadMode, Transform as Affine};

use crate::model::{Geom, PictureGeom, Rect};
use crate::snapshot::BoardSnapshot;
use crate::paint::rect_path;
use crate::render::ts_scale;

/// The coarsest a picture is ever held at: one held pixel for 64 x 64 of its
/// own (a picture far smaller than that on screen is drawn from its levels).
pub const MAX_REDUCTION: u32 = 64;

/// A decoded picture, kept premultiplied, with half-size copies made on
/// first need so a large picture drawn small is sampled from a near size
/// (quality, and far fewer pixels touched).
pub struct Picture {
    /// The held pixels: the picture itself, or a copy `reduction` times
    /// smaller on each side.
    base: Pixmap,
    /// The picture's own size, in its own pixels.
    full: (u32, u32),
    /// How many of the picture's own pixels one held pixel spans on a side
    /// (a power of two; 1 is full detail).
    reduction: u32,
    levels: OnceLock<Vec<Pixmap>>,
    /// Every pixel opaque: drawn 1:1 it is a row copy.
    opaque: bool,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{}, held 1/{})", self.full.0, self.full.1, self.reduction)
    }
}

/// The reduction a picture drawn at `scale` output pixels per picture pixel
/// can be held at and stay sharp: the largest power of two that still leaves
/// at least one held pixel for every output pixel. Full detail (1) for a
/// picture drawn at its own size or larger, or at a scale that is not a
/// number (a caller that needs every pixel).
pub fn reduction_for(scale: f32) -> u32 {
    if !(scale.is_finite() && scale > 0.0) || scale >= 0.5 {
        return 1;
    }
    let mut r = 1u32;
    while r < MAX_REDUCTION && (r * 2) as f32 * scale <= 1.0 {
        r *= 2;
    }
    r
}

/// How many output pixels one of picture `p`'s own pixels covers when its
/// element is drawn through a transform of scale `ts_scale` (board units to
/// output pixels times the element's own). Infinite when the picture's size
/// is not known, which asks for full detail.
pub fn picture_scale(p: &PictureGeom, ts_scale: f32) -> f32 {
    let r = p.rect.normalized();
    let crop = p.crop.map(|c| c.normalized()).filter(|c| c.w > 0.0 && c.h > 0.0);
    let (cw, ch) = match crop {
        Some(c) => (c.w, c.h),
        None if p.px_w > 0 && p.px_h > 0 => (p.px_w as f32, p.px_h as f32),
        None => return f32::INFINITY,
    };
    ts_scale * ((r.w / cw) * (r.h / ch)).abs().sqrt()
}

impl Picture {
    /// From straight-alpha RGBA bytes.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Picture> {
        Picture::held_from_rgba((width, height), 1, width, height, rgba)
    }

    /// `rgba` (straight alpha, `width` x `height`) held for a picture of size
    /// `full` reduced `reduction` times.
    fn held_from_rgba(full: (u32, u32), reduction: u32, width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Picture> {
        if rgba.len() != (width as usize) * (height as usize) * 4 {
            return None;
        }
        let mut opaque = true;
        for px in rgba.chunks_exact_mut(4) {
            let a = px[3] as u16;
            if a < 255 {
                opaque = false;
                px[0] = ((px[0] as u16 * a + 127) / 255) as u8;
                px[1] = ((px[1] as u16 * a + 127) / 255) as u8;
                px[2] = ((px[2] as u16 * a + 127) / 255) as u8;
            }
        }
        let base = Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(width, height)?)?;
        Some(Picture { base, full, reduction, levels: OnceLock::new(), opaque })
    }

    /// From premultiplied RGBA bytes (a paint tile's).
    pub(crate) fn from_premultiplied(width: u32, height: u32, rgba: Vec<u8>) -> Option<Picture> {
        let base = Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(width, height)?)?;
        Some(Picture { base, full: (width, height), reduction: 1, levels: OnceLock::new(), opaque: false })
    }

    /// The pixels, premultiplied. Only a picture held at full detail is
    /// read or changed pixel by pixel (paint tiles, pieces of a picture).
    pub(crate) fn pixmap(&self) -> &Pixmap {
        debug_assert_eq!(self.reduction, 1, "a reduced picture's pixels are not the picture's");
        &self.base
    }

    /// The pixels to change: the smaller copies are made again on next need.
    pub(crate) fn pixmap_mut(&mut self) -> &mut Pixmap {
        debug_assert_eq!(self.reduction, 1, "a reduced picture's pixels are not the picture's");
        self.levels = OnceLock::new();
        self.opaque = false;
        &mut self.base
    }

    /// Decode PNG, JPEG, GIF or WebP bytes (a blob's), at full detail.
    pub fn decode(bytes: &[u8]) -> Result<Picture, image::ImageError> {
        Picture::decode_reduced(bytes, 1)
    }

    /// Decode a blob's bytes held `reduction` times smaller on each side
    /// (rounded to a power of two, at most [`MAX_REDUCTION`]), never holding
    /// the picture at full size to get there where its codec allows: a JPEG
    /// is scaled in the DCT, a PNG read a row at a time
    /// ([`pimble_image::decode_reduced`]). As stored: its EXIF orientation
    /// is not applied, as it never was on a board.
    pub fn decode_reduced(bytes: &[u8], reduction: u32) -> Result<Picture, image::ImageError> {
        let r = reduction.clamp(1, MAX_REDUCTION).next_power_of_two();
        let reduced = pimble_image::decode_reduced(bytes, r)?;
        let (w, h) = reduced.image.dimensions();
        debug_assert_eq!((w, h), held_size(reduced.full, r));
        Picture::held_from_rgba(reduced.full, r, w, h, reduced.image.into_raw()).ok_or_else(|| {
            image::ImageError::Limits(image::error::LimitError::from_kind(image::error::LimitErrorKind::DimensionError))
        })
    }

    /// This picture held `reduction` times smaller (a power of two, no finer
    /// than it is held now), made from the pixels held, without decoding
    /// again. `None` when it is held that coarse or coarser already.
    pub fn reduced(&self, reduction: u32) -> Option<Picture> {
        let r = reduction.clamp(1, MAX_REDUCTION).next_power_of_two();
        if r <= self.reduction {
            return None;
        }
        let mut base = halve(&self.base)?;
        let mut at = self.reduction * 2;
        while at < r && base.width() > 1 && base.height() > 1 {
            base = halve(&base)?;
            at *= 2;
        }
        debug_assert_eq!((base.width(), base.height()), held_size(self.full, at));
        Some(Picture { base, full: self.full, reduction: at, levels: OnceLock::new(), opaque: self.opaque })
    }

    /// The picture's width, in its own pixels (whatever detail it is held at).
    pub fn width(&self) -> u32 {
        self.full.0
    }

    /// The picture's height, in its own pixels.
    pub fn height(&self) -> u32 {
        self.full.1
    }

    /// How many of the picture's own pixels one held pixel spans on a side:
    /// 1 at full detail.
    pub fn reduction(&self) -> u32 {
        self.reduction
    }

    /// Whether the pixels held are enough to draw this picture sharp at
    /// `scale` output pixels per picture pixel.
    pub fn is_enough_for(&self, scale: f32) -> bool {
        self.reduction <= reduction_for(scale)
    }

    /// The bytes of pixels held: the held pixels and the smaller copies made
    /// from them (a third more once made).
    pub fn bytes_held(&self) -> usize {
        let base = self.base.width() as usize * self.base.height() as usize * 4;
        match self.levels.get() {
            Some(levels) => base + levels.iter().map(|l| l.width() as usize * l.height() as usize * 4).sum::<usize>(),
            None => base,
        }
    }

    /// The held pixels, and how many of the picture's own pixels one of them
    /// spans on a side: exactly the reduction, held pixel `i` covering the
    /// picture's pixels `i * r` to `(i + 1) * r` (the last one, of a picture
    /// whose side is not a multiple of it, covering fewer). That is how every
    /// smaller copy is made: a decode at reduced size
    /// (`pimble_image::decode_reduced`) and each half-size copy alike.
    fn held(&self) -> (&Pixmap, f32) {
        (&self.base, self.reduction as f32)
    }

    /// The copy to sample when one picture pixel lands on `scale` output
    /// pixels, and how many of the picture's own pixels one of its pixels
    /// spans on a side.
    fn level_for(&self, scale: f32) -> (&Pixmap, f32) {
        let held = self.reduction as f32;
        if scale * held >= 0.5 {
            return self.held();
        }
        let levels = self.levels.get_or_init(|| {
            let mut out: Vec<Pixmap> = Vec::new();
            loop {
                let prev = out.last().unwrap_or(&self.base);
                if prev.width() < 32 || prev.height() < 32 {
                    break;
                }
                match halve(prev) {
                    Some(next) => out.push(next),
                    None => break,
                }
            }
            out
        });
        let mut factor = held;
        let mut chosen = &self.base;
        for level in levels {
            if scale * factor * 2.0 > 1.0 {
                break;
            }
            factor *= 2.0;
            chosen = level;
        }
        (chosen, factor)
    }
}

/// The size a picture of `full` pixels is held at, reduced `r` times.
fn held_size(full: (u32, u32), r: u32) -> (u32, u32) {
    pimble_image::reduced_size(full, r)
}

/// The pixel size stored in a picture's bytes, read from its header without
/// decoding it (what a new canvas of a picture, or an SVG export, needs).
pub fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    pimble_image::size(bytes)
}

/// A half-size copy, rounded up: out pixel `(x, y)` is the mean of the
/// source pixels `2x..2x+2` by `2y..2y+2` that exist, so the last column or
/// row of an odd-sized source averages the one it has (the block alignment
/// of `pimble_image::decode_reduced`). The pixels are premultiplied, so a
/// plain mean weights color by alpha.
fn halve(src: &Pixmap) -> Option<Pixmap> {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let (w, h) = (sw.div_ceil(2), sh.div_ceil(2));
    let mut out = Pixmap::new(w as u32, h as u32)?;
    let s = src.data();
    let d = out.data_mut();
    for y in 0..h {
        let rows = (2 * y)..(2 * y + 2).min(sh);
        for x in 0..w {
            let cols = (2 * x)..(2 * x + 2).min(sw);
            let n = (rows.len() * cols.len()) as u16;
            let o = (y * w + x) * 4;
            for c in 0..4 {
                let mut sum = 0u16;
                for sy in rows.clone() {
                    for sx in cols.clone() {
                        sum += s[(sy * sw + sx) * 4 + c] as u16;
                    }
                }
                d[o + c] = ((sum + n / 2) / n) as u8;
            }
        }
    }
    Some(out)
}

/// The longest side, in held pixels, a picture of a shown board that is off
/// screen is kept at: enough to show it at once when it is scrolled to,
/// while the detail it needs there is decoded (about 4 MB at most).
pub const OFF_SCREEN_SIDE: u32 = 1024;

/// What a view of a board needs of its pictures ([`picture_needs`]), each as
/// the reduction it may be held at ([`reduction_for`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PictureNeeds {
    /// The pictures drawn on screen: the finest detail over every element
    /// showing each, and full detail for a paint layer's (drawn into its
    /// tiles at full detail).
    pub shown: HashMap<String, u32>,
    /// The pictures only elements off screen (or hidden) show, at the detail
    /// that shows them at once when they are scrolled to: no more than
    /// [`OFF_SCREEN_SIDE`] pixels on their longest side, and no finer than
    /// they would be drawn at. Never a picture in `shown`.
    pub off_screen: HashMap<String, u32>,
}

/// What `snapshot`'s pictures need when it is drawn at `scale` pixels per
/// board unit with `visible` (a board rectangle) on screen; every element
/// counts as on screen when `visible` is `None`.
pub fn picture_needs(snapshot: &BoardSnapshot, scale: f32, visible: Option<&Rect>) -> PictureNeeds {
    let mut needs = PictureNeeds::default();
    let finest = |map: &mut HashMap<String, u32>, src: &str, need: u32| {
        map.entry(src.to_string()).and_modify(|n| *n = (*n).min(need)).or_insert(need);
    };
    for op in &snapshot.paint {
        if let crate::PaintBody::Pixels(p) = &op.raw.body {
            finest(&mut needs.shown, &p.src, 1);
        }
    }
    for e in &snapshot.elements {
        let Geom::Picture(p) = &e.raw.geom else { continue };
        let need = reduction_for(picture_scale(p, scale * ts_scale(&e.world)));
        if e.visible && visible.is_none_or(|v| v.intersects(&e.bounds)) {
            finest(&mut needs.shown, &p.src, need);
        } else {
            finest(&mut needs.off_screen, &p.src, need.max(off_screen_reduction(p.px_w.max(p.px_h))));
        }
    }
    let shown = &needs.shown;
    needs.off_screen.retain(|src, _| !shown.contains_key(src));
    needs
}

/// The reduction that brings a picture whose longest side is `side` pixels
/// to [`OFF_SCREEN_SIDE`] or less.
fn off_screen_reduction(side: u32) -> u32 {
    let mut r = 1;
    while r < MAX_REDUCTION && side.div_ceil(r) > OFF_SCREEN_SIDE {
        r *= 2;
    }
    r
}

// ── Where pictures come from ────────────────────────────────────────────

/// Where the renderer gets a picture's pixels, by the element's `src` (a
/// `pimble-blob:` URL). `None` draws a placeholder.
pub trait PictureSource {
    /// The picture at full detail: what a paint layer's pixels, a symbol and
    /// every exact copy (export, flattening) draw from.
    fn picture(&self, src: &str) -> Option<Arc<Picture>>;

    /// The picture for drawing at `scale` output pixels per picture pixel (a
    /// picture element in a view). A source that holds pictures at reduced
    /// detail answers one [`Picture::is_enough_for`] `scale` when it has it,
    /// and may answer a coarser one meanwhile (and fetch the finer one): the
    /// view draws again when it comes. By default, full detail.
    fn picture_for(&self, src: &str, scale: f32) -> Option<Arc<Picture>> {
        let _ = scale;
        self.picture(src)
    }

    /// Whether the picture can be drawn now, so a draw that has it may be
    /// kept: what a source that decodes on demand answers without decoding.
    /// By default, whether [`PictureSource::picture`] answers one.
    fn is_here(&self, src: &str) -> bool {
        self.picture(src).is_some()
    }
}

impl<F: Fn(&str) -> Option<Arc<Picture>>> PictureSource for F {
    fn picture(&self, src: &str) -> Option<Arc<Picture>> {
        self(src)
    }
}

impl PictureSource for HashMap<String, Arc<Picture>> {
    fn picture(&self, src: &str) -> Option<Arc<Picture>> {
        self.get(src).cloned()
    }
}

/// No pictures: every picture element draws its placeholder.
pub struct NoPictures;

impl PictureSource for NoPictures {
    fn picture(&self, _src: &str) -> Option<Arc<Picture>> {
        None
    }
}

// ── Drawing a picture ───────────────────────────────────────────────────

/// Draw `picture` (its `crop` in picture pixels; all of it when `None`)
/// stretched over `r`, a rectangle in the space `ts` maps to `pixmap`'s
/// pixels. Exactly one pixel per pixel on whole pixels is a copy; else it is
/// sampled from the nearest smaller copy, bilinear (nearest when `nearest`,
/// as a paint layer shows its pixels zoomed in). `anti_alias` off fills the
/// pixels whose centers are inside, so tiles side by side never leave a seam.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_picture_rect(pixmap: &mut Pixmap, picture: &Picture, r: Rect, crop: Option<Rect>, ts: Affine, opacity: f32, anti_alias: bool, nearest: bool) {
    let Some(rect_path) = rect_path(&r) else { return };
    let cropped = crop.map(|c| c.normalized()).filter(|c| c.w > 0.0 && c.h > 0.0);
    let crop = cropped.unwrap_or(Rect::new(0.0, 0.0, picture.width() as f32, picture.height() as f32));
    // Picture pixels to element space.
    let (kx, ky) = (r.w / crop.w, r.h / crop.h);
    let out_scale = ts_scale(&ts) * (kx * ky).abs().sqrt();
    let (level, f) = if nearest { picture.held() } else { picture.level_for(out_scale) };
    let image_ts = Affine::from_row(kx * f, 0.0, 0.0, ky * f, r.x - crop.x * kx, r.y - crop.y * ky);
    let full = ts.pre_concat(image_ts);
    // Exactly one pixel per pixel, unrotated, on whole pixels: no sampling.
    let exact = (full.sx - 1.0).abs() < 1e-4
        && (full.sy - 1.0).abs() < 1e-4
        && full.kx == 0.0
        && full.ky == 0.0
        && (full.tx - full.tx.round()).abs() < 1e-3
        && (full.ty - full.ty.round()).abs() < 1e-3;
    if exact && cropped.is_none() && opacity >= 1.0 {
        if picture.opaque && std::ptr::eq(level, &picture.base) {
            copy_opaque(pixmap, level, full.tx.round() as i64, full.ty.round() as i64);
            return;
        }
        draw_exact(pixmap, level, full.tx.round() as i64, full.ty.round() as i64);
        return;
    }
    let quality = if exact || nearest { FilterQuality::Nearest } else { FilterQuality::Bilinear };
    let shader = Pattern::new(level.as_ref(), SpreadMode::Pad, quality, opacity, image_ts);
    let paint = Paint { shader, anti_alias, ..Paint::default() };
    pixmap.fill_path(&rect_path, &paint, FillRule::Winding, ts, None);
}

/// A placed picture (a `pixels` operation with a transform, or one piece of
/// a large picture placed off the pixel grid) laid over `r` through `ts`,
/// bilinear, its outline grown by half an output pixel: a large picture
/// comes in pieces that meet edge to edge, and antialiasing each piece's
/// own edge would leave a faint seam between them (the picture's edge
/// pixels spread into the half pixel, so nothing else shows there).
pub(crate) fn draw_placed_picture(pixmap: &mut Pixmap, picture: &Picture, r: Rect, ts: Affine) {
    let scale = ts_scale(&ts);
    if !(scale > 0.0 && scale.is_finite()) || picture.width() == 0 || picture.height() == 0 {
        return;
    }
    let Some(path) = rect_path(&r.inflate(0.5 / scale)) else { return };
    let (kx, ky) = (r.w / picture.width() as f32, r.h / picture.height() as f32);
    let (level, f) = picture.level_for(scale * (kx * ky).abs().sqrt());
    let image_ts = Affine::from_row(kx * f, 0.0, 0.0, ky * f, r.x, r.y);
    let shader = Pattern::new(level.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, image_ts);
    let paint = Paint { shader, anti_alias: true, ..Paint::default() };
    pixmap.fill_path(&path, &paint, FillRule::Winding, ts, None);
}

/// A picture drawn one pixel per pixel at (`x`, `y`), source-over, over
/// only the part of `dst` it covers (whole pixels). tiny-skia's
/// `draw_pixmap` of a picture lying far outside on the left or top could
/// paint one column or row past its other edge (a flattened layer's tiles
/// met with a doubled seam: docs/DRAWING_CONTRACT.md "Large canvases").
fn draw_exact(dst: &mut Pixmap, src: &Pixmap, x: i64, y: i64) {
    let (x0, y0) = (x.max(0), y.max(0));
    let x1 = (x + src.width() as i64).min(dst.width() as i64);
    let y1 = (y + src.height() as i64).min(dst.height() as i64);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let Some(rect) = tiny_skia::Rect::from_ltrb(x0 as f32, y0 as f32, x1 as f32, y1 as f32) else { return };
    let shader = Pattern::new(src.as_ref(), SpreadMode::Pad, FilterQuality::Nearest, 1.0, Affine::from_translate(x as f32, y as f32));
    let paint = Paint { shader, anti_alias: false, ..Paint::default() };
    dst.fill_rect(rect, &paint, Affine::identity(), None);
}

/// An opaque picture drawn one pixel per pixel at (`x`, `y`): rows copied,
/// clipped to `dst`.
fn copy_opaque(dst: &mut Pixmap, src: &Pixmap, x: i64, y: i64) {
    let (dw, dh) = (dst.width() as i64, dst.height() as i64);
    let (sw, sh) = (src.width() as i64, src.height() as i64);
    let x0 = x.max(0);
    let x1 = (x + sw).min(dw);
    if x1 <= x0 {
        return;
    }
    let s = src.data();
    let d = dst.data_mut();
    for dy in y.max(0)..(y + sh).min(dh) {
        let sy = dy - y;
        let si = ((sy * sw + (x0 - x)) * 4) as usize;
        let di = ((dy * dw + x0) * 4) as usize;
        let n = ((x1 - x0) * 4) as usize;
        d[di..di + n].copy_from_slice(&s[si..si + n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Out pixel `(x, y)` of a half-size copy is the mean of the source
    /// pixels it covers: four inside, two on the last column or row of an
    /// odd source, and the corner one alone.
    #[test]
    fn a_half_size_copy_averages_only_the_pixels_it_covers() {
        // 3x3, gray: each pixel's value is 10 * (index + 1), opaque.
        let mut src = Pixmap::new(3, 3).unwrap();
        for (i, px) in src.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = 10 * (i as u8 + 1);
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let out = halve(&src).unwrap();
        assert_eq!((out.width(), out.height()), (2, 2));
        let at = |x: usize, y: usize| out.data()[(y * 2 + x) * 4];
        assert_eq!(at(0, 0), (10 + 20 + 40 + 50) / 4);
        assert_eq!(at(1, 0), (30 + 60) / 2, "last column: two pixels");
        assert_eq!(at(0, 1), (70 + 80) / 2, "last row: two pixels");
        assert_eq!(at(1, 1), 90, "the corner alone");
        assert!(out.data().as_chunks::<4>().0.iter().all(|px| px[3] == 255), "opaque throughout");
    }
}
