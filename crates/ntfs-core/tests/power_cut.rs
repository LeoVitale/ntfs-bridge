#![cfg(unix)]
//! Power cuts. Everything the engine writes is recorded, and the drive is put
//! back together the way a cut could leave it: of what was written since the
//! last completed flush, a drive may have kept any part, in any order.

mod common;
use common::*;
use ntfs_core::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};

/// What a drive keeps or loses as a whole.
const PIECE: usize = 4096;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

enum Event {
    Write(u64, Vec<u8>),
    Flush,
}

type Tape = Arc<Mutex<Vec<Event>>>;

fn open(fx: &Fixture, mode: OpenMode) -> (Result<RawVolume>, Tape) {
    let f = OpenOptions::new().read(true).write(true).open(&fx.image).unwrap();
    let tape = Tape::default();
    let copy = tape.clone();
    let v = RawVolume::open_through(f.into(), mode, None, move |a| {
        match a {
            Access::Read { .. } => {}
            Access::Write { offset, data } => {
                copy.lock().unwrap().push(Event::Write(offset, data.to_vec()))
            }
            Access::Flush => {
                copy.lock().unwrap().push(Event::Flush);
                // "I have no cache": the disk of this Mac is spared the many
                // flushes that are only of interest here.
                return cfg!(target_os = "macos").then_some(libc::ENOTSUP);
            }
        }
        None
    });
    (v, tape)
}

/// How sure we can be of a moment at which a flush was complete.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// More changes follow, so the volume has to be marked.
    Busy,
    /// Only the mark is still to be taken off.
    Saved,
    Clean,
}

#[derive(Clone)]
struct Doc {
    node: Ref,
    data: Arc<Vec<u8>>,
    /// The end may have no place on the drive yet, as it was never written.
    hole: bool,
}

struct Save {
    /// Length of the tape by then.
    at: usize,
    phase: Phase,
    /// By folder and name.
    docs: BTreeMap<(Ref, String), Doc>,
    /// Changes made by then.
    changes: usize,
}

enum What {
    /// The first was put in the place of the second.
    Replaced(Doc, Doc),
    Contents(Ref),
    /// Only ever longer, with these contents in the end.
    Grown(Ref, Arc<Vec<u8>>),
    Deleted(Ref),
    Renamed(Ref),
    /// Names in this folder.
    Folder(Ref),
}

/// A volume in use, and all there is to know about its past.
struct Diary {
    v: RawVolume,
    tape: Tape,
    folders: Vec<Ref>,
    /// Was there before, and stays: these and others.
    at_first: BTreeSet<Ref>,
    docs: BTreeMap<(Ref, String), Doc>,
    saves: Vec<Save>,
    /// With the length of the tape when each began.
    changes: Vec<(usize, What)>,
    serial: u32,
}

impl Diary {
    /// And the drive before it was opened.
    fn new(fx: &Fixture) -> (Self, Vec<u8>) {
        let mut v = fx.open();
        for d in ["/a", "/b"] {
            v.mkdir(d).unwrap();
        }
        v.close().unwrap();
        let before = fs::read(&fx.image).unwrap();
        let (v, tape) = open(fx, OpenMode::Auto);
        let mut v = v.unwrap();
        let root = v.root();
        let folders = vec![root, v.child(root, "a").unwrap(), v.child(root, "b").unwrap()];
        let at_first = v.children(root).unwrap().into_iter().map(|c| c.1).collect();
        let clean = Save { at: 0, phase: Phase::Clean, docs: BTreeMap::new(), changes: 0 };
        let (docs, changes) = (BTreeMap::new(), Vec::new());
        let saves = vec![clean];
        (Self { v, tape, folders, at_first, docs, saves, changes, serial: 0 }, before)
    }

    fn note(&mut self, what: What) {
        self.changes.push((self.tape.lock().unwrap().len(), what));
    }

    fn saved(&mut self, at: usize, phase: Phase) {
        let (docs, changes) = (self.docs.clone(), self.changes.len());
        self.saves.push(Save { at, phase, docs, changes });
    }

    fn begin(&mut self) {
        self.v.begin().unwrap();
        let at = self.tape.lock().unwrap().len();
        self.saved(at, Phase::Busy);
    }

    fn commit(&mut self) {
        let from = self.tape.lock().unwrap().len();
        self.v.commit().unwrap();
        let tape = self.tape.lock().unwrap();
        let flushes: Vec<usize> =
            (from..tape.len()).filter(|&i| matches!(tape[i], Event::Flush)).collect();
        let end = tape.len();
        drop(tape);
        let last = *flushes.last().expect("a commit flushes");
        assert_eq!(last + 1, end, "written after the last flush of a commit");
        // The last says that the mark is off, the one before that all is safe.
        // It is missing if nothing changed since the save before.
        match flushes[..] {
            [.., all, _] => self.saved(all + 1, Phase::Saved),
            _ => {
                let last = self.saves.last_mut().unwrap();
                assert_eq!(last.changes, self.changes.len());
                last.phase = Phase::Saved;
            }
        }
        self.saved(end, Phase::Clean);
    }

    fn data(&mut self, len: usize) -> Vec<u8> {
        self.serial += 1;
        pattern(len, self.serial)
    }

    fn create(&mut self, dir: Ref, len: usize, parts: usize, long: usize) {
        let data = Arc::new(self.data(len));
        let name = format!("{}{}", "n".repeat(long), self.serial);
        self.note(What::Folder(dir));
        let node = self.v.create(dir, &name, Kind::File).unwrap();
        self.note(What::Grown(node, data.clone()));
        for (i, part) in data.chunks(len.div_ceil(parts).max(1)).enumerate() {
            self.v.write_at(node, (i * len.div_ceil(parts)) as u64, part).unwrap();
        }
        self.docs.insert((dir, name), Doc { node, data, hole: false });
    }

    fn some(&self, rng: &mut Rng) -> Option<((Ref, String), Doc)> {
        let n = rng.below(self.docs.len().max(1));
        self.docs.iter().nth(n).map(|(k, d)| (k.clone(), d.clone()))
    }

    fn change(&mut self, rng: &mut Rng) {
        const SIZES: [usize; 7] = [0, 300, 700, 5000, 16_384, 16_384, 70_000];
        let dir = rng.pick(&self.folders);
        let known = self.some(rng);
        match (rng.below(12), known) {
            // overwritten
            (5, Some((key, mut doc))) if !doc.data.is_empty() => {
                let mut data = doc.data.to_vec();
                let at = rng.below(data.len());
                let len = 1 + rng.below((data.len() - at).min(40_000));
                let new = self.data(len);
                data[at..at + len].copy_from_slice(&new);
                self.note(What::Contents(doc.node));
                self.v.write_at(doc.node, at as u64, &new).unwrap();
                doc.data = Arc::new(data);
                self.docs.insert(key, doc);
            }
            // longer
            (6, Some((key, mut doc))) => {
                let new = self.data(1 + rng.below(30_000));
                let at = doc.data.len() as u64;
                doc.data = Arc::new([&doc.data[..], &new].concat());
                self.note(What::Grown(doc.node, doc.data.clone()));
                self.v.write_at(doc.node, at, &new).unwrap();
                self.docs.insert(key, doc);
            }
            // another size
            (7, Some((key, mut doc))) => {
                let mut data = doc.data.to_vec();
                data.resize(rng.below(60_000), 0);
                doc.hole |= data.len() > doc.data.len();
                self.note(What::Contents(doc.node));
                self.v.truncate(doc.node, data.len() as u64).unwrap();
                doc.data = Arc::new(data);
                self.docs.insert(key, doc);
            }
            // moved, or put in the place of another
            (n @ (8 | 9), Some((key, doc))) => {
                let onto = self.some(rng).filter(|o| n == 9 && o.0 != key);
                self.serial += 1;
                let to = onto.map_or((dir, format!("{} moved", self.serial)), |o| o.0);
                if let Some(old) = self.docs.get(&to).cloned() {
                    self.note(What::Deleted(old.node));
                    self.note(What::Replaced(doc.clone(), old));
                }
                for what in [What::Renamed(doc.node), What::Folder(key.0), What::Folder(to.0)] {
                    self.note(what);
                }
                self.v.replace(key.0, &key.1, to.0, &to.1).unwrap();
                self.docs.remove(&key);
                self.docs.insert(to, doc);
            }
            (10 | 11, Some((key, doc))) => {
                self.note(What::Deleted(doc.node));
                self.note(What::Folder(key.0));
                self.v.unlink(key.0, &key.1).unwrap();
                self.docs.remove(&key);
            }
            // Many names of some length, so that folders outgrow their blocks.
            _ => {
                let (len, parts) = (rng.pick(&SIZES), 1 + rng.below(3));
                let long = rng.below(100);
                self.create(dir, len, parts, long);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Kept {
    /// All of it: the writes arrived one after the other.
    All,
    /// Some of the writes, with this chance in ten.
    Writes(usize),
    /// Every piece of the drive as it was at any time since the flush.
    Pieces,
}

/// The drive as it was at the last completed flush, in a file. Changes to it
/// are taken back.
struct Drive {
    file: File,
    sure: Vec<u8>,
}

impl Drive {
    fn load(&self, window: &[Event], kept: Kept, rng: &mut Rng) -> BTreeSet<usize> {
        let mut now: BTreeMap<usize, Vec<Vec<u8>>> = BTreeMap::new();
        for e in window {
            let Event::Write(offset, data) = e else { panic!("a flush in between") };
            if matches!(kept, Kept::Writes(chance) if rng.below(10) >= chance) {
                continue;
            }
            let (mut at, mut data) = (*offset as usize, &data[..]);
            while !data.is_empty() {
                let (piece, skip) = (at / PIECE, at % PIECE);
                let n = (PIECE - skip).min(data.len());
                let states = now.entry(piece).or_default();
                let mut new = states.last().cloned().unwrap_or_else(|| self.piece(piece).to_vec());
                new[skip..skip + n].copy_from_slice(&data[..n]);
                states.push(new);
                at += n;
                data = &data[n..];
            }
        }
        for (piece, states) in &now {
            let state = match kept {
                Kept::Pieces => rng.below(states.len() + 1),
                _ => states.len(),
            };
            if state > 0 {
                self.file.write_all_at(&states[state - 1], (piece * PIECE) as u64).unwrap();
            }
        }
        now.into_keys().collect()
    }

    fn piece(&self, n: usize) -> &[u8] {
        &self.sure[n * PIECE..(n + 1) * PIECE]
    }

    fn restore(&self, pieces: impl IntoIterator<Item = usize>) {
        for p in pieces {
            self.file.write_all_at(self.piece(p), (p * PIECE) as u64).unwrap();
        }
    }

    /// These are certain from now on.
    fn keep(&mut self, events: &[Event]) {
        for e in events {
            if let Event::Write(offset, data) = e {
                let at = *offset as usize;
                self.sure[at..at + data.len()].copy_from_slice(data);
                self.file.write_all_at(data, *offset).unwrap();
            }
        }
    }
}

#[derive(Default, Debug)]
struct Tally {
    images: usize,
    clean: usize,
    files: usize,
    /// Whole, but not in a folder that was being changed.
    unlisted: usize,
    /// Renamed, and not to be read before Windows has repaired the volume.
    spoiled: usize,
}

fn contents(v: &mut RawVolume, node: Ref) -> Result<Vec<u8>> {
    let size = v.node(node)?.size;
    v.read_at(node, 0, size as usize)
}

fn whole(v: &mut RawVolume, doc: &Doc) -> bool {
    contents(v, doc.node).is_ok_and(|d| d == *doc.data)
}

/// What has to be true of a drive after a cut at `cut`.
fn check(d: &Diary, fx: &Fixture, cut: usize, kept: Kept, tally: &mut Tally) -> Tape {
    let (v, tape) = open(fx, OpenMode::Auto);
    let mut v = v.unwrap_or_else(|e| panic!("does not open: {e:?}"));
    let info = v.info().unwrap();
    let save = d.saves.iter().rfind(|s| s.at <= cut).unwrap();
    tally.images += 1;
    if info.read_only {
        assert_eq!(info.read_only_reason, Some("unclean"));
    } else {
        // Then nothing may be missing, and nothing half done.
        tally.clean += 1;
        assert_ne!(save.phase, Phase::Busy, "changes in progress and no mark");
        for dir in &d.folders {
            let there: BTreeSet<_> =
                v.children(*dir).unwrap().into_iter().filter(|c| !d.at_first.contains(&c.1)).collect();
            let docs = save.docs.iter().filter(|(k, _)| k.0 == *dir);
            assert_eq!(there, docs.map(|(k, d)| (k.1.clone(), d.node)).collect());
        }
    }

    let since = || d.changes[save.changes..].iter().filter(|c| c.0 <= cut).map(|c| &c.1);
    let (mut edited, mut deleted, mut renamed, mut folders, mut grown) =
        <(BTreeSet<_>, BTreeSet<_>, BTreeSet<_>, BTreeSet<_>, BTreeMap<_, _>)>::default();
    for what in since() {
        match what {
            What::Contents(n) => drop(edited.insert(*n)),
            What::Grown(n, data) => drop(grown.insert(*n, data)),
            What::Deleted(n) => drop(deleted.insert(*n)),
            What::Renamed(n) => drop(renamed.insert(*n)),
            What::Folder(n) => drop(folders.insert(*n)),
            What::Replaced(..) => {}
        }
    }
    for what in since() {
        if let What::Replaced(new, old) = what {
            let untouched = [new, old].iter().all(|d| {
                !edited.contains(&d.node) && grown.get(&d.node).is_none_or(|g| *g == &d.data)
            });
            let was_safe = save.docs.values().any(|d| d.node == old.node && d.data == old.data);
            // unless the new one is gone again itself
            if untouched && was_safe && !deleted.contains(&new.node) {
                let there = whole(&mut v, new) || whole(&mut v, old);
                // see `spoiled`
                let partly = !matches!(kept, Kept::All)
                    && v.node(new.node).is_err_and(|e| e.code == "io");
                assert!(there || partly, "neither the old nor the new version is there");
            }
        }
    }
    for ((dir, name), doc) in &save.docs {
        if !edited.contains(&doc.node) {
            match contents(&mut v, doc.node) {
                // Being made longer. A tiny one moves out of the file table
                // then, and a hole at the end gets a place. A drive that mixes
                // up the order can know of the place without what belongs there.
                Ok(data) if grown.contains_key(&doc.node) => assert!(
                    data.starts_with(&doc.data)
                        || ((doc.data.len() < 1024 || doc.hole) && !matches!(kept, Kept::All)),
                    "{name} lost what it had"
                ),
                // still there, or there again: then with its own contents
                Ok(data) => assert!(data == *doc.data, "{name} has other contents"),
                // With long names a file takes more than its record. A drive
                // that mixes up the order can know of the rest without having it.
                Err(_) if renamed.contains(&doc.node) && !matches!(kept, Kept::All) => {
                    tally.spoiled += 1
                }
                Err(e) => assert!(deleted.contains(&doc.node), "{name} cannot be read: {e:?}"),
            }
        }
        if deleted.contains(&doc.node) || renamed.contains(&doc.node) {
            continue;
        }
        tally.files += 1;
        let found = v.child(*dir, name);
        if found.as_ref().ok() != Some(&doc.node) {
            assert!(folders.contains(dir), "{name} is not in its folder: {found:?}");
            tally.unlisted += 1;
        }
    }
    // Contents go before what points to them. A drive that keeps the order
    // never shows a new file with something else in it.
    if matches!(kept, Kept::All) {
        for (node, data) in grown.iter().filter(|g| !edited.contains(g.0)) {
            if let Ok(there) = contents(&mut v, *node) {
                assert!(data.starts_with(&there), "{} bytes of something else", there.len());
            }
        }
    }
    tape
}

/// Cuts the power at many moments of the diary.
fn cut_everywhere(d: Diary, fx: &Fixture, before: Vec<u8>, seed: u64, cuts: usize) -> Tally {
    let mut rng = Rng(seed ^ 0x5EED);
    let tape = std::mem::take(&mut *d.tape.lock().unwrap());
    fs::write(&fx.image, &before).unwrap();
    let file = OpenOptions::new().write(true).open(&fx.image).unwrap();
    let mut drive = Drive { file, sure: before };
    // Next to every flush, and as many others as asked for.
    let mut at: BTreeSet<usize> = (0..=tape.len())
        .filter(|&i| {
            let flush = |i: usize| matches!(tape.get(i), Some(Event::Flush) | None);
            flush(i) || flush(i + 1) || (i > 0 && flush(i - 1))
        })
        .collect();
    at.extend((0..cuts).map(|_| rng.below(tape.len() + 1)));
    let mut tally = Tally::default();
    let mut sure = 0;
    for cut in at {
        let flushed = tape[..cut].iter().rposition(|e| matches!(e, Event::Flush)).map_or(0, |f| f + 1);
        drive.keep(&tape[sure..flushed]);
        sure = flushed;
        let some = Kept::Writes(rng.pick(&[1, 5, 9]));
        for kept in [Kept::All, some, Kept::Pieces, Kept::Pieces] {
            let window = &tape[flushed..cut];
            let changed = drive.load(window, kept, &mut rng);
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check(&d, fx, cut, kept, &mut tally)
            }));
            let Ok(own) = ran else {
                panic!("seed {seed:#x}, cut {cut} of {} ({flushed} flushed), {kept:?}", tape.len())
            };
            drive.restore(changed);
            for e in &*own.lock().unwrap() {
                if let Event::Write(offset, data) = e {
                    let at = *offset as usize;
                    drive.restore(at / PIECE..(at + data.len()).div_ceil(PIECE));
                }
            }
            if window.is_empty() {
                break;
            }
        }
    }
    tally
}

fn busy_day(seed: u64) {
    let fx = Fixture::new();
    let (mut d, before) = Diary::new(&fx);
    let mut rng = Rng(seed);
    for round in 0..14 {
        d.begin();
        for _ in 0..rng.pick(&[1, 4, 40]) {
            d.change(&mut rng);
            match rng.below(12) {
                // an fsync, or a file closed
                0..=2 => d.v.write_back().unwrap(),
                // the timer during a long copy
                3 => d.begin(),
                _ => {}
            }
        }
        if round == 6 {
            // more than is held back at most
            let dir = d.folders[1];
            d.create(dir, 9_500_000, 3, 5);
        }
        d.commit();
    }
    let tally = cut_everywhere(d, &fx, before, seed, 250);
    eprintln!("seed {seed:#x}: {tally:?}");
    assert!(tally.clean > 10 && tally.images > 5 * tally.clean, "{tally:?}");
}

/// The dirty mark is in a file record that exists twice. In 0.2.3 a cut between
/// the two left a volume that did not open any more, not even for reading.
#[test]
fn between_the_two_copies_of_the_mark() {
    let fx = Fixture::new();
    let (mut d, before) = Diary::new(&fx);
    d.begin();
    d.create(d.folders[1], 5000, 1, 5);
    d.commit();
    let tape = std::mem::take(&mut *d.tape.lock().unwrap());
    fs::write(&fx.image, &before).unwrap();
    let file = OpenOptions::new().write(true).open(&fx.image).unwrap();
    let mut drive = Drive { file, sure: before };
    let mirror = {
        let at = |o: usize| u64::from_le_bytes(drive.sure[o..o + 8].try_into().unwrap());
        at(0x38) as usize * PIECE
    };
    let (mut torn, mut start) = (0, 0);
    for end in (0..tape.len()).filter(|&i| matches!(tape[i], Event::Flush)) {
        let window = &tape[start..end];
        // Every part of what a drive may have kept, for the short ones: those
        // that write the mark, on the way in and on the way out.
        for part in 0..1usize << if window.len() <= 4 { window.len() } else { 0 } {
            let mut pieces = BTreeSet::new();
            for (i, e) in window.iter().enumerate().filter(|(i, _)| part >> i & 1 == 1) {
                let Event::Write(offset, data) = e else { unreachable!("{i}") };
                drive.file.write_all_at(data, *offset).unwrap();
                pieces.extend(*offset as usize / PIECE..(*offset as usize + data.len()).div_ceil(PIECE));
            }
            let now = fs::read(&fx.image).unwrap();
            let table = fx.mft() as usize;
            let differ = now[table..table + PIECE] != now[mirror..mirror + PIECE];
            torn += differ as usize;
            let own = check(&d, &fx, end, Kept::Pieces, &mut Tally::default());
            let (v, _) = open(&fx, OpenMode::Auto);
            assert!(!differ || v.unwrap().info().unwrap().read_only);
            for e in &*own.lock().unwrap() {
                if let Event::Write(offset, data) = e {
                    let at = *offset as usize;
                    pieces.extend(at / PIECE..(at + data.len()).div_ceil(PIECE));
                }
            }
            drive.restore(pieces);
        }
        drive.keep(window);
        start = end + 1;
    }
    assert!(torn >= 4, "{torn} images with two different copies");
}

/// Mounting looks for files in the root folder. It has to work while that one
/// is being rearranged, or nothing at all could be read.
#[test]
fn while_the_root_folder_grows() {
    let fx = Fixture::new();
    let (mut d, before) = Diary::new(&fx);
    let root = d.folders[0];
    for _ in 0..8 {
        d.begin();
        for _ in 0..9 {
            d.create(root, 0, 1, 120);
        }
        d.v.write_back().unwrap();
        d.commit();
    }
    let all = d.tape.lock().unwrap().len();
    let tally = cut_everywhere(d, &fx, before, 7, 4 * all);
    assert!(tally.unlisted > 0, "never cut in the middle of it: {tally:?}");
}

/// A file with little in it lies in the file table together with its names. If
/// the new one does not fit in there, the library has to put part of it
/// elsewhere, and that has to be there first.
#[test]
fn renaming_to_a_long_name() {
    let fx = Fixture::new();
    let (mut d, before) = Diary::new(&fx);
    let dir = d.folders[1];
    d.begin();
    for _ in 0..12 {
        d.create(dir, 300, 1, 100);
    }
    d.commit();
    for (key, doc) in d.docs.clone() {
        d.begin();
        for what in [What::Renamed(doc.node), What::Folder(dir)] {
            d.note(what);
        }
        let to = "m".repeat(110) + &key.1;
        d.v.replace(dir, &key.1, dir, &to).unwrap();
        d.docs.remove(&key);
        d.docs.insert((dir, to), doc);
        d.commit();
    }
    let all = d.tape.lock().unwrap().len();
    let tally = cut_everywhere(d, &fx, before, 11, 4 * all);
    assert!(tally.spoiled < tally.files / 50, "{tally:?}");
}

/// Nearly full, with the only large place taken up by files that replace each
/// other. Each new one runs out of room at first, and what it had written by
/// then is on the drive along with the deletion.
#[test]
fn while_running_out_of_room() {
    const BIG: usize = 1_200_000;
    let fx = Fixture::new();
    let (v, _) = open(&fx, OpenMode::Auto);
    let mut v = v.unwrap();
    let root = v.root();
    v.begin().unwrap();
    let f = v.create(root, "place", Kind::File).unwrap();
    v.write_at(f, 0, &pattern(BIG, 1)).unwrap();
    scatter(&mut v);
    v.begin().unwrap();
    v.unlink(root, "place").unwrap();
    v.commit().unwrap();
    drop(v);

    let (mut d, before) = Diary::new(&fx);
    let dir = d.folders[1];
    for round in 0..8 {
        d.begin();
        if let Some((key, doc)) = d.docs.iter().next_back().map(|(k, d)| (k.clone(), d.clone())) {
            d.note(What::Deleted(doc.node));
            d.note(What::Folder(key.0));
            d.v.unlink(key.0, &key.1).unwrap();
            d.docs.remove(&key);
        }
        let from = d.tape.lock().unwrap().len();
        d.create(dir, BIG, 1 + round % 3, 5);
        let tape = d.tape.lock().unwrap();
        let saved = tape[from..].iter().any(|e| matches!(e, Event::Flush));
        assert_eq!(saved, round > 0, "round {round}");
        drop(tape);
        d.commit();
    }
    let all = d.tape.lock().unwrap().len();
    let tally = cut_everywhere(d, &fx, before, 13, 4 * all);
    assert!(tally.clean > 10, "{tally:?}");
}

/// The order of the writes says nothing to a drive with a cache. When a copy
/// is saved, it has to empty the cache before it learns of the new file.
#[test]
fn a_flush_between_contents_and_what_points_to_them() {
    let fx = Fixture::new();
    let (mut d, _) = Diary::new(&fx);
    d.begin();
    let from = d.tape.lock().unwrap().len();
    d.create(d.folders[1], 200_000, 1, 5);
    let doc = d.docs.values().next().unwrap().clone();
    d.commit();
    let tape = d.tape.lock().unwrap();
    let record = fx.mft() + (doc.node & 0xffff_ffff) * 1024;
    let covers = |e: &Event, at: u64| {
        matches!(e, Event::Write(o, data) if (*o..*o + data.len() as u64).contains(&at))
    };
    let written = |e: &Event| {
        matches!(e, Event::Write(_, data) if data.windows(64).any(|w| *w == doc.data[..64]))
    };
    let contents = from + tape[from..].iter().rposition(written).unwrap();
    let first = from + tape[from..].iter().position(|e| covers(e, record)).unwrap();
    assert!(contents < first);
    assert!(tape[contents..first].iter().any(|e| matches!(e, Event::Flush)));
}

#[test]
fn seed_1() {
    busy_day(0x9E37_79B9);
}

#[test]
fn seed_2() {
    busy_day(0xDEAD_BEEF_CAFE);
}

#[test]
fn seed_3() {
    busy_day(42);
}

#[test]
fn seed_4() {
    busy_day(0x7F6E_5D4C_3B24);
}
