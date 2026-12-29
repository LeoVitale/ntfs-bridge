//! Serves an open volume to this computer's own NFS client, which is how it
//! becomes a writable disk in Finder without a kernel extension.
//!
//! NFS version 3 (RFC 1813), only the parts a local mount uses. It listens on
//! the loopback address, accepts mounts only until [`Server::seal`], and every
//! file handle carries a random token, so other programs cannot walk in.

use crate::log::log;
use crate::{Error, Kind, Node, RawVolume, Ref, Result, Ticks, VolumeInfo};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Largest read or write in one request that we accept.
pub const MAX_IO: u32 = 1 << 20;
/// What the mount asks for. macOS sends up to 128 writes ahead, and on a
/// connection to itself they all sit in the network memory of the kernel. With
/// larger ones a long copy uses that up, and then everything on the network
/// waits, this server's replies included.
#[cfg(target_os = "macos")]
pub const MOUNT_IO: u32 = 128 << 10;
const MAX_RECORD: usize = MAX_IO as usize + 4096;
const MAX_REPLY_LISTING: usize = 256 * 1024;

/// The volume is marked clean again after this long without changes, and
/// flushed at least this often during a long copy.
const QUIET: Duration = Duration::from_secs(1);
const FLUSH_EVERY: Duration = Duration::from_secs(5);
/// After a failed save the next try waits, twice as long each time up to this.
/// Asking a failing drive again and again only makes it worse.
const MAX_PAUSE: Duration = Duration::from_secs(60);

/// macOS declares a server that says nothing for 5 seconds "interrupted", and
/// soon after takes the disk away in the middle of a copy. So when a drive
/// stops for a while, somebody is told to try again later this often.
const PATIENCE: Duration = Duration::from_secs(3);
/// How long the result of a request answered with "later" is kept. macOS asks
/// again after at most 30 seconds.
const KEEP_LATE: Duration = Duration::from_secs(45);
/// Requests waiting for the drive. The connection is not read beyond this.
const MAX_WAITING: usize = 256;

const NFS: u32 = 100_003;
const MOUNT: u32 = 100_005;

mod status {
    pub const OK: u32 = 0;
    pub const PERM: u32 = 1;
    pub const NOENT: u32 = 2;
    pub const IO: u32 = 5;
    pub const NXIO: u32 = 6;
    pub const ACCES: u32 = 13;
    pub const EXIST: u32 = 17;
    pub const NOTDIR: u32 = 20;
    pub const ISDIR: u32 = 21;
    pub const INVAL: u32 = 22;
    pub const FBIG: u32 = 27;
    pub const NOSPC: u32 = 28;
    pub const ROFS: u32 = 30;
    pub const NAMETOOLONG: u32 = 63;
    pub const NOTEMPTY: u32 = 66;
    pub const STALE: u32 = 70;
    pub const BADHANDLE: u32 = 10001;
    pub const NOTSUPP: u32 = 10004;
    pub const TOOSMALL: u32 = 10005;
    pub const LATER: u32 = 10008;
}

/// A status other than OK.
struct Fail(u32);

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        let code = match e.code {
            "not_found" => status::NOENT,
            "exists" => status::EXIST,
            "denied" | "special_file" => status::ACCES,
            "no_space" => status::NOSPC,
            "not_empty" => status::NOTEMPTY,
            "read_only" => status::ROFS,
            "bad_name" | "into_itself" => status::INVAL,
            "wrong_kind" => status::NOTDIR,
            "stale" => status::STALE,
            "too_large" => status::FBIG,
            "disconnected" => status::NXIO,
            // "unsaved" too
            _ => status::IO,
        };
        if matches!(code, status::IO | status::NXIO) {
            log(format_args!("the drive refused something: {} {}", e.code, e.detail));
        }
        Fail(code)
    }
}

/// None while someone else has it.
fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

type Reply<T = ()> = std::result::Result<T, Fail>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// Wire format (XDR)

struct Input<'a>(&'a [u8]);

/// The request ends too early or makes no sense.
struct Garbage;

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> std::result::Result<&'a [u8], Garbage> {
        if n > self.0.len() {
            return Err(Garbage);
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn u32(&mut self) -> std::result::Result<u32, Garbage> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> std::result::Result<u64, Garbage> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn opaque(&mut self) -> std::result::Result<&'a [u8], Garbage> {
        let n = self.u32()? as usize;
        let data = self.take(n)?;
        self.take(n.wrapping_neg() % 4)?;
        Ok(data)
    }
    fn option<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> std::result::Result<T, Garbage>,
    ) -> std::result::Result<Option<T>, Garbage> {
        Ok(if self.u32()? != 0 { Some(f(self)?) } else { None })
    }
}

#[derive(Default)]
struct Output(Vec<u8>);

impl Output {
    fn u32(&mut self, n: u32) -> &mut Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn u64(&mut self, n: u64) -> &mut Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn opaque(&mut self, data: &[u8]) -> &mut Self {
        self.u32(data.len() as u32);
        self.0.extend_from_slice(data);
        self.0.resize(self.0.len() + data.len().wrapping_neg() % 4, 0);
        self
    }
}

/// Seconds between 1601 and 1970.
const EPOCH_DIFF: i64 = 11_644_473_600;

fn to_wire_time(t: Ticks) -> (u32, u32) {
    let secs = t.div_euclid(10_000_000) - EPOCH_DIFF;
    match u32::try_from(secs) {
        Ok(s) => (s, t.rem_euclid(10_000_000) as u32 * 100),
        Err(_) if secs < 0 => (0, 0),
        Err(_) => (u32::MAX, 0),
    }
}

fn from_wire_time(secs: u32, nanos: u32) -> Ticks {
    (secs as i64 + EPOCH_DIFF) * 10_000_000 + (nanos / 100) as i64
}

fn now() -> Ticks {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    from_wire_time(d.as_secs() as u32, d.subsec_nanos())
}

// ---------------------------------------------------------------------------
// Names

/// Characters a Mac allows and Windows does not, and the private code points
/// macOS itself stores for them on Windows disks and shares. A slash typed in
/// Finder arrives here as a colon.
const MAPPED: [(char, char); 8] = [
    ('"', '\u{f020}'),
    ('*', '\u{f021}'),
    (':', '\u{f022}'),
    ('<', '\u{f023}'),
    ('>', '\u{f024}'),
    ('?', '\u{f025}'),
    ('\\', '\u{f026}'),
    ('|', '\u{f027}'),
];
const LAST_SPACE: char = '\u{f028}';
const LAST_DOT: char = '\u{f029}';

fn to_disk_name(raw: &[u8]) -> Reply<String> {
    let name = std::str::from_utf8(raw).map_err(|_| Fail(status::INVAL))?;
    if name.is_empty() || name.contains(['/', '\0']) {
        return Err(Fail(status::INVAL));
    }
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '\u{1}'..='\u{1f}' => char::from_u32(0xf000 + c as u32).unwrap_or(c),
            _ => MAPPED.iter().find(|m| m.0 == c).map_or(c, |m| m.1),
        })
        .collect();
    let last = match out.chars().last() {
        Some(' ') => Some(LAST_SPACE),
        Some('.') if name != "." && name != ".." => Some(LAST_DOT),
        _ => None,
    };
    if let Some(c) = last {
        out.pop();
        out.push(c);
    }
    if out.encode_utf16().count() > 255 {
        return Err(Fail(status::NAMETOOLONG));
    }
    Ok(out)
}

fn to_mac_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '\u{f001}'..='\u{f01f}' => char::from_u32(c as u32 - 0xf000).unwrap_or(c),
            LAST_SPACE => ' ',
            LAST_DOT => '.',
            _ => MAPPED.iter().find(|m| m.1 == c).map_or(c, |m| m.0),
        })
        .collect()
}

/// Windows housekeeping in the root folder, which it hides from people too.
fn is_housekeeping(name: &str) -> bool {
    name.eq_ignore_ascii_case("System Volume Information")
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
}

// ---------------------------------------------------------------------------
// Server

struct Listed {
    cookie: u64,
    name: String,
    node: Ref,
}

struct State {
    /// None once stopped.
    vol: Option<RawVolume>,
    read_only: bool,
    root: Ref,
    /// Changes since the volume was last marked clean.
    changed: bool,
    last_change: Instant,
    last_flush: Instant,
    /// After a failed save: when, and how long to wait from then on.
    failed_save: Option<(Instant, Duration)>,
    /// Recent directory listings, dropped whenever a name changes.
    listings: VecDeque<(Ref, Arc<Vec<Listed>>)>,
    /// Exclusive creations, to recognise a repeated request.
    exclusive: VecDeque<(Ref, u64)>,
    /// Replies to requests that must not run twice.
    replies: VecDeque<((u32, u32), Vec<u8>)>,
}

type Peer = Arc<Mutex<TcpStream>>;

struct Job {
    call: Call,
    record: Vec<u8>,
    peer: Peer,
}

/// Several requests only if they are writes joined into one.
struct Running {
    since: Instant,
    senders: Vec<Sender>,
}

struct Sender {
    call: Call,
    peer: Peer,
    /// Already told to come back later.
    put_off: bool,
}

struct Work {
    waiting: VecDeque<Job>,
    running: Option<Running>,
    /// Outcomes of changes whose sender was put off while they ran, by
    /// procedure and arguments: doing them twice would fail or do harm.
    late: Vec<(Instant, Vec<u8>, Vec<u8>)>,
    /// When anyone last got a reply, or work last arrived at an idle server.
    last_sign: Instant,
}

struct Shared {
    state: Mutex<State>,
    /// What `info` says while the drive keeps `state` busy.
    last_info: Mutex<VolumeInfo>,
    /// Why the drive was given up on, or why it could not be closed properly.
    failure: Mutex<Option<Error>>,
    work: Mutex<Work>,
    work_changed: Condvar,
    token: [u8; 16],
    /// Another one means that writes not yet committed may be lost, so the
    /// client sends them again.
    verifier: u64,
    uid: u32,
    gid: u32,
    sealed: AtomicBool,
    stopping: AtomicBool,
    connections: Mutex<Vec<TcpStream>>,
}

pub struct Server {
    port: u16,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Server {
    /// Files appear as belonging to the user running this.
    pub fn start(mut vol: RawVolume) -> Result<Self> {
        use crate::Volume;
        let info = vol.info()?;
        let read_only = info.read_only;
        let (mut token, mut verifier) = ([0; 16], [0; 8]);
        let mut random = std::fs::File::open("/dev/urandom")?;
        random.read_exact(&mut token)?;
        random.read_exact(&mut verifier)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                root: vol.root(),
                vol: Some(vol),
                read_only,
                changed: false,
                last_change: Instant::now(),
                last_flush: Instant::now(),
                failed_save: None,
                listings: VecDeque::new(),
                exclusive: VecDeque::new(),
                replies: VecDeque::new(),
            }),
            last_info: Mutex::new(info),
            failure: Mutex::new(None),
            work: Mutex::new(Work {
                waiting: VecDeque::new(),
                running: None,
                late: Vec::new(),
                last_sign: Instant::now(),
            }),
            work_changed: Condvar::new(),
            token,
            verifier: u64::from_be_bytes(verifier),
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
            sealed: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            connections: Mutex::new(Vec::new()),
        });
        let (a, b, c, d) = (shared.clone(), shared.clone(), shared.clone(), shared.clone());
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        let threads = vec![
            thread("nfs-accept").spawn(move || accept(a, listener))?,
            thread("nfs-flush").spawn(move || flush_loop(b))?,
            thread("nfs-work").spawn(move || c.work_loop())?,
            thread("nfs-patience").spawn(move || d.patience_loop())?,
        ];
        Ok(Self { port, shared, threads })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Refuses further mounts. Called as soon as ours is in place.
    pub fn seal(&self) {
        self.shared.sealed.store(true, SeqCst);
    }

    /// False once the drive was found gone or was given up on.
    pub fn is_connected(&self) -> bool {
        self.failure().is_none()
            // Busy says nothing about being gone.
            && try_lock(&self.shared.state)
                .is_none_or(|s| s.vol.as_ref().is_some_and(|v| v.is_connected()))
    }

    /// What went wrong with the drive as a whole. Still known after `stop`.
    pub fn failure(&self) -> Option<Error> {
        lock(&self.shared.failure).clone()
    }

    pub fn info(&self) -> Result<VolumeInfo> {
        use crate::Volume;
        if let Some(mut state) = try_lock(&self.shared.state) {
            let Some(vol) = &mut state.vol else {
                return Err(Error::new("disconnected", "server stopped"));
            };
            *lock(&self.shared.last_info) = vol.info()?;
        }
        Ok(lock(&self.shared.last_info).clone())
    }

    /// The drive stops answering for as long as the result is kept.
    #[doc(hidden)]
    pub fn stall(&self) -> impl Sized + '_ {
        lock(&self.shared.state)
    }

    #[cfg(feature = "faults")]
    pub fn forget_cache(&self) {
        if let Some(v) = &mut lock(&self.shared.state).vol {
            v.forget_cache();
        }
    }

    /// Finishes pending changes and closes the volume. Unmount first. Safe to
    /// call twice: a failure is reported again.
    pub fn stop(&self) -> Result<()> {
        use crate::Volume;
        let (vol, marked) = self.finish();
        let closed = vol.map_or(Ok(()), |v| Box::new(v).close());
        let mut failure = lock(&self.shared.failure);
        for e in [closed.err(), marked.err()].into_iter().flatten() {
            if failure.as_ref().is_none_or(|f| f.code != "unsaved") {
                // Gone with nothing pending is harmless. After anything else
                // the last changes may be missing, whatever the library says.
                *failure = Some(match e.code {
                    "disconnected" => e,
                    _ => Error::new("unsaved", e.detail),
                });
            }
        }
        failure.clone().map_or(Ok(()), Err)
    }

    /// Stops serving and gives the volume back, still open.
    pub fn into_volume(self) -> Result<RawVolume> {
        let (vol, marked) = self.finish();
        marked?;
        vol.ok_or_else(|| Error::new("disconnected", "server stopped"))
    }

    fn finish(&self) -> (Option<RawVolume>, Result<()>) {
        let mut state = lock(&self.shared.state);
        let marked = state.save();
        let vol = state.vol.take();
        drop(state);
        if !self.shared.stopping.swap(true, SeqCst) {
            for c in lock(&self.shared.connections).drain(..) {
                let _ = c.shutdown(Shutdown::Both);
            }
            drop(lock(&self.shared.work));
            self.shared.work_changed.notify_all();
            // Wakes the thread waiting in accept().
            let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        }
        (vol, marked)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn accept(shared: Arc<Shared>, listener: TcpListener) {
    for stream in listener.incoming() {
        if shared.stopping.load(SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        let _ = stream.set_nodelay(true);
        let Ok(copy) = stream.try_clone() else { continue };
        {
            let mut open = lock(&shared.connections);
            open.retain(|c| c.peer_addr().is_ok());
            open.push(copy);
        }
        let shared = shared.clone();
        let _ = std::thread::Builder::new().name("nfs-client".into()).spawn(move || {
            let ended = serve(&shared, &stream);
            if !shared.stopping.load(SeqCst) {
                log(format_args!("macOS hung up: {ended:?}"));
                // All we hear of an eject in Finder, and the cable may be
                // pulled next. A failure is found again by `stop`.
                let mut state = lock(&shared.state);
                if let Err(e) = state.save() {
                    log(format_args!("saving the volume failed: {} {}", e.code, e.detail));
                }
                shared.note_loss(&state);
            }
            let _ = stream.shutdown(Shutdown::Both);
        });
    }
}

fn flush_loop(shared: Arc<Shared>) {
    while !shared.stopping.load(SeqCst) {
        std::thread::sleep(Duration::from_millis(250));
        let mut state = lock(&shared.state);
        let start = Instant::now();
        let result = state.flush_if_due();
        if let Err(e) = result {
            log(format_args!("saving the volume failed: {} {}", e.code, e.detail));
        }
        if start.elapsed() >= Duration::from_secs(1) {
            log(format_args!("saving the volume took {:?}", start.elapsed()));
        }
        shared.note_loss(&state);
    }
}

/// One connection: length-prefixed records in, replies out as they are ready.
fn serve(shared: &Shared, mut stream: &TcpStream) -> std::io::Result<()> {
    let peer = Arc::new(Mutex::new(stream.try_clone()?));
    loop {
        let mut record = Vec::new();
        loop {
            let mut head = [0; 4];
            stream.read_exact(&mut head)?;
            let head = u32::from_be_bytes(head);
            let len = (head & 0x7fff_ffff) as usize;
            let start = record.len();
            if start + len > MAX_RECORD {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            record.resize(start + len, 0);
            stream.read_exact(&mut record[start..])?;
            if head >> 31 == 1 {
                break;
            }
        }
        let Some(call) = Call::read(&record) else {
            return Err(std::io::ErrorKind::InvalidData.into());
        };
        shared.enqueue(Job { call, record, peer: peer.clone() });
    }
}

/// A broken connection shows in the thread that reads from it.
fn send(peer: &Peer, reply: &[u8]) {
    let mut framed = Vec::with_capacity(reply.len() + 4);
    framed.extend_from_slice(&(reply.len() as u32 | 1 << 31).to_be_bytes());
    framed.extend_from_slice(reply);
    let _ = lock(peer).write_all(&framed);
}

/// The header of a request.
#[derive(Clone, Copy)]
struct Call {
    xid: u32,
    program: u32,
    version: u32,
    proc: u32,
    uid: u32,
    /// Where the arguments start.
    args: usize,
}

impl Call {
    /// None if it is not a call at all.
    fn read(record: &[u8]) -> Option<Self> {
        let mut input = Input(record);
        let mut header = || {
            let xid = input.u32()?;
            let (kind, rpc) = (input.u32()?, input.u32()?);
            if kind != 0 || rpc != 2 {
                return Err(Garbage);
            }
            let (program, version, proc) = (input.u32()?, input.u32()?, input.u32()?);
            let flavor = input.u32()?;
            let credential = input.opaque()?;
            input.u32()?;
            input.opaque()?;
            let uid = if flavor == 1 { caller(credential)? } else { u32::MAX };
            Ok(Self { xid, program, version, proc, uid, args: record.len() - input.0.len() })
        };
        header().ok()
    }

    fn is_nfs(&self) -> bool {
        self.program == NFS && self.version == 3 && (1..=21).contains(&self.proc)
    }

    /// Changes that must not run twice.
    fn once(&self) -> bool {
        self.is_nfs() && matches!(self.proc, 2 | 8 | 9 | 12 | 13 | 14)
    }

    fn failure(&self, code: u32) -> Vec<u8> {
        // Every optional attribute that follows a failure: none.
        let empty = match self.proc {
            1 => 0,
            3..=6 | 16..=20 => 1,
            14 => 4,
            15 => 3,
            _ => 2,
        };
        let mut out = accepted(self.xid, 0);
        out.u32(code);
        for _ in 0..empty {
            out.u32(0);
        }
        out.0
    }
}

fn accepted(xid: u32, code: u32) -> Output {
    let mut out = Output::default();
    out.u32(xid).u32(1).u32(0).u32(0).u32(0).u32(code);
    out
}

/// The arguments of a WRITE.
struct Write3<'a> {
    handle: &'a [u8],
    offset: u64,
    /// 0: may be held back until a COMMIT.
    stable: u32,
    data: &'a [u8],
}

impl<'a> Write3<'a> {
    fn read(job: &'a Job) -> Option<Self> {
        if !job.call.is_nfs() || job.call.proc != 7 {
            return None;
        }
        let mut input = Input(&job.record[job.call.args..]);
        let mut read = || {
            let (handle, offset) = (input.opaque()?, input.u64()?);
            let (count, stable) = (input.u32()?, input.u32()?);
            let data = input.opaque()?.get(..count as usize).ok_or(Garbage)?;
            Ok::<_, Garbage>(Self { handle, offset, stable, data })
        };
        read().ok().filter(|w| !w.data.is_empty())
    }
}

impl Work {
    /// Takes the waiting writes that go on where this one ends. They were all
    /// sent without waiting for each other, so their order is ours to choose.
    fn continuations(&mut self, first: &Job) -> Vec<Job> {
        let mut out = Vec::new();
        let Some(w) = Write3::read(first) else { return out };
        let (handle, mut end) = (w.handle, w.offset.saturating_add(w.data.len() as u64));
        let mut room = (MAX_IO as usize).saturating_sub(w.data.len());
        while let Some((i, len)) = self.waiting.iter().enumerate().find_map(|(i, job)| {
            let w = Write3::read(job)?;
            let fits = w.handle == handle && w.offset == end && w.data.len() <= room;
            (fits && job.call.uid == first.call.uid).then_some((i, w.data.len()))
        }) {
            end += len as u64;
            room -= len;
            out.extend(self.waiting.remove(i));
        }
        out
    }
}

impl Shared {
    fn enqueue(&self, job: Job) {
        let mut work = lock(&self.work);
        while work.waiting.len() >= MAX_WAITING && !self.stopping.load(SeqCst) {
            work = self.work_changed.wait(work).unwrap_or_else(|p| p.into_inner());
        }
        if work.waiting.is_empty() && work.running.is_none() {
            work.last_sign = Instant::now();
        }
        work.waiting.push_back(job);
        self.work_changed.notify_all();
    }

    /// Runs the requests one after the other, as the volume needs.
    fn work_loop(&self) {
        loop {
            let mut work = lock(&self.work);
            let job = loop {
                if self.stopping.load(SeqCst) {
                    return;
                }
                if let Some(job) = work.waiting.pop_front() {
                    break job;
                }
                work = self.work_changed.wait(work).unwrap_or_else(|p| p.into_inner());
            };
            let call = job.call;
            let what = || [&[call.proc as u8], &job.record[call.args..]].concat();
            work.late.retain(|l| l.0.elapsed() < KEEP_LATE);
            let known = match work.late.is_empty() || !call.once() {
                true => None,
                false => work.late.iter().position(|l| l.1 == what()).map(|i| work.late.remove(i).2),
            };
            let more = work.continuations(&job);
            let since = Instant::now();
            let senders = std::iter::once(&job).chain(&more);
            work.running = Some(Running {
                since,
                senders: senders
                    .map(|j| Sender { call: j.call, peer: j.peer.clone(), put_off: false })
                    .collect(),
            });
            self.work_changed.notify_all();
            drop(work);

            let replies = match known {
                Some(mut reply) => {
                    reply[..4].copy_from_slice(&call.xid.to_be_bytes());
                    vec![reply]
                }
                None => self.joined(&job, &more).unwrap_or_else(|| {
                    std::iter::once(&job).chain(&more).map(|j| self.answer(j)).collect()
                }),
            };
            if since.elapsed() >= PATIENCE {
                log(format_args!("request {} took {:?}", call.proc, since.elapsed()));
            }
            let mut work = lock(&self.work);
            let Some(running) = work.running.take() else { continue };
            if call.once() && running.senders[0].put_off {
                work.late.push((Instant::now(), what(), replies[0].clone()));
            }
            if running.senders.iter().any(|s| !s.put_off) {
                work.last_sign = Instant::now();
            }
            drop(work);
            for (sender, reply) in running.senders.iter().zip(&replies) {
                if !sender.put_off {
                    send(&sender.peer, reply);
                }
            }
        }
    }

    /// Remembers why the drive was given up on, for whoever asks later.
    fn note_loss(&self, state: &State) {
        if let Some(e) = state.vol.as_ref().and_then(|v| v.loss()) {
            let mut failure = lock(&self.failure);
            if failure.is_none() {
                log(format_args!("the drive is left alone from now on: {}", e.code));
                *failure = Some(e);
            }
        }
    }

    fn answer(&self, job: &Job) -> Vec<u8> {
        // Without an answer macOS would wait and then drop the disk.
        catch_unwind(AssertUnwindSafe(|| self.call(&job.call, &job.record))).unwrap_or_else(|_| {
            log(format_args!("request {} crashed", job.call.proc));
            job.call.failure(status::IO)
        })
    }

    /// Writes that continue each other as a single one, which spares the drive
    /// most of the bookkeeping. None if there is nothing to join, or if it
    /// fails: one by one, each gets its own answer.
    fn joined(&self, first: &Job, more: &[Job]) -> Option<Vec<Vec<u8>>> {
        if more.is_empty() {
            return None;
        }
        let writes: Vec<Write3> =
            std::iter::once(first).chain(more).map(Write3::read).collect::<Option<_>>()?;
        let data = writes.iter().map(|w| w.data).collect::<Vec<_>>().concat();
        let mut args = Output::default();
        args.opaque(writes[0].handle).u64(writes[0].offset);
        let stable = writes.iter().map(|w| w.stable).max().unwrap_or(0);
        args.u32(data.len() as u32).u32(stable).opaque(&data);
        let whole = Job {
            call: Call { args: 0, ..first.call },
            record: args.0,
            peer: first.peer.clone(),
        };
        let reply = self.answer(&whole);
        // status, attributes before (size, two times) and after, count, mode,
        // verifier
        const BEFORE: usize = 32;
        const AFTER: usize = BEFORE + 24 + 4;
        if reply.len() != AFTER + 84 + 16 || reply[24..28] != [0; 4] {
            return None;
        }
        let calls = std::iter::once(first).chain(more).map(|j| j.call);
        let replies = calls.zip(&writes).enumerate().map(|(i, (call, w))| {
            let mut r = reply.clone();
            r[..4].copy_from_slice(&call.xid.to_be_bytes());
            let count = r.len() - 16;
            r[count..count + 4].copy_from_slice(&(w.data.len() as u32).to_be_bytes());
            if i > 0 {
                // As if they had come one after the other. Otherwise macOS
                // believes that someone else changed the file in between.
                r.copy_within(AFTER + 20..AFTER + 28, BEFORE);
                r.copy_within(AFTER + 68..AFTER + 84, BEFORE + 8);
            }
            r
        });
        Some(replies.collect())
    }

    /// Keeps up the conversation while the drive does not answer.
    fn patience_loop(&self) {
        while !self.stopping.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(250));
            let mut work = lock(&self.work);
            if work.last_sign.elapsed() < PATIENCE {
                continue;
            }
            let running = work
                .running
                .as_mut()
                .filter(|r| r.since.elapsed() >= PATIENCE)
                .and_then(|r| r.senders.iter_mut().find(|s| !s.put_off && s.call.is_nfs()));
            let (peer, reply) = if let Some(s) = running {
                log(format_args!("the drive is slow: request {} put off", s.call.proc));
                s.put_off = true;
                (s.peer.clone(), s.call.failure(status::LATER))
            } else if let Some(i) = work.waiting.iter().position(|j| j.call.is_nfs()) {
                let Some(job) = work.waiting.remove(i) else { continue };
                (job.peer, job.call.failure(status::LATER))
            } else {
                continue;
            };
            work.last_sign = Instant::now();
            self.work_changed.notify_all();
            drop(work);
            send(&peer, &reply);
        }
    }

    fn call(&self, call: &Call, record: &[u8]) -> Vec<u8> {
        let Call { xid, program, version, proc, uid, args } = *call;
        let mut input = Input(&record[args..]);
        if program != NFS && program != MOUNT {
            return accepted(xid, 1).0;
        }
        if version != 3 {
            return accepted(xid, 2).u32(3).u32(3).0.clone();
        }
        let mut out = accepted(xid, 0);
        if program == MOUNT {
            return match self.mount(proc, &mut out) {
                true => out.0,
                false => accepted(xid, 3).0,
            };
        }
        if proc == 0 {
            return out.0;
        }
        if proc > 21 {
            return accepted(xid, 3).0;
        }
        let mut state = lock(&self.state);
        if call.once() {
            if let Some((_, reply)) = state.replies.iter().find(|r| r.0 == (xid, proc)) {
                return reply.clone();
            }
        }
        out.u32(status::OK);
        let trusted = uid == self.uid || uid == 0;
        let result = if !trusted && !matches!(proc, 1 | 18..=20) {
            Ok(Err(Fail(status::ACCES)))
        } else {
            self.nfs(&mut state, proc, &mut input, &mut out)
        };
        self.note_loss(&state);
        match result {
            Err(Garbage) => return accepted(xid, 4).0,
            Ok(Ok(())) => {}
            Ok(Err(Fail(code))) => out.0 = call.failure(code),
        }
        if call.once() {
            state.replies.push_back(((xid, proc), out.0.clone()));
            if state.replies.len() > 128 {
                state.replies.pop_front();
            }
        }
        out.0
    }

    fn mount(&self, proc: u32, out: &mut Output) -> bool {
        match proc {
            0 | 3 | 4 => {}
            1 if self.sealed.load(SeqCst) => {
                out.u32(status::ACCES);
            }
            1 => {
                let root = lock(&self.state).root;
                out.u32(status::OK).opaque(&self.handle(root)).u32(1).u32(1);
            }
            _ => return false,
        }
        true
    }

    fn handle(&self, node: Ref) -> Vec<u8> {
        [&self.token[..], &node.to_be_bytes()].concat()
    }

    fn node_of(&self, handle: &[u8]) -> Reply<Ref> {
        match handle.split_at_checked(16) {
            Some((token, node)) if token == self.token && node.len() == 8 => {
                Ok(Ref::from_be_bytes(node.try_into().unwrap()))
            }
            _ => Err(Fail(status::BADHANDLE)),
        }
    }

    fn attributes(&self, node: Ref, n: &Node, out: &mut Output) {
        let dir = n.kind == Kind::Dir;
        // NTFS has no Unix permissions: everything belongs to the person
        // using the Mac, and programs stay runnable.
        let mode = if n.kind == Kind::Special { 0 } else { 0o700 };
        out.u32(if dir { 2 } else { 1 }).u32(mode).u32(if dir { 2 } else { 1 });
        out.u32(self.uid).u32(self.gid);
        out.u64(if dir { 4096 } else { n.size }).u64(n.allocated);
        out.u64(0); // device numbers
        out.u64(u64::from_be_bytes(self.token[..8].try_into().unwrap()));
        out.u64(file_id(node));
        for t in [n.accessed, n.modified, n.changed] {
            let (s, ns) = to_wire_time(t);
            out.u32(s).u32(ns);
        }
    }

    fn some_attributes(&self, state: &mut State, node: Ref, out: &mut Output) {
        match state.vol().and_then(|v| Ok(v.node(node)?)) {
            Ok(n) => {
                out.u32(1);
                self.attributes(node, &n, out);
            }
            Err(_) => {
                out.u32(0);
            }
        }
    }

    /// Attributes before and after a change, so the client keeps its cache.
    fn change(&self, state: &mut State, node: Ref, before: Option<Node>, out: &mut Output) {
        match before {
            Some(n) => {
                out.u32(1).u64(if n.kind == Kind::Dir { 4096 } else { n.size });
                for t in [n.modified, n.changed] {
                    let (s, ns) = to_wire_time(t);
                    out.u32(s).u32(ns);
                }
            }
            None => {
                out.u32(0);
            }
        }
        self.some_attributes(state, node, out);
    }

    /// The outer error is a malformed request, the inner one an ordinary
    /// failure reported to the client.
    fn nfs(&self, state: &mut State, proc: u32, input: &mut Input, out: &mut Output)
        -> std::result::Result<Reply, Garbage> {
        let handle = input.opaque()?;
        // Arguments are read in full before anything happens.
        Ok(match proc {
            1 => self.node_of(handle).and_then(|node| {
                let n = state.vol()?.node(node)?;
                self.attributes(node, &n, out);
                Ok(())
            }),
            2 => {
                let set = SetAttributes::read(input)?;
                let guard = input.option(|i| Ok((i.u32()?, i.u32()?)))?;
                self.node_of(handle).and_then(|node| self.set_attributes(state, node, set, guard, out))
            }
            3 => {
                let name = input.opaque()?;
                self.node_of(handle).and_then(|dir| self.lookup(state, dir, name, out))
            }
            4 => {
                let wanted = input.u32()?;
                self.node_of(handle).and_then(|node| {
                    let n = state.vol()?.node(node)?;
                    let mut granted = wanted & if n.kind == Kind::Dir { 0x1f } else { 0x3d };
                    if state.read_only {
                        granted &= !0x1c;
                    }
                    if n.kind == Kind::Special {
                        granted = 0;
                    }
                    out.u32(1);
                    self.attributes(node, &n, out);
                    out.u32(granted);
                    Ok(())
                })
            }
            6 => {
                let (offset, count) = (input.u64()?, input.u32()?);
                self.node_of(handle).and_then(|node| {
                    let vol = state.vol()?;
                    let n = vol.node(node)?;
                    if n.kind == Kind::Dir {
                        return Err(Fail(status::ISDIR));
                    }
                    let data = vol.read_at(node, offset, count.min(MAX_IO) as usize)?;
                    out.u32(1);
                    self.attributes(node, &n, out);
                    out.u32(data.len() as u32);
                    out.u32((offset.saturating_add(data.len() as u64) >= n.size) as u32);
                    out.opaque(&data);
                    Ok(())
                })
            }
            7 => {
                let (offset, count, stable) = (input.u64()?, input.u32()?, input.u32()?);
                let data = input.opaque()?;
                let data = data.get(..count as usize).ok_or(Garbage)?;
                self.node_of(handle).and_then(|node| {
                    let before = state.changing()?.node(node)?;
                    if before.kind == Kind::Dir {
                        return Err(Fail(status::ISDIR));
                    }
                    if !data.is_empty() {
                        state.vol()?.write_at(node, offset, data)?;
                    }
                    if stable != 0 {
                        state.vol()?.write_back()?;
                    }
                    self.change(state, node, Some(before), out);
                    out.u32(count).u32(if stable == 0 { 0 } else { 2 }).u64(self.verifier);
                    Ok(())
                })
            }
            8 => {
                let name = input.opaque()?;
                let how = match input.u32()? {
                    2 => Create::Exclusive(input.u64()?),
                    mode => Create::File { guarded: mode == 1, set: SetAttributes::read(input)? },
                };
                self.node_of(handle).and_then(|dir| self.create(state, dir, name, how, out))
            }
            9 => {
                let name = input.opaque()?;
                let set = SetAttributes::read(input)?;
                self.node_of(handle)
                    .and_then(|dir| self.create(state, dir, name, Create::Dir(set), out))
            }
            12 | 13 => {
                let name = input.opaque()?;
                self.node_of(handle)
                    .and_then(|dir| self.remove(state, dir, name, proc == 13, out))
            }
            14 => {
                let from = input.opaque()?;
                let (to_handle, to) = (input.opaque()?, input.opaque()?);
                self.node_of(handle).and_then(|from_dir| {
                    let to_dir = self.node_of(to_handle)?;
                    let (from, to) = (to_disk_name(from)?, to_disk_name(to)?);
                    let vol = state.changing()?;
                    let (a, b) = (vol.node(from_dir)?, vol.node(to_dir)?);
                    state.listings.clear();
                    state.vol()?.replace(from_dir, &from, to_dir, &to)?;
                    self.change(state, from_dir, Some(a), out);
                    self.change(state, to_dir, Some(b), out);
                    Ok(())
                })
            }
            16 => {
                let (cookie, _verifier, count) = (input.u64()?, input.u64()?, input.u32()?);
                self.node_of(handle)
                    .and_then(|dir| self.list(state, dir, cookie, count, false, out))
            }
            17 => {
                let (cookie, _verifier) = (input.u64()?, input.u64()?);
                let (_names, count) = (input.u32()?, input.u32()?);
                self.node_of(handle)
                    .and_then(|dir| self.list(state, dir, cookie, count, true, out))
            }
            18 => self.node_of(handle).and_then(|node| {
                use crate::Volume;
                let info = state.vol()?.info()?;
                self.some_attributes(state, node, out);
                out.u64(info.total).u64(info.free).u64(info.free);
                // NTFS makes room for more files as long as there is space.
                let files = info.free / 1024;
                out.u64(files).u64(files).u64(files).u32(0);
                Ok(())
            }),
            19 => self.node_of(handle).map(|node| {
                self.some_attributes(state, node, out);
                for n in [MAX_IO, MAX_IO, 4096, MAX_IO, MAX_IO, 4096, 65536] {
                    out.u32(n);
                }
                out.u64(1 << 44).u32(0).u32(100).u32(0x18);
            }),
            20 => self.node_of(handle).map(|node| {
                self.some_attributes(state, node, out);
                // one link, 255 characters, no silent truncation, owner fixed,
                // case ignored but kept
                for n in [1, 255, 1, 1, 1, 1] {
                    out.u32(n);
                }
            }),
            21 => self.node_of(handle).and_then(|node| {
                let n = state.vol()?.node(node)?;
                // Now it is with the drive, whose cache the flush thread
                // empties. A Mac's own disk promises no more for an fsync, and
                // macOS asks for this about five times for each small file:
                // emptying the cache every time makes a copy ten times slower.
                state.vol()?.write_back()?;
                self.change(state, node, Some(n), out);
                out.u64(self.verifier);
                Ok(())
            }),
            // links and devices
            _ => Err(Fail(status::NOTSUPP)),
        })
    }

    fn lookup(&self, state: &mut State, dir: Ref, name: &[u8], out: &mut Output) -> Reply {
        let vol = state.vol()?;
        let node = match name {
            b"." => dir,
            b".." => vol.node(dir)?.parent,
            _ => vol.child(dir, &to_disk_name(name)?)?,
        };
        let n = vol.node(node)?;
        out.opaque(&self.handle(node)).u32(1);
        self.attributes(node, &n, out);
        self.some_attributes(state, dir, out);
        Ok(())
    }

    fn set_attributes(
        &self,
        state: &mut State,
        node: Ref,
        set: SetAttributes,
        guard: Option<(u32, u32)>,
        out: &mut Output,
    ) -> Reply {
        let before = state.vol()?.node(node)?;
        if guard.is_some_and(|g| g != to_wire_time(before.changed)) {
            return Err(Fail(10002)); // NFS3ERR_NOT_SYNC
        }
        // Owner and permissions have no place on this disk. Accepting them
        // quietly, as macOS does on exFAT, is what lets copies succeed.
        if !set.is_empty() {
            let vol = state.changing()?;
            set.apply(vol, node, before.kind)?;
        }
        self.change(state, node, Some(before), out);
        Ok(())
    }

    fn create(&self, state: &mut State, dir: Ref, name: &[u8], how: Create, out: &mut Output)
        -> Reply {
        let disk = to_disk_name(name)?;
        if name == b"." || name == b".." {
            return Err(Fail(status::EXIST));
        }
        let before = state.changing()?.node(dir)?;
        let existing = match state.vol()?.child(dir, &disk) {
            Ok(node) => Some(node),
            Err(e) if e.code == "not_found" => None,
            Err(e) => return Err(e.into()),
        };
        let node = match (&how, existing) {
            (Create::Exclusive(id), Some(node)) if state.exclusive.contains(&(node, *id)) => node,
            (Create::File { guarded: false, set }, Some(node)) => {
                let vol = state.vol()?;
                let kind = vol.node(node)?.kind;
                if kind != Kind::File {
                    return Err(Fail(status::EXIST));
                }
                set.apply(vol, node, kind)?;
                node
            }
            (_, Some(_)) => return Err(Fail(status::EXIST)),
            (_, None) => {
                state.listings.clear();
                let kind = if matches!(how, Create::Dir(_)) { Kind::Dir } else { Kind::File };
                let vol = state.vol()?;
                let node = vol.create(dir, &disk, kind)?;
                match &how {
                    Create::File { set, .. } | Create::Dir(set) => set.apply(vol, node, kind)?,
                    Create::Exclusive(id) => {
                        state.exclusive.push_back((node, *id));
                        if state.exclusive.len() > 64 {
                            state.exclusive.pop_front();
                        }
                    }
                }
                node
            }
        };
        let n = state.vol()?.node(node)?;
        out.u32(1).opaque(&self.handle(node)).u32(1);
        self.attributes(node, &n, out);
        self.change(state, dir, Some(before), out);
        Ok(())
    }

    fn remove(&self, state: &mut State, dir: Ref, name: &[u8], want_dir: bool, out: &mut Output)
        -> Reply {
        if name == b"." || name == b".." {
            return Err(Fail(status::INVAL));
        }
        let name = to_disk_name(name)?;
        let vol = state.changing()?;
        let before = vol.node(dir)?;
        let node = vol.child(dir, &name)?;
        match (vol.node(node)?.kind == Kind::Dir, want_dir) {
            (true, false) => return Err(Fail(status::PERM)),
            (false, true) => return Err(Fail(status::NOTDIR)),
            _ => {}
        }
        state.listings.clear();
        state.vol()?.unlink(dir, &name)?;
        self.change(state, dir, Some(before), out);
        Ok(())
    }

    fn list(
        &self,
        state: &mut State,
        dir: Ref,
        cookie: u64,
        max: u32,
        plus: bool,
        out: &mut Output,
    ) -> Reply {
        let parent = state.vol()?.node(dir)?.parent;
        let listing = state.listing(dir)?;
        let limit = out.0.len() + (max as usize).min(MAX_REPLY_LISTING);
        self.some_attributes(state, dir, out);
        out.u64(0);
        let dots = [(1, ".", dir), (2, "..", parent)];
        let from = listing.partition_point(|l| l.cookie <= cookie);
        let entries = dots
            .into_iter()
            .filter(|d| d.0 > cookie)
            .chain(listing[from..].iter().map(|l| (l.cookie, l.name.as_str(), l.node)));
        let mut sent = 0;
        let mut complete = true;
        for (cookie, name, node) in entries {
            let start = out.0.len();
            out.u32(1).u64(file_id(node)).opaque(to_mac_name(name).as_bytes()).u64(cookie);
            if plus {
                match state.vol()?.node(node) {
                    Ok(n) => {
                        out.u32(1);
                        self.attributes(node, &n, out);
                        out.u32(1).opaque(&self.handle(node));
                    }
                    // Listed but damaged: let the client ask for it by name.
                    Err(_) => {
                        out.u32(0).u32(0);
                    }
                }
            }
            if out.0.len() + 8 > limit {
                out.0.truncate(start);
                complete = false;
                break;
            }
            sent += 1;
        }
        if sent == 0 && !complete {
            return Err(Fail(status::TOOSMALL));
        }
        out.u32(0).u32(complete as u32);
        Ok(())
    }
}

/// The user id in an AUTH_SYS credential.
fn caller(credential: &[u8]) -> std::result::Result<u32, Garbage> {
    let mut c = Input(credential);
    c.u32()?;
    c.opaque()?;
    c.u32()
}

fn file_id(node: Ref) -> u64 {
    node & 0xffff_ffff_ffff
}

enum Create {
    File { guarded: bool, set: SetAttributes },
    Exclusive(u64),
    Dir(SetAttributes),
}

struct SetAttributes {
    size: Option<u64>,
    accessed: Option<Ticks>,
    modified: Option<Ticks>,
}

impl SetAttributes {
    fn read(input: &mut Input) -> std::result::Result<Self, Garbage> {
        for _mode_owner_group in 0..3 {
            input.option(Input::u32)?;
        }
        let size = input.option(Input::u64)?;
        let mut time = || {
            Ok(match input.u32()? {
                0 => None,
                1 => Some(now()),
                _ => Some(from_wire_time(input.u32()?, input.u32()?)),
            })
        };
        Ok(Self { size, accessed: time()?, modified: time()? })
    }

    fn is_empty(&self) -> bool {
        self.size.is_none() && self.accessed.is_none() && self.modified.is_none()
    }

    fn apply(&self, vol: &mut RawVolume, node: Ref, kind: Kind) -> Reply {
        if let Some(size) = self.size {
            if kind != Kind::File {
                return Err(Fail(status::ISDIR));
            }
            vol.truncate(node, size)?;
        }
        if self.modified.is_some() || self.accessed.is_some() {
            vol.set_times(node, self.modified, self.accessed)?;
        }
        Ok(())
    }
}

impl State {
    fn vol(&mut self) -> Reply<&mut RawVolume> {
        let vol = self.vol.as_mut().ok_or(Fail(status::NXIO))?;
        // Some answers are still known without it, and would only hide that
        // the drive is lost.
        match vol.loss() {
            Some(e) => Err(e.into()),
            None => Ok(vol),
        }
    }

    /// Call before every change.
    fn changing(&mut self) -> Reply<&mut RawVolume> {
        use crate::Volume;
        if self.read_only {
            return Err(Fail(status::ROFS));
        }
        if !self.changed {
            self.vol()?.begin()?;
            self.changed = true;
            self.last_flush = Instant::now();
        }
        self.last_change = Instant::now();
        self.vol()
    }

    fn flush_if_due(&mut self) -> Result<()> {
        let Some(vol) = self.vol.as_ref().filter(|_| self.changed) else { return Ok(()) };
        let waiting = self.failed_save.is_some_and(|(at, pause)| at.elapsed() < pause);
        if waiting || !vol.is_connected() {
            return Ok(());
        }
        let result = self.save_if_due();
        self.failed_save = result.is_err().then(|| {
            let pause = self.failed_save.map_or(FLUSH_EVERY, |(_, p)| (p * 2).min(MAX_PAUSE));
            (Instant::now(), pause)
        });
        result
    }

    /// Everything is safe afterwards and the volume marked clean.
    fn save(&mut self) -> Result<()> {
        use crate::Volume;
        if let Some(vol) = self.vol.as_mut().filter(|_| self.changed) {
            vol.commit()?;
            self.changed = false;
        }
        Ok(())
    }

    fn save_if_due(&mut self) -> Result<()> {
        use crate::Volume;
        if self.last_change.elapsed() >= QUIET {
            return self.save();
        }
        let Some(vol) = &mut self.vol else { return Ok(()) };
        if self.last_flush.elapsed() >= FLUSH_EVERY {
            // Still busy: write everything out, but stay marked as in use.
            vol.begin()?;
            self.last_flush = Instant::now();
        }
        Ok(())
    }

    /// Ordered by file, so that a listing resumes at the right place even
    /// after entries were deleted in between.
    fn listing(&mut self, dir: Ref) -> Reply<Arc<Vec<Listed>>> {
        if let Some((_, l)) = self.listings.iter().find(|l| l.0 == dir) {
            return Ok(l.clone());
        }
        let root = dir == self.root;
        let mut children = self.vol()?.children(dir)?;
        children.retain(|(name, _)| !(root && is_housekeeping(name)));
        children.sort_by(|a, b| (file_id(a.1), &a.0).cmp(&(file_id(b.1), &b.0)));
        let mut out: Vec<Listed> = Vec::with_capacity(children.len());
        for (name, node) in children {
            // Hard links in one folder share the file; the low bits differ.
            let base = file_id(node) << 12;
            let cookie = match out.last() {
                Some(l) if l.cookie >= base => l.cookie + 1,
                _ => base,
            };
            out.push(Listed { cookie, name, node });
        }
        let out = Arc::new(out);
        self.listings.push_back((dir, out.clone()));
        if self.listings.len() > 8 {
            self.listings.pop_front();
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for name in ["a.txt", "12:30?.txt", "nota. ", "fim.", "a\\b|c", "ação", "\u{1}x"] {
            let Ok(disk) = to_disk_name(name.as_bytes()) else { panic!("{name}") };
            assert!(!disk.contains([':', '?', '\\', '|']) && !disk.ends_with(['.', ' ']), "{disk}");
            assert_eq!(to_mac_name(&disk), name);
        }
        assert!(to_disk_name(b"a/b").is_err());
        assert!(to_disk_name(b"\xff").is_err());
        assert!(to_disk_name("é".repeat(256).as_bytes()).is_err());
        assert!(to_disk_name("é".repeat(255).as_bytes()).is_ok());
    }

    #[test]
    fn times_round_trip() {
        for t in [(0, 0), (1_800_000_000, 123_456_700), (u32::MAX, 0)] {
            assert_eq!(to_wire_time(from_wire_time(t.0, t.1)), t);
        }
        assert_eq!(to_wire_time(0), (0, 0));
    }
}
