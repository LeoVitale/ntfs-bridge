//! One program per drive. macOS lets two of them open the same raw device for
//! writing, and then each overwrites what the other has just written.

use crate::{Error, Result};
use std::fs::{File, OpenOptions, Permissions};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Lasts until it is dropped or this program ends, no matter how. The programs
/// we start do not inherit it, as Rust opens every file that way.
pub struct Claim {
    locked: File,
}

impl Drop for Claim {
    /// Closing the file is not enough. A program that another thread is just
    /// starting has a copy of it for an instant, and that would keep the lock.
    fn drop(&mut self) {
        unsafe { libc::flock(self.locked.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The same for every account on this Mac. Unlike `/tmp`, macOS does not clean
/// it up, which would let a second program lock a new file of the same name.
fn path(id: &str) -> PathBuf {
    Path::new("/var/tmp").join(format!("ntfs-bridge-{id}.lock"))
}

/// Fails with `open_elsewhere` while another program, or this one, has it.
pub fn claim(id: &str) -> Result<Claim> {
    let path = path(id);
    let elsewhere = || Error::new("open_elsewhere", id);
    for _ in 0..10 {
        let file = open(&path).map_err(|e| Error::new("io", format!("{}: {e}", path.display())))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = std::io::Error::last_os_error();
            return Err(if e.kind() == ErrorKind::WouldBlock { elsewhere() } else { e.into() });
        }
        let claim = Claim { locked: file };
        // Someone may have deleted the file just now. A lock on it is worth
        // nothing then, because the next one to come makes another.
        let (mine, current) = (claim.locked.metadata()?, std::fs::symlink_metadata(&path));
        if current.is_ok_and(|c| (c.dev(), c.ino()) == (mine.dev(), mine.ino())) {
            return Ok(claim);
        }
    }
    Err(elsewhere())
}

/// Reading is enough to lock it, so it may belong to another account.
fn open(path: &Path) -> std::io::Result<File> {
    let existing = || {
        // Anyone can put things in that folder: no links, and no waiting.
        let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        OpenOptions::new().read(true).custom_flags(flags).open(path)
    };
    match existing() {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        other => return other,
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(f) => {
            f.set_permissions(Permissions::from_mode(0o644))?;
            Ok(f)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => existing(),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    /// Of a drive that no Mac has. The file goes away at the end.
    struct Id(String);
    impl Id {
        fn new(n: u32) -> Self {
            Self(format!("disk7{}s{n}", std::process::id()))
        }
    }
    impl Drop for Id {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(path(&self.0));
        }
    }

    fn refused(id: &str) -> bool {
        claim(id).err().is_some_and(|e| e.code == "open_elsewhere")
    }

    #[test]
    fn one_at_a_time() {
        let (a, b) = (Id::new(1), Id::new(2));
        let held = claim(&a.0).unwrap();
        assert!(refused(&a.0));
        claim(&b.0).unwrap();
        drop(held);
        claim(&a.0).unwrap();
        // whoever comes from another account can still read, and so lock, it
        assert_eq!(path(&a.0).metadata().unwrap().mode() & 0o777, 0o644);
    }

    /// It has a copy of every open file until it takes over.
    #[test]
    fn a_program_being_started_does_not_keep_the_drive() {
        let id = Id::new(6);
        let held = claim(&id.0).unwrap();
        let copy = held.locked.try_clone().unwrap();
        drop(held);
        let _next = claim(&id.0).unwrap();
        // Nor does it take the drive from whoever has it by then.
        drop(copy);
        assert!(refused(&id.0));
    }

    #[test]
    fn a_deleted_file_does_not_let_two_in() {
        let id = Id::new(3);
        let first = claim(&id.0).unwrap();
        drop(first);
        std::fs::remove_file(path(&id.0)).unwrap();
        let _held = claim(&id.0).unwrap();
        assert!(refused(&id.0));
    }

    /// Refused before macOS is asked for anything, which would answer that
    /// there is no such drive.
    #[test]
    fn a_claimed_drive_is_neither_opened_nor_ejected() {
        let id = Id::new(4);
        let _held = claim(&id.0).unwrap();
        let open = crate::open_drive(&id.0, crate::OpenMode::Auto, |_| {});
        assert_eq!(open.err().unwrap().code, "open_elsewhere");
        assert_eq!(crate::eject(&id.0).unwrap_err().code, "open_elsewhere");
    }

    const HOLD: &str = "NTFS_BRIDGE_TEST_HOLD";

    /// Not a test by itself: the other program in the one below.
    #[test]
    fn holder() {
        let Ok(id) = std::env::var(HOLD) else { return };
        let _held = claim(&id).unwrap();
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        println!("\nHELD {}", child.id());
        child.wait().unwrap();
    }

    #[test]
    fn killing_the_program_frees_the_drive() {
        let id = Id::new(5);
        let mut other = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "claim::tests::holder", "--nocapture"])
            .env(HOLD, &id.0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(other.stdout.take().unwrap()).lines();
        let child: i32 = lines
            .find_map(|l| l.unwrap().strip_prefix("HELD ").map(|n| n.parse().unwrap()))
            .expect("the other program did not start");
        let while_open = refused(&id.0);
        other.kill().unwrap();
        other.wait().unwrap();
        // The program it had started is still running, and does not have it.
        let freed = claim(&id.0).is_ok();
        let running = unsafe { libc::kill(child, 0) } == 0;
        unsafe { libc::kill(child, libc::SIGKILL) };
        assert!(while_open && freed && running, "{while_open} {freed} {running}");
    }
}
