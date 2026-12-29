#![cfg(unix)]
//! The file server behind the Finder disk, spoken to over the wire the way a
//! system NFS client does.

mod common;
use common::*;
use ntfs_core::*;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::Duration;

const NOENT: u32 = 2;
const IO: u32 = 5;
const ACCES: u32 = 13;
const EXIST: u32 = 17;
const INVAL: u32 = 22;
const NOTEMPTY: u32 = 66;
const STALE: u32 = 70;
const BADHANDLE: u32 = 10001;
const UNSTABLE: u32 = 0;
const FILE_SYNC: u32 = 2;

type Handle = Vec<u8>;

struct Answer(Vec<u8>, usize);
impl Answer {
    fn u32(&mut self) -> u32 {
        self.1 += 4;
        u32::from_be_bytes(self.0[self.1 - 4..self.1].try_into().unwrap())
    }
    fn u64(&mut self) -> u64 {
        (self.u32() as u64) << 32 | self.u32() as u64
    }
    fn bytes(&mut self) -> Vec<u8> {
        let n = self.u32() as usize;
        let out = self.0[self.1..self.1 + n].to_vec();
        self.1 += n.div_ceil(4) * 4;
        out
    }
    fn attrs(&mut self) -> Attrs {
        let (kind, mode) = (self.u32(), self.u32());
        self.1 += 12;
        let size = self.u64();
        self.1 += 8 + 8 + 8;
        let id = self.u64();
        self.1 += 8;
        let mtime = (self.u32(), self.u32());
        self.1 += 8;
        Attrs { dir: kind == 2, mode, size, id, mtime }
    }
    fn some_attrs(&mut self) -> Option<Attrs> {
        (self.u32() == 1).then(|| self.attrs())
    }
    fn wcc(&mut self) {
        assert_eq!(self.u32(), 1);
        self.1 += 24;
        self.some_attrs().unwrap();
    }
    fn end(&self) {
        assert_eq!(self.1, self.0.len(), "unread bytes in the reply");
    }
}

#[derive(Debug, Clone, Copy)]
struct Attrs {
    dir: bool,
    mode: u32,
    size: u64,
    id: u64,
    mtime: (u32, u32),
}

fn opaque(b: &[u8]) -> Vec<u8> {
    let mut out = (b.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(b);
    out.resize(out.len().div_ceil(4) * 4, 0);
    out
}

fn num(n: u32) -> Vec<u8> {
    n.to_be_bytes().to_vec()
}

struct Client {
    stream: TcpStream,
    xid: u32,
    uid: u32,
}

impl Client {
    fn connect(s: &Server) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", s.port())).unwrap();
        stream.set_nodelay(true).unwrap(); // two small writes per request
        Self { stream, xid: 100, uid: unsafe { libc::getuid() } }
    }

    fn send(&mut self, program: u32, proc: u32, args: &[Vec<u8>]) -> Answer {
        let xid = self.post(program, proc, args);
        let mut a = self.receive();
        assert_eq!([a.u32(), a.u32(), a.u32(), a.u32(), a.u32(), a.u32()], [xid, 1, 0, 0, 0, 0]);
        a
    }

    /// Without waiting for the reply.
    fn post(&mut self, program: u32, proc: u32, args: &[Vec<u8>]) -> u32 {
        self.xid += 1;
        let auth = [num(0), opaque(b"mac"), num(self.uid), num(0), num(0)].concat();
        let head = [self.xid, 0, 2, program, 3, proc, 1].map(num).concat();
        let call = [head, opaque(&auth), num(0), num(0), args.concat()].concat();
        // two fragments, as TCP clients may do
        let (a, b) = call.split_at(20);
        self.stream.write_all(&[num(20), a.to_vec()].concat()).unwrap();
        self.stream.write_all(&[num(b.len() as u32 | 1 << 31), b.to_vec()].concat()).unwrap();
        self.xid
    }

    fn receive(&mut self) -> Answer {
        let mut head = [0; 4];
        self.stream.read_exact(&mut head).unwrap();
        let mut reply = vec![0; (u32::from_be_bytes(head) & 0x7fff_ffff) as usize];
        self.stream.read_exact(&mut reply).unwrap();
        Answer(reply, 0)
    }

    fn nfs(&mut self, proc: u32, args: &[Vec<u8>]) -> std::result::Result<Answer, u32> {
        let mut a = self.send(100_003, proc, args);
        match a.u32() {
            0 => Ok(a),
            code => {
                // An error reply still has its (empty) attribute fields.
                while a.1 < a.0.len() {
                    assert_eq!(a.u32(), 0);
                }
                Err(code)
            }
        }
    }

    fn mount(&mut self) -> std::result::Result<Handle, u32> {
        let mut a = self.send(100_005, 1, &[opaque(b"/")]);
        match a.u32() {
            0 => Ok(a.bytes()),
            e => Err(e),
        }
    }

    fn getattr(&mut self, h: &Handle) -> std::result::Result<Attrs, u32> {
        let mut a = self.nfs(1, &[opaque(h)])?;
        let out = a.attrs();
        a.end();
        Ok(out)
    }

    fn lookup(&mut self, dir: &Handle, name: &str) -> std::result::Result<Handle, u32> {
        let mut a = self.nfs(3, &[opaque(dir), opaque(name.as_bytes())])?;
        let h = a.bytes();
        a.some_attrs().unwrap();
        a.some_attrs().unwrap();
        a.end();
        Ok(h)
    }

    fn made(mut a: Answer) -> Handle {
        assert_eq!(a.u32(), 1);
        let h = a.bytes();
        a.some_attrs().unwrap();
        a.wcc();
        a.end();
        h
    }

    fn create(&mut self, dir: &Handle, name: &str) -> std::result::Result<Handle, u32> {
        let none = [num(0), num(0), num(0), num(0), num(0), num(0)].concat();
        self.nfs(8, &[opaque(dir), opaque(name.as_bytes()), num(1), none]).map(Self::made)
    }

    fn create_exclusive(&mut self, dir: &Handle, name: &str, id: u32) -> std::result::Result<Handle, u32> {
        self.nfs(8, &[opaque(dir), opaque(name.as_bytes()), num(2), num(id), num(0)]).map(Self::made)
    }

    fn mkdir(&mut self, dir: &Handle, name: &str) -> std::result::Result<Handle, u32> {
        let mode = [num(1), num(0o755), num(0), num(0), num(0), num(0), num(0)].concat();
        self.nfs(9, &[opaque(dir), opaque(name.as_bytes()), mode]).map(Self::made)
    }

    fn write(&mut self, h: &Handle, offset: u64, data: &[u8]) -> std::result::Result<(), u32> {
        let (stable, _) = self.write_as(h, offset, data, UNSTABLE)?;
        assert_eq!(stable, UNSTABLE, "it is only in memory");
        Ok(())
    }

    /// How safe it is said to be, and the verifier.
    fn write_as(&mut self, h: &Handle, offset: u64, data: &[u8], stable: u32)
        -> std::result::Result<(u32, u64), u32> {
        let (at, len) = (offset.to_be_bytes().to_vec(), num(data.len() as u32));
        let mut a = self.nfs(7, &[opaque(h), at, len, num(stable), opaque(data)])?;
        a.wcc();
        assert_eq!(a.u32(), data.len() as u32);
        let out = (a.u32(), a.u64());
        a.end();
        Ok(out)
    }

    fn commit(&mut self, h: &Handle) -> std::result::Result<u64, u32> {
        let mut a = self.nfs(21, &[opaque(h), vec![0; 12]])?;
        a.wcc();
        let verifier = a.u64();
        a.end();
        Ok(verifier)
    }

    fn read(&mut self, h: &Handle, offset: u64, len: u32) -> std::result::Result<(Vec<u8>, bool), u32> {
        let mut a = self.nfs(6, &[opaque(h), offset.to_be_bytes().to_vec(), num(len)])?;
        a.some_attrs().unwrap();
        let (count, eof) = (a.u32(), a.u32() == 1);
        let data = a.bytes();
        a.end();
        assert_eq!(count as usize, data.len());
        Ok((data, eof))
    }

    fn read_all(&mut self, h: &Handle) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let (data, eof) = self.read(h, out.len() as u64, 200_000).unwrap();
            out.extend(data);
            if eof {
                return out;
            }
        }
    }

    fn set(&mut self, h: &Handle, size: Option<u64>, mtime: Option<u32>) -> std::result::Result<(), u32> {
        let size = size.map_or(num(0), |n| [num(1), n.to_be_bytes().to_vec()].concat());
        let mtime = mtime.map_or(num(0), |t| [num(2), num(t), num(500)].concat());
        let sattr = [num(1), num(0o644), num(1), num(501), num(0), size, num(0), mtime].concat();
        let mut a = self.nfs(2, &[opaque(h), sattr, num(0)])?;
        a.wcc();
        a.end();
        Ok(())
    }

    fn remove(&mut self, dir: &Handle, name: &str, is_dir: bool) -> std::result::Result<(), u32> {
        let proc = if is_dir { 13 } else { 12 };
        self.nfs(proc, &[opaque(dir), opaque(name.as_bytes())]).map(|mut a| {
            a.wcc();
            a.end();
        })
    }

    fn rename(&mut self, a: &Handle, from: &str, b: &Handle, to: &str) -> std::result::Result<(), u32> {
        let args = [opaque(a), opaque(from.as_bytes()), opaque(b), opaque(to.as_bytes())];
        self.nfs(14, &args).map(|mut a| {
            a.wcc();
            a.wcc();
            a.end();
        })
    }

    /// One page of READDIR or READDIRPLUS: names, last cookie, end reached.
    fn page(&mut self, dir: &Handle, cookie: u64, max: u32, plus: bool) -> (Vec<String>, u64, bool) {
        let mut args = vec![opaque(dir), cookie.to_be_bytes().to_vec(), vec![0; 8]];
        args.extend(plus.then(|| num(max)));
        args.push(num(max));
        let mut a = self.nfs(if plus { 17 } else { 16 }, &args).unwrap();
        a.some_attrs().unwrap();
        a.u64();
        let (mut names, mut last) = (Vec::new(), cookie);
        while a.u32() == 1 {
            let id = a.u64();
            names.push(String::from_utf8(a.bytes()).unwrap());
            last = a.u64();
            if plus {
                assert_eq!(a.some_attrs().unwrap().id, id);
                assert_eq!(a.u32(), 1);
                a.bytes();
            }
        }
        let end = a.u32() == 1;
        a.end();
        (names, last, end)
    }

    fn names(&mut self, dir: &Handle, plus: bool) -> Vec<String> {
        let (mut out, mut cookie) = (Vec::new(), 0);
        loop {
            let (names, last, end) = self.page(dir, cookie, 2000, plus);
            out.extend(names);
            cookie = last;
            if end {
                assert_eq!(out[..2], [".", ".."]);
                out.drain(..2);
                out.sort();
                return out;
            }
        }
    }
}

fn serve(fx: &Fixture) -> (Server, Client, Handle) {
    let f = OpenOptions::new().read(true).write(true).open(&fx.image).unwrap();
    let s = Server::start(RawVolume::open(f.into(), OpenMode::Auto).unwrap()).unwrap();
    let mut c = Client::connect(&s);
    let root = c.mount().unwrap();
    (s, c, root)
}

/// The same with a drive that can be made to fail.
fn serve_watched(fx: &Fixture, sector: Option<u32>) -> (Server, Client, Handle, Arc<Rig>) {
    let (v, drive) = fx.open_watched(sector);
    let s = Server::start(v).unwrap();
    let mut c = Client::connect(&s);
    let root = c.mount().unwrap();
    (s, c, root, drive)
}

#[test]
fn a_copied_file_arrives_whole() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let dir = c.mkdir(&root, "Fotos").unwrap();
    let data = pattern(3_500_000, 5);
    let f = c.create(&dir, "praia.jpg").unwrap();
    // blocks out of order, as a busy client sends them
    let mut blocks: Vec<_> = data.chunks(300_000).enumerate().collect();
    blocks.swap(1, 4);
    blocks.reverse();
    for (i, b) in blocks {
        c.write(&f, i as u64 * 300_000, b).unwrap();
    }
    c.set(&f, None, Some(1_700_000_000)).unwrap();
    let a = c.getattr(&f).unwrap();
    assert_eq!((a.size, a.mtime, a.mode, a.dir), (3_500_000, (1_700_000_000, 500), 0o700, false));
    assert!(c.read_all(&f) == data);
    s.stop().unwrap();
    fx.verify();
    let mut v = fx.open();
    assert!(content(&mut *v, "/Fotos/praia.jpg") == data);
    assert_eq!(v.stat("/Fotos/praia.jpg").unwrap().modified_ms, 1_700_000_000_000);
}

#[test]
fn writing_after_setting_the_date_updates_it() {
    let fx = Fixture::new();
    let (_s, mut c, root) = serve(&fx);
    let f = c.create(&root, "a").unwrap();
    c.set(&f, None, Some(1_000_000_000)).unwrap();
    c.write(&f, 0, b"x").unwrap();
    assert!(c.getattr(&f).unwrap().mtime.0 > 1_700_000_000);
    drop(_s);
    assert!(fx.open().stat("/a").unwrap().modified_ms > 1_700_000_000_000);
}

#[test]
fn renaming_replaces_like_a_mac_expects() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let (old, new) = (c.create(&root, "texto.txt").unwrap(), c.create(&root, ".tmp1").unwrap());
    c.write(&old, 0, b"antigo").unwrap();
    c.write(&new, 0, b"novo").unwrap();
    c.rename(&root, ".tmp1", &root, "texto.txt").unwrap();
    let f = c.lookup(&root, "TEXTO.TXT").unwrap();
    assert_eq!(c.read_all(&f), b"novo");
    assert_eq!(c.getattr(&old).unwrap_err(), STALE);
    // only the case changes
    c.rename(&root, "texto.txt", &root, "Texto.txt").unwrap();
    assert_eq!(c.names(&root, true), ["Texto.txt"]);

    let (a, b) = (c.mkdir(&root, "a").unwrap(), c.mkdir(&root, "b").unwrap());
    let inner = c.mkdir(&a, "dentro").unwrap();
    assert_eq!(c.rename(&root, "a", &inner, "a").unwrap_err(), INVAL);
    assert_eq!(c.rename(&root, "Texto.txt", &root, "a").unwrap_err(), EXIST);
    assert_eq!(c.rename(&root, "b", &root, "a").unwrap_err(), NOTEMPTY);
    c.rename(&root, "a", &root, "b").unwrap(); // b was empty
    assert_eq!(c.getattr(&b).unwrap_err(), STALE);
    assert_eq!(c.lookup(&inner, "..").unwrap(), a);
    s.stop().unwrap();
    fx.verify();
    let mut v = fx.open();
    // a saved document must not stay hidden like its temporary file
    let l = v.list("/").unwrap();
    assert_eq!(names(&mut *v, "/"), ["Texto.txt", "b"]);
    assert!(l.iter().all(|e| !e.hidden));
}

#[test]
fn deleting_and_reused_records() {
    let fx = Fixture::new();
    let (_s, mut c, root) = serve(&fx);
    let d = c.mkdir(&root, "d").unwrap();
    let f = c.create(&d, "f").unwrap();
    assert_eq!(c.remove(&root, "d", true).unwrap_err(), NOTEMPTY);
    assert_eq!(c.remove(&d, "f", true).unwrap_err(), 20);
    c.remove(&d, "f", false).unwrap();
    assert_eq!(c.remove(&d, "f", false).unwrap_err(), NOENT);
    for i in 0..20 {
        c.create(&d, &format!("n{i}")).unwrap(); // takes over the record of f
    }
    assert_eq!(c.write(&f, 0, b"x").unwrap_err(), STALE);
    assert_eq!(c.read(&f, 0, 10).unwrap_err(), STALE);
}

#[test]
fn a_big_folder_can_be_listed_and_emptied_while_listing() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let d = c.mkdir(&root, "muitos").unwrap();
    let mut expected: Vec<String> = (0..700).map(|i| format!("arquivo número {i}.txt")).collect();
    for n in &expected {
        c.create(&d, n).unwrap();
    }
    expected.sort();
    assert_eq!(c.names(&d, true), expected);
    assert_eq!(c.names(&d, false), expected);
    // what rm -r does
    let mut cookie = 0;
    loop {
        let (names, last, end) = c.page(&d, cookie, 4000, true);
        for n in names.iter().filter(|n| *n != "." && *n != "..") {
            c.remove(&d, n, false).unwrap();
        }
        if end {
            break;
        }
        cookie = last;
    }
    c.remove(&root, "muitos", true).unwrap();
    s.stop().unwrap();
    fx.verify();
}

#[test]
fn names_a_mac_allows_and_windows_does_not() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    // decomposed, as many Mac programs write it
    c.create(&root, "Relato\u{301}rio 12:30?.txt").unwrap();
    c.create(&root, ".DS_Store").unwrap();
    assert_eq!(c.names(&root, true), [".DS_Store", "Relatório 12:30?.txt"]);
    c.lookup(&root, "Relato\u{301}rio 12:30?.txt").unwrap();
    assert_eq!(c.create(&root, "Relatório 12:30?.txt").unwrap_err(), EXIST);
    assert_eq!(c.create(&root, "CON").unwrap_err(), INVAL);
    assert_eq!(c.lookup(&root, "$MFT").unwrap_err(), NOENT);
    s.stop().unwrap();
    let mut v = fx.open();
    let l = v.list("/").unwrap();
    assert!(l.iter().find(|e| e.name == ".DS_Store").unwrap().hidden);
    assert!(l.iter().all(|e| !e.name.contains([':', '?'])));
}

#[test]
fn strangers_are_kept_out() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let f = c.create(&root, "a").unwrap();
    s.seal();
    let mut other = Client::connect(&s);
    assert_eq!(other.mount().unwrap_err(), ACCES);
    let mut guess = f.clone();
    guess[3] ^= 1;
    assert_eq!(other.getattr(&guess).unwrap_err(), BADHANDLE);
    other.uid = 4242;
    assert_eq!(other.read(&f, 0, 1).unwrap_err(), ACCES);
    // nonsense closes that connection and nothing else
    let mut bad = TcpStream::connect(("127.0.0.1", s.port())).unwrap();
    bad.write_all(&[0xff; 64]).unwrap();
    let _ = bad.read(&mut [0; 8]);
    c.getattr(&f).unwrap();
}

#[test]
fn exclusive_creation_can_be_repeated_by_its_author_only() {
    let fx = Fixture::new();
    let (_s, mut c, root) = serve(&fx);
    let f = c.create_exclusive(&root, "a", 7).unwrap();
    assert_eq!(c.create_exclusive(&root, "a", 7).unwrap(), f);
    assert_eq!(c.create_exclusive(&root, "a", 8).unwrap_err(), EXIST);
}

#[test]
fn a_damaged_volume_is_served_read_only() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let a = c.create(&root, "a").unwrap();
    c.commit(&a).unwrap();
    // Copy the disk half way through a change: the dirty mark must be there.
    let pulled = fx.dir.path().join("pulled.img");
    std::fs::copy(&fx.image, &pulled).unwrap();
    std::thread::sleep(Duration::from_millis(1800));
    let calm = fx.dir.path().join("calm.img");
    std::fs::copy(&fx.image, &calm).unwrap();
    drop(s);
    let open = |p| {
        let f = OpenOptions::new().read(true).write(true).open(p).unwrap();
        RawVolume::open(f.into(), OpenMode::Auto).unwrap()
    };
    assert!(!open(&calm).info().unwrap().read_only, "clean again after a quiet second");
    let mut v = open(&pulled);
    assert_eq!(v.info().unwrap().read_only_reason, Some("unclean"));
    let s = Server::start(v).unwrap();
    let mut c = Client::connect(&s);
    let root = c.mount().unwrap();
    assert_eq!(c.create(&root, "b").unwrap_err(), 30);
    assert_eq!(c.names(&root, true), ["a"]);
}

/// Random edits in place against a model.
#[test]
fn random_edits() {
    let fx = Fixture::new();
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut below = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let mut model: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for round in 0..4 {
        let (s, mut c, root) = serve(&fx);
        for (name, data) in &model {
            let f = c.lookup(&root, name).unwrap();
            assert!(c.read_all(&f) == *data, "{name} in round {round}");
        }
        for step in 0..500u32 {
            let name = format!("f{}", below(12));
            match below(10) {
                0 if model.remove(&name).is_some() => c.remove(&root, &name, false).unwrap(),
                1 if model.contains_key(&name) => {
                    let to = format!("f{}", below(12));
                    c.rename(&root, &name, &root, &to).unwrap();
                    let d = model.remove(&name).unwrap();
                    model.insert(to, d);
                }
                n => {
                    let f = match model.get(&name) {
                        Some(_) => c.lookup(&root, &name).unwrap(),
                        None => c.create(&root, &name).unwrap(),
                    };
                    let d = model.entry(name).or_default();
                    if n < 4 {
                        let size = below(400_000);
                        c.set(&f, Some(size), None).unwrap();
                        d.resize(size as usize, 0);
                    } else {
                        let max = [300, 5000, 150_000][below(3) as usize];
                        let (at, len) = (below(500_000) as usize, 1 + below(max) as usize);
                        let data = pattern(len, step + 1);
                        c.write(&f, at as u64, &data).unwrap();
                        d.resize(d.len().max(at + len), 0);
                        d[at..at + len].copy_from_slice(&data);
                    }
                    assert_eq!(c.getattr(&f).unwrap().size, d.len() as u64);
                }
            }
        }
        s.stop().unwrap();
        fx.verify();
    }
}

/// macOS takes the disk away from a server that says nothing for too long.
#[test]
fn a_drive_that_stops_for_a_while_loses_nothing() {
    const LATER: u32 = 10008;
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let f = c.create(&root, "a.bin").unwrap();
    let data = pattern(200_000, 3);
    let stalled = s.stall();
    // Someone who only asks is told to come back, and so is the next one.
    for _ in 0..2 {
        let start = std::time::Instant::now();
        assert_eq!(c.write(&f, 0, &data).unwrap_err(), LATER);
        assert!(start.elapsed() < Duration::from_secs(8));
    }
    assert_eq!(s.info().unwrap().label, "Viagem");
    assert!(s.is_connected());
    drop(stalled);
    c.write(&f, 0, &data).unwrap();
    assert!(c.read_all(&f) == data);

    // A change put off while it was running happens once, and the second
    // request gets its result.
    let stalled = s.stall();
    assert_eq!(c.remove(&root, "a.bin", false).unwrap_err(), LATER);
    drop(stalled);
    c.remove(&root, "a.bin", false).unwrap();
    assert_eq!(c.remove(&root, "a.bin", false).unwrap_err(), NOENT);
    s.stop().unwrap();
    fx.verify();
}

/// macOS sends many writes without waiting. Those that continue each other are
/// joined, and each still gets its own answer.
#[test]
fn writes_sent_ahead_all_arrive() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let files = [c.create(&root, "a").unwrap(), c.create(&root, "b").unwrap()];
    let data = [pattern(3_000_000, 1), pattern(3_000_000, 2)];
    const BLOCK: usize = 50_001;
    let mut sent = BTreeMap::new();
    // Holding the drive lets them pile up.
    let stalled = s.stall();
    for i in 0..61 {
        let block = if i % 7 == 3 { i + 1 } else if i % 7 == 4 { i - 1 } else { i };
        for f in 0..2 {
            let at = block * BLOCK;
            let Some(part) = data[f].get(at..(at + BLOCK).min(3_000_000)) else { continue };
            let offset = (at as u64).to_be_bytes().to_vec();
            let args = [opaque(&files[f]), offset, num(part.len() as u32), num(0), opaque(part)];
            sent.insert(c.post(100_003, 7, &args), part.len() as u32);
        }
    }
    drop(stalled);
    let mut sizes = Vec::new();
    while !sent.is_empty() {
        let mut a = c.receive();
        let xid = a.u32();
        a.1 += 20;
        assert_eq!(a.u32(), 0);
        assert_eq!(a.u32(), 1);
        let before = a.u64();
        a.1 += 16;
        sizes.push((before, a.some_attrs().unwrap().size));
        assert_eq!(Some(a.u32()), sent.remove(&xid));
        a.1 += 12;
        a.end();
    }
    assert!(sizes.iter().all(|s| s.0 <= s.1));
    for f in 0..2 {
        assert!(c.read_all(&files[f]) == data[f]);
    }
    s.stop().unwrap();
    fx.verify();
}

/// Of two writes that are joined, one has to be on the drive when it is
/// answered. Then both have to, and both are told so.
#[test]
fn joined_writes_are_as_safe_as_the_safest() {
    const LEN: usize = 100_000;
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    for (seed, modes) in [(1, [UNSTABLE, FILE_SYNC]), (3, [FILE_SYNC, UNSTABLE])] {
        let data = pattern(2 * LEN, seed);
        // They are joined if both arrive before the server looks at the first,
        // which can take longer on a busy computer.
        let joined = [50, 200, 800, 2000].iter().any(|&pause| {
            let f = c.create(&root, &format!("{seed} {pause}")).unwrap();
            let stalled = s.stall();
            let mut sent = vec![c.post(100_003, 1, &[opaque(&f)])]; // keeps it busy
            for (part, mode) in data.chunks(LEN).zip(modes) {
                let offset = if sent.len() == 1 { 0 } else { LEN as u64 };
                let offset = offset.to_be_bytes().to_vec();
                let args = [opaque(&f), offset, num(LEN as u32), num(mode), opaque(part)];
                sent.push(c.post(100_003, 7, &args));
            }
            std::thread::sleep(Duration::from_millis(pause));
            drop(stalled);
            let mut replies = sent.iter().map(|xid| {
                let mut a = c.receive();
                assert_eq!(a.u32(), *xid);
                a.1 += 20;
                assert_eq!(a.u32(), 0);
                a
            });
            replies.next();
            let said: Vec<u32> = replies
                .map(|mut a| {
                    a.wcc();
                    assert_eq!(a.u32(), LEN as u32);
                    a.u32()
                })
                .collect();
            assert!(modes.iter().zip(&said).all(|(asked, said)| said >= asked), "{modes:?}: {said:?}");
            said == [FILE_SYNC; 2]
        });
        assert!(joined, "{modes:?}");
        fx.place_of(&data);
    }
    s.stop().unwrap();
}

/// In 0.2.3 it was asked again every 250 ms while the copy went on.
#[test]
fn a_refused_flush_stops_the_copy() {
    let fx = Fixture::new();
    let (s, mut c, root, drive) = serve_watched(&fx, None);
    let f = c.create(&root, "a.bin").unwrap();
    drive.refuse_flush.store(true, SeqCst);
    let block = pattern(100_000, 1);
    let start = std::time::Instant::now();
    // keeps writing, so the save comes from the five second limit
    let refused = (0..).find_map(|i| {
        assert!(start.elapsed() < Duration::from_secs(8), "the copy went on");
        std::thread::sleep(Duration::from_millis(50));
        c.write(&f, i % 100 * 100_000, &block).err()
    });
    assert_eq!(refused, Some(IO));
    assert_eq!(drive.refused().len(), 1);
    let asked = drive.total();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(c.read(&f, 0, 10).unwrap_err(), IO);
    assert!(!s.is_connected());
    // told every time, by stopping too
    assert_eq!(s.failure().unwrap().code, "unsaved");
    assert_eq!(s.stop().unwrap_err().code, "unsaved");
    assert_eq!(s.stop().unwrap_err().code, "unsaved");
    assert_eq!(drive.total(), asked);
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
}

/// One bad spot in the way of a save: the drive is still there, but asking it
/// four times a second would not help it.
#[test]
fn a_failed_save_is_not_repeated_at_once() {
    let fx = Fixture::new();
    // On such a drive a file record is part of a sector, so it is read first.
    let (s, mut c, root, drive) = serve_watched(&fx, Some(4096));
    let a = c.create(&root, "a").unwrap();
    c.commit(&a).unwrap(); // or it would still be known
    let mft = fx.mft();
    *drive.bad.lock().unwrap() = Some(mft..mft + 4096);
    s.forget_cache();
    std::thread::sleep(Duration::from_millis(5500));
    let tries = drive.refused();
    let saves = 1 + tries.windows(2).filter(|w| w[1] - w[0] > Duration::from_millis(100)).count();
    assert!(!tries.is_empty() && saves == 1, "{saves} saves, {} reads", tries.len());
    assert!(s.is_connected());
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
    *drive.bad.lock().unwrap() = None;
    s.stop().unwrap();
    assert!(!fx.reopened().read_only);
    assert_eq!(names(&mut *fx.open(), "/"), ["a"]);
}

fn on_drive(fx: &Fixture, data: &[u8]) -> bool {
    std::fs::read(&fx.image).unwrap().windows(data.len()).step_by(512).any(|w| w == data)
}

/// In 0.2.3 every write was called safe, whatever the drive had made of it.
#[test]
fn writes_are_only_called_safe_when_they_are() {
    let fx = Fixture::new();
    let (s, mut c, root) = serve(&fx);
    let f = c.create(&root, "a").unwrap();
    let data = [pattern(8192, 1), pattern(8192, 2), pattern(8192, 3)];
    let (stable, verifier) = c.write_as(&f, 0, &data[0], UNSTABLE).unwrap();
    assert_eq!(stable, UNSTABLE);
    assert!(!on_drive(&fx, &data[0]));
    assert_eq!(c.commit(&f).unwrap(), verifier);
    assert!(on_drive(&fx, &data[0]));
    // who asks for more gets more
    for (i, how) in [(1, 1), (2, FILE_SYNC)] {
        let (stable, same) = c.write_as(&f, i * 8192, &data[i as usize], how).unwrap();
        assert_eq!((stable, same), (FILE_SYNC, verifier));
        assert!(on_drive(&fx, &data[i as usize]));
    }
    s.stop().unwrap();
    // Another server knows nothing of what this one held, and says so.
    let (_s, mut c, root) = serve(&fx);
    let f = c.lookup(&root, "a").unwrap();
    assert!(c.read_all(&f) == data.concat());
    assert_ne!(c.commit(&f).unwrap(), verifier);
}

/// Accepted long ago, refused now: whoever asks whether it is safe has to
/// learn of it.
#[test]
fn a_refused_write_is_reported_by_the_commit() {
    let fx = Fixture::new();
    let (s, mut c, root, drive) = serve_watched(&fx, None);
    let f = c.create(&root, "a.bin").unwrap();
    c.commit(&f).unwrap();
    drive.refuse_writes.store(true, SeqCst);
    c.write(&f, 0, &pattern(100_000, 1)).unwrap();
    assert_eq!(c.commit(&f).unwrap_err(), IO);
    assert_eq!(drive.refused().len(), 3);
    // It would work again. What is missing stays missing.
    drive.refuse_writes.store(false, SeqCst);
    let asked = drive.total();
    assert_eq!(c.commit(&f).unwrap_err(), IO);
    assert_eq!(c.write(&f, 0, b"x").unwrap_err(), IO);
    assert_eq!(s.stop().unwrap_err().code, "unsaved");
    assert_eq!(drive.total(), asked);
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
}

/// The same without anybody asking: the next request fails, whatever it is.
#[test]
fn a_refused_write_is_reported_without_a_commit() {
    let fx = Fixture::new();
    let (s, mut c, root, drive) = serve_watched(&fx, None);
    let f = c.create(&root, "a.bin").unwrap();
    c.write(&f, 0, &pattern(100_000, 1)).unwrap();
    drive.refuse_writes.store(true, SeqCst);
    std::thread::sleep(Duration::from_millis(1800));
    assert_eq!(c.getattr(&root).unwrap_err(), IO);
    assert_eq!(drive.refused().len(), 3);
    assert_eq!(s.failure().unwrap().code, "unsaved");
    assert_eq!(s.stop().unwrap_err().code, "unsaved");
}

/// macOS does not say that it unmounts, it only hangs up. Finder shows the
/// drive as ejected then, so what is held cannot wait for the quiet second.
#[cfg(target_os = "macos")]
#[test]
fn hanging_up_saves_at_once() {
    let fx = Fixture::new();
    let (_s, mut c, root, drive) = serve_watched(&fx, None);
    // no waiting for the real disk, which may be busy with other tests
    *drive.flush_errno.lock().unwrap() = libc::ENOTSUP;
    drive.refuse_flush.store(true, SeqCst);
    c.create(&root, "a").unwrap();
    let changed = std::time::Instant::now();
    assert_eq!(fx.reopened().read_only_reason, Some("unclean"));
    drop(c);
    while fx.reopened().read_only {
        assert!(changed.elapsed() < Duration::from_millis(900), "left to the timer");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(names(&mut *fx.open(), "/"), ["a"]);
}
