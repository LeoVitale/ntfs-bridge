//! Open drives, and the single transfer that may be running.

use ntfs_core::{Control, Error, OpenMode, Progress, Result, Volume};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Shared = Arc<Mutex<Option<Box<dyn Volume>>>>;

#[derive(Default)]
pub struct Sessions {
    open: Mutex<HashMap<String, Shared>>,
    busy: AtomicBool,
    cancel: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Sessions {
    pub fn open(&self, id: &str, mode: OpenMode) -> Result<()> {
        // A drive already open for reading is released before a forced open.
        if mode == OpenMode::ForceWrite {
            self.close(id)?;
        }
        let shared = lock(&self.open).entry(id.to_owned()).or_default().clone();
        let mut slot = lock(&shared);
        // Ejected from Finder or unplugged since: start over. But if files may
        // be incomplete, say so once instead of hiding it behind a fresh start.
        match slot.as_mut().map(|v| v.info()) {
            Some(Err(e)) if e.code == "unsaved" => {
                *slot = None;
                drop(slot);
                lock(&self.open).remove(id);
                return Err(e);
            }
            Some(Err(_)) => *slot = None,
            _ => {}
        }
        if slot.is_none() {
            match ntfs_core::open_drive(id, mode) {
                Ok(v) => *slot = Some(v),
                Err(e) => {
                    lock(&self.open).remove(id);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    pub fn with<T>(&self, id: &str, f: impl FnOnce(&mut dyn Volume) -> Result<T>) -> Result<T> {
        let slot = lock(&self.open).get(id).cloned();
        let slot = slot.ok_or_else(|| Error::new("not_open", id))?;
        let mut slot = lock(&slot);
        let volume = slot.as_mut().ok_or_else(|| Error::new("not_open", id))?;
        f(volume.as_mut())
    }

    /// Fails with `busy`, and stays open, while another program uses it. After
    /// any other failure it is closed, but not everything was saved.
    pub fn close(&self, id: &str) -> Result<()> {
        let detached = self.with(id, |v| v.detach());
        match &detached {
            Err(e) if e.code == "not_open" => return Ok(()),
            Err(e) if e.code == "busy" => return detached,
            _ => {}
        }
        let slot = lock(&self.open).remove(id);
        let closed = slot.and_then(|s| lock(&s).take()).map_or(Ok(()), |v| v.close());
        detached.and(closed)
    }

    /// Lets go of the drives that failed with changes still unsaved, maybe
    /// while only Finder was using them, and returns which. Asking does not
    /// touch the drive.
    pub fn take_failed(&self) -> Vec<String> {
        let mut open = lock(&self.open);
        let failed = |slot: &Shared| {
            // Whoever is using it right now gets to know by themselves.
            slot.try_lock().is_ok_and(|mut slot| {
                slot.as_mut().is_some_and(|v| v.info().is_err_and(|e| e.code == "unsaved"))
            })
        };
        let ids: Vec<String> =
            open.iter().filter(|(_, slot)| failed(slot)).map(|(id, _)| id.clone()).collect();
        let slots: Vec<_> = ids.iter().filter_map(|id| open.remove(id)).collect();
        drop(open);
        drop(slots);
        ids
    }

    fn ids(&self) -> Vec<String> {
        lock(&self.open).keys().cloned().collect()
    }

    pub fn has_open_drives(&self) -> bool {
        !lock(&self.open).is_empty()
    }

    /// Before quitting. The first drive in use stops it.
    pub fn release_all(&self) -> Result<()> {
        for id in self.ids() {
            self.close(&id)?;
            ntfs_core::hand_back(&id);
        }
        Ok(())
    }

    /// The app is ending no matter what, for instance because the computer is
    /// shutting down.
    pub fn close_all(&self) {
        for id in self.ids() {
            let slot = lock(&self.open).remove(&id);
            let closed = slot.and_then(|s| lock(&s).take()).map_or(Ok(()), |v| v.close());
            // A drive that just failed is better left alone.
            if closed.is_ok() {
                ntfs_core::hand_back(&id);
            }
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Runs one transfer. A second one is refused rather than queued.
    pub fn transfer<T>(
        &self,
        id: &str,
        report: impl Fn(&Progress),
        f: impl FnOnce(&mut dyn Volume, &dyn Control) -> Result<T>,
    ) -> Result<T> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(Error::new("transfer_running", ""));
        }
        struct Release<'a>(&'a AtomicBool);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _release = Release(&self.busy);
        self.cancel.store(false, Ordering::SeqCst);
        let ctl = Reporter { cancel: &self.cancel, report, last: Mutex::new(None) };
        self.with(id, |v| f(v, &ctl))
    }
}

/// Forwards progress at most every 50 ms: the interface cannot show more.
struct Reporter<'a, F> {
    cancel: &'a AtomicBool,
    report: F,
    last: Mutex<Option<Instant>>,
}

impl<F: Fn(&Progress)> Control for Reporter<'_, F> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn progress(&self, p: &Progress) {
        let mut last = lock(&self.last);
        let done = p.files_done == p.files_total;
        if done || last.is_none_or(|t| t.elapsed() > Duration::from_millis(50)) {
            *last = Some(Instant::now());
            (self.report)(p);
        }
    }
}
