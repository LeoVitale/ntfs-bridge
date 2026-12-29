//! Development and tests: disk images listed in NTFS_BRIDGE_IMAGES.

use crate::{Drive, OpenMode, RawVolume, Result, Volume};
use std::fs::OpenOptions;

pub fn list_drives() -> Result<Vec<Drive>> {
    let list = std::env::var("NTFS_BRIDGE_IMAGES").unwrap_or_default();
    Ok(list
        .split(':')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let info = OpenOptions::new()
                .read(true)
                .open(p)
                .map_err(Into::into)
                .and_then(|f| RawVolume::open(f.into(), OpenMode::Auto))
                .and_then(|mut v| v.info());
            Drive {
                id: p.to_owned(),
                name: info.as_ref().map(|i| i.label.clone()).unwrap_or_default(),
                total: info.as_ref().map(|i| i.total).unwrap_or(0),
                free: info.ok().map(|i| i.free),
                external: true,
            }
        })
        .collect())
}

/// Only the app uses it here, so it never leaves by itself.
pub fn open_drive(
    id: &str,
    mode: OpenMode,
    _left: impl FnOnce(Result<()>) + Send + 'static,
) -> Result<Box<dyn Volume>> {
    let f = OpenOptions::new().read(true).write(true).open(id)?;
    Ok(Box::new(RawVolume::open(f.into(), mode)?))
}

pub fn eject(_id: &str) -> Result<bool> {
    Ok(true)
}

/// Nothing was taken from the system, so there is nothing to give back.
pub fn hand_back(_id: &str) {}
