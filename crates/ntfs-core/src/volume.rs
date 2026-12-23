use crate::Result;
use serde::Serialize;
use std::io::Read;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Drive {
    /// `disk4s1` on macOS, `E:` on Windows, an image path on Linux.
    pub id: String,
    pub name: String,
    pub total: u64,
    pub free: Option<u64>,
    pub external: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
    pub label: String,
    pub total: u64,
    pub free: u64,
    pub read_only: bool,
    /// Why writing is off: `unclean` or `hibernated`.
    pub read_only_reason: Option<&'static str>,
    /// Where Finder or Explorer shows it. None if only the app can see it.
    pub location: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Dir,
    /// Link, junction, cloud placeholder: listed but never followed.
    Special,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified_ms: i64,
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// Writable if the volume is healthy, otherwise read-only with a reason.
    Auto,
    /// Writable even if it was not closed cleanly.
    ForceWrite,
}

/// An open NTFS volume. Paths use `/` and start at the volume root.
pub trait Volume: Send {
    fn info(&mut self) -> Result<VolumeInfo>;
    fn stat(&mut self, path: &str) -> Result<Entry>;
    fn list(&mut self, path: &str) -> Result<Vec<Entry>>;
    /// An error from `sink` stops the read and is returned.
    fn read(&mut self, path: &str, sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>;
    fn mkdir(&mut self, path: &str) -> Result<()>;
    /// Creates a file that must not exist. Leaves nothing behind on failure.
    fn write_new(&mut self, path: &str, size: u64, modified_ms: i64, source: &mut dyn Read)
        -> Result<()>;
    /// Fails if `to` exists.
    fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    /// Removes a file, a link or an empty directory.
    fn remove(&mut self, path: &str) -> Result<()>;
    /// Called around every group of changes.
    fn begin(&mut self) -> Result<()> {
        Ok(())
    }
    fn commit(&mut self) -> Result<()> {
        Ok(())
    }
    /// Takes the volume out of Finder. Fails with `busy`, leaving everything
    /// as it was, while some program uses it. `close` does not wait for that.
    fn detach(&mut self) -> Result<()> {
        Ok(())
    }
    fn close(self: Box<Self>) -> Result<()>;
}

pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}
