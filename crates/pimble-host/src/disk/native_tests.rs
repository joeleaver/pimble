//! The native disk on the machine the tests run on. CI runs these on Linux
//! and on Windows (`.github/workflows/ci.yml`, "cargo test (windows)"), where a
//! handle that may not write cannot sync and an open file refuses a rename.

use std::io;

use tempfile::tempdir;

use crate::{Disk, TmpName};

#[tokio::test]
async fn a_durable_write_puts_the_file_there_and_leaves_no_temporary() {
    let dir = tempdir().unwrap();
    let disk = Disk::default();
    let path = dir.path().join("sync-state.json");
    disk.write_durable(&path, b"one").await.unwrap();
    disk.write_durable(&path, b"two").await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"two");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn syncing_says_whether_there_is_a_file() {
    let dir = tempdir().unwrap();
    let disk = Disk::default();
    let path = dir.path().join("a");
    assert!(!disk.sync_file(&path).await.unwrap(), "no such file");
    std::fs::write(&path, b"bytes").unwrap();
    assert!(disk.sync_file(&path).await.unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), b"bytes", "opening to sync changes nothing");
    disk.sync_dir(dir.path()).await;
}

/// Read only to this user: still synced, where a handle that only reads can.
#[cfg(unix)]
#[tokio::test]
async fn a_file_this_user_may_not_write_is_synced() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, b"bytes").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert!(Disk::default().sync_file(&path).await.unwrap());
}

/// A file that cannot be opened was not synced, and is not said to be absent.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_opened_to_sync_is_an_error() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("a");
    std::fs::write(&file, b"bytes").unwrap();
    // Through a file, as through a directory: ENOTDIR, whoever runs the tests.
    assert!(Disk::default().sync_file(file.join("b")).await.is_err());
}

#[tokio::test]
async fn every_way_of_writing_writes() {
    let dir = tempdir().unwrap();
    let disk = Disk::default();
    let path = dir.path().join("a");
    disk.write(&path, b"0123").await.unwrap();
    disk.append(&path, b"4567").await.unwrap();
    disk.write_at(&path, 2, b"xy").await.unwrap();
    assert_eq!(disk.read(&path).await.unwrap(), b"01xy4567");
    assert_eq!(disk.read_range(&path, 2, 3).await.unwrap(), b"xy4");
    disk.write_atomic(&path, b"new", TmpName::Unique).await.unwrap();
    assert_eq!(disk.read(&path).await.unwrap(), b"new");
    disk.write_private_atomic(&path, b"private").await.unwrap();
    assert_eq!(disk.read(&path).await.unwrap(), b"private");
    assert_eq!(disk.read(dir.path().join("none")).await.unwrap_err().kind(), io::ErrorKind::NotFound);
}

/// A replacement that fails answers its error and takes its temporary away.
#[tokio::test]
async fn a_failed_replacement_is_an_error_and_leaves_what_was_there() {
    let dir = tempdir().unwrap();
    let disk = Disk::default();
    // A directory that is not empty cannot be replaced by a file anywhere.
    let path = dir.path().join("a");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("inside"), b"kept").unwrap();
    assert!(disk.write_atomic(&path, b"new", TmpName::Unique).await.is_err());
    assert!(disk.write_durable(&path, b"new").await.is_err());
    assert!(disk.write_private_atomic(&path, b"new").await.is_err());
    assert_eq!(std::fs::read(path.join("inside")).unwrap(), b"kept");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary is left");
}

/// Another program's open file, as Windows sees it.
#[cfg(windows)]
mod held_by_another_program {
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::*;

    const FILE_SHARE_READ: u32 = 1;

    /// `path` opened as a scanner or a sync tool does that shares reading
    /// and nothing else: not writing, not replacing.
    fn hold(path: &Path) -> File {
        OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).unwrap()
    }

    fn release_after(file: File, ms: u64) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            drop(file);
        })
    }

    /// What the retry is for: without it, this is what Windows answers.
    #[test]
    fn windows_refuses_to_replace_a_held_file() {
        let dir = tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();
        let held = hold(&to);
        let code = std::fs::rename(&from, &to).unwrap_err().raw_os_error();
        assert!(matches!(code, Some(5 | 32)), "{code:?}");
        drop(held);
        std::fs::rename(&from, &to).unwrap();
    }

    /// And to sync through a handle that may not write.
    #[test]
    fn windows_syncs_only_through_a_handle_that_may_write() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, b"bytes").unwrap();
        assert_eq!(File::open(&path).unwrap().sync_all().unwrap_err().raw_os_error(), Some(5));
    }

    #[tokio::test]
    async fn a_file_held_for_a_moment_is_replaced() {
        let dir = tempdir().unwrap();
        let disk = Disk::default();
        for durable in [false, true] {
            let path = dir.path().join(format!("{durable}"));
            std::fs::write(&path, b"old").unwrap();
            let releasing = release_after(hold(&path), 200);
            if durable {
                disk.write_durable(&path, b"new").await.unwrap();
            } else {
                disk.write_atomic(&path, b"new", TmpName::Unique).await.unwrap();
            }
            releasing.join().unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "no temporary is left");
    }

    #[tokio::test]
    async fn a_file_held_for_a_moment_is_synced_and_appended_to() {
        let dir = tempdir().unwrap();
        let disk = Disk::default();
        let path = dir.path().join("a");
        std::fs::write(&path, b"old").unwrap();
        let releasing = release_after(hold(&path), 200);
        assert!(disk.sync_file(&path).await.unwrap());
        releasing.join().unwrap();
        let releasing = release_after(hold(&path), 200);
        disk.append(&path, b" and new").await.unwrap();
        releasing.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old and new");
    }

    #[tokio::test]
    async fn a_file_held_for_good_is_an_error_and_keeps_what_it_held() {
        let dir = tempdir().unwrap();
        let disk = Disk::default();
        let path = dir.path().join("a");
        std::fs::write(&path, b"old").unwrap();
        let held = hold(&path);
        let started = Instant::now();
        let error = disk.write_atomic(&path, b"new", TmpName::Unique).await.unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
        assert!(started.elapsed() >= Duration::from_secs(2), "it was tried again first");
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary is left");
    }
}
