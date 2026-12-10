//! The renderer (contract section 8): a [`BoardSnapshot`], the pictures it
//! names and a view in, pixels out, on tiny-skia. The board view's raster
//! cache ([`crate::BoardView`]), the loader for pictures in text, export, the
//! clipboard and the MCP all draw through [`draw_region`], so every copy of a
//! board agrees with the live view by construction.

use std::collections::HashSet;

use tiny_skia::{BlendMode, FillRule, FilterQuality, Paint, Pixmap, PixmapPaint, SpreadMode, Stroke, Transform as Affine};

use crate::model::*;
pub(crate) use crate::paint::stroke_path;
use crate::paint::{element_ops, rect_path, Op, Space, StrokeStyle};
use crate::snapshot::{BoardSnapshot, Element, SHADOW_OFFSET};
pub(crate) use crate::picture::{draw_picture_rect, draw_placed_picture};
pub use crate::picture::{picture_needs, picture_scale, picture_size, PictureNeeds, reduction_for, NoPictures, Picture, PictureSource, MAX_REDUCTION, OFF_SCREEN_SIDE};
/// The most pixels on a side [`render_extent`] renders.
pub const MAX_EXTENT_PX: f32 = 8192.0;

// ── Views and output ────────────────────────────────────────────────────

/// What part of the board a pixel buffer shows: the board point at pixel
/// (0, 0), and pixels per board unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

impl View {
    pub fn new(x: f32, y: f32, scale: f32) -> Self {
        Self { x, y, scale }
    }

    /// `rect` fitted into `width` x `height` pixels, centered, with
    /// `margin` pixels kept clear on every side.
    pub fn fit(rect: &Rect, width: u32, height: u32, margin: f32) -> View {
        let aw = (width as f32 - 2.0 * margin).max(1.0);
        let ah = (height as f32 - 2.0 * margin).max(1.0);
        let scale = (aw / rect.w.max(1e-3)).min(ah / rect.h.max(1e-3));
        let c = rect.center();
        View { x: c.x - width as f32 / 2.0 / scale, y: c.y - height as f32 / 2.0 / scale, scale }
    }

    /// The board rectangle `width` x `height` pixels show.
    pub fn board_rect(&self, width: u32, height: u32) -> Rect {
        Rect::new(self.x, self.y, width as f32 / self.scale, height as f32 / self.scale)
    }

    /// Board units to pixels.
    pub fn transform(&self) -> Affine {
        Affine::from_row(self.scale, 0.0, 0.0, self.scale, -self.x * self.scale, -self.y * self.scale)
    }

    pub fn to_board(&self, px: f32, py: f32) -> Point {
        Point::new(self.x + px / self.scale, self.y + py / self.scale)
    }

    pub fn to_pixels(&self, p: Point) -> (f32, f32) {
        ((p.x - self.x) * self.scale, (p.y - self.y) * self.scale)
    }
}

/// Straight-alpha RGBA pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    /// From a tiny-skia pixmap (premultiplied), demultiplied.
    pub fn from_pixmap(pixmap: Pixmap) -> RgbaImage {
        let (width, height) = (pixmap.width(), pixmap.height());
        let mut data = pixmap.take();
        for px in data.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a != 0 && a != 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        RgbaImage { width, height, data }
    }

    /// JPEG bytes at `quality` (1 to 100), flattened onto `background`
    /// (JPEG has no transparency).
    pub fn encode_jpeg(&self, quality: u8, background: Color) -> Result<Vec<u8>, image::ImageError> {
        let mut rgb = Vec::with_capacity((self.width * self.height * 3) as usize);
        for px in self.data.chunks_exact(4) {
            let a = px[3] as u32;
            for (c, b) in px[..3].iter().zip([background.r, background.g, background.b]) {
                rgb.push(((*c as u32 * a + b as u32 * (255 - a) + 127) / 255) as u8);
            }
        }
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100)).encode(
            &rgb,
            self.width,
            self.height,
            image::ExtendedColorType::Rgb8,
        )?;
        Ok(out)
    }

    /// PNG bytes (Copy Picture, Save Picture As...).
    pub fn encode_png(&self) -> Result<Vec<u8>, image::ImageError> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::write_buffer_with_format(&mut out, &self.data, self.width, self.height, image::ExtendedColorType::Rgba8, image::ImageFormat::Png)?;
        Ok(out.into_inner())
    }
}

pub(crate) fn tiny_color(c: Color, opacity: f32) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, (c.a as f32 * opacity.clamp(0.0, 1.0)).round() as u8)
}

/// Render `view` of the board into a new `width` x `height` pixmap filled
/// with `background` (transparent when `None`).
pub fn render(
    snapshot: &BoardSnapshot,
    pictures: &dyn PictureSource,
    view: &View,
    width: u32,
    height: u32,
    background: Option<Color>,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    draw_region(&mut pixmap, snapshot, pictures, view);
    // The elements are drawn on a transparent layer and laid over the
    // background, so a highlighter multiplies only what is under it on the
    // board, never the background (which would turn it black on a dark one).
    if let Some(bg) = background {
        let mut out = Pixmap::new(pixmap.width(), pixmap.height())?;
        out.fill(tiny_color(bg, 1.0));
        let over = PixmapPaint { opacity: 1.0, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest };
        out.draw_pixmap(0, 0, pixmap.as_ref(), &over, Affine::identity(), None);
        return Some(out);
    }
    Some(pixmap)
}

/// A board rendered as a picture: what it shows (its page, or its visible
/// extent trimmed to the pixels that are not fully transparent) and where
/// that is on the board.
#[derive(Debug, Clone)]
pub struct Rendered {
    /// The board rectangle the image shows.
    pub rect: Rect,
    pub image: RgbaImage,
}

/// Render the board as a picture at `scale` pixels per board unit
/// (contract section 1, "The visible extent"): a board with a page renders
/// its page on the page's fill; otherwise the visible extent, on
/// transparency, trimmed to the pixels that are not fully transparent. The
/// scale is lowered so no side passes [`MAX_EXTENT_PX`]. `None` when nothing
/// shows.
pub fn render_extent(snapshot: &BoardSnapshot, pictures: &dyn PictureSource, scale: f32) -> Option<Rendered> {
    let rect = snapshot.render_rect()?;
    let background = snapshot.page.as_ref().map(|p| p.fill.unwrap_or(Color::WHITE));
    render_area(snapshot, pictures, rect, scale, background, None, snapshot.page.is_none())
}

/// Render `rect` of the board (export, a selection, a frame) at `scale`
/// pixels per board unit, lowered so no side passes [`MAX_EXTENT_PX`], over
/// `background` (transparent when `None`). `only` draws just those elements
/// and their members (everything whose chain of parents reaches one of
/// them). `trim` cuts the image down to the pixels that are not fully
/// transparent. `None` when the rectangle is empty, or trimming leaves
/// nothing.
pub fn render_area(
    snapshot: &BoardSnapshot,
    pictures: &dyn PictureSource,
    rect: Rect,
    scale: f32,
    background: Option<Color>,
    only: Option<&HashSet<String>>,
    trim: bool,
) -> Option<Rendered> {
    render_area_with(snapshot, pictures, rect, scale, background, only, trim, true)
}

/// [`render_area`] without the layers' clips (docs/DRAWING_WAVE6_CONTRACT.md
/// section 1): what the elements hold, as a layer's thumbnail shows it.
pub fn render_area_unclipped(
    snapshot: &BoardSnapshot,
    pictures: &dyn PictureSource,
    rect: Rect,
    scale: f32,
    only: Option<&HashSet<String>>,
) -> Option<Rendered> {
    render_area_with(snapshot, pictures, rect, scale, None, only, false, false)
}

#[allow(clippy::too_many_arguments)]
fn render_area_with(
    snapshot: &BoardSnapshot,
    pictures: &dyn PictureSource,
    rect: Rect,
    scale: f32,
    background: Option<Color>,
    only: Option<&HashSet<String>>,
    trim: bool,
    clipped: bool,
) -> Option<Rendered> {
    let rect = rect.normalized();
    if !(rect.w > 0.0 && rect.h > 0.0 && rect.is_finite()) {
        return None;
    }
    let scale = scale.min(MAX_EXTENT_PX / rect.w.max(rect.h)).max(1e-4);
    let x0 = (rect.x * scale).floor();
    let y0 = (rect.y * scale).floor();
    let w = ((rect.right() * scale).ceil() - x0).max(1.0) as u32;
    let h = ((rect.bottom() * scale).ceil() - y0).max(1.0) as u32;
    let view = View::new(x0 / scale, y0 / scale, scale);
    let mut pixmap = Pixmap::new(w, h)?;
    if let Some(bg) = background {
        pixmap.fill(tiny_color(bg, 1.0));
    }
    let mask = only.map(|ids| included(snapshot, ids));
    draw_region_masked(&mut pixmap, snapshot, pictures, &view, mask.as_deref(), clipped);
    if !trim {
        return Some(Rendered { rect: view.board_rect(w, h), image: RgbaImage::from_pixmap(pixmap) });
    }
    let (pixmap, (minx, miny)) = trim_transparent(pixmap)?;
    let rect = Rect::new(
        view.x + minx as f32 / scale,
        view.y + miny as f32 / scale,
        pixmap.width() as f32 / scale,
        pixmap.height() as f32 / scale,
    );
    Some(Rendered { rect, image: RgbaImage::from_pixmap(pixmap) })
}

/// `pixmap` cut down to the pixels that are not fully transparent, and where
/// the cut starts in it. `None` when every pixel is transparent.
pub(crate) fn trim_transparent(pixmap: Pixmap) -> Option<(Pixmap, (u32, u32))> {
    let (w, h) = (pixmap.width(), pixmap.height());
    let data = pixmap.data();
    let (mut minx, mut miny, mut maxx, mut maxy) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for y in 0..h {
        let row = &data[(y * w * 4) as usize..((y + 1) * w * 4) as usize];
        let mut first = None;
        let mut last = None;
        for x in 0..w {
            if row[(x * 4 + 3) as usize] != 0 {
                first.get_or_insert(x);
                last = Some(x);
            }
        }
        if let (Some(f), Some(l)) = (first, last) {
            minx = minx.min(f);
            maxx = maxx.max(l);
            miny = miny.min(y);
            maxy = maxy.max(y);
        }
    }
    if minx == u32::MAX {
        return None;
    }
    let (tw, th) = (maxx - minx + 1, maxy - miny + 1);
    if (tw, th) == (w, h) {
        return Some((pixmap, (0, 0)));
    }
    let cut = pixmap.clone_rect(tiny_skia::IntRect::from_xywh(minx as i32, miny as i32, tw, th)?)?;
    Some((cut, (minx, miny)))
}

/// Per element (z-order), whether it is one of `ids` or a member, at any
/// depth, of one of them.
pub(crate) fn included(snapshot: &BoardSnapshot, ids: &HashSet<String>) -> Vec<bool> {
    snapshot
        .elements
        .iter()
        .map(|e| {
            let mut at = Some(e);
            // Parents never make a cycle (the snapshot cut them); the bound
            // is a guard.
            for _ in 0..=snapshot.elements.len() {
                let Some(cur) = at else { break };
                if ids.contains(cur.id()) {
                    return true;
                }
                at = cur.parent.as_deref().and_then(|p| snapshot.get(p));
            }
            false
        })
        .collect()
}

/// The union of the bounds of the elements `ids` names (that have anything
/// to show); `None` when none do.
pub fn selection_bounds(snapshot: &BoardSnapshot, ids: &[String]) -> Option<Rect> {
    ids.iter()
        .filter_map(|id| snapshot.get(id))
        .filter(|e| e.has_extent && e.bounds.is_finite())
        .map(|e| e.bounds)
        .reduce(|a, b| a.union(&b))
}

/// Draw every visible element `view` touches over what `pixmap` holds. The
/// one drawing path: everything else calls this.
pub fn draw_region(pixmap: &mut Pixmap, snapshot: &BoardSnapshot, pictures: &dyn PictureSource, view: &View) {
    draw_region_masked(pixmap, snapshot, pictures, view, None, true);
}

/// [`draw_region`], drawing only the elements `mask` (by z-order index)
/// allows when given.
///
/// Layers are composited in drawing order (docs/DRAWING_CONTRACT.md
/// section 1): an element of a layer at full opacity and normal blend, in
/// no group that needs a buffer, is drawn straight into `pixmap` (the fast
/// path, what every board without blending takes); an isolated layer or
/// group gets a buffer of its own, opened at its first element and blended
/// down with its opacity and blend when the drawing order leaves it. The
/// drawing order keeps each layer's and group's elements together, so one
/// stack of buffers is enough.
fn draw_region_masked(pixmap: &mut Pixmap, snapshot: &BoardSnapshot, pictures: &dyn PictureSource, view: &View, mask: Option<&[bool]>, clipped: bool) {
    draw_region_in(pixmap, snapshot, pictures, view, mask, clipped, None);
}

/// What layer or group `at` holds, drawn as the renderer draws it inside its
/// buffer (its children's buffers, blends, clips and soft edges), without
/// its own opacity, blend, clip, blur and feather: what a layer's blur and
/// feather work on (docs/DRAWING_WAVE6_CONTRACT.md section 3).
pub(crate) fn draw_layer_inside(pixmap: &mut Pixmap, snapshot: &BoardSnapshot, pictures: &dyn PictureSource, view: &View, mask: Option<&[bool]>, clipped: bool, at: usize) {
    draw_region_in(pixmap, snapshot, pictures, view, mask, clipped, Some(at));
}

/// What the drawing loop needs when it closes a buffer.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    snapshot: &'a BoardSnapshot,
    pictures: &'a dyn PictureSource,
    vt: Affine,
    clipped: bool,
    mask: Option<&'a [bool]>,
}

#[allow(clippy::too_many_arguments)]
fn draw_region_in(pixmap: &mut Pixmap, snapshot: &BoardSnapshot, pictures: &dyn PictureSource, view: &View, mask: Option<&[bool]>, clipped: bool, root: Option<usize>) {
    let region = view.board_rect(pixmap.width(), pixmap.height());
    let vt = view.transform();
    let (w, h) = (pixmap.width(), pixmap.height());
    let ctx = Ctx { snapshot, pictures, vt, clipped, mask };
    let mut stack: Vec<(usize, Pixmap)> = Vec::new();
    let tree = snapshot.layer_tree();
    let inside = |layer: usize| root.is_none_or(|r| tree.is_within(layer, r));
    // Paint layers draw at their place in the layer order, between the
    // elements of the layers below and above them (none when only some
    // elements are drawn: paint belongs to no element).
    let paint: Vec<usize> = if mask.is_some() { Vec::new() } else { snapshot.paint_layers_in(&region).into_iter().filter(|l| inside(*l)).collect() };
    let mut next_paint = 0;
    const NONE: &[usize] = &[];
    // Drawing inside `root`, the buffers are those inside it.
    let chain_of = |layer: usize| {
        let chain = snapshot.chains.get(layer).map_or(NONE, |c| c.as_slice());
        match root.and_then(|r| chain.iter().position(|c| *c == r)) {
            Some(p) => &chain[p + 1..],
            None => chain,
        }
    };
    for i in snapshot.query(&region) {
        if mask.is_some_and(|m| !m[i]) {
            continue;
        }
        let e = &snapshot.elements[i];
        if root.is_some() && !e.layer_index.is_some_and(inside) {
            continue;
        }
        if let Some(l) = e.layer_index {
            while next_paint < paint.len() && paint[next_paint] < l {
                let layer = paint[next_paint];
                next_paint += 1;
                if !enter(pixmap, &mut stack, chain_of(layer), w, h, &ctx) {
                    return;
                }
                let target = match stack.last_mut() {
                    Some((_, buffer)) => buffer,
                    None => &mut *pixmap,
                };
                snapshot.paint_cache().draw_layer(target, snapshot, layer, view, &region, pictures);
            }
        }
        let chain = e.layer_index.map_or(NONE, chain_of);
        if !enter(pixmap, &mut stack, chain, w, h, &ctx) {
            return;
        }
        let target = match stack.last_mut() {
            Some((_, buffer)) => buffer,
            None => &mut *pixmap,
        };
        draw_element(target, e, pictures, vt, &region);
    }
    for &layer in &paint[next_paint..] {
        if !enter(pixmap, &mut stack, chain_of(layer), w, h, &ctx) {
            return;
        }
        let target = match stack.last_mut() {
            Some((_, buffer)) => buffer,
            None => &mut *pixmap,
        };
        snapshot.paint_cache().draw_layer(target, snapshot, layer, view, &region, pictures);
    }
    while !stack.is_empty() {
        close_buffer(pixmap, &mut stack, &ctx);
    }
}

/// Make the open buffers `chain` (close the ones it leaves, open the ones
/// it enters). False when a buffer could not be made.
fn enter(pixmap: &mut Pixmap, stack: &mut Vec<(usize, Pixmap)>, chain: &[usize], w: u32, h: u32, ctx: &Ctx) -> bool {
    let common = stack.iter().zip(chain).take_while(|((open, _), want)| open == *want).count();
    while stack.len() > common {
        close_buffer(pixmap, stack, ctx);
    }
    for layer in &chain[stack.len()..] {
        match Pixmap::new(w, h) {
            Some(buffer) => stack.push((*layer, buffer)),
            None => return false,
        }
    }
    true
}

/// Blend the innermost open buffer into the one below it (or `pixmap`) with
/// its layer's opacity and blend, inside its clip when it has one
/// (docs/DRAWING_WAVE6_CONTRACT.md section 1: the mask is the size of the
/// target, a tile or the visible area, never of the world), after its blur
/// and feather (section 3: the clip cuts what the blur spread).
fn close_buffer(pixmap: &mut Pixmap, stack: &mut Vec<(usize, Pixmap)>, ctx: &Ctx) {
    let Some((layer, mut buffer)) = stack.pop() else { return };
    let (snapshot, vt, clipped) = (ctx.snapshot, ctx.vt, ctx.clipped);
    let l = &snapshot.layers[layer];
    if l.blur > 0.0 || l.feather > 0.0 {
        crate::soft::soften_layer(&mut buffer, snapshot, ctx.pictures, layer, vt, ctx.mask, clipped);
    }
    let paint = PixmapPaint { opacity: l.opacity, blend_mode: l.blend.to_tiny(), quality: FilterQuality::Nearest };
    let target = match stack.last_mut() {
        Some((_, below)) => below,
        None => pixmap,
    };
    blend_clipped(target, &buffer, &paint, if clipped { snapshot.clip_of(layer) } else { None }, vt);
}

/// Blend `buffer` (the same size as `target`) onto `target` with `paint`,
/// only inside `clip` when given.
pub(crate) fn blend_clipped(target: &mut Pixmap, buffer: &Pixmap, paint: &PixmapPaint, clip: Option<&crate::clip::Clip>, vt: Affine) {
    match clip {
        None => target.draw_pixmap(0, 0, buffer.as_ref(), paint, Affine::identity(), None),
        Some(clip) => {
            // Nothing of the clip in this target: nothing shows.
            let Some(mask) = clip.mask(buffer.width(), buffer.height(), vt) else { return };
            target.draw_pixmap(0, 0, buffer.as_ref(), paint, Affine::identity(), Some(&mask));
        }
    }
}

fn paint_of(color: Color, opacity: f32) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(tiny_color(color, opacity));
    paint.anti_alias = true;
    paint
}

/// A paint of `color`, or of `gradient` (in the path's own space: the
/// renderer's transform carries it with the path) when it has one that
/// tiny-skia can draw.
fn paint_with(color: Color, gradient: Option<&crate::paint::GradientPaint>, opacity: f32) -> Paint<'static> {
    let mut paint = paint_of(color, opacity);
    if let Some(g) = gradient {
        if let Some(shader) = gradient_shader(g, opacity) {
            paint.shader = shader;
        }
    }
    paint
}

fn gradient_shader(g: &crate::paint::GradientPaint, opacity: f32) -> Option<tiny_skia::Shader<'static>> {
    let stops: Vec<tiny_skia::GradientStop> =
        g.gradient.stops.iter().map(|s| tiny_skia::GradientStop::new(s.offset.clamp(0.0, 1.0), tiny_color(s.color, opacity))).collect();
    let (from, to, radius) = g.points();
    let (a, b) = (tiny_skia::Point::from_xy(from.x, from.y), tiny_skia::Point::from_xy(to.x, to.y));
    match g.gradient.kind {
        GradientKind::Linear => tiny_skia::LinearGradient::new(a, b, stops, SpreadMode::Pad, Affine::identity()),
        GradientKind::Radial => tiny_skia::RadialGradient::new(a, a, radius, stops, SpreadMode::Pad, Affine::identity()),
    }
}

fn stroke_of(width: f32, dash: Dash) -> Stroke {
    StrokeStyle::plain(width, dash).tiny()
}

/// The scale a transform applies (its area factor's square root).
pub(crate) fn ts_scale(ts: &Affine) -> f32 {
    (ts.sx * ts.sy - ts.kx * ts.ky).abs().sqrt()
}

pub(crate) fn stroke_paint(kind: &Kind, color: Color, opacity: f32) -> Paint<'static> {
    let mut paint = paint_of(color, opacity);
    if matches!(kind, Kind::Highlighter) {
        paint.blend_mode = BlendMode::Multiply;
    }
    paint
}

pub(crate) fn draw_element(pixmap: &mut Pixmap, e: &Element, pictures: &dyn PictureSource, vt: Affine, region: &Rect) {
    if e.style.feather > 0.0 && crate::soft::draw_feathered(pixmap, e, pictures, vt, region) {
        return;
    }
    draw_element_hard(pixmap, e, pictures, vt, region);
}

/// [`draw_element`] with a hard edge (its feather left out).
pub(crate) fn draw_element_hard(pixmap: &mut Pixmap, e: &Element, pictures: &dyn PictureSource, vt: Affine, region: &Rect) {
    if e.raw.kind == Kind::Scatter {
        crate::scatter::draw(pixmap, e, pictures, vt, region);
        return;
    }
    let ts = vt.pre_concat(e.world);
    for op in element_ops(e, region, Some(ts_scale(&ts))) {
        match op {
            Op::Fill { path, color, gradient, opacity, rule, space, shadow, multiply } => {
                let mut t = if space == Space::Element { ts } else { vt };
                if shadow {
                    t = t.pre_translate(SHADOW_OFFSET, SHADOW_OFFSET);
                }
                let mut paint = paint_with(color, gradient.as_ref(), opacity);
                if multiply {
                    paint.blend_mode = BlendMode::Multiply;
                }
                pixmap.fill_path(path.get(), &paint, rule, t, None);
            }
            Op::Stroke { path, color, gradient, opacity, stroke, space, multiply } => {
                let t = if space == Space::Element { ts } else { vt };
                let mut paint = paint_with(color, gradient.as_ref(), opacity);
                if multiply {
                    paint.blend_mode = BlendMode::Multiply;
                }
                pixmap.stroke_path(path.get(), &paint, &stroke.tiny(), t, None);
            }
            Op::Picture(p) => draw_picture(pixmap, e, p, pictures, ts),
        }
    }
}

fn draw_picture(pixmap: &mut Pixmap, e: &Element, p: &PictureGeom, pictures: &dyn PictureSource, ts: Affine) {
    let r = p.rect.normalized();
    let Some(rect_path) = rect_path(&r) else { return };
    // Asked for at the detail this draw needs: a picture shown small is
    // held small (crate::picture).
    let Some(picture) = pictures.picture_for(&p.src, picture_scale(p, ts_scale(&ts))) else {
        // Not here yet (or not decodable): a placeholder.
        pixmap.fill_path(&rect_path, &paint_of(Color::rgb(0xe0, 0xe0, 0xe0), e.opacity), FillRule::Winding, ts, None);
        pixmap.stroke_path(&rect_path, &paint_of(Color::rgb(0x9e, 0x9e, 0x9e), e.opacity), &stroke_of(1.0 / ts_scale(&ts).max(1e-3), Dash::Solid), ts, None);
        return;
    };
    draw_picture_rect(pixmap, &picture, r, p.crop, ts, e.opacity, true, false);
}

// ── Paint layers ────────────────────────────────────────────────────────

/// One paint layer alone (`layer` its id) as a picture at `scale` pixels per
/// board unit (lowered so no side passes [`MAX_EXTENT_PX`]): its
/// operations' extent, trimmed to the pixels that are not fully
/// transparent. For a layer's thumbnail, and SVG export's embedded paint.
/// `None` when it paints nothing.
pub fn render_paint_layer(snapshot: &BoardSnapshot, layer: &str, pictures: &dyn PictureSource, scale: f32, within: Option<Rect>) -> Option<Rendered> {
    let at = snapshot.layers.iter().position(|l| l.id == layer)?;
    let mut rect = snapshot.paint_bounds(layer)?;
    if let Some(w) = within {
        rect = rect.intersect(&w.normalized())?;
    }
    let scale = scale.min(MAX_EXTENT_PX / rect.w.max(rect.h)).max(1e-4);
    let x0 = (rect.x * scale).floor();
    let y0 = (rect.y * scale).floor();
    let w = ((rect.right() * scale).ceil() - x0).max(1.0) as u32;
    let h = ((rect.bottom() * scale).ceil() - y0).max(1.0) as u32;
    let view = View::new(x0 / scale, y0 / scale, scale);
    let mut pixmap = Pixmap::new(w, h)?;
    let region = view.board_rect(w, h);
    snapshot.paint_cache().draw_layer(&mut pixmap, snapshot, at, &view, &region, pictures);
    let (pixmap, (minx, miny)) = trim_transparent(pixmap)?;
    let rect = Rect::new(view.x + minx as f32 / scale, view.y + miny as f32 / scale, pixmap.width() as f32 / scale, pixmap.height() as f32 / scale);
    Some(Rendered { rect, image: RgbaImage::from_pixmap(pixmap) })
}

/// The eyedropper (docs/DRAWING_CONTRACT.md section 3, "Tools"): the color
/// of the composited canvas at board point `at`, sampled at the paint
/// layers' density (a pixel of half a board unit), straight alpha. Laid over
/// `background` when given (what the person sees), else transparent where
/// nothing is drawn.
pub fn sample_color(snapshot: &BoardSnapshot, pictures: &dyn PictureSource, at: Point, background: Option<Color>) -> Color {
    let half = 0.5 / crate::brush::PX_PER_UNIT;
    let view = View::new(at.x - half, at.y - half, crate::brush::PX_PER_UNIT);
    let Some(pixmap) = render(snapshot, pictures, &view, 1, 1, background) else { return Color::TRANSPARENT };
    let image = RgbaImage::from_pixmap(pixmap);
    Color::rgba(image.data[0], image.data[1], image.data[2], image.data[3])
}
