use crate::claim::claim;
use crate::fd_passing::receive_fd;
use crate::mount::show_in_finder;
use crate::{Drive, Error, OpenMode, RawVolume, Result, Volume};
use plist::Value;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::Arc;

fn diskutil(args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("/usr/sbin/diskutil").args(args).output()?;
    if !out.status.success() {
        let text = [out.stdout, out.stderr].concat();
        let text = String::from_utf8_lossy(&text).trim().to_owned();
        let code = if text.contains("in use") || text.contains("dissented") { "busy" } else { "io" };
        return Err(Error::new(code, text));
    }
    Ok(out.stdout)
}

fn diskutil_plist(args: &[&str]) -> Result<Value> {
    Value::from_reader_xml(diskutil(args)?.as_slice())
        .map_err(|e| Error::new("io", format!("diskutil: {e}")))
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.as_dictionary().and_then(|d| d.get(key)).and_then(Value::as_string).unwrap_or("")
}

fn flag(v: &Value, key: &str) -> bool {
    v.as_dictionary().and_then(|d| d.get(key)).and_then(Value::as_boolean).unwrap_or(false)
}

fn number(v: &Value, key: &str) -> u64 {
    v.as_dictionary()
        .and_then(|d| d.get(key))
        .and_then(Value::as_unsigned_integer)
        .unwrap_or(0)
}

/// Identifiers of whole disks and partitions that could hold NTFS.
fn candidates(list: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let disks = list
        .as_dictionary()
        .and_then(|d| d.get("AllDisksAndPartitions"))
        .and_then(Value::as_array);
    for disk in disks.into_iter().flatten() {
        let parts = disk.as_dictionary().and_then(|d| d.get("Partitions")).and_then(Value::as_array);
        match parts {
            Some(parts) if !parts.is_empty() => {
                for p in parts {
                    if matches!(text(p, "Content"), "Windows_NTFS" | "Microsoft Basic Data") {
                        out.push(text(p, "DeviceIdentifier").to_owned());
                    }
                }
            }
            // A drive formatted without a partition table.
            _ => out.push(text(disk, "DeviceIdentifier").to_owned()),
        }
    }
    out.retain(|id| valid_id(id));
    out
}

fn is_ntfs(info: &Value) -> bool {
    text(info, "FilesystemType").eq_ignore_ascii_case("ntfs")
        || (text(info, "FilesystemType").is_empty() && text(info, "Content") == "Windows_NTFS")
}

pub fn list_drives() -> Result<Vec<Drive>> {
    let list = diskutil_plist(&["list", "-plist"])?;
    let mut out = Vec::new();
    for id in candidates(&list) {
        // The drive may be pulled out between the two calls.
        let Ok(info) = diskutil_plist(&["info", "-plist", &id]) else { continue };
        if !is_ntfs(&info) {
            continue;
        }
        let mounted = !text(&info, "MountPoint").is_empty();
        out.push(Drive {
            name: text(&info, "VolumeName").to_owned(),
            total: number(&info, "TotalSize").max(number(&info, "Size")),
            free: mounted.then(|| number(&info, "FreeSpace")),
            external: !flag(&info, "Internal"),
            id,
        });
    }
    Ok(out)
}

/// `disk4` or `disk4s1`: nothing else may reach a command line or /dev.
fn valid_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("disk") else { return false };
    let mut parts = rest.split('s');
    let digits = |s: Option<&str>| s.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    digits(parts.next()) && parts.all(|p| digits(Some(p)))
}

/// `left` runs if the drive goes away without the app asking for it: Ok after
/// an eject in Finder, `disconnected`, or `unsaved` if changes may be missing.
pub fn open_drive(
    id: &str,
    mode: OpenMode,
    left: impl FnOnce(Result<()>) + Send + 'static,
) -> Result<Box<dyn Volume>> {
    if !valid_id(id) {
        return Err(Error::new("not_found", id));
    }
    // Before anything else, so that a drive in use elsewhere stays untouched.
    // Kept here too, until macOS has it back if this fails.
    let claim = Arc::new(claim(id)?);
    // macOS mounts NTFS read-only by itself. It has to let go first.
    let mounted = !text(&diskutil_plist(&["info", "-plist", id])?, "MountPoint").is_empty();
    if mounted {
        diskutil(&["unmount", id])?;
    }
    let device = format!("/dev/r{id}");
    let opened = open_device(&device)
        .and_then(|fd| RawVolume::open(fd, mode))
        .map(|v| v.holding(claim.clone()));
    let owned = id.to_owned();
    let connected = {
        let id = id.to_owned();
        // An unanswered question is no reason to take the drive away.
        move || diskutil_plist(&["list", "-plist"]).map_or(true, |l| candidates(&l).contains(&id))
    };
    let left = move |how: Result<()>| {
        // Ejected in Finder means "I am about to unplug it": power it down too.
        // One that just failed is better left alone.
        if how.is_ok() {
            let _ = eject(&owned);
        }
        left(how);
    };
    match opened.and_then(|v| show_in_finder(v, connected, left)) {
        Ok(v) => Ok(v),
        Err(e) => {
            // One that just failed is better left alone.
            if mounted && !matches!(e.code, "disconnected" | "unsaved") {
                hand_back(id);
            }
            Err(e)
        }
    }
}

fn open_device(device: &str) -> Result<OwnedFd> {
    // Besides working when run as root, this makes macOS show its one-time
    // "access removable volumes" question for this app.
    match std::fs::OpenOptions::new().read(true).write(true).open(device) {
        Ok(f) => Ok(f.into()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => authopen(device),
        Err(e) => Err(e.into()),
    }
}

/// Asks for an administrator password and receives the open device. Only
/// Apple's tool runs with privileges, never this app.
fn authopen(device: &str) -> Result<OwnedFd> {
    let (ours, theirs) = UnixStream::pair()?;
    let mut child = Command::new("/usr/libexec/authopen")
        .args(["-stdoutpipe", "-o", &libc::O_RDWR.to_string(), device])
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(theirs)))
        .stderr(Stdio::piped())
        .spawn()?;
    let fd = receive_fd(&ours);
    let mut detail = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut detail);
    }
    child.wait()?;
    fd?.ok_or_else(|| {
        let busy = detail.contains("busy");
        Error::new(if busy { "busy" } else { "denied" }, detail.trim().to_owned())
    })
}

/// True when the drive can be unplugged right away.
pub fn eject(id: &str) -> Result<bool> {
    if !valid_id(id) {
        return Err(Error::new("not_found", id));
    }
    // Another program may still have changes to save on it.
    let _claim = claim(id)?;
    diskutil(&["eject", id]).map(|_| true)
}

/// Lets macOS mount the drive again, so it returns to Finder.
pub fn hand_back(id: &str) {
    if valid_id(id) {
        let _ = diskutil(&["mount", id]);
    }
}

#[cfg(test)]
mod tests {
    use super::valid_id;

    #[test]
    fn ids() {
        assert!(valid_id("disk4") && valid_id("disk12s3") && valid_id("disk3s1s1"));
        for bad in ["", "disk", "disk4s", "disks1", "disk4/../x", "/dev/disk4", "disk4 -force"] {
            assert!(!valid_id(bad), "{bad}");
        }
    }
}
