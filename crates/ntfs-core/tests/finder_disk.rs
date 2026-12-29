#![cfg(target_os = "macos")]
//! A failing drive as a person meets it: mounted by macOS itself, in a home
//! folder of its own.

mod common;
use common::*;
use ntfs_core::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One at a time: they share the home folder and the name of the drive.
static ALONE: Mutex<()> = Mutex::new(());

struct Mounted {
    vol: Box<dyn Volume>,
    place: PathBuf,
    drive: Arc<Rig>,
    /// How it left without being asked to, each time that was reported.
    left: Arc<Mutex<Vec<&'static str>>>,
    fx: Fixture,
    _alone: MutexGuard<'static, ()>,
}

impl Mounted {
    fn left(&self) -> Vec<&'static str> {
        self.left.lock().unwrap().clone()
    }

    /// Reported by now, and not once more in the time it takes to notice.
    fn left_once(&self, how: &str) {
        wait_until("not reported", || !self.left().is_empty());
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(self.left(), [how]);
    }
}

fn mount() -> Mounted {
    let left = Arc::new(Mutex::new(Vec::new()));
    let told = left.clone();
    mount_with(left, move |how| told.lock().unwrap().push(how.map_or_else(|e| e.code, |()| "saved")))
}

fn mount_with(
    left: Arc<Mutex<Vec<&'static str>>>,
    report: impl FnOnce(Result<()>) + Send + 'static,
) -> Mounted {
    let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    let fx = Fixture::new();
    let home = fx.dir.path().join("home");
    fs::create_dir_all(home.join("Library/Logs")).unwrap();
    std::env::set_var("HOME", home);
    let (v, drive) = fx.open_watched(None);
    let plug = drive.clone();
    let mut vol = show_in_finder(v, move || !*plug.gone.lock().unwrap(), report).unwrap();
    let place = vol.info().unwrap().location.expect("macOS refused the mount").into();
    Mounted { vol, place, drive, left, fx, _alone }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(15), "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn umount(place: &Path) {
    assert!(std::process::Command::new("/sbin/umount").arg(place).status().unwrap().success());
}

#[test]
fn a_drive_that_fails_during_a_copy() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    m.drive.refuse_flush.store(true, SeqCst);
    let src = m.fx.local("b.bin", &pattern(200_000, 2));
    // Whichever comes first, a copy in the app or a look at the drive, has to
    // name the real reason, not some input/output error.
    let mut seen = None;
    wait_until("nobody noticed", || {
        let copied = put(&mut *m.vol, &src, "/").and_then(|()| m.vol.remove("/b.bin"));
        seen = copied.err().or_else(|| m.vol.info().err());
        seen.is_some()
    });
    assert_eq!(seen.unwrap().code, "unsaved");
    wait_until("still in Finder", || !m.place.exists());
    m.left_once("unsaved");
    let asked = m.drive.total();
    assert_eq!(m.vol.info().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.detach().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
    assert_eq!(m.drive.refused().len(), 1);
    assert_eq!(m.drive.total(), asked);
    assert_eq!(m.fx.reopened().read_only_reason, Some("unclean"));
}

/// macOS accepts writes long before the drive does. A program that asks whether
/// its file is safe, as copying does, must not be told yes.
#[test]
fn a_refused_write_reaches_the_program() {
    use std::io::Write;
    let mut m = mount();
    m.drive.refuse_writes.store(true, SeqCst);
    let copied = fs::File::create(m.place.join("a.bin"))
        .and_then(|mut f| f.write_all(&pattern(500_000, 1)).and_then(|()| f.sync_all()));
    assert!(copied.is_err());
    assert_eq!(m.drive.refused().len(), 3);
    assert_eq!(m.vol.detach().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
}

#[test]
fn pulling_the_cable_during_a_copy() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    *m.drive.gone.lock().unwrap() = true;
    let _ = fs::write(m.place.join("b.bin"), pattern(500_000, 2));
    wait_until("still in Finder", || !m.place.exists());
    assert_eq!(m.vol.info().unwrap_err().code, "unsaved");
    m.left_once("unsaved");
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
}

/// Everything was saved, so nobody has to worry about files.
#[test]
fn pulling_the_cable_of_an_idle_drive() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    wait_until("not saved", || !m.fx.reopened().read_only);
    *m.drive.gone.lock().unwrap() = true;
    m.left_once("disconnected");
    assert!(!m.place.exists());
    assert_eq!(m.vol.info().unwrap_err().code, "disconnected");
    m.vol.close().unwrap();
}

/// Whoever ejects in the app gets the answer there, and only there.
#[test]
fn ejecting_reports_what_was_not_saved() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    m.drive.refuse_flush.store(true, SeqCst);
    assert_eq!(m.vol.detach().unwrap_err().code, "unsaved");
    std::thread::sleep(Duration::from_millis(1200));
    assert!(m.left().is_empty());
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
    assert_eq!(m.fx.reopened().read_only_reason, Some("unclean"));
}

/// Finder cannot be told, so the app is.
#[test]
fn ejecting_in_finder_does_not_hide_it() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    m.drive.refuse_flush.store(true, SeqCst);
    umount(&m.place);
    m.left_once("unsaved");
    assert_eq!(m.vol.info().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
}

/// The app lets go of the volume as soon as it hears of the failure, on the
/// very thread that watches the disk.
#[test]
fn the_volume_can_be_dropped_by_whoever_is_told() {
    let held: Arc<Mutex<Option<Box<dyn Volume>>>> = Arc::default();
    let (tell, told) = mpsc::channel();
    let theirs = held.clone();
    let m = mount_with(Arc::default(), move |how| {
        // Asking still works, and does not wait for this to end.
        let mut vol = theirs.lock().unwrap().take().unwrap();
        let asked = vol.info().map(drop);
        drop(vol);
        tell.send((how, asked)).unwrap();
    });
    let Mounted { vol, place, drive, .. } = m;
    *held.lock().unwrap() = Some(vol);
    fs::write(place.join("a.bin"), pattern(500_000, 1)).unwrap();
    drive.refuse_flush.store(true, SeqCst);
    umount(&place);
    let (how, asked) = told.recv_timeout(Duration::from_secs(15)).expect("stuck");
    assert_eq!((how.unwrap_err().code, asked.unwrap_err().code), ("unsaved", "unsaved"));
}

#[test]
fn ejecting_a_healthy_drive() {
    let mut m = mount();
    let data = pattern(500_000, 1);
    fs::write(m.place.join("a.bin"), &data).unwrap();
    umount(&m.place);
    m.left_once("saved");
    assert_eq!(m.vol.info().unwrap_err().code, "disconnected");
    m.vol.close().unwrap();
    assert!(content(&mut *m.fx.open(), "/a.bin") == data);
}
