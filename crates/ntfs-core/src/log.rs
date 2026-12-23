//! What went wrong and when, for finding out later why a copy stopped. Kept
//! only on this computer, without names of files:
//! `~/Library/Logs/NTFS Bridge.log`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SIZE: u64 = 1 << 20;
/// A dying drive may fail thousands of times; the first ones tell enough.
const MAX_LINES: u32 = 5000;

static OUT: Mutex<Option<(Option<File>, u32)>> = Mutex::new(None);

fn open() -> Option<File> {
    let dir = PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs");
    let path = dir.join("NTFS Bridge.log");
    if path.metadata().is_ok_and(|m| m.len() > MAX_SIZE) {
        let _ = std::fs::rename(&path, dir.join("NTFS Bridge (antigo).log"));
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

pub fn log(line: std::fmt::Arguments) {
    eprintln!("{line}");
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut out = OUT.lock().unwrap_or_else(|p| p.into_inner());
    let (file, lines) = out.get_or_insert_with(|| (open(), 0));
    *lines += 1;
    if let Some(f) = file.as_mut().filter(|_| *lines <= MAX_LINES) {
        let _ = writeln!(f, "{} {line}", utc());
    }
}

/// 2026-12-23T20:37:05Z, by the usual civil-from-days arithmetic.
fn utc() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (days, s) = (secs / 86400 + 719_468, secs % 86400);
    let (era, doe) = (days / 146_097, days % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + (month <= 2) as i64;
    format!("{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}
