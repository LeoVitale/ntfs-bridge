#![cfg(unix)]
//! A drive that fails half way: what the engine still asks of it, and what it
//! tells the person.

mod common;
use common::*;
use ntfs_core::*;
use std::fs;
use std::sync::atomic::Ordering::SeqCst;

#[test]
fn a_refused_flush_is_final() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    let root = v.root();
    v.begin().unwrap();
    let node = v.create(root, "a.bin", Kind::File).unwrap();
    v.write_at(node, 0, &pattern(300_000, 1)).unwrap();

    drive.refuse_flush.store(true, SeqCst);
    assert_eq!(v.commit().unwrap_err().code, "unsaved");
    assert_eq!(drive.refused().len(), 1);

    // It would work again, which proves nothing about what is missing. Not
    // even closing asks anything more of the drive.
    drive.refuse_flush.store(false, SeqCst);
    let (asked, left) = (drive.total(), fs::read(&fx.image).unwrap());
    for r in [
        v.write_at(node, 0, b"x"),
        v.read_at(node, 0, 10).map(drop),
        v.children(root).map(drop),
        v.info().map(drop),
        v.begin(),
        v.commit(),
    ] {
        assert_eq!(r.unwrap_err().code, "unsaved");
    }
    assert_eq!(Box::new(v).close().unwrap_err().code, "unsaved");
    assert_eq!(drive.total(), asked);
    assert!(fs::read(&fx.image).unwrap() == left);
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
}

/// Pulled out with nothing pending: nobody has to worry about files.
#[test]
fn losing_an_idle_drive_is_only_a_disconnect() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    v.begin().unwrap();
    v.mkdir("/a").unwrap();
    v.commit().unwrap();
    *drive.gone.lock().unwrap() = true;
    v.forget_cache();
    assert_eq!(v.list("/").unwrap_err().code, "disconnected");
    let asked = drive.total();
    assert_eq!(v.list("/").unwrap_err().code, "disconnected");
    let _ = Box::new(v).close();
    assert_eq!(drive.total(), asked);
    assert!(!fx.reopened().read_only);
}

/// Some USB adapters have no cache, and that is no failure.
#[cfg(target_os = "macos")]
#[test]
fn a_drive_without_a_cache_is_fine() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    *drive.flush_errno.lock().unwrap() = libc::ENOTSUP;
    drive.refuse_flush.store(true, SeqCst);
    v.begin().unwrap();
    v.mkdir("/a").unwrap();
    v.commit().unwrap();
    Box::new(v).close().unwrap();
    assert!(!fx.reopened().read_only);
}
