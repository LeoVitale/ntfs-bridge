//! Access by file reference and by byte range: what a mounted volume needs,
//! as opposed to the whole files the app copies.

use super::*;

/// Record number plus sequence number, so a reused record is noticed.
pub type Ref = u64;

/// NTFS time: 100 ns units since 1601.
pub type Ticks = i64;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct NbNode {
    size: i64,
    allocated: i64,
    created: i64,
    modified: i64,
    changed: i64,
    accessed: i64,
    parent: u64,
    attrs: u32,
    kind: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct Node {
    pub kind: Kind,
    pub parent: Ref,
    pub size: u64,
    pub allocated: u64,
    pub modified: Ticks,
    pub changed: Ticks,
    pub accessed: Ticks,
    pub hidden: bool,
}

type RefCb = extern "C" fn(*mut c_void, *const c_char, u64) -> c_int;

extern "C" {
    fn nb_root(v: *mut NbVol) -> u64;
    fn nb_node_get(v: *mut NbVol, node: u64, out: *mut NbNode) -> c_int;
    fn nb_child(v: *mut NbVol, dir: u64, name: *const c_char, out: *mut u64) -> c_int;
    fn nb_children(v: *mut NbVol, dir: u64, cb: RefCb, ctx: *mut c_void) -> c_int;
    fn nb_pread(v: *mut NbVol, node: u64, buf: *mut c_void, len: usize, off: i64) -> i64;
    fn nb_pwrite(v: *mut NbVol, node: u64, buf: *const c_void, len: usize, off: i64) -> c_int;
    fn nb_truncate(v: *mut NbVol, node: u64, size: i64) -> c_int;
    fn nb_set_times(v: *mut NbVol, node: u64, modified: i64, accessed: i64) -> c_int;
    fn nb_create_at(v: *mut NbVol, dir: u64, name: *const c_char, is_dir: c_int, out: *mut u64)
        -> c_int;
    fn nb_save(v: *mut NbVol) -> c_int;
    fn nb_remove_at(v: *mut NbVol, dir: u64, name: *const c_char) -> c_int;
    fn nb_move_at(
        v: *mut NbVol,
        from_dir: u64,
        from: *const c_char,
        to_dir: u64,
        to: *const c_char,
    ) -> c_int;
}

extern "C" fn on_ref(ctx: *mut c_void, name: *const c_char, node: u64) -> c_int {
    let (list, name) = unsafe { (&mut *(ctx as *mut Vec<(String, Ref)>), CStr::from_ptr(name)) };
    list.push((name.to_string_lossy().into_owned(), node));
    0
}

impl RawVolume {
    pub fn root(&mut self) -> Ref {
        unsafe { nb_root(self.ptr()) }
    }

    pub fn node(&mut self, node: Ref) -> Result<Node> {
        let mut n = NbNode::default();
        self.check(unsafe { nb_node_get(self.ptr(), node, &mut n) })?;
        Ok(Node {
            kind: kind(n.kind),
            parent: n.parent,
            size: n.size.max(0) as u64,
            allocated: n.allocated.max(0) as u64,
            modified: n.modified,
            changed: n.changed,
            accessed: n.accessed,
            hidden: n.attrs & 0x6 != 0,
        })
    }

    /// Finds a name in whichever Unicode form it was stored, and returns the
    /// form that matched.
    fn find(&mut self, dir: Ref, name: &str) -> Result<(CString, Ref)> {
        let mut last = Error::new("not_found", name);
        for spelling in [name.to_owned(), name.nfc().collect(), name.nfd().collect()] {
            let c = as_is(&spelling)?;
            let mut out = 0;
            match self.check(unsafe { nb_child(self.ptr(), dir, c.as_ptr(), &mut out) }) {
                Ok(()) => return Ok((c, out)),
                Err(e) if e.code == "not_found" => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    pub fn child(&mut self, dir: Ref, name: &str) -> Result<Ref> {
        self.find(dir, name).map(|(_, r)| r)
    }

    pub fn children(&mut self, dir: Ref) -> Result<Vec<(String, Ref)>> {
        let mut out: Vec<(String, Ref)> = Vec::new();
        let ctx = (&mut out as *mut Vec<(String, Ref)>).cast();
        self.check(unsafe { nb_children(self.ptr(), dir, on_ref, ctx) })?;
        Ok(out)
    }

    /// Shorter than `len` only at the end of the file.
    pub fn read_at(&mut self, node: Ref, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let offset = signed(offset)?;
        let n = unsafe { nb_pread(self.ptr(), node, buf.as_mut_ptr().cast(), len, offset) };
        if n < 0 {
            self.check(n as c_int)?;
        }
        buf.truncate(n as usize);
        Ok(buf)
    }

    pub fn write_at(&mut self, node: Ref, offset: u64, data: &[u8]) -> Result<()> {
        let offset = signed(offset)?;
        self.check(unsafe { nb_pwrite(self.ptr(), node, data.as_ptr().cast(), data.len(), offset) })
    }

    pub fn truncate(&mut self, node: Ref, size: u64) -> Result<()> {
        let size = signed(size)?;
        self.check(unsafe { nb_truncate(self.ptr(), node, size) })
    }

    pub fn set_times(&mut self, node: Ref, modified: Option<Ticks>, accessed: Option<Ticks>)
        -> Result<()> {
        let (m, a) = (modified.unwrap_or(0), accessed.unwrap_or(0));
        self.check(unsafe { nb_set_times(self.ptr(), node, m, a) })
    }

    pub fn create(&mut self, dir: Ref, name: &str, kind: Kind) -> Result<Ref> {
        // The library only knows about the composed form it is about to write.
        match self.find(dir, name) {
            Ok(_) => return Err(Error::new("exists", name)),
            Err(e) if e.code == "not_found" => {}
            Err(e) => return Err(e),
        }
        let c = composed(name)?;
        let mut out = 0;
        let is_dir = (kind == Kind::Dir) as c_int;
        self.check(unsafe { nb_create_at(self.ptr(), dir, c.as_ptr(), is_dir, &mut out) })?;
        Ok(out)
    }

    /// Removes a file or an empty directory.
    pub fn unlink(&mut self, dir: Ref, name: &str) -> Result<()> {
        let (c, _) = self.find(dir, name)?;
        self.check(unsafe { nb_remove_at(self.ptr(), dir, c.as_ptr()) })
    }

    fn move_at(&mut self, from_dir: Ref, from: &CStr, to_dir: Ref, to: &CStr) -> Result<()> {
        self.check(unsafe { nb_move_at(self.ptr(), from_dir, from.as_ptr(), to_dir, to.as_ptr()) })
    }

    /// Like rename(2): replaces a file, or an empty directory by a directory.
    pub fn replace(&mut self, from_dir: Ref, from: &str, to_dir: Ref, to: &str) -> Result<()> {
        let (from, source) = self.find(from_dir, from)?;
        let new = composed(to)?;
        let source_is_dir = self.node(source)?.kind == Kind::Dir;
        if source_is_dir {
            self.refuse_cycle(source, to_dir)?;
        }
        let (old, target) = match self.find(to_dir, to) {
            Err(e) if e.code == "not_found" => return self.move_at(from_dir, &from, to_dir, &new),
            other => other?,
        };
        if target == source {
            if from_dir == to_dir {
                if from == new {
                    return Ok(());
                }
                // "foto.jpg" to "Foto.jpg": the same name as far as NTFS knows.
                let tmp = self.unused_name(to_dir)?;
                self.move_at(from_dir, &from, to_dir, &tmp)?;
                let done = self.move_at(to_dir, &tmp, to_dir, &new);
                if done.is_err() {
                    self.move_at(to_dir, &tmp, from_dir, &from)?;
                }
                return done;
            }
            // Two hard links to one file: rename(2) leaves both.
            return Ok(());
        }
        let target_is_dir = self.node(target)?.kind == Kind::Dir;
        if source_is_dir != target_is_dir {
            return Err(Error::new("exists", to));
        }
        if target_is_dir && !self.children(target)?.is_empty() {
            return Err(Error::new("not_empty", to));
        }
        // This is how programs save a document. After a power cut one of the two
        // has to be there, so the new one is safe before the old one goes.
        self.check(unsafe { nb_save(self.ptr()) })?;
        // Set the old one aside instead of deleting it, to undo on failure.
        let aside = self.unused_name(to_dir)?;
        self.move_at(to_dir, &old, to_dir, &aside)?;
        if let Err(e) = self.move_at(from_dir, &from, to_dir, &new) {
            self.move_at(to_dir, &aside, to_dir, &old)?;
            return Err(e);
        }
        self.check(unsafe { nb_remove_at(self.ptr(), to_dir, aside.as_ptr()) })
    }

    /// For the instant between two renames.
    fn unused_name(&mut self, dir: Ref) -> Result<CString> {
        for n in 1..1000 {
            let name = format!(".ntfs-bridge-moving-{n}.tmp");
            match self.child(dir, &name) {
                Err(e) if e.code == "not_found" => return as_is(&name),
                other => other?,
            };
        }
        Err(Error::new("exists", "temporary names"))
    }

    fn refuse_cycle(&mut self, source: Ref, mut dir: Ref) -> Result<()> {
        let root = self.root();
        while dir != root {
            if dir == source {
                return Err(Error::new("into_itself", ""));
            }
            let parent = self.node(dir)?.parent;
            if parent == dir {
                break;
            }
            dir = parent;
        }
        Ok(())
    }
}

fn signed(n: u64) -> Result<i64> {
    i64::try_from(n).map_err(|_| Error::new("too_large", n.to_string()))
}
