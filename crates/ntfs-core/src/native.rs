//! A volume the operating system can already read and write (Windows).

use crate::{Entry, Error, Kind, Result, Volume, VolumeInfo};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

pub struct NativeVolume {
    root: PathBuf,
    info: Box<dyn Fn() -> Result<VolumeInfo> + Send>,
}

impl NativeVolume {
    pub fn new(root: PathBuf, info: impl Fn() -> Result<VolumeInfo> + Send + 'static) -> Self {
        Self { root, info: Box::new(info) }
    }

    fn real(&self, path: &str) -> Result<PathBuf> {
        let mut out = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." || part.contains(['\\', ':']) {
                return Err(Error::new("bad_name", part));
            }
            out.push(part);
        }
        Ok(out)
    }

    fn real_new(&self, path: &str) -> Result<PathBuf> {
        let name = path.rsplit('/').next().unwrap_or("");
        if !valid_windows_name(name) {
            return Err(Error::new("bad_name", name));
        }
        self.real(path)
    }
}

/// Windows silently rewrites some of these ("a." becomes "a"), so refuse
/// them here instead of creating something with another name.
fn valid_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && !stem.ends_with('0'));
    !name.is_empty()
        && !device
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
}

fn entry(name: String, m: &fs::Metadata) -> Entry {
    #[cfg(windows)]
    let (hidden, reparse) = {
        use std::os::windows::fs::MetadataExt;
        (m.file_attributes() & 0x6 != 0, m.file_attributes() & 0x400 != 0)
    };
    #[cfg(not(windows))]
    let (hidden, reparse) = (name.starts_with('.'), m.is_symlink());
    Entry {
        kind: match () {
            _ if reparse => Kind::Special,
            _ if m.is_dir() => Kind::Dir,
            _ => Kind::File,
        },
        size: if m.is_file() { m.len() } else { 0 },
        modified_ms: m.modified().ok().map_or(0, crate::ops::to_ms),
        hidden,
        name,
    }
}

impl Volume for NativeVolume {
    fn info(&mut self) -> Result<VolumeInfo> {
        (self.info)()
    }

    fn stat(&mut self, path: &str) -> Result<Entry> {
        let m = fs::symlink_metadata(self.real(path)?)?;
        Ok(entry(path.rsplit('/').next().unwrap_or("").to_owned(), &m))
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.real(path)?)? {
            let e = e?;
            // A file may vanish or be locked between the two calls.
            if let Ok(m) = e.metadata() {
                out.push(entry(e.file_name().to_string_lossy().into_owned(), &m));
            }
        }
        Ok(out)
    }

    fn read(&mut self, path: &str, sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let mut f = fs::File::open(self.real(path)?)?;
        let mut buf = vec![0; 1 << 20];
        loop {
            match f.read(&mut buf)? {
                0 => return Ok(()),
                n => sink(&buf[..n])?,
            }
        }
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        Ok(fs::create_dir(self.real_new(path)?)?)
    }

    fn write_new(&mut self, path: &str, _size: u64, modified_ms: i64, source: &mut dyn Read)
        -> Result<()> {
        let real = self.real_new(path)?;
        let mut f = fs::File::create_new(&real)?;
        let result = (|| {
            let mut buf = vec![0; 1 << 20];
            loop {
                match source.read(&mut buf).map_err(crate::ops::unwrap_io)? {
                    0 => break,
                    n => f.write_all(&buf[..n])?,
                }
            }
            if modified_ms > 0 {
                f.set_modified(UNIX_EPOCH + Duration::from_millis(modified_ms as u64))?;
            }
            f.sync_all()?;
            Ok(())
        })();
        drop(f);
        if result.is_err() {
            let _ = fs::remove_file(&real);
        }
        result
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let to = self.real_new(to)?;
        if fs::symlink_metadata(&to).is_ok() {
            return Err(Error::new("exists", to.display().to_string()));
        }
        Ok(fs::rename(self.real(from)?, to)?)
    }

    fn remove(&mut self, path: &str) -> Result<()> {
        let real = self.real(path)?;
        let m = fs::symlink_metadata(&real)?;
        // Links to directories need remove_dir on Windows; it does not follow them.
        #[cfg(windows)]
        let dir = std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x10 != 0;
        #[cfg(not(windows))]
        let dir = m.is_dir();
        if dir { fs::remove_dir(real)? } else { fs::remove_file(real)? }
        Ok(())
    }

    fn close(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::valid_windows_name;

    #[test]
    fn windows_names() {
        for ok in ["a.txt", "Relatório 2026.pdf", ".gitignore", "COM0", "console.log"] {
            assert!(valid_windows_name(ok), "{ok}");
        }
        for bad in ["", "a?", "a:b", "nul", "NUL.txt", "com1", "fim.", "fim ", "a/b"] {
            assert!(!valid_windows_name(bad), "{bad}");
        }
    }
}
