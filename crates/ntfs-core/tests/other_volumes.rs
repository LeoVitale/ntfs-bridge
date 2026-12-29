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

const RECORD: usize = 1024;

fn num(b: &[u8], at: usize, len: usize) -> usize {
    b[at..at + len].iter().rev().fold(0, |n, &x| n << 8 | x as usize)
}

fn set(b: &mut [u8], at: usize, len: usize, n: usize) {
    b[at..at + len].copy_from_slice(&n.to_le_bytes()[..len]);
}

/// The last two bytes of each sector of a record are kept at its start.
fn unprotect(r: &mut [u8]) {
    let kept = num(r, 4, 2);
    for i in 1..num(r, 6, 2) {
        r.copy_within(kept + 2 * i..kept + 2 * i + 2, i * 512 - 2);
    }
}

fn protect(r: &mut [u8]) {
    let kept = num(r, 4, 2);
    for i in 1..num(r, 6, 2) {
        r.copy_within(i * 512 - 2..i * 512, kept + 2 * i);
        r.copy_within(kept..kept + 2, i * 512 - 2);
    }
}

/// What a file outside of its record holds, from the list of its places.
fn read_runs(image: &[u8], mut run: &[u8]) -> Vec<u8> {
    let (mut out, mut place) = (Vec::new(), 0i64);
    while run[0] != 0 {
        let (l, p) = ((run[0] & 15) as usize, (run[0] >> 4) as usize);
        let unused = 64 - 8 * p as u32;
        place += (num(run, 1 + l, p) as i64) << unused >> unused;
        out.extend_from_slice(&image[place as usize * 4096..][..num(run, 1, l) * 4096]);
        run = &run[1 + l + p..];
    }
    out
}

/// The list for one piece, or for a hole.
fn one_run(place: Option<usize>, clusters: usize) -> Vec<u8> {
    // They have a sign.
    let len = |n: usize| (1..8).find(|b| n < 1 << (8 * b - 1)).unwrap();
    let (l, p) = (len(clusters), place.map_or(0, len));
    let (clusters, place) = (clusters.to_le_bytes(), place.unwrap_or(0).to_le_bytes());
    [&[(p << 4 | l) as u8], &clusters[..l], &place[..p], &[0]].concat()
}

/// The same volume with clusters of another size, where the copy of the file
/// table holds so many records. Windows makes it with four, and other systems
/// fill the cluster. Returns where the copy is.
fn laid_out(cluster: usize, copied: usize) -> (Fixture, u64) {
    let fx = Fixture::new();
    let old = fs::read(&fx.image).unwrap();
    let sectors = old.len() / 512 - 1;
    let clusters = sectors * 512 / cluster;
    let total = 64; // file records
    let mut new = vec![0; old.len()];

    let mut records: Vec<_> =
        old[fx.mft() as usize..].chunks(RECORD).take(27).map(<[u8]>::to_vec).collect();
    records.iter_mut().for_each(|r| unprotect(r));
    for n in records.len()..total {
        let mut r = vec![0; RECORD];
        r[..8].copy_from_slice(b"FILE\x30\0\x03\0");
        for (at, value) in [(16, 1), (20, 56), (24, 64), (28, RECORD), (44, n), (48, 1)] {
            set(&mut r, at, 2, value);
        }
        set(&mut r, 56, 4, 0xffff_ffff);
        records.push(r);
    }

    // The boot sector comes first, and its file is the only one to stay there.
    let mut next = 8192usize.div_ceil(cluster);
    let mut places = [0; 3];
    for (n, r) in records.iter_mut().enumerate() {
        let mut at = num(r, 20, 2);
        while num(r, at, 4) != 0xffff_ffff {
            let (kind, len) = (num(r, at, 4), num(r, at + 4, 4));
            if r[at + 8] != 0 {
                let list = at + num(r, at + 32, 2);
                let size = match (n, kind) {
                    (0, 0x80) => total * RECORD,
                    (1, _) => copied * RECORD,
                    (6, _) => clusters.div_ceil(64) * 8,
                    (8, _) => clusters * cluster, // bad ones: a hole
                    _ => num(r, at + 48, 8),
                };
                let taken = size.div_ceil(cluster);
                let place = match n {
                    7 => Some(0),
                    8 => None,
                    _ => {
                        next += taken;
                        Some(next - taken)
                    }
                };
                match (n, kind) {
                    (0, 0x80) => places[0] = place.unwrap(),
                    (1, _) => places[1] = place.unwrap(),
                    (6, _) => places[2] = place.unwrap(),
                    (7 | 8, _) => {}
                    _ => {
                        let data = read_runs(&old, &r[list..]);
                        new[place.unwrap() * cluster..][..size].copy_from_slice(&data[..size]);
                    }
                }
                set(r, at + 24, 8, taken - 1);
                set(r, at + 40, 8, taken * cluster);
                set(r, at + 48, 8, size);
                if n != 8 {
                    set(r, at + 56, 8, size);
                }
                let run = one_run(place, taken);
                r[list..at + len].fill(0);
                r[list..list + run.len()].copy_from_slice(&run);
            } else if kind == 0x90 {
                // Blocks of an index are smaller than a cluster: in sectors.
                let value = at + num(r, at + 20, 2);
                r[value + 12] = 8;
            }
            at += len;
        }
    }
    records.iter_mut().for_each(|r| protect(r));
    let [table, copy, bitmap] = places.map(|p| p * cluster);
    new[table..][..total * RECORD].copy_from_slice(&records.concat());
    new[copy..][..copied * RECORD].copy_from_slice(&records[..copied].concat());
    for c in (0..next).chain(clusters..clusters.div_ceil(64) * 64) {
        new[bitmap + c / 8] |= 1 << (c % 8);
    }

    new[..8192].copy_from_slice(&old[..8192]);
    let per_cluster = cluster / 512;
    new[13] = per_cluster as u8;
    set(&mut new, 0x30, 8, places[0]);
    set(&mut new, 0x38, 8, places[1]);
    new[0x40] = 0xf6; // 1024 bytes
    new[0x44] = 0xf4; // 4096 bytes
    new.copy_within(..512, sectors * 512);
    fs::write(&fx.image, new).unwrap();
    (fx, copy as u64)
}

/// Only what the copy holds can differ from the table.
#[test]
fn a_copy_of_the_file_table_that_does_not_fill_its_cluster() {
    for (cluster, copied) in [(8192, 4), (65536, 4), (65536, 64)] {
        let (fx, copy) = laid_out(cluster, copied);
        if copied == 4 {
            poke(&fx, copy + 4 * RECORD as u64, b"left over from something else");
        }
        let data = pattern(300_000, 1);
        let mut v = fx.try_open(OpenMode::Auto).unwrap();
        assert_eq!(v.info().unwrap().read_only_reason, None, "{copied} in {cluster}");
        v.begin().unwrap();
        v.mkdir("/dir").unwrap();
        v.write_new("/dir/a.bin", 300_000, 0, &mut &data[..]).unwrap();
        v.commit().unwrap();
        v.close().unwrap();
        assert!(content(&mut *fx.open(), "/dir/a.bin") == data, "{copied} in {cluster}");
    }
}

/// As a power cut leaves it: the table has a change that the copy has not.
#[test]
fn a_torn_record_in_the_copy_of_the_file_table() {
    for (cluster, copied, torn) in [(8192, 4, 3), (65536, 4, 3), (65536, 64, 3), (65536, 64, 9)] {
        let (fx, copy) = laid_out(cluster, copied);
        // The number of the last change to this record, in its head.
        poke(&fx, copy + (torn * RECORD + 8) as u64, &[0x55]);
        let what = format!("record {torn} of {copied} in {cluster}");
        let mut v = fx.try_open(OpenMode::Auto).unwrap();
        assert_eq!(v.info().unwrap().read_only_reason, Some("unclean"), "{what}");
        assert!(v.list("/").unwrap().is_empty(), "{what}");
    }
}
