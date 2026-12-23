#![cfg(unix)]
//! Thousands of random changes compared with an in-memory model, reopening
//! the volume now and then. Catches stale caches and index damage.

mod common;
use common::*;
use ntfs_core::*;
use std::collections::BTreeMap;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn check(v: &mut dyn Volume, dir: &str, model: &BTreeMap<String, Option<Vec<u8>>>) {
    let prefix = format!("{dir}/");
    let expected: Vec<_> = model
        .keys()
        .filter_map(|k| k.strip_prefix(&prefix))
        .filter(|k| !k.contains('/'))
        .map(str::to_owned)
        .collect();
    assert_eq!(names(v, if dir.is_empty() { "/" } else { dir }), expected, "in {dir:?}");
    for name in expected {
        let path = format!("{dir}/{name}");
        match &model[&path] {
            Some(data) => assert!(content(v, &path) == *data, "{path}"),
            None => check(v, &path, model),
        }
    }
}

fn run(seed: u64) {
    let fx = Fixture::new();
    let mut rng = Rng(seed);
    let mut model: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    let mut v = fx.open();
    for step in 0..700 {
        let mut dirs: Vec<String> =
            model.iter().filter(|(_, d)| d.is_none()).map(|(k, _)| k.clone()).collect();
        dirs.push(String::new());
        let dir = dirs[rng.below(dirs.len())].clone();
        // long names push small folders out of the file table quickly
        let name = format!("item {step} {}n", "ç".repeat(rng.below(60)));
        let path = format!("{dir}/{name}");
        let keys: Vec<String> = model.keys().cloned().collect();
        let pick = keys.get(rng.below(keys.len().max(1))).cloned();
        match (rng.below(10), pick) {
            (0..=1, _) if path.matches('/').count() < 6 => {
                v.create_folder(&path).unwrap();
                model.insert(path, None);
            }
            (2..=5, _) => {
                let data = pattern([0, 300, 5000, 70_000][rng.below(4)], step);
                let src = fx.local(&name, &data);
                put(&mut *v, &src, if dir.is_empty() { "/" } else { &dir }).unwrap();
                std::fs::remove_file(src).unwrap();
                model.insert(path, Some(data));
            }
            (6..=8, Some(from)) if from != dir && !dir.starts_with(&format!("{from}/")) => {
                v.move_entry(&from, &path).unwrap();
                let moved: Vec<_> = model
                    .keys()
                    .filter(|k| **k == from || k.starts_with(&format!("{from}/")))
                    .cloned()
                    .collect();
                for k in moved {
                    let d = model.remove(&k).unwrap();
                    model.insert(format!("{path}{}", &k[from.len()..]), d);
                }
            }
            (9, Some(gone)) => {
                delete(&mut *v, std::slice::from_ref(&gone), &Ctl::default()).unwrap();
                model.retain(|k, _| *k != gone && !k.starts_with(&format!("{gone}/")));
            }
            _ => {}
        }
        if step % 50 == 49 {
            check(&mut *v, "", &model);
        }
        if step % 175 == 174 {
            v.close().unwrap();
            fx.verify();
            v = fx.open();
        }
    }
    check(&mut *v, "", &model);
}

#[test]
fn seed_1() {
    run(0x9E37_79B9);
}

#[test]
fn seed_2() {
    run(0xDEAD_BEEF_CAFE);
}

#[test]
fn seed_3() {
    run(42);
}
