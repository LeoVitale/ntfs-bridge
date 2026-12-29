//! Lets a test stand between the engine and the drive.

use crate::{OpenMode, RawVolume, Result};
use libc::{c_int, c_void};
use std::os::fd::OwnedFd;

/// What the engine is about to ask of the drive.
#[derive(Debug, Clone, Copy)]
pub enum Access<'a> {
    Read { offset: u64, len: usize },
    Write { offset: u64, data: &'a [u8] },
    /// Empty the drive's own cache.
    Flush,
}

type Gate = Box<dyn Fn(Access) -> Option<i32> + Send + Sync>;
type GateCb = extern "C" fn(*mut c_void, c_int, *const c_void, i64, i64) -> c_int;

extern "C" {
    fn nb_gate_next_open(gate: Option<GateCb>, ctx: *mut c_void, sector: i64);
    fn nb_forget_cache(v: *mut c_void);
}

extern "C" fn on_access(ctx: *mut c_void, what: c_int, buf: *const c_void, len: i64, off: i64)
    -> c_int {
    let gate = unsafe { &*(ctx as *const Gate) };
    let (offset, len) = (off as u64, len as usize);
    let access = match what {
        0 => Access::Read { offset, len },
        1 => {
            let data = unsafe { std::slice::from_raw_parts(buf as *const u8, len) };
            Access::Write { offset, data }
        }
        _ => Access::Flush,
    };
    gate(access).unwrap_or(0)
}

impl RawVolume {
    /// Like `open`, but `gate` sees every access to the drive before it
    /// happens, and refuses it by returning an errno. With `sector` the drive
    /// only takes blocks of that size.
    pub fn open_through(
        fd: OwnedFd,
        mode: OpenMode,
        sector: Option<u32>,
        gate: impl Fn(Access) -> Option<i32> + Send + Sync + 'static,
    ) -> Result<Self> {
        let gate: Gate = Box::new(gate);
        // Never freed: the volume may outlive any place to keep it.
        let ctx = Box::into_raw(Box::new(gate));
        unsafe { nb_gate_next_open(Some(on_access), ctx.cast(), sector.unwrap_or(0) as i64) };
        let vol = Self::open(fd, mode);
        unsafe { nb_gate_next_open(None, std::ptr::null_mut(), 0) };
        vol
    }

    /// The next reads come from the drive again.
    pub fn forget_cache(&mut self) {
        unsafe { nb_forget_cache(self.ptr().cast()) }
    }
}
