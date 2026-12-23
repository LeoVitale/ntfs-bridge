//! The Windows backend. It is plain std::fs, so it runs everywhere.

use ntfs_core::*;
use std::fs;

struct Go;
impl Control for Go {
    fn cancelled(&self) -> bool {
        false
    }
    fn progress(&self, _: &Progress) {}
}

fn open(root: &std::path::Path) -> Box<dyn Volume> {
    Box::new(NativeVolume::new(root.to_owned(), || {
        Ok(VolumeInfo {
            label: "Teste".into(),
            total: 1 << 30,
            free: 1 << 29,
            read_only: false,
            read_only_reason: None,
            location: None,
        })
    }))
}

#[test]
fn copy_rename_export_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let (drive, pc) = (tmp.path().join("drive"), tmp.path().join("pc"));
    fs::create_dir_all(&drive).unwrap();
    fs::create_dir_all(pc.join("Docs/a")).unwrap();
    fs::write(pc.join("Docs/a/plano.txt"), "v1").unwrap();

    let mut v = open(&drive);
    let src = [pc.join("Docs")];
    import(&mut *v, &src, "/", Conflict::Ask, &Go).unwrap();
    assert_eq!(import(&mut *v, &src, "/", Conflict::Ask, &Go).unwrap_err().code, "exists");
    fs::write(pc.join("Docs/a/plano.txt"), "v2").unwrap();
    import(&mut *v, &src, "/", Conflict::Replace, &Go).unwrap();
    assert_eq!(fs::read(drive.join("Docs/a/plano.txt")).unwrap(), b"v2");
    assert_eq!(v.list("/Docs/a").unwrap().len(), 1, "no temporary files left");

    v.move_entry("/Docs", "/DOCS").unwrap();
    v.create_folder("/Nova").unwrap();
    v.move_entry("/DOCS/a", "/Nova/a").unwrap();
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    export(&mut *v, &["/Nova".into()], &out, Conflict::Ask, &Go).unwrap();
    assert_eq!(fs::read(out.join("Nova/a/plano.txt")).unwrap(), b"v2");
    delete(&mut *v, &["/Nova".into(), "/DOCS".into()], &Go).unwrap();
    assert!(v.list("/").unwrap().is_empty());
}

#[test]
fn never_leaves_the_drive() {
    let tmp = tempfile::tempdir().unwrap();
    let mut v = open(tmp.path());
    for path in ["/../x", "/a/../../x", "/a\\..\\x", "/C:x"] {
        assert_eq!(v.stat(path).unwrap_err().code, "bad_name", "{path}");
        assert_eq!(v.create_folder(path).unwrap_err().code, "bad_name", "{path}");
    }
    assert_eq!(delete(&mut *v, &["/".into()], &Go).unwrap_err().code, "denied");
}
