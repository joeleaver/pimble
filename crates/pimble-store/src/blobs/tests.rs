//! `BlobStore`'s tests (the module documentation says what a blob is).

use super::*;
use pimble_host::disk::faulty::{Faulted, FaultyDisk};
use pimble_host::disk::testfs as fs;
use tempfile::TempDir;

/// The smallest thing that passes for a PNG here: the signature, then
/// `len - 8` bytes that differ from one image to the next.
fn png(len: usize, seed: u8) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0..len.saturating_sub(8)).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)));
    bytes
}

fn store() -> (TempDir, BlobStore) {
    let dir = TempDir::new().unwrap();
    let blobs = BlobStore::new(StoreId::new(), dir.path());
    (dir, blobs)
}

fn names(blobs: &BlobStore) -> Vec<String> {
    fs::names(&blobs.dir).unwrap_or_default()
}

fn sentence(result: Result<impl std::fmt::Debug>) -> String {
    result.unwrap_err().to_string()
}

#[tokio::test]
async fn a_blob_is_put_and_read_back_with_its_type() {
    let (_dir, blobs) = store();
    let image = png(5000, 1);
    let id = blobs.put("image/png", image.clone()).await.unwrap();
    assert_eq!(blobs.get(id).await.unwrap(), Some(Blob { mime: ImageMime::Png, bytes: image.clone() }));
    assert!(blobs.has(id).await);
    assert_eq!(names(&blobs), vec![id.to_string()], "one file, named by the id, and no part left");

    // On disk: the header the contract describes, then the bytes.
    let file = fs::read(blobs.path(id)).unwrap();
    assert_eq!(&file[..4], b"PIMG");
    assert_eq!(file[4], 1);
    assert_eq!(&file[6..6 + file[5] as usize], b"image/png");
    assert!(file.ends_with(&image));

    // The same picture again is a second blob.
    let again = blobs.put("image/png", image).await.unwrap();
    assert_ne!(again, id);

    let absent = BlobId::new();
    assert_eq!(blobs.get(absent).await.unwrap(), None);
    assert_eq!(blobs.missing(&[id, absent, again]).await, vec![absent]);
}

#[tokio::test]
async fn what_is_not_an_accepted_image_is_refused_with_a_sentence() {
    let (_dir, blobs) = store();
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>".to_vec();
    assert_eq!(sentence(blobs.put("image/svg+xml", svg.clone()).await), NOT_AN_IMAGE);
    // An SVG that says it is a PNG, and a PNG that says it is a JPEG.
    assert_eq!(sentence(blobs.put("image/png", svg).await), NOT_AN_IMAGE);
    assert_eq!(sentence(blobs.put("image/jpeg", png(100, 0)).await), NOT_AN_IMAGE);
    assert_eq!(sentence(blobs.put("image/png", Vec::new()).await), EMPTY_IMAGE);
    assert_eq!(sentence(blobs.put("image/png", png(MAX_IMAGE_BYTES as usize + 1, 0)).await), IMAGE_TOO_LARGE);
    assert_eq!(IMAGE_TOO_LARGE, "Pictures can be at most 20 MiB.");
    assert!(names(&blobs).is_empty(), "a refusal writes nothing: {:?}", names(&blobs));

    // Exactly the limit is kept.
    let id = blobs.put("image/png", png(MAX_IMAGE_BYTES as usize, 0)).await.unwrap();
    assert!(blobs.has(id).await);
}

#[tokio::test]
async fn a_file_that_fails_its_hash_is_an_absent_blob() {
    let (_dir, blobs) = store();
    let image = png(4000, 2);
    let id = blobs.put("image/png", image.clone()).await.unwrap();

    // One flipped bit in the image.
    let path = blobs.path(id);
    let mut file = fs::read(&path).unwrap();
    let last = file.len() - 1;
    file[last] ^= 1;
    fs::write(&path, &file).unwrap();
    assert_eq!(blobs.get(id).await.unwrap(), None);

    // Cut short: not even held.
    fs::write(&path, &file[..file.len() / 2]).unwrap();
    assert!(!blobs.has(id).await);
    assert_eq!(blobs.get(id).await.unwrap(), None);
    assert_eq!(blobs.missing(&[id]).await, vec![id]);

    // Not a blob file at all.
    fs::write(&path, b"junk").unwrap();
    assert_eq!(blobs.get(id).await.unwrap(), None);

    // An absent blob can be put again under its id.
    assert!(blobs.put_as(id, "image/png", image.clone()).await.unwrap());
    assert_eq!(blobs.get(id).await.unwrap().unwrap().bytes, image);
}

#[tokio::test]
async fn putting_under_a_given_id_is_a_no_op_for_the_same_bytes_and_an_error_for_others() {
    let (_dir, blobs) = store();
    let id = BlobId::new();
    let image = png(3000, 3);
    assert!(blobs.put_as(id, "image/png", image.clone()).await.unwrap());
    let written = fs::modified(blobs.path(id)).unwrap();
    assert!(!blobs.put_as(id, "image/png", image.clone()).await.unwrap());
    assert_eq!(fs::modified(blobs.path(id)).unwrap(), written, "the file was not rewritten");

    let err = blobs.put_as(id, "image/png", png(3000, 4)).await.unwrap_err();
    assert!(err.to_string().contains("different contents"), "{err}");
    assert_eq!(blobs.get(id).await.unwrap().unwrap().bytes, image, "the first bytes stay");
    assert_eq!(sentence(blobs.put_as(BlobId::new(), "image/svg+xml", image).await), NOT_AN_IMAGE);
}

#[tokio::test]
async fn a_chunked_upload_is_readable_only_once_its_last_chunk_arrives() {
    let (_dir, blobs) = store();
    let image = png(10_000, 5);
    let total = image.len() as u64;

    let first = blobs.upload_chunk(None, "image/png", total, 0, image[..4096].to_vec()).await.unwrap();
    assert_eq!((first.received, first.complete), (4096, false));
    assert!(!blobs.has(first.id).await);
    assert_eq!(blobs.get(first.id).await.unwrap(), None);
    assert_eq!(names(&blobs), vec![format!(".{}.part", first.id)]);

    // A chunk from the wrong place changes nothing and loses nothing.
    for offset in [0, 4000, 5000] {
        let err = blobs.upload_chunk(Some(first.id), "image/png", total, offset, image[4096..8000].to_vec()).await.unwrap_err();
        assert!(err.to_string().contains("out of step"), "{err}");
    }
    // Nor does one that changes its story.
    assert!(blobs.upload_chunk(Some(first.id), "image/png", total + 1, 4096, image[4096..8000].to_vec()).await.is_err());
    assert!(blobs.upload_chunk(Some(first.id), "image/gif", total, 4096, image[4096..8000].to_vec()).await.is_err());
    assert!(blobs.upload_chunk(Some(first.id), "image/png", total, 4096, image[4096..].iter().chain(&[0u8]).copied().collect()).await.is_err());

    let second = blobs.upload_chunk(Some(first.id), "image/png", total, 4096, image[4096..8000].to_vec()).await.unwrap();
    assert_eq!((second.id, second.received, second.complete), (first.id, 8000, false));
    let last = blobs.upload_chunk(Some(first.id), "image/png", total, 8000, image[8000..].to_vec()).await.unwrap();
    assert_eq!((last.received, last.complete), (total, true));

    assert_eq!(blobs.get(first.id).await.unwrap(), Some(Blob { mime: ImageMime::Png, bytes: image.clone() }));
    assert_eq!(names(&blobs), vec![first.id.to_string()]);
    // A finished upload takes no more.
    assert!(blobs.upload_chunk(Some(first.id), "image/png", total, total - 1, vec![0]).await.is_err());
    // An upload nobody started.
    assert!(blobs.upload_chunk(Some(BlobId::new()), "image/png", total, 4096, image[4096..].to_vec()).await.is_err());
}

#[tokio::test]
async fn a_chunked_copy_keeps_the_id_it_was_given_and_a_held_one_is_done_at_once() {
    let (_dir, blobs) = store();
    let image = png(10_000, 6);
    let total = image.len() as u64;
    let id = BlobId::new();
    let first = blobs.upload_chunk_as(None, Some(id), "image/png", total, 0, image[..5000].to_vec()).await.unwrap();
    assert_eq!((first.id, first.complete), (id, false));
    let last = blobs.upload_chunk(Some(id), "image/png", total, 5000, image[5000..].to_vec()).await.unwrap();
    assert!(last.complete);
    assert_eq!(blobs.get(id).await.unwrap().unwrap().bytes, image);

    let again = blobs.upload_chunk_as(None, Some(id), "image/png", total, 0, image[..5000].to_vec()).await.unwrap();
    assert_eq!((again.id, again.received, again.complete), (id, total, true));
    assert_eq!(names(&blobs), vec![id.to_string()]);
}

#[tokio::test]
async fn an_upload_is_refused_for_its_size_at_the_first_chunk_and_for_its_bytes_at_the_last() {
    let (_dir, blobs) = store();
    let over = MAX_IMAGE_BYTES + 1;
    assert_eq!(sentence(blobs.upload_chunk(None, "image/png", over, 0, png(4096, 0)).await), IMAGE_TOO_LARGE);
    assert_eq!(sentence(blobs.upload_chunk(None, "image/svg+xml", 9000, 0, png(4096, 0)).await), NOT_AN_IMAGE);
    // A first chunk large enough to tell is checked at once.
    assert_eq!(sentence(blobs.upload_chunk(None, "image/png", 9000, 0, vec![b'<'; 4096]).await), NOT_AN_IMAGE);
    assert!(names(&blobs).is_empty(), "{:?}", names(&blobs));

    // One too small to tell is caught when the image is whole.
    let first = blobs.upload_chunk(None, "image/png", 200, 0, vec![b'<'; 100]).await.unwrap();
    assert_eq!(sentence(blobs.upload_chunk(Some(first.id), "image/png", 200, 100, vec![b'>'; 100]).await), NOT_AN_IMAGE);
    assert!(names(&blobs).is_empty(), "a refused upload leaves nothing: {:?}", names(&blobs));
}

#[tokio::test]
async fn an_abandoned_upload_is_swept() {
    let (_dir, blobs) = store();
    let kept = blobs.put("image/png", png(2000, 6)).await.unwrap();
    let image = png(10_000, 7);
    let abandoned = blobs.upload_chunk(None, "image/png", image.len() as u64, 0, image[..5000].to_vec()).await.unwrap();
    assert_eq!(names(&blobs).len(), 2);

    // A new upload does not disturb one that is still fresh.
    let other = blobs.upload_chunk(None, "image/png", image.len() as u64, 0, image[..5000].to_vec()).await.unwrap();
    assert!(fs::exists(blobs.part_path(abandoned.id)));

    assert_eq!(blobs.sweep_partial().await.unwrap(), 2);
    assert_eq!(names(&blobs), vec![kept.to_string()]);
    assert!(blobs.has(kept).await);
    assert!(blobs.upload_chunk(Some(other.id), "image/png", image.len() as u64, 5000, image[5000..].to_vec()).await.is_err());
    assert_eq!(names(&blobs), vec![kept.to_string()]);

    // A store with no blobs directory sweeps nothing.
    let (_dir, empty) = store();
    assert_eq!(empty.sweep_partial().await.unwrap(), 0);
}

/// A picture whose bytes could not be put on the disk, or in their place, is
/// an error and leaves nothing behind that counts as held; the same picture
/// is taken once the disk works (what every Windows install failed at until
/// the sync opened its file to write).
#[tokio::test]
async fn a_picture_that_cannot_be_stored_is_an_error_and_can_be_sent_again() {
    let (disk, faults) = FaultyDisk::over(Disk::memory());
    let blobs = BlobStore::new_on(&disk, &Runtime::default(), StoreId::new(), Path::new("/store.pimble"));
    for of in [Faulted::Sync, Faulted::Rename] {
        faults.fail(of, "blobs", 1);
        assert!(blobs.put("image/png", png(2000, 1)).await.is_err(), "{of:?}");
        let id = blobs.put("image/png", png(2000, 1)).await.unwrap();
        assert_eq!(blobs.get(id).await.unwrap().unwrap().bytes, png(2000, 1));

        // In chunks, the last of which puts it in place.
        let image = png(10_000, 2);
        let total = image.len() as u64;
        let first = blobs.upload_chunk(None, "image/png", total, 0, image[..5000].to_vec()).await.unwrap();
        faults.fail(of, "blobs", 1);
        assert!(blobs.upload_chunk(Some(first.id), "image/png", total, 5000, image[5000..].to_vec()).await.is_err(), "{of:?}");
        assert!(!blobs.has(first.id).await, "{of:?}");
    }
}
