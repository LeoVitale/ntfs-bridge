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

/// The same if a change is what finds out: it was never accepted.
#[test]
fn a_change_after_losing_an_idle_drive() {
    // The mark is in two places. Among large sectors each has to be read before
    // it can be written, and the drive may still be there for the first.
    for (sector, half_way) in [(None, false), (Some(4096), false), (Some(4096), true)] {
        let fx = Fixture::new();
        let (mut v, drive) = fx.open_watched(sector);
        v.begin().unwrap();
        v.mkdir("/a").unwrap();
        v.commit().unwrap();
        if sector.is_some() {
            v.forget_cache();
        }
        if half_way {
            *drive.gone_at.lock().unwrap() = Some(fx.mirror());
        } else {
            *drive.gone.lock().unwrap() = true;
        }
        assert_eq!(v.begin().unwrap_err().code, "disconnected", "{sector:?} {half_way}");
        assert_eq!(v.loss().unwrap().code, "disconnected");
        let asked = drive.total();
        assert_eq!(v.begin().unwrap_err().code, "disconnected");
        assert_eq!(v.mkdir("/b").unwrap_err().code, "disconnected");
        assert_ne!(Box::new(v).close().err().map(|e| e.code), Some("unsaved"));
        assert_eq!(drive.total(), asked);
        assert!(!fx.reopened().read_only);
        assert_eq!(names(&mut *fx.open(), "/"), ["a"]);
    }
}

/// Still there, so nobody pulled it out. Finder has accepted by then what it
/// is about to write.
#[test]
fn a_change_on_an_idle_drive_that_refuses() {
    for flush in [true, false] {
        let fx = Fixture::new();
        let (mut v, drive) = fx.open_watched(None);
        let refuse = if flush { &drive.refuse_flush } else { &drive.refuse_writes };
        refuse.store(true, SeqCst);
        assert_eq!(v.begin().unwrap_err().code, "unsaved");
        assert_eq!(v.mkdir("/a").unwrap_err().code, "unsaved");
        assert_eq!(Box::new(v).close().unwrap_err().code, "unsaved");
    }
}

#[test]
fn a_change_after_losing_a_drive_with_unsaved_ones() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    v.begin().unwrap();
    v.mkdir("/a").unwrap();
    *drive.gone.lock().unwrap() = true;
    assert_eq!(v.begin().unwrap_err().code, "unsaved");
    assert_eq!(v.mkdir("/b").unwrap_err().code, "unsaved");
    assert_eq!(Box::new(v).close().unwrap_err().code, "unsaved");
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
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

/// Where a file of one piece lies on the drive.
fn place_of(fx: &Fixture, data: &[u8]) -> u64 {
    let image = fs::read(&fx.image).unwrap();
    let at = (0..image.len() - data.len()).step_by(4096).find(|&i| image[i..].starts_with(data));
    at.expect("in one piece") as u64
}

/// Reading ahead finds a bad spot long before anyone asks for it. Everything
/// around it can still be read, down to the sector.
#[test]
fn a_bad_spot_among_good_ones() {
    const BAD: u64 = 1_234_944; // in the middle of a line of the cache
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    let root = v.root();
    let data = pattern(3_000_000, 1);
    v.begin().unwrap();
    let f = v.create(root, "a.bin", Kind::File).unwrap();
    v.write_at(f, 0, &data).unwrap();
    v.commit().unwrap();
    let start = place_of(&fx, &data);
    *drive.bad.lock().unwrap() = Some(start + BAD..start + BAD + 512);
    v.forget_cache();

    const STEP: usize = 131_072;
    for at in (0..data.len()).step_by(STEP) {
        let end = data.len().min(at + STEP);
        let hit = (at as u64..end as u64).contains(&BAD);
        match v.read_at(f, at as u64, end - at) {
            Ok(got) if !hit => assert!(got == data[at..end], "at {at}"),
            // What comes before the spot, or nothing.
            Ok(got) => assert!(got.len() as u64 <= BAD - at as u64 && data[at..].starts_with(&got)),
            Err(e) => assert!(hit && e.code == "io", "at {at}: {e:?}"),
        }
    }
    // The spot alone is missing, before and after it was found.
    for again in 0..2 {
        for at in (BAD - 32 * 512..BAD + 32 * 512).step_by(512) {
            let got = v.read_at(f, at, 512);
            let want = &data[at as usize..at as usize + 512];
            assert!(if at == BAD { got.is_err() } else { got.unwrap() == want }, "{at}, {again}");
        }
    }
    assert!(v.is_connected());
    // Each try can take such a drive many seconds.
    let tries = drive.refused().len();
    assert!(tries <= 8, "asked for the bad spot {tries} times");
    // And it can be written, which is how drives get rid of such spots.
    v.begin().unwrap();
    v.write_at(f, BAD, &[7; 512]).unwrap();
    v.commit().unwrap();
    assert_eq!(v.read_at(f, BAD, 512).unwrap(), [7; 512]);
}

/// The last part of a drive is rarely as long as what is read at once.
#[test]
fn a_drive_of_an_odd_size() {
    use std::os::unix::fs::FileExt;
    let fx = Fixture::new();
    // Ends in the middle of a line, with one sector behind the last cluster.
    let clusters = fs::metadata(&fx.image).unwrap().len() / 4096 - 7;
    let size = clusters * 4096 + 512;
    let image = fs::OpenOptions::new().write(true).open(&fx.image).unwrap();
    image.write_all_at(&(clusters * 8).to_le_bytes(), 0x28).unwrap();
    image.set_len(size).unwrap();
    // What is cut off is not free: the last bits of the bitmap.
    let last = fx.bitmap() + clusters / 8;
    image.write_all_at(&[0xffu8 << (clusters % 8)], last).unwrap();
    assert_ne!(size % 16384, 0);

    let (mut v, drive) = fx.open_watched(None);
    let root = v.root();
    let mut files = Vec::new();
    v.begin().unwrap();
    // A file takes a cluster for each 4096 bytes, so this fills the last one.
    for i in 0.. {
        let len = if v.info().unwrap().free > 8 << 20 { 4 << 20 } else { 4096 };
        let written = v
            .create(root, &format!("f{i}"), Kind::File)
            .and_then(|f| v.write_at(f, 0, &pattern(len, i)).map(|()| f));
        match written {
            Ok(f) => files.push((f, len, i)),
            Err(e) => {
                assert_eq!(e.code, "no_space");
                break;
            }
        }
    }
    v.commit().unwrap();
    v.forget_cache();
    for (f, len, i) in files {
        assert!(v.read_at(f, 0, len).unwrap() == pattern(len, i), "f{i}");
    }
    let seen = drive.seen.lock().unwrap();
    let last = (clusters - 1) * 4096;
    assert!(seen.iter().any(|s| s.ask == Ask::Write && s.offset + s.len as u64 > last));
    assert!(seen.iter().all(|s| s.offset + s.len as u64 <= size));
}

/// Such drives refuse anything else.
#[test]
fn a_drive_with_large_sectors() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(Some(4096));
    let root = v.root();
    let data = pattern(100_001, 1);
    v.begin().unwrap();
    let f = v.create(root, "a.bin", Kind::File).unwrap();
    for (i, part) in data.chunks(777).enumerate() {
        v.write_at(f, i as u64 * 777, part).unwrap();
    }
    v.commit().unwrap();
    v.forget_cache();
    assert!(v.read_at(f, 0, data.len()).unwrap() == data);
    Box::new(v).close().unwrap();
    let seen = drive.seen.lock().unwrap();
    assert!(seen.iter().all(|s| s.offset % 4096 == 0 && s.len % 4096 == 0));
    assert!(content(&mut *fx.open(), "/a.bin") == data);
}

/// A long copy must not pile up in memory.
#[test]
fn little_is_held_back() {
    let fx = Fixture::new();
    let (mut v, drive) = fx.open_watched(None);
    let root = v.root();
    v.begin().unwrap();
    let f = v.create(root, "a.bin", Kind::File).unwrap();
    let block = pattern(1 << 20, 1);
    let from = drive.total();
    for i in 1..=40 {
        v.write_at(f, (i - 1) << 20, &block).unwrap();
        let seen = drive.seen.lock().unwrap();
        let written: usize =
            seen[from..].iter().filter(|s| s.ask == Ask::Write).map(|s| s.len).sum();
        assert!(i << 20 <= written as u64 + (9 << 20), "{written} of {i} MB");
        // joined, too
        assert!(seen.len() - from <= 2 * i as usize);
    }
    v.commit().unwrap();
}

/// What a deleted file took up is only given to others once the deletion is
/// safe. On a full drive that must not look like no room at all.
#[test]
fn room_given_up_can_be_used_at_once() {
    let fx = Fixture::new();
    let (mut v, _) = fx.open_watched(None);
    let root = v.root();
    v.begin().unwrap();
    let len = (v.info().unwrap().free * 2 / 3) as usize;
    let mut last = Vec::new();
    for i in 0..4 {
        last = pattern(len, i);
        let f = v.create(root, "a.bin", Kind::File).unwrap();
        for (n, part) in last.chunks(1 << 20).enumerate() {
            v.write_at(f, (n as u64) << 20, part).unwrap();
        }
        if i < 3 {
            v.unlink(root, "a.bin").unwrap();
        }
    }
    v.commit().unwrap();
    Box::new(v).close().unwrap();
    fx.verify();
    assert!(content(&mut *fx.open(), "/a.bin") == last);
}

/// The library gives up on finding room among many small gaps. Then the place
/// of a file just deleted is needed, however much else is free.
#[test]
fn room_given_up_can_be_used_between_small_gaps() {
    for (mb, by_path) in [(20, false), (2, false), (2, true)] {
        let what = format!("{mb} MB deleted, by path: {by_path}");
        let fx = Fixture::new();
        let (mut v, _) = fx.open_watched(None);
        let root = v.root();
        v.begin().unwrap();
        let big = v.create(root, "big", Kind::File).unwrap();
        for i in 0..mb {
            v.write_at(big, i << 20, &pattern(1 << 20, i as u32)).unwrap();
        }
        scatter(&mut v);
        // Enough, as far as the numbers go.
        assert!(v.info().unwrap().free > 2 << 20);

        let data = pattern(400_000, 1);
        v.begin().unwrap();
        v.unlink(root, "big").unwrap();
        if by_path {
            v.write_new("/new", 400_000, 0, &mut &data[..]).expect(&what);
        } else {
            let f = v.create(root, "new", Kind::File).unwrap();
            v.write_at(f, 0, &data).expect(&what);
        }
        v.commit().unwrap();
        Box::new(v).close().unwrap();
        fx.verify();
        assert!(content(&mut *fx.open(), "/new") == data, "{what}");
    }
}
