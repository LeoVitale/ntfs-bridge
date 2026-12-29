#![cfg(unix)]
//! A drive that refuses every write. On its own because it limits the whole
//! process.

mod common;
use common::*;
use ntfs_core::*;

fn limit_file_size(bytes: libc::rlim_t) {
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let mut l: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut l), 0);
        l.rlim_cur = bytes.min(l.rlim_max);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &l), 0);
    }
}

#[test]
fn is_left_alone_after_a_few_refusals() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    let root = v.root();
    v.begin().unwrap();
    let node = v.create(root, "a.bin", Kind::File).unwrap();
    v.write_at(node, 0, &pattern(100_000, 1)).unwrap();
    v.write_back().unwrap();
    assert!(v.is_connected());

    limit_file_size(512);
    // Held in memory at first. Whoever hands it over learns of the refusal.
    v.write_at(node, 0, &pattern(100_000, 2)).unwrap();
    let asked = drive.total();
    assert_eq!(v.write_back().unwrap_err().code, "unsaved");
    assert_eq!(drive.total() - asked, 3);
    assert!(!v.is_connected());

    // Even if it would work again: what was refused is missing by now, and what
    // was accepted before may be.
    limit_file_size(libc::RLIM_INFINITY);
    let left = std::fs::read(&fx.image).unwrap();
    assert_eq!(v.write_at(node, 0, &pattern(100_000, 2)).unwrap_err().code, "unsaved");
    assert_eq!(v.commit().unwrap_err().code, "unsaved");
    assert_eq!(Box::new(v).close().unwrap_err().code, "unsaved");
    assert!(std::fs::read(&fx.image).unwrap() == left, "written to after giving up");
    assert_eq!(drive.total() - asked, 3);
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
}
