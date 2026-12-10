//! The pictures an exact copy draws from (export, Copy Picture, flattening):
//! every one at full detail, decoded from its bytes when the copy is made
//! and let go of with it (docs/IMAGE_MARKUP_CONTRACT.md, "Pictures held at
//! the size drawn"). A copy only needs the pictures' bytes to be here;
//! whatever detail the views hold, and whatever they keep, is not changed.

use super::picture_cache::{held_at_full, picture_bytes_shared};
use super::*;
use pimble_board::PictureSource;

/// The full-size pictures one copy holds decoded at once, beyond the one it
/// is drawing: a copy of a canvas with more than this in photos decodes one
/// again when it is drawn a second time, rather than holding them all.
const COPY_BUDGET: usize = 256 << 20;

/// The pictures for one exact copy: create one per copy, and drop it with
/// the copy. Asked for a picture, it answers the view's when that is held at
/// full detail, else decodes it at full detail from its bytes, keeping the
/// most recently decoded within [`COPY_BUDGET`].
#[derive(Default)]
pub(super) struct FullPictures {
    /// Decoded for this copy, least recently asked first.
    decoded: RefCell<Vec<(String, Arc<Picture>)>>,
    /// Whether a picture whose bytes are here could not be decoded: the
    /// copy drew its placeholder, so it is not the exact copy promised.
    unreadable: Cell<bool>,
}

impl FullPictures {
    pub(super) fn new() -> FullPictures {
        FullPictures::default()
    }

    /// Whether a picture this copy drew could not be decoded from its bytes.
    pub(super) fn found_unreadable(&self) -> bool {
        self.unreadable.get()
    }
}

impl PictureSource for FullPictures {
    fn picture(&self, src: &str) -> Option<Arc<Picture>> {
        if let Some(picture) = held_at_full(src) {
            return Some(picture);
        }
        let mut decoded = self.decoded.borrow_mut();
        if let Some(at) = decoded.iter().position(|(s, _)| s == src) {
            let entry = decoded.remove(at);
            let picture = entry.1.clone();
            decoded.push(entry);
            return Some(picture);
        }
        let bytes = picture_bytes_shared(src)?;
        let picture = match Picture::decode(&bytes) {
            Ok(picture) => Arc::new(picture),
            Err(e) => {
                tracing::warn!("the picture {src} could not be decoded: {e}");
                self.unreadable.set(true);
                return None;
            }
        };
        drop(bytes);
        decoded.push((src.to_string(), picture.clone()));
        let mut held: usize = decoded.iter().map(|(_, p)| p.bytes_held()).sum();
        while held > COPY_BUDGET && decoded.len() > 1 {
            held -= decoded.remove(0).1.bytes_held();
        }
        Some(picture)
    }

    fn picture_for(&self, src: &str, _scale: f32) -> Option<Arc<Picture>> {
        self.picture(src)
    }

    /// Whether its bytes are here, decoding nothing: a check before a draw
    /// must not evict the pictures a copy over [`COPY_BUDGET`] is drawing.
    fn is_here(&self, src: &str) -> bool {
        held_at_full(src).is_some() || self.decoded.borrow().iter().any(|(s, _)| s == src) || picture_bytes_shared(src).is_some()
    }
}

/// Whether the bytes of every picture `snapshot` draws are here, so an
/// exact copy of it can be made now. The ones that are not are asked for and
/// kept once they come until the copy is tried again (`pictures::want`,
/// [`crate::pictures::Then::ReadsAgain`]): however many pictures a canvas
/// holds, the second try finds them all. Nothing is decoded to answer this.
pub(super) fn pictures_here(snapshot: &BoardSnapshot) -> bool {
    let mut here = true;
    for src in snapshot.picture_srcs() {
        if picture_bytes_shared(&src).is_some() {
            continue;
        }
        here = false;
        if let Some(url) = BlobUrl::parse(&src) {
            // Held now (it came since the look above) or on its way: either
            // way the copy is tried again.
            let _ = crate::pictures::want(&url, crate::pictures::Then::ReadsAgain);
        }
    }
    here
}

#[cfg(test)]
mod tests {
    use super::super::picture_cache::PICTURES;
    use super::*;
    use pimble_board::{Board, Geom, Kind, NewElement, PictureGeom, Stamp};

    const HERE: &str = "pimble-blob:00000000-0000-0000-0000-000000000001/aaaaaaaaaaaaaaaaaaaaaaaaaa";
    const AWAY: &str = "pimble-blob:00000000-0000-0000-0000-000000000001/bbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn png(w: u32, h: u32) -> Vec<u8> {
        pimble_board::RgbaImage { width: w, height: h, data: vec![180; (w * h * 4) as usize] }.encode_png().unwrap()
    }

    fn board_of(srcs: &[&str]) -> BoardSnapshot {
        let t = "2026-12-09T10:00:00.000Z";
        let board = Board::standalone();
        board.create(Stamp::new(None, t)).unwrap();
        for src in srcs {
            let picture = PictureGeom { rect: Rect::new(0.0, 0.0, 64.0, 32.0), src: src.to_string(), px_w: 64, px_h: 32, crop: None };
            board.add_element(Stamp::new(None, t), NewElement::new(Kind::Picture, Geom::Picture(picture))).unwrap();
        }
        board.snapshot()
    }

    /// A view holding a picture at a quarter: an exact copy still draws it at
    /// full detail, decoded from its bytes for the copy, and the view keeps
    /// what it held.
    #[test]
    fn a_copy_draws_every_picture_at_full_detail_whatever_the_view_holds() {
        let bytes = png(64, 32);
        let quarter = Arc::new(Picture::decode_reduced(&bytes, 4).unwrap());
        super::super::seed_picture(HERE, quarter, bytes);
        let copy = FullPictures::new();
        let full = copy.picture_for(HERE, 0.01).unwrap();
        assert_eq!((full.reduction(), full.width(), full.height()), (1, 64, 32));
        assert!(Arc::ptr_eq(&full, &copy.picture(HERE).unwrap()), "decoded once for the copy");
        let held = PICTURES.with(|p| p.borrow().decoded.get(HERE).map(|p| p.reduction()));
        assert_eq!(held, Some(4), "the view's picture is not changed");
        drop(copy);
        assert_eq!(Arc::strong_count(&full), 1, "let go of with the copy");
    }

    /// Whether a copy can be made is a look at the bytes: nothing is
    /// decoded to know.
    #[test]
    fn a_copy_needs_only_the_bytes_here_and_decodes_nothing_to_know() {
        PICTURES.with(|p| {
            p.borrow_mut().raw.insert(HERE.into(), Arc::new(png(64, 32)));
        });
        assert!(pictures_here(&board_of(&[HERE])));
        assert!(!pictures_here(&board_of(&[HERE, AWAY])));
        assert!(PICTURES.with(|p| p.borrow().decoded.is_empty()), "nothing decoded");
    }

    /// Asked whether a picture is here, a copy looks at its bytes and
    /// decodes nothing; a picture whose bytes do not decode is drawn as its
    /// placeholder, and the copy says so.
    #[test]
    fn a_copy_knows_when_a_picture_it_drew_could_not_be_read() {
        PICTURES.with(|p| {
            let mut p = p.borrow_mut();
            p.raw.insert(HERE.into(), Arc::new(png(64, 32)));
            p.raw.insert(AWAY.into(), Arc::new(b"not a picture".to_vec()));
        });
        let copy = FullPictures::new();
        assert!(copy.is_here(HERE) && copy.is_here(AWAY));
        assert!(copy.decoded.borrow().is_empty(), "nothing decoded to know");
        assert!(copy.picture(HERE).is_some());
        assert!(!copy.found_unreadable());
        assert!(copy.picture(AWAY).is_none());
        assert!(copy.found_unreadable());
    }
}
