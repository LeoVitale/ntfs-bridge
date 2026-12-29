#![cfg(target_os = "macos")]
//! A failing drive as a person meets it: mounted by macOS itself, in a home
//! folder of its own.

mod common;
use common::*;
use ntfs_core::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One at a time: they share the home folder and the name of the drive.
static ALONE: Mutex<()> = Mutex::new(());

struct Mounted {
    vol: Box<dyn Volume>,
    place: PathBuf,
    drive: Arc<Rig>,
    ejected: Arc<AtomicBool>,
    fx: Fixture,
    _alone: MutexGuard<'static, ()>,
}

fn mount() -> Mounted {
    let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    let fx = Fixture::new();
    let home = fx.dir.path().join("home");
    fs::create_dir_all(home.join("Library/Logs")).unwrap();
    std::env::set_var("HOME", home);
    let (v, drive) = fx.open_watched(None);
    let ejected = Arc::new(AtomicBool::new(false));
    let told = ejected.clone();
    let mut vol = show_in_finder(v, || true, move || told.store(true, SeqCst)).unwrap();
    let place = vol.info().unwrap().location.expect("macOS refused the mount").into();
    Mounted { vol, place, drive, ejected, fx, _alone }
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
    let asked = m.drive.total();
    assert_eq!(m.vol.info().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.detach().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
    assert_eq!(m.drive.refused().len(), 1);
    assert_eq!(m.drive.total(), asked);
    assert!(!m.ejected.load(SeqCst));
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
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
}

#[test]
fn ejecting_reports_what_was_not_saved() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    m.drive.refuse_flush.store(true, SeqCst);
    assert_eq!(m.vol.detach().unwrap_err().code, "unsaved");
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
    assert_eq!(m.fx.reopened().read_only_reason, Some("unclean"));
}

/// Finder cannot be told, so the drive is not powered down and the app knows.
#[test]
fn ejecting_in_finder_does_not_hide_it() {
    let mut m = mount();
    fs::write(m.place.join("a.bin"), pattern(500_000, 1)).unwrap();
    m.drive.refuse_flush.store(true, SeqCst);
    umount(&m.place);
    wait_until("not noticed", || m.vol.info().is_err_and(|e| e.code == "unsaved"));
    std::thread::sleep(Duration::from_secs(1));
    assert!(!m.ejected.load(SeqCst));
    assert_eq!(m.vol.close().unwrap_err().code, "unsaved");
}

#[test]
fn ejecting_a_healthy_drive() {
    let mut m = mount();
    let data = pattern(500_000, 1);
    fs::write(m.place.join("a.bin"), &data).unwrap();
    umount(&m.place);
    wait_until("not ejected", || m.ejected.load(SeqCst));
    assert_eq!(m.vol.info().unwrap_err().code, "disconnected");
    m.vol.close().unwrap();
    assert!(content(&mut *m.fx.open(), "/a.bin") == data);
}
