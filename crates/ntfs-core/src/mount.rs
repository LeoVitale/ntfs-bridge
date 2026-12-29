//! Puts an open volume in Finder: our own file server on this Mac, mounted
//! with the system's NFS client in the person's home folder. Needs neither
//! administrator rights nor anything installed.

use crate::log::log;
use crate::{Entry, Error, NativeVolume, RawVolume, Result, Server, Volume, VolumeInfo};
use std::ffi::CStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Place {
    InFinder,
    /// Someone is taking it out, or closing it after an eject in Finder.
    Leaving,
    Out,
}

struct Mount {
    path: PathBuf,
    server: Server,
    /// Locked only to look or to change it, never while waiting for the drive.
    place: Mutex<Place>,
    moved: Condvar,
}

/// The app reads and writes through the mounted folder like everyone else, so
/// that Finder and the app never see different contents.
pub struct MountedVolume {
    mount: Arc<Mount>,
    files: NativeVolume,
}

/// Falls back to the volume itself, usable only inside the app, if macOS
/// refuses the mount. The disk also leaves Finder when the drive is unplugged,
/// which `connected` tells even if nobody is using it.
///
/// `left` runs once if the volume goes away without `detach` or `close`, on a
/// thread of its own and after everything is closed, so it may drop the volume.
/// It gets Ok after an eject in Finder, `disconnected` for a drive pulled out
/// with nothing pending, and `unsaved` if changes may be missing.
pub fn show_in_finder(
    mut vol: RawVolume,
    connected: impl Fn() -> bool + Send + 'static,
    left: impl FnOnce(Result<()>) + Send + 'static,
) -> Result<Box<dyn Volume>> {
    let info = vol.info()?;
    let path = match mount_point(&info.label) {
        Ok(p) => p,
        Err(e) => {
            log(format_args!("no folder to mount on: {e}"));
            return Ok(Box::new(vol));
        }
    };
    let server = Server::start(vol)?;
    let result = mount(server.port(), &path, info.read_only);
    server.seal();
    if let Err(e) = result {
        log(format_args!("mount failed: {e}"));
        let _ = std::fs::remove_dir(&path);
        return Ok(Box::new(server.into_volume()?));
    }
    log(format_args!("in Finder: {} of {} bytes free", info.free, info.total));
    let mount = Arc::new(Mount {
        path: path.clone(),
        server,
        place: Mutex::new(Place::InFinder),
        moved: Condvar::new(),
    });
    let watched = mount.clone();
    std::thread::Builder::new()
        .name("mount-watch".into())
        .spawn(move || watched.watch(connected, left))?;
    let owner = mount.clone();
    let files = NativeVolume::new(path, move || {
        let location = Some(owner.path.to_string_lossy().into_owned());
        Ok(VolumeInfo { location, ..owner.server.info()? })
    });
    Ok(Box::new(MountedVolume { mount, files }))
}

impl Mount {
    fn place(&self) -> MutexGuard<'_, Place> {
        self.place.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Waits for an eject under way: only its end tells what was saved.
    fn settled(&self) -> MutexGuard<'_, Place> {
        self.moved
            .wait_while(self.place(), |p| *p == Place::Leaving)
            .unwrap_or_else(|p| p.into_inner())
    }

    fn move_to(&self, place: Place) {
        *self.place() = place;
        self.moved.notify_all();
    }

    fn watch(&self, connected: impl Fn() -> bool, left: impl FnOnce(Result<()>)) {
        for tick in 1u64.. {
            std::thread::sleep(Duration::from_millis(500));
            let gone = !self.server.is_connected() || (tick % 10 == 0 && !connected());
            {
                let mut place = self.place();
                match *place {
                    // By the app, which tells the person itself.
                    Place::Out => return,
                    Place::InFinder if gone || !is_mounted(&self.path) => *place = Place::Leaving,
                    _ => continue,
                }
            }
            let how = if gone {
                log(format_args!("the drive is gone"));
                // The cable was pulled: nothing left to wait for.
                let _ = unmount(&self.path, true);
                self.finish().and(Err(Error::new("disconnected", "the drive is gone")))
            } else {
                log(format_args!("taken out of Finder"));
                self.finish()
            };
            if let Err(e) = &how {
                log(format_args!("it left with an error: {e}"));
            }
            return left(how);
        }
    }

    /// Fails with `busy` while any program has a file open there, unless
    /// forced. Any other failure means that it is out of Finder, but that not
    /// everything was saved.
    fn detach(&self, force: bool) -> Result<()> {
        {
            let mut place = self.settled();
            if *place == Place::Out {
                return self.unsaved().map_or(Ok(()), Err);
            }
            // So that the watcher does not take it for an eject in Finder.
            *place = Place::Leaving;
        }
        if let Err(e) = unmount(&self.path, force) {
            if is_mounted(&self.path) && !force {
                self.move_to(Place::InFinder);
                return Err(e);
            }
        }
        self.finish()
    }

    /// The end of leaving, once it is unmounted.
    fn finish(&self) -> Result<()> {
        let _ = std::fs::remove_dir(&self.path);
        let saved = self.server.stop();
        self.move_to(Place::Out);
        saved
    }

    /// A drive that was merely pulled out has nothing left to report.
    fn unsaved(&self) -> Option<Error> {
        self.server.failure().filter(|e| e.code != "disconnected")
    }
}

impl MountedVolume {
    fn on_files<T>(&mut self, f: impl FnOnce(&mut NativeVolume) -> Result<T>) -> Result<T> {
        // Without this, writes after an eject would land in the empty folder
        // left behind on the Mac's own disk.
        let mounted = *self.mount.settled() == Place::InFinder && is_mounted(&self.mount.path);
        let result = match mounted {
            true => f(&mut self.files),
            false => Err(Error::new("disconnected", "no longer mounted")),
        };
        // All that comes through the mounted folder is that something failed.
        result.map_err(|e| self.mount.server.failure().unwrap_or(e))
    }
}

impl Volume for MountedVolume {
    fn info(&mut self) -> Result<VolumeInfo> {
        self.on_files(|v| v.info())
    }
    fn stat(&mut self, path: &str) -> Result<Entry> {
        self.on_files(|v| v.stat(path))
    }
    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        self.on_files(|v| v.list(path))
    }
    fn read(&mut self, path: &str, sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        self.on_files(|v| v.read(path, sink))
    }
    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.on_files(|v| v.mkdir(path))
    }
    fn write_new(&mut self, path: &str, size: u64, modified_ms: i64, source: &mut dyn Read)
        -> Result<()> {
        self.on_files(|v| v.write_new(path, size, modified_ms, source))
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.on_files(|v| v.rename(from, to))
    }
    fn remove(&mut self, path: &str) -> Result<()> {
        self.on_files(|v| v.remove(path))
    }

    fn detach(&mut self) -> Result<()> {
        self.mount.detach(false)
    }

    fn close(self: Box<Self>) -> Result<()> {
        self.mount.detach(false).or_else(|_| self.mount.detach(true))
    }
}

impl Drop for MountedVolume {
    fn drop(&mut self) {
        let _ = self.mount.detach(true);
    }
}

fn mount(port: u16, path: &Path, read_only: bool) -> Result<()> {
    // hard: a slow drive must not turn into a failed write. deadtimeout: if
    // the app dies, the disk goes away by itself instead of hanging Finder.
    // mutejukebox: being told to try later, which the server does while the
    // drive is slow, is not worth a warning on screen.
    // nordirplus: with it, macOS 26 refuses to add an attribute such as a
    // Finder tag (EPERM, without asking us) to files it has just listed.
    let options = format!(
        "vers=3,tcp,port={port},mountport={port},hard,intr,deadtimeout=60,mutejukebox,locallocks,nordirplus,nonegnamecache,nosuid,\
         rsize={io},wsize={io},readahead=16,{mode}",
        io = crate::nfs::MOUNT_IO,
        mode = if read_only { "ro" } else { "rw" },
    );
    // Finder's sidebar shows the server's name, so give it the drive's. With
    // `localhost` the name is only for show and the address is this Mac. The
    // option is undocumented, hence the second try without it.
    let label = path.file_name().unwrap_or_default().to_string_lossy();
    let named = format!("{options},localhost,inet");
    let source = format!("{}:/", server_name(&label));
    run(Command::new("/sbin/mount_nfs").args(["-o", &named, "--", &source]).arg(path)).or_else(|e| {
        log(format_args!("mount with the drive's name failed: {e}"));
        run(Command::new("/sbin/mount_nfs").args(["-o", &options, "127.0.0.1:/"]).arg(path))
    })
}

/// `mount_nfs` gives these characters a meaning of their own in a server name.
fn server_name(label: &str) -> String {
    let name = label.replace([':', ',', '/', '[', ']', '<', '>'], " ");
    match name.split_whitespace().collect::<Vec<_>>().join(" ") {
        n if n.is_empty() => "NTFS".to_owned(),
        n => n,
    }
}

fn unmount(path: &Path, force: bool) -> Result<()> {
    if force {
        return run(Command::new("/sbin/umount").arg("-f").arg(path));
    }
    // diskutil asks Finder and Spotlight to let go first.
    run(Command::new("/sbin/umount").arg(path))
        .or_else(|_| run(Command::new("/usr/sbin/diskutil").arg("unmount").arg(path)))
        .map_err(|e| Error::new("busy", e.detail))
}

fn run(command: &mut Command) -> Result<()> {
    let out = command.output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = [out.stdout, out.stderr].concat();
    Err(Error::new("io", String::from_utf8_lossy(&text).trim().to_owned()))
}

/// `~/NTFS Bridge/<name of the drive>`. The last part is the name Finder shows.
fn mount_point(label: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| Error::new("io", "HOME is not set"))?;
    let base = Path::new(&home).join("NTFS Bridge");
    std::fs::create_dir_all(&base)?;
    let base = base.canonicalize()?;
    let name = match label.replace('/', ":").trim_matches(['.', ' ']) {
        "" => "NTFS".to_owned(),
        n => n.to_owned(),
    };
    for n in 1..100 {
        let path = base.join(if n == 1 { name.clone() } else { format!("{name} {n}") });
        if is_mounted(&path) {
            continue;
        }
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            // left over from last time, unless someone put files in it
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none()) {
                    return Ok(path);
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::new("exists", base.display().to_string()))
}

/// Asks the kernel's table, which never waits for a file server.
fn is_mounted(path: &Path) -> bool {
    let mut table: Vec<libc::statfs> = Vec::with_capacity(256);
    let size = (table.capacity() * size_of::<libc::statfs>()) as i32;
    let n = unsafe { libc::getfsstat(table.as_mut_ptr(), size, libc::MNT_NOWAIT) };
    if n < 0 {
        // Better to report a later error than a false eject.
        return true;
    }
    unsafe { table.set_len(n as usize) };
    table.iter().any(|m| {
        let on = unsafe { CStr::from_ptr(m.f_mntonname.as_ptr()) };
        on.to_bytes() == path.as_os_str().as_encoded_bytes()
    })
}

#[cfg(test)]
mod tests {
    use super::server_name;

    #[test]
    fn server_names_keep_the_label_readable() {
        assert_eq!(server_name("Fotos e Vídeos"), "Fotos e Vídeos");
        assert_eq!(server_name("A:/b, <c> [d]"), "A b c d");
        assert_eq!(server_name("::"), "NTFS");
    }
}
