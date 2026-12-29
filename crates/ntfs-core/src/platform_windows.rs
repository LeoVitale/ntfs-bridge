use crate::native::NativeVolume;
use crate::{Drive, Error, OpenMode, Result, Volume, VolumeInfo};
use std::path::PathBuf;
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn narrow(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

/// Label, file system name and flags.
fn volume_information(id: &str) -> Result<(String, String, u32)> {
    let root = wide(&format!("{id}\\"));
    let (mut label, mut fs, mut flags) = ([0u16; 261], [0u16; 261], 0u32);
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((narrow(&label), narrow(&fs), flags))
}

/// Total and available bytes.
fn space(id: &str) -> Result<(u64, u64)> {
    let root = wide(&format!("{id}\\"));
    let (mut avail, mut total) = (0u64, 0u64);
    let ok = unsafe {
        GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, std::ptr::null_mut())
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((total, avail))
}

fn info(id: &str) -> Result<VolumeInfo> {
    let (label, _, flags) = volume_information(id)?;
    let (total, free) = space(id)?;
    let read_only = flags & FILE_READ_ONLY_VOLUME != 0;
    Ok(VolumeInfo {
        label,
        total,
        free,
        read_only,
        read_only_reason: read_only.then_some("read_only"),
        location: Some(format!("{id}\\")),
    })
}

/// NTFS drives other than the one Windows runs from.
pub fn list_drives() -> Result<Vec<Drive>> {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let id = format!("{}:", (b'A' + i) as char);
        let kind = unsafe { GetDriveTypeW(wide(&format!("{id}\\")).as_ptr()) };
        if id.eq_ignore_ascii_case(&system) || !matches!(kind, DRIVE_REMOVABLE | DRIVE_FIXED) {
            continue;
        }
        let Ok((label, fs, _)) = volume_information(&id) else { continue };
        if fs != "NTFS" {
            continue;
        }
        let (total, free) = space(&id)?;
        out.push(Drive {
            name: label,
            total,
            free: Some(free),
            // USB SSDs report as fixed disks, so this only marks pen drives.
            external: kind == DRIVE_REMOVABLE,
            id,
        });
    }
    Ok(out)
}

fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Windows itself holds the drive and tells the person about it.
pub fn open_drive(
    id: &str,
    _mode: OpenMode,
    _left: impl FnOnce(Result<()>) + Send + 'static,
) -> Result<Box<dyn Volume>> {
    if !valid_id(id) {
        return Err(Error::new("not_found", id));
    }
    let (_, fs, _) = volume_information(id)?;
    if fs != "NTFS" {
        return Err(Error::new("not_ntfs", fs));
    }
    let owned = id.to_owned();
    // The \\?\ prefix lifts the 260 character path limit.
    let root = PathBuf::from(format!("\\\\?\\{id}\\"));
    Ok(Box::new(NativeVolume::new(root, move || info(&owned))))
}

/// Opens the "Safely Remove Hardware" window: Windows decides what can be
/// powered off and warns about programs still using the drive.
pub fn eject(_id: &str) -> Result<bool> {
    std::process::Command::new("rundll32.exe")
        .args(["shell32.dll,Control_RunDLL", "hotplug.dll"])
        .spawn()?;
    Ok(false)
}

/// Nothing was taken from the system, so there is nothing to give back.
pub fn hand_back(_id: &str) {}
