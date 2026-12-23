use crate::{Drive, Error, OpenMode, RawVolume, Result, Volume};
use plist::Value;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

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

pub fn open_drive(id: &str, mode: OpenMode) -> Result<Box<dyn Volume>> {
    if !valid_id(id) {
        return Err(Error::new("not_found", id));
    }
    // macOS mounts NTFS read-only by itself. It has to let go first.
    let mounted = !text(&diskutil_plist(&["info", "-plist", id])?, "MountPoint").is_empty();
    if mounted {
        diskutil(&["unmount", id])?;
    }
    let device = format!("/dev/r{id}");
    let opened = open_device(&device).and_then(|fd| RawVolume::open(fd, mode));
    match opened {
        Ok(v) => Ok(Box::new(v)),
        Err(e) => {
            if mounted {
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

/// None if the other side closed without sending a descriptor.
fn receive_fd(socket: &UnixStream) -> Result<Option<OwnedFd>> {
    let mut byte = [0u8; 16];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: byte.len() };
    let mut control = [0u64; 8]; // u64 for alignment
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&control) as _;
    loop {
        let n = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut msg, 0) };
        if n >= 0 {
            break;
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    unsafe {
        let hdr = libc::CMSG_FIRSTHDR(&msg);
        if hdr.is_null()
            || (*hdr).cmsg_level != libc::SOL_SOCKET
            || (*hdr).cmsg_type != libc::SCM_RIGHTS
        {
            return Ok(None);
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(hdr) as *const libc::c_int);
        Ok(Some(OwnedFd::from_raw_fd(fd)))
    }
}

/// True when the drive can be unplugged right away.
pub fn eject(id: &str) -> Result<bool> {
    if !valid_id(id) {
        return Err(Error::new("not_found", id));
    }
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
