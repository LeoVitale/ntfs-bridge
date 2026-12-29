#![cfg(unix)]
#![allow(dead_code)]

use ntfs_core::*;
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tempfile::TempDir;

pub struct Fixture {
    pub dir: TempDir,
    pub image: PathBuf,
}

impl Fixture {
    /// A fresh 64 MB NTFS volume.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("volume.img");
        let gz = File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ntfs-64m.img.gz"));
        std::io::copy(
            &mut flate2::read::GzDecoder::new(gz.unwrap()),
            &mut File::create(&image).unwrap(),
        )
        .unwrap();
        Self { dir, image }
    }

    pub fn try_open(&self, mode: OpenMode) -> Result<Box<dyn Volume>> {
        let f = OpenOptions::new().read(true).write(true).open(&self.image).unwrap();
        Ok(Box::new(RawVolume::open(f.into(), mode)?))
    }

    pub fn open(&self) -> Box<dyn Volume> {
        let mut v = self.try_open(OpenMode::Auto).unwrap();
        assert!(!v.info().unwrap().read_only);
        v
    }

    /// Everything the engine asks of the drive passes through the result.
    pub fn open_watched(&self, sector: Option<u32>) -> (RawVolume, Arc<Rig>) {
        let f = OpenOptions::new().read(true).write(true).open(&self.image).unwrap();
        let drive = Arc::new(Rig::default());
        let gate = drive.clone();
        let v = RawVolume::open_through(f.into(), OpenMode::Auto, sector, move |a| gate.answer(a));
        (v.unwrap(), drive)
    }

    /// Where the file table starts.
    pub fn mft(&self) -> u64 {
        use std::os::unix::fs::FileExt;
        let mut boot = [0; 512];
        File::open(&self.image).unwrap().read_exact_at(&mut boot, 0).unwrap();
        let cluster = u16::from_le_bytes([boot[11], boot[12]]) as u64 * boot[13] as u64;
        cluster * u64::from_le_bytes(boot[0x30..0x38].try_into().unwrap())
    }

    /// Where the copy of its first records is.
    pub fn mirror(&self) -> u64 {
        use std::os::unix::fs::FileExt;
        let mut place = [0; 8];
        File::open(&self.image).unwrap().read_exact_at(&mut place, 0x38).unwrap();
        u64::from_le_bytes(place) * 4096
    }

    /// Where the bitmap of clusters starts. Its record is the seventh, and
    /// attribute 0x80 there says where it is.
    pub fn bitmap(&self) -> u64 {
        use std::os::unix::fs::FileExt;
        let mut record = [0; 1024];
        let at = self.mft() + 6 * record.len() as u64;
        File::open(&self.image).unwrap().read_exact_at(&mut record, at).unwrap();
        let word = |at: usize| u16::from_le_bytes([record[at], record[at + 1]]) as usize;
        let mut at = word(20);
        while record[at] != 0x80 {
            at += word(at + 4);
        }
        let run = &record[at + word(at + 32)..];
        let (length, place) = ((run[0] & 15) as usize, (run[0] >> 4) as usize);
        let mut cluster = [0; 8];
        cluster[..place].copy_from_slice(&run[1 + length..][..place]);
        u64::from_le_bytes(cluster) * 4096
    }

    /// Where a file of one piece lies on the drive.
    pub fn place_of(&self, data: &[u8]) -> u64 {
        let image = fs::read(&self.image).unwrap();
        let mut places = (0..image.len() - data.len()).step_by(4096);
        places.find(|&i| image[i..].starts_with(data)).expect("in one piece") as u64
    }

    /// As the drive would open after being pulled out right now.
    pub fn reopened(&self) -> VolumeInfo {
        self.try_open(OpenMode::Auto).unwrap().info().unwrap()
    }

    pub fn local(&self, name: &str, data: &[u8]) -> PathBuf {
        let p = self.dir.path().join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, data).unwrap();
        p
    }

    /// Independent consistency check: cluster accounting by ntfsresize.
    pub fn verify(&self) {
        match std::process::Command::new("ntfsresize")
            .args(["--info", "--force", "--no-progress-bar"])
            .arg(&self.image)
            .output()
        {
            Ok(o) => assert!(
                o.status.success(),
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(_) => assert!(std::env::var_os("REQUIRE_NTFSPROGS").is_none(), "ntfsresize missing"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ask {
    Read,
    Write,
    Flush,
}

#[derive(Debug, Clone, Copy)]
pub struct Seen {
    pub ask: Ask,
    pub offset: u64,
    pub len: usize,
    pub refused: bool,
    pub at: Instant,
}

/// Stands in for the drive: notes what is asked of it and fails on demand.
#[derive(Default)]
pub struct Rig {
    pub seen: Mutex<Vec<Seen>>,
    pub refuse_flush: AtomicBool,
    pub refuse_writes: AtomicBool,
    /// EIO if zero.
    pub flush_errno: Mutex<i32>,
    /// Cannot be read.
    pub bad: Mutex<Option<Range<u64>>>,
    /// Pulled out.
    pub gone: Mutex<bool>,
    /// Pulled out as soon as this place is read.
    pub gone_at: Mutex<Option<u64>>,
}

impl Rig {
    fn answer(&self, a: Access) -> Option<i32> {
        let (ask, offset, len) = match a {
            Access::Read { offset, len } => (Ask::Read, offset, len),
            Access::Write { offset, data } => (Ask::Write, offset, data.len()),
            Access::Flush => (Ask::Flush, 0, 0),
        };
        let place = self.gone_at.lock().unwrap().filter(|_| ask == Ask::Read);
        let here = place.is_some_and(|p| (offset..offset + len as u64).contains(&p));
        let mut gone = self.gone.lock().unwrap();
        *gone |= here;
        let gone = *gone;
        let refused = gone || match ask {
            Ask::Read => self
                .bad
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|b| offset < b.end && b.start < offset + len as u64),
            Ask::Write => self.refuse_writes.load(SeqCst),
            Ask::Flush => self.refuse_flush.load(SeqCst),
        };
        self.seen.lock().unwrap().push(Seen { ask, offset, len, refused, at: Instant::now() });
        let errno = match (ask, *self.flush_errno.lock().unwrap()) {
            _ if gone => libc::ENXIO,
            (Ask::Flush, e) if e != 0 => e,
            _ => libc::EIO,
        };
        refused.then_some(errno)
    }

    pub fn total(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    pub fn refused(&self) -> Vec<Instant> {
        self.seen.lock().unwrap().iter().filter(|s| s.refused).map(|s| s.at).collect()
    }
}

/// Leaves nothing but small gaps between files free, 2.5 MB in all.
pub fn scatter(v: &mut RawVolume) {
    let root = v.root();
    let dir = v.create(root, "small", Kind::Dir).unwrap();
    let f = v.create(dir, "rest", Kind::File).unwrap();
    for i in 0.. {
        if v.info().unwrap().free < 11 << 20 {
            break;
        }
        v.write_at(f, i << 20, &[1; 1 << 20]).unwrap();
    }
    let mut n = 0;
    while v.info().unwrap().free > 200 << 10 {
        let f = v.create(dir, &n.to_string(), Kind::File).unwrap();
        v.write_at(f, 0, &[2; 8192]).unwrap();
        n += 1;
    }
    v.commit().unwrap();
    v.begin().unwrap();
    for i in (0..n).step_by(4) {
        v.unlink(dir, &i.to_string()).unwrap();
    }
    v.commit().unwrap();
}

/// Never cancels, unless told to after some bytes.
#[derive(Default)]
pub struct Ctl {
    pub cancel_after: Option<u64>,
    pub seen: Cell<u64>,
    pub files: Cell<u64>,
}

impl Control for Ctl {
    fn cancelled(&self) -> bool {
        self.cancel_after.is_some_and(|n| self.seen.get() >= n)
    }
    fn progress(&self, p: &Progress) {
        assert!(p.bytes_done >= self.seen.get(), "progress goes backwards");
        self.seen.set(p.bytes_done);
        self.files.set(p.files_done);
    }
}

pub fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

pub fn content(v: &mut dyn Volume, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    v.read(path, &mut |d| {
        out.extend_from_slice(d);
        Ok(())
    })
    .unwrap();
    out
}

pub fn names(v: &mut dyn Volume, path: &str) -> Vec<String> {
    let mut n: Vec<_> = v.list(path).unwrap().into_iter().map(|e| e.name).collect();
    n.sort();
    n
}

pub fn put(v: &mut dyn Volume, src: &Path, dest: &str) -> Result<()> {
    import(v, &[src.to_owned()], dest, Conflict::Ask, &Ctl::default())
}
