#![cfg(unix)]
//! Volumes that are not laid out like the one of the other tests, and some that
//! make no sense.

mod common;
use common::*;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::FileExt;

/// Changes a few bytes of the volume.
fn poke(fx: &Fixture, at: u64, data: &[u8]) {
    OpenOptions::new().write(true).open(&fx.image).unwrap().write_all_at(data, at).unwrap();
}

/// The bitmap rarely fills its last cluster. The library clears the rest, which
/// is not to be taken for clusters that were given up.
#[test]
fn bits_behind_the_last_cluster() {
    let fx = Fixture::new();
    let clusters = fs::metadata(&fx.image).unwrap().len() / 4096 - 1;
    let used = clusters.div_ceil(64) * 8;
    assert_ne!(used % 4096, 0);
    poke(&fx, fx.bitmap() + used, &vec![0xff; 4096 - used as usize % 4096]);

    let mut v = fx.open();
    let files: Vec<_> = (0..3).map(|i| (format!("/f{i}"), pattern(5000, i))).collect();
    for (path, data) in &files {
        v.begin().unwrap();
        v.write_new(path, 5000, 0, &mut &data[..]).unwrap();
        v.commit().unwrap();
        assert!(!fx.reopened().read_only);
    }
    v.close().unwrap();
    fx.verify();
    let mut v = fx.open();
    for (path, data) in &files {
        assert!(content(&mut *v, path) == *data);
    }
}
