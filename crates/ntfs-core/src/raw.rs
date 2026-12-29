//! NTFS through the bundled ntfs-3g library.

use crate::{Entry, Error, Kind, OpenMode, Result, Volume, VolumeInfo};
use libc::{c_char, c_int, c_void};
use std::ffi::{CStr, CString};
use std::io::Read;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

#[path = "nodes.rs"]
mod nodes;
pub use nodes::{Node, Ref, Ticks};

#[repr(C)]
pub(crate) struct NbVol {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Default)]
struct NbStat {
    size: i64,
    mtime_ms: i64,
    attrs: u32,
    kind: i32,
}

#[repr(C)]
struct NbInfo {
    total: i64,
    free: i64,
    readonly: i32,
    label: [c_char; 512],
}

const NB_RDONLY: c_int = 1;
const NB_FORCE: c_int = 2;
const E_UNCLEAN: c_int = -10001;
const E_HIBERNATED: c_int = -10002;
const E_REPARSE: c_int = -10003;
const E_BADNAME: c_int = -10004;
const E_UNSAVED: c_int = -10005;

/// What `nb_state` says of a drive that is still there.
const ALIVE: c_int = 0;
const GONE: c_int = 1;

type DirCb = extern "C" fn(*mut c_void, *const c_char, *const NbStat) -> c_int;
type SinkCb = extern "C" fn(*mut c_void, *const c_void, usize) -> c_int;
type SourceCb = extern "C" fn(*mut c_void, *mut c_void, usize) -> i64;

extern "C" {
    static nb_max_held: c_int;
    fn nb_open(fd: c_int, flags: c_int, out: *mut *mut NbVol) -> c_int;
    fn nb_close(v: *mut NbVol) -> c_int;
    fn nb_state(v: *mut NbVol) -> c_int;
    fn nb_volume_info(v: *mut NbVol, info: *mut NbInfo) -> c_int;
    fn nb_begin(v: *mut NbVol) -> c_int;
    fn nb_commit(v: *mut NbVol) -> c_int;
    fn nb_write_back(v: *mut NbVol) -> c_int;
    fn nb_lookup(v: *mut NbVol, path: *const c_char, st: *mut NbStat) -> c_int;
    fn nb_list(v: *mut NbVol, path: *const c_char, cb: DirCb, ctx: *mut c_void) -> c_int;
    fn nb_read(v: *mut NbVol, path: *const c_char, cb: SinkCb, ctx: *mut c_void) -> c_int;
    fn nb_mkdir(v: *mut NbVol, path: *const c_char) -> c_int;
    fn nb_write_new(
        v: *mut NbVol,
        path: *const c_char,
        size_hint: i64,
        mtime_ms: i64,
        cb: SourceCb,
        ctx: *mut c_void,
    ) -> c_int;
    fn nb_rename(v: *mut NbVol, from: *const c_char, to: *const c_char) -> c_int;
    fn nb_remove(v: *mut NbVol, path: *const c_char) -> c_int;
}

/// No change is held in memory for longer than this.
pub(crate) fn max_held() -> Duration {
    Duration::from_secs(unsafe { nb_max_held } as u64)
}

fn check(ret: c_int) -> Result<()> {
    match ret {
        0 => Ok(()),
        E_UNCLEAN => Err(Error::new("unclean", "journal not clean or volume marked dirty")),
        E_HIBERNATED => Err(Error::new("hibernated", "Windows still holds cached metadata")),
        E_REPARSE => Err(Error::new("special_file", "reparse point")),
        E_BADNAME => Err(Error::new("bad_name", "name not allowed on Windows")),
        E_UNSAVED => Err(unsaved()),
        e if -e == libc::ESTALE => Err(Error::new("stale", "the file no longer exists")),
        // How the library sums up any failed save. No other program is involved.
        e if -e == libc::EBUSY => Err(Error::new("io", "a change could not be saved")),
        e if -e == libc::EINVAL => Err(Error::new("not_ntfs", "invalid argument or not NTFS")),
        e => Err(std::io::Error::from_raw_os_error(-e).into()),
    }
}

fn unsaved() -> Error {
    Error::new("unsaved", "the drive failed before everything was saved")
}

/// macOS file pickers hand out decomposed names ("e" + accent). Windows
/// expects the composed form, so names are stored that way.
fn composed(path: &str) -> Result<CString> {
    CString::new(path.nfc().collect::<String>()).map_err(|_| Error::new("bad_name", "NUL in name"))
}

/// Existing entries may use either form: try the given spelling first.
fn as_is(path: &str) -> Result<CString> {
    CString::new(path).map_err(|_| Error::new("bad_name", "NUL in name"))
}

fn kind(n: i32) -> Kind {
    match n {
        0 => Kind::File,
        1 => Kind::Dir,
        _ => Kind::Special,
    }
}

fn entry(name: String, st: &NbStat) -> Entry {
    Entry {
        name,
        kind: kind(st.kind),
        size: st.size.max(0) as u64,
        modified_ms: st.mtime_ms,
        hidden: st.attrs & 0x6 != 0, // hidden or system
    }
}

pub struct RawVolume {
    vol: NonNull<NbVol>,
    reason: Option<&'static str>,
    /// Let go of only once the drive is closed.
    hold: Option<Box<dyn Send>>,
}

// The handle is only used through &mut self, so by one thread at a time.
unsafe impl Send for RawVolume {}

impl RawVolume {
    pub fn open(fd: OwnedFd, mode: OpenMode) -> Result<Self> {
        let mut head = [0u8; 4096];
        let n = unsafe { libc::pread(fd.as_raw_fd(), head.as_mut_ptr().cast(), head.len(), 0) };
        if n < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        match &head[3..11] {
            b"NTFS    " => {}
            b"-FVE-FS-" => return Err(Error::new("bitlocker", "BitLocker volume")),
            _ => return Err(Error::new("not_ntfs", "no NTFS boot sector")),
        }
        if mode == OpenMode::ForceWrite {
            return Self::open_with(fd, NB_FORCE, None);
        }
        let writable = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE
            == libc::O_RDWR;
        if !writable {
            return Self::open_with(fd, NB_RDONLY, Some("denied"));
        }
        match Self::open_with(fd.try_clone()?, 0, None) {
            Err(e) if matches!(e.code, "unclean" | "hibernated" | "read_only") => {
                Self::open_with(fd, NB_RDONLY, Some(e.code))
            }
            other => other,
        }
    }

    fn open_with(fd: OwnedFd, flags: c_int, reason: Option<&'static str>) -> Result<Self> {
        let mut out = std::ptr::null_mut();
        check(unsafe { nb_open(fd.into_raw_fd(), flags, &mut out) })?;
        let vol = NonNull::new(out).ok_or_else(|| Error::new("io", "no volume"))?;
        Ok(Self { vol, reason, hold: None })
    }

    /// Keeps something for as long as the drive is open.
    #[cfg(target_os = "macos")]
    pub(crate) fn holding(self, what: impl Send + 'static) -> Self {
        let mut this = self;
        this.hold = Some(Box::new(what));
        this
    }

    /// Why the drive was given up on: `disconnected`, or `unsaved` if it had
    /// accepted changes that may be missing now. It stays that way until the
    /// volume is opened again.
    pub fn loss(&self) -> Option<Error> {
        match unsafe { nb_state(self.ptr()) } {
            ALIVE => None,
            GONE => Some(Error::new("disconnected", "the drive is gone")),
            _ => Some(unsaved()),
        }
    }

    /// Hands all changes to the drive, which may still keep them in its own
    /// cache until the next `begin` or `commit`.
    pub fn write_back(&mut self) -> Result<()> {
        self.check(unsafe { nb_write_back(self.ptr()) })
    }

    pub fn is_connected(&self) -> bool {
        self.loss().is_none()
    }

    /// Once the drive is lost every failure has that one cause, whatever the
    /// library made of it.
    fn check(&self, ret: c_int) -> Result<()> {
        check(ret).map_err(|e| self.loss().unwrap_or(e))
    }

    pub(crate) fn ptr(&self) -> *mut NbVol {
        self.vol.as_ptr()
    }
}

extern "C" fn on_entry(ctx: *mut c_void, name: *const c_char, st: *const NbStat) -> c_int {
    let (list, name, st) =
        unsafe { (&mut *(ctx as *mut Vec<Entry>), CStr::from_ptr(name), &*st) };
    list.push(entry(name.to_string_lossy().into_owned(), st));
    0
}

struct SinkCtx<'a> {
    sink: &'a mut dyn FnMut(&[u8]) -> Result<()>,
    error: Option<Error>,
}

extern "C" fn on_data(ctx: *mut c_void, buf: *const c_void, len: usize) -> c_int {
    let (ctx, data) = unsafe {
        (&mut *(ctx as *mut SinkCtx), std::slice::from_raw_parts(buf as *const u8, len))
    };
    match catch_unwind(AssertUnwindSafe(|| (ctx.sink)(data))) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            ctx.error = Some(e);
            1
        }
        Err(_) => {
            ctx.error = Some(Error::new("io", "panic in reader"));
            1
        }
    }
}

struct SourceCtx<'a> {
    source: &'a mut dyn Read,
    error: Option<Error>,
}

extern "C" fn on_fill(ctx: *mut c_void, buf: *mut c_void, cap: usize) -> i64 {
    let (ctx, data) = unsafe {
        (&mut *(ctx as *mut SourceCtx), std::slice::from_raw_parts_mut(buf as *mut u8, cap))
    };
    let mut filled = 0;
    // Fill the whole buffer: large aligned writes are much faster.
    while filled < cap {
        match catch_unwind(AssertUnwindSafe(|| ctx.source.read(&mut data[filled..]))) {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => filled += n,
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(Err(e)) => {
                ctx.error = Some(crate::ops::unwrap_io(e));
                return -1;
            }
            Err(_) => {
                ctx.error = Some(Error::new("io", "panic in writer"));
                return -1;
            }
        }
    }
    filled as i64
}

impl Volume for RawVolume {
    fn info(&mut self) -> Result<VolumeInfo> {
        // Asking takes no access to the drive, so it would succeed.
        if let Some(e) = self.loss() {
            return Err(e);
        }
        let mut info = NbInfo { total: 0, free: 0, readonly: 0, label: [0; 512] };
        self.check(unsafe { nb_volume_info(self.ptr(), &mut info) })?;
        let label = unsafe { CStr::from_ptr(info.label.as_ptr()) };
        Ok(VolumeInfo {
            label: label.to_string_lossy().into_owned(),
            total: info.total.max(0) as u64,
            free: info.free.max(0) as u64,
            read_only: info.readonly != 0,
            read_only_reason: self.reason,
            location: None,
        })
    }

    fn stat(&mut self, path: &str) -> Result<Entry> {
        let mut st = NbStat::default();
        let c = as_is(path)?;
        let mut ret = unsafe { nb_lookup(self.ptr(), c.as_ptr(), &mut st) };
        if ret == -libc::ENOENT {
            let c = composed(path)?;
            ret = unsafe { nb_lookup(self.ptr(), c.as_ptr(), &mut st) };
        }
        self.check(ret)?;
        Ok(entry(path.rsplit('/').next().unwrap_or("").to_owned(), &st))
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let c = as_is(path)?;
        let mut out: Vec<Entry> = Vec::new();
        self.check(unsafe { nb_list(self.ptr(), c.as_ptr(), on_entry, (&mut out as *mut Vec<Entry>).cast()) })?;
        Ok(out)
    }

    fn read(&mut self, path: &str, sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let c = as_is(path)?;
        let mut ctx = SinkCtx { sink, error: None };
        let ret = unsafe { nb_read(self.ptr(), c.as_ptr(), on_data, (&mut ctx as *mut SinkCtx).cast()) };
        match ctx.error {
            Some(e) => Err(e),
            None => self.check(ret),
        }
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        let c = new_path(path)?;
        self.check(unsafe { nb_mkdir(self.ptr(), c.as_ptr()) })
    }

    fn write_new(&mut self, path: &str, size: u64, modified_ms: i64, source: &mut dyn Read)
        -> Result<()> {
        let c = new_path(path)?;
        let mut ctx = SourceCtx { source, error: None };
        let ret = unsafe {
            nb_write_new(
                self.ptr(),
                c.as_ptr(),
                size as i64,
                modified_ms,
                on_fill,
                (&mut ctx as *mut SourceCtx).cast(),
            )
        };
        match ctx.error {
            Some(e) => Err(e),
            None => self.check(ret),
        }
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (as_is(from)?, new_path(to)?);
        self.check(unsafe { nb_rename(self.ptr(), from.as_ptr(), to.as_ptr()) })
    }

    fn remove(&mut self, path: &str) -> Result<()> {
        let c = as_is(path)?;
        self.check(unsafe { nb_remove(self.ptr(), c.as_ptr()) })
    }

    fn begin(&mut self) -> Result<()> {
        self.check(unsafe { nb_begin(self.ptr()) })
    }

    fn commit(&mut self) -> Result<()> {
        self.check(unsafe { nb_commit(self.ptr()) })
    }

    fn close(mut self: Box<Self>) -> Result<()> {
        let (vol, hold) = (self.vol, self.hold.take());
        std::mem::forget(*self);
        let closed = check(unsafe { nb_close(vol.as_ptr()) });
        drop(hold);
        closed
    }
}

/// Composes only the last component: the parent already exists on disk with
/// whatever spelling it has.
fn new_path(path: &str) -> Result<CString> {
    let (dir, name) = path.rsplit_once('/').ok_or_else(|| Error::new("bad_name", "no parent"))?;
    composed(name).and_then(|n| as_is(&format!("{dir}/{}", n.to_string_lossy())))
}

impl Drop for RawVolume {
    fn drop(&mut self) {
        unsafe { nb_close(self.vol.as_ptr()) };
    }
}
