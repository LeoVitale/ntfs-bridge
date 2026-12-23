//! Copies and deletions of whole trees, with progress and cancellation.

use crate::{join, Error, Kind, Result, Volume};
use serde::Serialize;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
}

/// How a running operation talks to its owner.
pub trait Control {
    fn cancelled(&self) -> bool;
    fn progress(&self, p: &Progress);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// Stop with `exists` before anything is copied.
    Ask,
    Replace,
    /// "photo.jpg" becomes "photo (2).jpg".
    KeepBoth,
    Skip,
}

pub(crate) fn to_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}

/// `Read` can only fail with io::Error; this carries ours through it.
pub(crate) fn unwrap_io(e: std::io::Error) -> Error {
    match e.get_ref().and_then(|r| r.downcast_ref::<Error>()) {
        Some(inner) => inner.clone(),
        None => e.into(),
    }
}

fn check_cancel(ctl: &dyn Control) -> Result<()> {
    if ctl.cancelled() {
        return Err(Error::new("cancelled", ""));
    }
    Ok(())
}

/// Runs `f` between begin and commit. Commit also runs after a failure, as
/// every step in `f` leaves the volume consistent.
fn changing<T>(vol: &mut dyn Volume, f: impl FnOnce(&mut dyn Volume) -> Result<T>) -> Result<T> {
    vol.begin()?;
    let result = f(vol);
    let commit = vol.commit();
    let value = result?;
    commit?;
    Ok(value)
}

struct Step {
    from: PathBuf,
    /// Relative to the destination directory, with `/`.
    to: String,
    size: u64,
    modified_ms: i64,
    dir: bool,
}

fn plan_import(path: &Path, to: String, out: &mut Vec<Step>, ctl: &dyn Control) -> Result<()> {
    check_cancel(ctl)?;
    let m = fs::symlink_metadata(path)?;
    if m.is_symlink() {
        return Ok(()); // links to this computer mean nothing on the drive
    }
    out.push(Step {
        from: path.to_owned(),
        to: to.clone(),
        size: if m.is_file() { m.len() } else { 0 },
        modified_ms: m.modified().map_or(0, to_ms),
        dir: m.is_dir(),
    });
    if m.is_dir() {
        for e in fs::read_dir(path)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            // Finder bookkeeping that only clutters the drive on Windows.
            if name == ".DS_Store" || name.starts_with("._") {
                continue;
            }
            plan_import(&e.path(), join(&to, &name), out, ctl)?;
        }
    }
    Ok(())
}

struct Tracked<'a, R> {
    inner: R,
    ctl: &'a dyn Control,
    p: &'a mut Progress,
}

impl<R: Read> Read for Tracked<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        check_cancel(self.ctl).map_err(std::io::Error::other)?;
        let n = self.inner.read(buf)?;
        self.p.bytes_done += n as u64;
        self.ctl.progress(self.p);
        Ok(n)
    }
}

fn exists(vol: &mut dyn Volume, path: &str) -> Result<bool> {
    match vol.stat(path) {
        Ok(_) => Ok(true),
        Err(e) if e.code == "not_found" => Ok(false),
        Err(e) => Err(e),
    }
}

fn numbered(name: &str, n: u32) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({n}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({n})"),
    }
}

fn free_name(name: &str, mut taken: impl FnMut(&str) -> Result<bool>) -> Result<String> {
    for n in 2..10_000 {
        let candidate = numbered(name, n);
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(Error::new("exists", name))
}

fn base_name(path: &Path) -> Result<String> {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::new("bad_name", path.display().to_string()))
}

/// Copies files and folders from this computer into `dest` on the volume.
pub fn import(
    vol: &mut dyn Volume,
    sources: &[PathBuf],
    dest: &str,
    conflict: Conflict,
    ctl: &dyn Control,
) -> Result<()> {
    let mut steps = Vec::new();
    let mut clashes = Vec::new();
    for src in sources {
        let mut name = base_name(src)?;
        if exists(vol, &join(dest, &name))? {
            match conflict {
                Conflict::Ask => {
                    clashes.push(name);
                    continue;
                }
                Conflict::Skip => continue,
                Conflict::KeepBoth => name = free_name(&name, |c| exists(vol, &join(dest, c)))?,
                Conflict::Replace => {}
            }
        }
        plan_import(src, name, &mut steps, ctl)?;
    }
    if !clashes.is_empty() {
        return Err(Error::new("exists", clashes.join("\n")));
    }

    let mut p = Progress {
        files_total: steps.iter().filter(|s| !s.dir).count() as u64,
        bytes_total: steps.iter().map(|s| s.size).sum(),
        ..Default::default()
    };
    // Each file also needs up to one cluster of slack and its own record.
    let needed = p.bytes_total + steps.len() as u64 * 5120;
    if needed > vol.info()?.free {
        return Err(Error::new("no_space", needed.to_string()));
    }

    changing(vol, |vol| {
        for step in &steps {
            check_cancel(ctl)?;
            let target = join(dest, &step.to);
            p.current = step.to.clone();
            ctl.progress(&p);
            let old = match vol.stat(&target) {
                Ok(e) => Some(e.kind),
                Err(e) if e.code == "not_found" => None,
                Err(e) => return Err(e),
            };
            if step.dir {
                match old {
                    None => vol.mkdir(&target)?,
                    Some(Kind::Dir) => {} // merge
                    Some(_) => return Err(Error::new("wrong_kind", step.to.clone())),
                }
                continue;
            }
            if old.is_some_and(|k| k != Kind::File) {
                return Err(Error::new("wrong_kind", step.to.clone()));
            }
            let file = fs::File::open(&step.from)?;
            let mut reader = Tracked { inner: file, ctl, p: &mut p };
            put_file(vol, &target, step.size, step.modified_ms, &mut reader, old.is_some())?;
            p.files_done += 1;
            ctl.progress(&p);
        }
        Ok(())
    })
}

/// Writes under a temporary name first, so the final name only ever holds a
/// complete file and a failed replacement keeps the old one.
fn put_file(
    vol: &mut dyn Volume,
    target: &str,
    size: u64,
    modified_ms: i64,
    source: &mut dyn Read,
    replace: bool,
) -> Result<()> {
    let dir = target.rsplit_once('/').map_or("", |(d, _)| d);
    let tmp = temp_path(vol, dir, "tmp")?;
    vol.write_new(&tmp, size, modified_ms, source)?;
    let old = if replace {
        let old = temp_path(vol, dir, "old")?;
        if let Err(e) = vol.rename(target, &old) {
            let _ = vol.remove(&tmp);
            return Err(e);
        }
        Some(old)
    } else {
        None
    };
    if let Err(e) = vol.rename(&tmp, target) {
        let _ = vol.remove(&tmp);
        if let Some(old) = old {
            let _ = vol.rename(&old, target);
        }
        return Err(e);
    }
    match old {
        Some(old) => vol.remove(&old),
        None => Ok(()),
    }
}

fn temp_path(vol: &mut dyn Volume, dir: &str, ext: &str) -> Result<String> {
    for n in 0..10_000 {
        let path = join(dir, &format!(".ntfs-bridge-{n}.{ext}"));
        if !exists(vol, &path)? {
            return Ok(path);
        }
    }
    Err(Error::new("exists", dir))
}

fn plan_export(
    vol: &mut dyn Volume,
    path: &str,
    to: PathBuf,
    out: &mut Vec<(String, PathBuf, crate::Entry)>,
    ctl: &dyn Control,
) -> Result<()> {
    check_cancel(ctl)?;
    let e = vol.stat(path)?;
    let dir = e.kind == Kind::Dir;
    if e.kind == Kind::Special {
        // Inside a folder a link is skipped; chosen directly it is an error.
        return if out.is_empty() { Err(Error::new("special_file", path)) } else { Ok(()) };
    }
    out.push((path.to_owned(), to.clone(), e));
    if dir {
        for child in vol.list(path)? {
            // Names come from the drive: never let one escape the folder.
            if child.name.contains(['/', '\0']) || child.name == ".." {
                continue;
            }
            plan_export(vol, &join(path, &child.name), to.join(&child.name), out, ctl)?;
        }
    }
    Ok(())
}

/// Copies files and folders from the volume to a folder on this computer.
pub fn export(
    vol: &mut dyn Volume,
    sources: &[String],
    dest: &Path,
    conflict: Conflict,
    ctl: &dyn Control,
) -> Result<()> {
    let mut steps = Vec::new();
    let mut clashes = Vec::new();
    for src in sources {
        let mut name = src.rsplit('/').next().unwrap_or("").to_owned();
        if name.is_empty() {
            return Err(Error::new("bad_name", src));
        }
        if fs::symlink_metadata(dest.join(&name)).is_ok() {
            match conflict {
                Conflict::Ask => {
                    clashes.push(name);
                    continue;
                }
                Conflict::Skip => continue,
                Conflict::KeepBoth => {
                    name = free_name(&name, |c| Ok(fs::symlink_metadata(dest.join(c)).is_ok()))?
                }
                Conflict::Replace => {}
            }
        }
        let mut part = Vec::new();
        plan_export(vol, src, dest.join(name), &mut part, ctl)?;
        steps.append(&mut part);
    }
    if !clashes.is_empty() {
        return Err(Error::new("exists", clashes.join("\n")));
    }

    let mut p = Progress {
        files_total: steps.iter().filter(|s| s.2.kind == Kind::File).count() as u64,
        bytes_total: steps.iter().map(|s| s.2.size).sum(),
        ..Default::default()
    };
    for (from, to, e) in &steps {
        check_cancel(ctl)?;
        p.current = e.name.clone();
        ctl.progress(&p);
        if e.kind == Kind::Dir {
            if !to.is_dir() {
                fs::create_dir(to)?;
            }
            continue;
        }
        if to.is_dir() {
            return Err(Error::new("wrong_kind", to.display().to_string()));
        }
        // Same rule as put_file: the final name only holds complete files.
        let tmp = to.with_file_name(format!(".ntfs-bridge-{}.tmp", std::process::id()));
        let result = (|| {
            let mut f = fs::File::create(&tmp)?;
            vol.read(from, &mut |data| {
                check_cancel(ctl)?;
                f.write_all(data)?;
                p.bytes_done += data.len() as u64;
                ctl.progress(&p);
                Ok(())
            })?;
            if e.modified_ms > 0 {
                f.set_modified(UNIX_EPOCH + Duration::from_millis(e.modified_ms as u64))?;
            }
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, to)?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        p.files_done += 1;
        ctl.progress(&p);
    }
    Ok(())
}

fn plan_delete(vol: &mut dyn Volume, path: &str, out: &mut Vec<String>) -> Result<()> {
    if vol.stat(path)?.kind == Kind::Dir {
        for child in vol.list(path)? {
            plan_delete(vol, &join(path, &child.name), out)?;
        }
    }
    out.push(path.to_owned()); // children first
    Ok(())
}

/// Deletes for good: NTFS has no recycle bin outside Windows.
pub fn delete(vol: &mut dyn Volume, paths: &[String], ctl: &dyn Control) -> Result<()> {
    let mut all = Vec::new();
    for path in paths {
        if path.trim_matches('/').is_empty() {
            return Err(Error::new("denied", "volume root"));
        }
        plan_delete(vol, path, &mut all)?;
    }
    let mut p = Progress { files_total: all.len() as u64, ..Default::default() };
    changing(vol, |vol| {
        for path in &all {
            check_cancel(ctl)?;
            p.current = path.rsplit('/').next().unwrap_or("").to_owned();
            vol.remove(path)?;
            p.files_done += 1;
            ctl.progress(&p);
        }
        Ok(())
    })
}

impl dyn Volume + '_ {
    /// Creates a folder as one complete change.
    pub fn create_folder(&mut self, path: &str) -> Result<()> {
        changing(self, |v| v.mkdir(path))
    }

    /// Renames or moves within the volume.
    pub fn move_entry(&mut self, from: &str, to: &str) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let (f, t) = (from.to_lowercase(), to.to_lowercase());
        if t.starts_with(&format!("{f}/")) {
            return Err(Error::new("into_itself", to));
        }
        changing(self, |v| {
            if f != t {
                return v.rename(from, to);
            }
            // Only the case changes: both spellings are the same name on
            // NTFS, so go through a temporary one.
            let dir = from.rsplit_once('/').map_or("", |(d, _)| d);
            let tmp = temp_path(v, dir, "tmp")?;
            v.rename(from, &tmp)?;
            v.rename(&tmp, to).inspect_err(|_| {
                let _ = v.rename(&tmp, from);
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::numbered;

    #[test]
    fn numbered_names() {
        assert_eq!(numbered("foto.jpg", 2), "foto (2).jpg");
        assert_eq!(numbered("pasta", 3), "pasta (3)");
        assert_eq!(numbered(".env", 2), ".env (2)");
    }
}
