//! Open drives, and the single transfer that may be running.

use ntfs_core::{Control, Error, OpenMode, Progress, Result, Volume};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// One opening of a drive. Whoever takes it out of `Sessions::open` is the one
/// who tells the person how it ended.
#[derive(Default)]
struct Slot {
    name: OnceLock<String>,
    /// None before it is open and after it is closed.
    volume: Mutex<Option<Box<dyn Volume>>>,
}

/// A drive that failed while the app was not asking anything of it, with files
/// on it that may be incomplete.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Lost {
    pub drive: String,
    /// Empty if the drive has none, or failed before we knew it.
    pub name: String,
}

/// Why the app does not quit. `closed` are the drives it had let go of before
/// it got to this one.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Blocked {
    Copying,
    InUse { drive: String, name: String, closed: Vec<String> },
    Unsaved { drive: String, name: String, closed: Vec<String> },
}

type Left = Box<dyn FnOnce(Result<()>) + Send>;

#[derive(Default)]
pub struct Sessions {
    /// Locked only to look something up. Waiting for a drive with it would
    /// hold up all the others, and the window.
    open: Mutex<HashMap<String, Arc<Slot>>>,
    busy: AtomicBool,
    cancel: AtomicBool,
}

impl Slot {
    fn name(&self) -> String {
        self.name.get().cloned().unwrap_or_default()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Sessions {
    /// `lost` runs if the drive fails later on, once it is closed here.
    pub fn open(
        self: &Arc<Self>,
        id: &str,
        mode: OpenMode,
        lost: impl FnOnce(Lost) + Send + 'static,
    ) -> Result<()> {
        // A drive already open for reading is released before a forced open.
        if mode == OpenMode::ForceWrite {
            self.close(id)?;
        }
        self.open_with(id, |left| ntfs_core::open_drive(id, mode, left), lost)
    }

    fn open_with(
        self: &Arc<Self>,
        id: &str,
        open: impl FnOnce(Left) -> Result<Box<dyn Volume>>,
        lost: impl FnOnce(Lost) + Send + 'static,
    ) -> Result<()> {
        loop {
            let slot = lock(&self.open).entry(id.to_owned()).or_default().clone();
            let mut volume = lock(&slot.volume);
            if let Some(v) = volume.as_mut() {
                if v.info().is_ok() {
                    return Ok(());
                }
                // Ejected from Finder or unplugged since: start over. But if
                // files may be incomplete, say so once instead of hiding it
                // behind a fresh start.
                let closed = volume.take().map_or(Ok(()), |v| v.close());
                self.take(id, &slot);
                match closed {
                    Err(e) if e.code == "unsaved" => return Err(e),
                    _ => continue,
                }
            }
            // Closed while we waited for it.
            if !lock(&self.open).get(id).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                continue;
            }
            let left = {
                let (sessions, id, slot) = (self.clone(), id.to_owned(), Arc::downgrade(&slot));
                move |how: Result<()>| {
                    if let Some(slot) = slot.upgrade() {
                        sessions.left(id, &slot, how, lost);
                    }
                }
            };
            return match open(Box::new(left)) {
                Ok(mut v) => {
                    let _ = slot.name.set(v.info().map(|i| i.label).unwrap_or_default());
                    *volume = Some(v);
                    Ok(())
                }
                Err(e) => {
                    self.take(id, &slot);
                    Err(e)
                }
            };
        }
    }

    /// The drive went away without the app asking for it. If nothing is
    /// missing, the next look at it finds out.
    fn left(&self, id: String, slot: &Arc<Slot>, how: Result<()>, lost: impl FnOnce(Lost)) {
        let failed = how.is_err_and(|e| e.code == "unsaved");
        if !failed || !self.take(&id, slot) {
            return;
        }
        lost(Lost { drive: id, name: slot.name() });
        // Someone may still be using it, or only just be putting it in here.
        let volume = lock(&slot.volume).take();
        drop(volume);
    }

    fn slot(&self, id: &str) -> Option<Arc<Slot>> {
        lock(&self.open).get(id).cloned()
    }

    /// False if someone else has taken this opening out already.
    fn take(&self, id: &str, slot: &Arc<Slot>) -> bool {
        let mut open = lock(&self.open);
        let there = open.get(id).is_some_and(|s| Arc::ptr_eq(s, slot));
        if there {
            open.remove(id);
        }
        there
    }

    pub fn with<T>(&self, id: &str, f: impl FnOnce(&mut dyn Volume) -> Result<T>) -> Result<T> {
        let slot = self.slot(id).ok_or_else(|| Error::new("not_open", id))?;
        let mut volume = lock(&slot.volume);
        let volume = volume.as_mut().ok_or_else(|| Error::new("not_open", id))?;
        f(volume.as_mut())
    }

    /// Fails with `busy`, and stays open, while another program uses it. After
    /// any other failure it is closed, but not everything was saved.
    pub fn close(&self, id: &str) -> Result<()> {
        self.release(id).map(drop)
    }

    /// Like `close`. False if it was not open.
    fn release(&self, id: &str) -> Result<bool> {
        let Some(slot) = self.slot(id) else { return Ok(false) };
        let mut volume = lock(&slot.volume);
        let Some(v) = volume.as_mut() else { return Ok(false) };
        let detached = v.detach();
        if detached.as_ref().is_err_and(|e| e.code == "busy") {
            return detached.map(|()| true);
        }
        self.take(id, &slot);
        let closed = volume.take().map_or(Ok(()), |v| v.close());
        detached.and(closed).map(|()| true)
    }

    fn ids(&self) -> Vec<String> {
        lock(&self.open).keys().cloned().collect()
    }

    pub fn has_open_drives(&self) -> bool {
        !lock(&self.open).is_empty()
    }

    /// Before quitting. The first drive that is in use, or fails, stops it.
    pub fn release_all(&self) -> std::result::Result<(), Blocked> {
        let mut closed = Vec::new();
        for drive in self.ids() {
            let name = self.slot(&drive).map(|s| s.name()).unwrap_or_default();
            match self.release(&drive) {
                Ok(true) => ntfs_core::hand_back(&drive),
                // It has just failed, and is better left alone.
                Ok(false) => {}
                // Pulled out with nothing left to save.
                Err(e) if e.code == "disconnected" => {}
                Err(e) if e.code == "busy" => return Err(Blocked::InUse { drive, name, closed }),
                Err(_) => return Err(Blocked::Unsaved { drive, name, closed }),
            }
            closed.push(drive);
        }
        Ok(())
    }

    /// The app is ending no matter what, for instance because the computer is
    /// shutting down.
    pub fn close_all(&self) {
        for id in self.ids() {
            let slot = lock(&self.open).remove(&id);
            let closed = slot.and_then(|s| lock(&s.volume).take()).map(|v| v.close());
            // A drive that just failed is better left alone.
            if closed.is_some_and(|c| c.is_ok()) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use ntfs_core::{Entry, VolumeInfo};
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::mpsc::{channel, Receiver};

    /// Stands in for a drive. The names used here are none that a system would
    /// give to a real one, so nothing is ever asked of the system.
    #[derive(Default)]
    struct Drive {
        /// Answers nothing while the test holds it.
        stuck: Mutex<()>,
        asked: AtomicUsize,
        failure: Mutex<Option<&'static str>>,
        gone: AtomicBool,
    }

    impl Drive {
        fn failing(code: &'static str) -> Arc<Self> {
            let drive = Self::default();
            *lock(&drive.failure) = Some(code);
            Arc::new(drive)
        }

        fn ask(&self) -> Result<()> {
            self.asked.fetch_add(1, SeqCst);
            drop(lock(&self.stuck));
            lock(&self.failure).map_or(Ok(()), |code| Err(Error::new(code, "")))
        }
    }

    struct Fake(Arc<Drive>);

    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.gone.store(true, SeqCst);
        }
    }

    impl Volume for Fake {
        fn info(&mut self) -> Result<VolumeInfo> {
            self.0.ask()?;
            let (label, total, free) = ("Viagem".to_owned(), 0, 0);
            Ok(VolumeInfo { label, total, free, read_only: false, read_only_reason: None, location: None })
        }
        fn list(&mut self, _: &str) -> Result<Vec<Entry>> {
            self.0.ask().map(|()| Vec::new())
        }
        fn detach(&mut self) -> Result<()> {
            self.0.ask()
        }
        fn close(self: Box<Self>) -> Result<()> {
            self.0.ask()
        }
        fn stat(&mut self, _: &str) -> Result<Entry> {
            unreachable!()
        }
        fn read(&mut self, _: &str, _: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
            unreachable!()
        }
        fn mkdir(&mut self, _: &str) -> Result<()> {
            unreachable!()
        }
        fn write_new(&mut self, _: &str, _: u64, _: i64, _: &mut dyn Read) -> Result<()> {
            unreachable!()
        }
        fn rename(&mut self, _: &str, _: &str) -> Result<()> {
            unreachable!()
        }
        fn remove(&mut self, _: &str) -> Result<()> {
            unreachable!()
        }
    }

    /// What the engine calls when the drive leaves, and what the person hears.
    fn open(s: &Arc<Sessions>, id: &str, drive: &Arc<Drive>) -> Result<(Option<Left>, Receiver<Lost>)> {
        let (tell, told) = channel();
        let mut kept = None;
        let volume = Box::new(Fake(drive.clone()));
        s.open_with(
            id,
            |left| {
                kept = Some(left);
                Ok(volume)
            },
            move |lost| tell.send(lost).unwrap(),
        )?;
        Ok((kept, told))
    }

    fn unsaved() -> Result<()> {
        Err(Error::new("unsaved", ""))
    }

    fn lost(drive: &str, name: &str) -> Lost {
        Lost { drive: drive.into(), name: name.into() }
    }

    /// Fails where the real thing would hang.
    fn at_once<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, result) = channel();
        std::thread::spawn(move || done.send(f()));
        result.recv_timeout(Duration::from_secs(3)).expect("waits for the other drive")
    }

    #[test]
    fn a_stuck_drive_does_not_hold_up_the_others() {
        type Way = fn(&Arc<Sessions>, Left);
        let ways: [(&str, Way); 4] = [
            ("listing", |s, _| drop(s.with("a", |v| v.list("/")))),
            ("ejecting", |s, _| drop(s.close("a"))),
            ("opening again", |s, _| drop(open(s, "a", &Arc::default()))),
            ("failing", |s, left| {
                let busy = s.clone();
                let user = std::thread::spawn(move || drop(busy.with("a", |v| v.list("/"))));
                std::thread::sleep(Duration::from_millis(50));
                left(unsaved());
                user.join().unwrap();
            }),
        ];
        for (what, way) in ways {
            let (s, stuck) = (Arc::new(Sessions::default()), Arc::new(Drive::default()));
            let (left, _told) = open(&s, "a", &stuck).unwrap();
            let asked = stuck.asked.load(SeqCst);
            let hold = lock(&stuck.stuck);
            let waiting = {
                let s = s.clone();
                std::thread::spawn(move || way(&s, left.unwrap()))
            };
            while stuck.asked.load(SeqCst) == asked {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(100));
            let (one, two) = (s.clone(), s.clone());
            at_once(move || one.has_open_drives());
            at_once(move || {
                open(&two, "b", &Arc::default()).unwrap();
                two.with("b", |v| v.list("/")).unwrap();
            });
            assert!(!waiting.is_finished(), "{what} did not wait");
            drop(hold);
            waiting.join().unwrap();
        }
    }

    #[test]
    fn a_failed_drive_is_closed_and_told_once() {
        let (s, drive) = (Arc::new(Sessions::default()), Arc::new(Drive::default()));
        let (left, told) = open(&s, "a", &drive).unwrap();
        left.unwrap()(unsaved());
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [lost("a", "Viagem")]);
        assert!(drive.gone.load(SeqCst) && !s.has_open_drives());
        s.close("a").unwrap();
        // and it can be opened again
        open(&s, "a", &Arc::default()).unwrap();
        s.with("a", |v| v.list("/")).unwrap();
    }

    #[test]
    fn a_drive_may_fail_before_it_is_even_open() {
        let (s, drive) = (Arc::new(Sessions::default()), Arc::new(Drive::default()));
        let (tell, told) = channel();
        let volume = Box::new(Fake(drive.clone()));
        let (heard, on_time) = channel();
        s.open_with(
            "a",
            |left| {
                std::thread::spawn(move || left(unsaved()));
                heard.send(told.recv_timeout(Duration::from_secs(3))).unwrap();
                Ok(volume)
            },
            move |lost| tell.send(lost).unwrap(),
        )
        .unwrap();
        assert_eq!(on_time.recv().unwrap(), Ok(lost("a", "")));
        let start = Instant::now();
        while !drive.gone.load(SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(3), "still held");
            std::thread::yield_now();
        }
        assert!(!s.has_open_drives());
    }

    /// Whoever ejects, quits or opens it again gets the answer right there.
    #[test]
    fn what_an_action_reports_is_not_told_again() {
        type Action = fn(&Arc<Sessions>) -> bool;
        fn failed(r: Result<()>) -> bool {
            r.is_err_and(|e| e.code == "unsaved")
        }
        let actions: [Action; 3] = [
            |s| failed(s.close("a")),
            |s| matches!(s.release_all(), Err(Blocked::Unsaved { .. })),
            |s| failed(open(s, "a", &Arc::default()).map(drop)),
        ];
        for act in actions {
            let (s, drive) = (Arc::new(Sessions::default()), Arc::new(Drive::default()));
            let (left, told) = open(&s, "a", &drive).unwrap();
            // As if the action were still busy with it when the engine calls.
            let _in_hand = s.slot("a");
            *lock(&drive.failure) = Some("unsaved");
            assert!(act(&s));
            assert!(!s.has_open_drives());
            // The next opening has nothing to do with it.
            open(&s, "a", &Arc::default()).unwrap();
            left.unwrap()(unsaved());
            assert!(told.try_recv().is_err());
            s.with("a", |v| v.list("/")).unwrap();
        }
    }

    #[test]
    fn quitting_names_the_drive_that_stops_it() {
        for code in ["busy", "unsaved"] {
            let (s, stops) = (Arc::new(Sessions::default()), Arc::new(Drive::default()));
            open(&s, "a", &Arc::default()).unwrap();
            open(&s, "b", &stops).unwrap();
            *lock(&stops.failure) = Some(code);
            let blocked = s.release_all().unwrap_err();
            // Which of the two comes first is up to the list.
            let closed = if s.slot("a").is_none() { vec!["a".to_owned()] } else { Vec::new() };
            let (drive, name) = ("b".to_owned(), "Viagem".to_owned());
            let in_use = code == "busy";
            assert_eq!(blocked, match in_use {
                true => Blocked::InUse { drive, name, closed },
                false => Blocked::Unsaved { drive, name, closed },
            });
            assert_eq!(s.slot("b").is_some(), in_use);
        }
    }

    #[test]
    fn a_drive_pulled_out_with_nothing_pending_does_not_stop_the_app_from_quitting() {
        let (s, drive) = (Arc::new(Sessions::default()), Arc::new(Drive::default()));
        open(&s, "a", &drive).unwrap();
        *lock(&drive.failure) = Some("disconnected");
        s.release_all().unwrap();
        assert!(!s.has_open_drives());
    }

    #[test]
    fn a_drive_that_left_with_everything_saved_is_no_news() {
        for how in [Ok(()), Err(Error::new("disconnected", ""))] {
            let (s, drive) = (Arc::new(Sessions::default()), Drive::failing("disconnected"));
            let (left, told) = open(&s, "a", &drive).unwrap();
            left.unwrap()(how);
            assert!(told.try_recv().is_err());
            // Found out on the next look, and a fresh start after that.
            assert_eq!(s.with("a", |v| v.list("/")).unwrap_err().code, "disconnected");
            open(&s, "a", &Arc::default()).unwrap();
            s.with("a", |v| v.list("/")).unwrap();
        }
    }
}
