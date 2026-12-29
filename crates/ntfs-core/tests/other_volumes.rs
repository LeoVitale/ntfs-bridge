#![cfg(unix)]
//! Volumes that are not laid out like the one of the other tests, and some that
//! make no sense.

mod common;
use common::*;
use ntfs_core::*;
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

/// Sectors of 2100 bytes: the cluster does not end where a file record does.
/// The library refuses that, and nothing may go wrong before it is asked.
#[test]
fn a_sector_size_that_makes_no_sense() {
    const TABLE: u64 = 1000;
    const COPY: u64 = 2000;
    let fx = Fixture::new();
    poke(&fx, 11, &2100u16.to_le_bytes());
    poke(&fx, 13, &[1]);
    poke(&fx, 0x30, &[TABLE.to_le_bytes(), COPY.to_le_bytes()].concat());
    poke(&fx, 0x40, &[0xf7]); // file records of 512 bytes
    let mut record = [0; 512];
    record[..8].copy_from_slice(b"FILE\x2a\0\x02\0");
    record[44..46].copy_from_slice(b"AA");
    for place in [TABLE, COPY] {
        poke(&fx, place * 2100, &record.repeat(5));
    }
    for mode in [OpenMode::Auto, OpenMode::ForceWrite] {
        assert_eq!(fx.try_open(mode).err().unwrap().code, "not_ntfs");
    }
}
