//! The only door between the interface and the engine.

use crate::session::Sessions;
use ntfs_core::{Conflict, Drive, Entry, Error, OpenMode, Progress, Result, VolumeInfo};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::ipc::Channel;
use tauri::State;

type Shared<'a> = State<'a, Arc<Sessions>>;

/// Disk work never runs on the interface thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| Error::new("io", e.to_string()))?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnConflict {
    Ask,
    Replace,
    KeepBoth,
    Skip,
}

impl From<OnConflict> for Conflict {
    fn from(c: OnConflict) -> Self {
        match c {
            OnConflict::Ask => Self::Ask,
            OnConflict::Replace => Self::Replace,
            OnConflict::KeepBoth => Self::KeepBoth,
            OnConflict::Skip => Self::Skip,
        }
    }
}

#[derive(Serialize)]
pub struct Folder {
    info: VolumeInfo,
    entries: Vec<Entry>,
}

#[tauri::command]
pub async fn list_drives() -> Result<Vec<Drive>> {
    blocking(ntfs_core::list_drives).await
}

#[tauri::command]
pub async fn open_drive(sessions: Shared<'_>, drive: String, force_write: bool) -> Result<()> {
    let s = sessions.inner().clone();
    let mode = if force_write { OpenMode::ForceWrite } else { OpenMode::Auto };
    blocking(move || s.open(&drive, mode)).await
}

#[tauri::command]
pub async fn list_folder(sessions: Shared<'_>, drive: String, path: String) -> Result<Folder> {
    let s = sessions.inner().clone();
    blocking(move || s.with(&drive, |v| Ok(Folder { entries: v.list(&path)?, info: v.info()? }))).await
}

#[tauri::command]
pub async fn create_folder(sessions: Shared<'_>, drive: String, path: String) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || s.with(&drive, |v| v.create_folder(&path))).await
}

#[tauri::command]
pub async fn move_entry(sessions: Shared<'_>, drive: String, from: String, to: String) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || s.with(&drive, |v| v.move_entry(&from, &to))).await
}

#[tauri::command]
pub async fn copy_to_drive(
    sessions: Shared<'_>,
    drive: String,
    sources: Vec<PathBuf>,
    folder: String,
    on_conflict: OnConflict,
    on_progress: Channel<Progress>,
) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || {
        s.transfer(&drive, |p| drop(on_progress.send(p.clone())), |v, ctl| {
            ntfs_core::import(v, &sources, &folder, on_conflict.into(), ctl)
        })
    })
    .await
}

#[tauri::command]
pub async fn copy_to_computer(
    sessions: Shared<'_>,
    drive: String,
    sources: Vec<String>,
    folder: PathBuf,
    on_conflict: OnConflict,
    on_progress: Channel<Progress>,
) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || {
        s.transfer(&drive, |p| drop(on_progress.send(p.clone())), |v, ctl| {
            ntfs_core::export(v, &sources, &folder, on_conflict.into(), ctl)
        })
    })
    .await
}

#[tauri::command]
pub async fn delete_entries(
    sessions: Shared<'_>,
    drive: String,
    paths: Vec<String>,
    on_progress: Channel<Progress>,
) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || {
        s.transfer(&drive, |p| drop(on_progress.send(p.clone())), |v, ctl| {
            ntfs_core::delete(v, &paths, ctl)
        })
    })
    .await
}

#[tauri::command]
pub fn cancel_transfer(sessions: Shared<'_>) {
    sessions.cancel();
}

#[tauri::command]
pub async fn eject_drive(sessions: Shared<'_>, drive: String) -> Result<bool> {
    let s = sessions.inner().clone();
    if s.is_busy() {
        return Err(Error::new("transfer_running", ""));
    }
    blocking(move || {
        s.close(&drive)?;
        ntfs_core::eject(&drive)
    })
    .await
}

/// Opens the drive in Finder or Explorer.
#[tauri::command]
pub async fn reveal_drive(sessions: Shared<'_>, drive: String) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || {
        let place = s.with(&drive, |v| v.info())?.location;
        let place = place.ok_or_else(|| Error::new("not_found", drive))?;
        let program = if cfg!(windows) { "explorer.exe" } else { "/usr/bin/open" };
        std::process::Command::new(program).arg(place).spawn()?.wait()?;
        Ok(())
    })
    .await
}

/// Open drives whose last files may be incomplete. Each is told once.
#[tauri::command]
pub async fn failed_drives(sessions: Shared<'_>) -> Result<Vec<String>> {
    let s = sessions.inner().clone();
    blocking(move || Ok(s.take_failed())).await
}

/// The drive was pulled out: let go of it. Fails only if files may be
/// incomplete.
#[tauri::command]
pub async fn forget_drive(sessions: Shared<'_>, drive: String) -> Result<()> {
    let s = sessions.inner().clone();
    blocking(move || match s.close(&drive) {
        Err(e) if e.code == "unsaved" => Err(e),
        _ => Ok(()),
    })
    .await
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Pick {
    Files,
    Folders,
    Destination,
}

/// Shows the system's file picker. Empty if the person cancels.
#[tauri::command]
pub async fn pick(app: tauri::AppHandle, what: Pick) -> Result<Vec<PathBuf>> {
    use tauri_plugin_dialog::DialogExt;
    // End-to-end tests cannot click on native windows.
    #[cfg(debug_assertions)]
    if let Ok(list) = std::env::var(match what {
        Pick::Destination => "NTFS_BRIDGE_PICK_DESTINATION",
        _ => "NTFS_BRIDGE_PICK_SOURCES",
    }) {
        return Ok(std::env::split_paths(&list).collect());
    }
    blocking(move || {
        let dialog = app.dialog().file();
        let picked = match what {
            Pick::Files => dialog.blocking_pick_files().unwrap_or_default(),
            Pick::Folders => dialog.blocking_pick_folders().unwrap_or_default(),
            Pick::Destination => dialog.blocking_pick_folder().into_iter().collect(),
        };
        Ok(picked.into_iter().filter_map(|p| p.into_path().ok()).collect())
    })
    .await
}
