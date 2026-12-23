//! Exercises a real drive through the same calls the app makes. Used by CI
//! to pass one disk back and forth between Windows and macOS.
//!
//!   disk_check list
//!   disk_check write  <drive> <tag>   creates /<tag> and checks it
//!   disk_check verify <drive> <tag>   checks /<tag> written elsewhere

use ntfs_core::*;
use std::fs;
use std::path::Path;

struct Go;
impl Control for Go {
    fn cancelled(&self) -> bool {
        false
    }
    fn progress(&self, _: &Progress) {}
}

const SIZES: [usize; 6] = [0, 700, 4096, 65_537, 1_048_577, 7_500_001];

fn data(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 31 + i / 251 + size) as u8).collect()
}

fn build(dir: &Path) {
    let deep = dir.join("Documentos/Relatórios 2026/ação");
    fs::create_dir_all(&deep).unwrap();
    for size in SIZES {
        fs::write(deep.join(format!("{size}.bin")), data(size)).unwrap();
    }
    fs::create_dir(dir.join("muitos")).unwrap();
    for i in 0..300 {
        fs::write(dir.join(format!("muitos/arquivo {i:03}.txt")), format!("n {i}")).unwrap();
    }
}

fn verify(v: &mut dyn Volume, tag: &str) {
    let out = tempfile::tempdir().unwrap();
    export(v, &[format!("/{tag}")], out.path(), Conflict::Ask, &Go).unwrap();
    let root = out.path().join(tag);
    for size in SIZES {
        let p = root.join(format!("Documentos/Relatórios 2026/ação/{size}.bin"));
        assert!(fs::read(&p).unwrap() == data(size), "{}", p.display());
    }
    for i in 0..300 {
        let p = root.join(format!("muitos/arquivo {i:03}.txt"));
        assert_eq!(fs::read_to_string(p).unwrap(), format!("n {i}"));
    }
    println!("{tag}: ok");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let drives = list_drives().unwrap();
    println!("{drives:#?}");
    let (cmd, id, tag) = match args[..] {
        ["list"] => return,
        [cmd, id, tag] => (cmd, id, tag),
        _ => panic!("usage: disk_check list | write|verify <drive> <tag>"),
    };
    assert!(drives.iter().any(|d| d.id == id), "{id} not listed");

    let mut v = open_drive(id, OpenMode::Auto).unwrap();
    println!("{:?}", v.info().unwrap());
    if cmd == "write" {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join(tag);
        fs::create_dir(&src).unwrap();
        build(&src);
        import(&mut *v, std::slice::from_ref(&src), "/", Conflict::Ask, &Go).unwrap();
        import(&mut *v, &[src], "/", Conflict::Replace, &Go).unwrap();
        v.create_folder(&format!("/{tag}/provisória")).unwrap();
        v.move_entry(&format!("/{tag}/provisória"), &format!("/{tag}/vazia")).unwrap();
        delete(&mut *v, &[format!("/{tag}/vazia")], &Go).unwrap();
        v.close().unwrap();
        v = open_drive(id, OpenMode::Auto).unwrap();
    }
    assert!(!v.info().unwrap().read_only);
    verify(&mut *v, tag);
    v.close().unwrap();
}
