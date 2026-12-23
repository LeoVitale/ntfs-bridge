#![cfg(unix)]
#![allow(dead_code)]

use ntfs_core::*;
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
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
