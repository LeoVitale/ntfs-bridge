//! Exercises a real drive through the same calls the app makes. Used by CI
//! to pass one disk back and forth between Windows and macOS.
//!
//!   disk_check list
//!   disk_check write  <drive> <tag>   creates /<tag> and checks it
//!   disk_check verify <drive> <tag>   checks /<tag> written elsewhere
//!   disk_check finder <drive> <tag>   macOS: works on it through Finder, then
//!                                     ejects it there and leaves /<tag>
//!   disk_check unplug <drive> <tag>   macOS: the disk image dies in the middle of a
//!                                     copy, as if someone pulled the cable
//!   disk_check stall <drive> <tag>    macOS: the disk stops answering for most of a
//!                                     minute while Finder copies onto it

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

fn finder(mut v: Box<dyn Volume>, id: &str, tag: &str) {
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program).args(args).status().unwrap().success()
    };
    let place = v.info().unwrap().location.expect("not mounted");
    let local = tempfile::tempdir().unwrap();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/support/finder_check.sh");
    assert!(run("bash", &[script, &place, local.path().to_str().unwrap()]));

    println!("--- An open file keeps the drive from being taken away");
    let held = fs::File::create(format!("{place}/aberto.txt")).unwrap();
    assert_eq!(v.detach().unwrap_err().code, "busy");
    drop(held);
    build(&Path::new(&place).join(tag));
    verify(&mut *v, tag);
    v.detach().unwrap();
    v.close().unwrap();
    assert!(!Path::new(&place).exists());

    println!("--- Everything is there after opening again; then eject in Finder");
    let mut v = open_drive(id, OpenMode::Auto, |_| {}).unwrap();
    assert!(!v.info().unwrap().read_only);
    verify(&mut *v, tag);
    let name = Path::new(&place).file_name().unwrap().to_str().unwrap();
    if !run("osascript", &["-e", &format!("tell application \"Finder\" to eject disk \"{name}\"")]) {
        println!("Finder did not eject it, using umount");
        assert!(run("/sbin/umount", &[&place]));
    }
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(v.info().unwrap_err().code, "disconnected");
    assert!(!list_drives().unwrap().iter().any(|d| d.id == id), "still powered");
}

fn unplug(mut v: Box<dyn Volume>) {
    let place = v.info().unwrap().location.expect("not mounted");
    let file = Path::new(&place).join("interrompido.bin");
    let copy = std::thread::spawn(move || {
        let mut f = fs::File::create(file)?;
        for _ in 0..100_000 {
            std::io::Write::write_all(&mut f, &data(65_536))?;
            f.sync_all()?;
        }
        std::io::Result::Ok(())
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    // The process behind an attached image; without it the disk vanishes.
    let killed = std::process::Command::new("pkill").args(["-9", "-f", "diskimages-helper"]).status();
    println!("{killed:?}");
    let start = std::time::Instant::now();
    println!("the copy ended with {:?}", copy.join().unwrap().unwrap_err());
    while Path::new(&place).exists() {
        assert!(start.elapsed().as_secs() < 20, "still in Finder");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    println!("out of Finder after {:?}", start.elapsed());
    // More than a disconnect: the file being copied is incomplete.
    assert_eq!(v.info().unwrap_err().code, "unsaved");
    assert_eq!(v.close().unwrap_err().code, "unsaved");
}

fn stall(mut v: Box<dyn Volume>) {
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program).args(args).status().unwrap().success()
    };
    let place = v.info().unwrap().location.expect("not mounted");
    let local = tempfile::tempdir().unwrap();
    // Finder does not take the temporary folder itself, whose name is hidden.
    let source = local.path().join("Downloads");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("grande.bin"), data(1_200_000_000)).unwrap();
    for i in 0..60 {
        fs::write(source.join(format!("pequeno {i}.bin")), data(10_000 + i)).unwrap();
    }
    let copy = std::thread::spawn({
        let (from, to) = (source.display().to_string(), place.clone());
        move || {
            let script = format!(
                "with timeout of 300 seconds\ntell application \"Finder\" to duplicate \
                 (POSIX file \"{from}\" as alias) to (POSIX file \"{to}\" as alias)\n\
                 end timeout"
            );
            std::process::Command::new("osascript").args(["-e", &script]).status().unwrap().success()
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(1500));
    // The processes behind an attached image, which then answers nothing.
    let signal = |s: &str| run("sudo", &["pkill", s, "diskimages-help"]);
    println!("stopped: {}", signal("-STOP"));
    std::thread::sleep(std::time::Duration::from_secs(55));
    let finished = copy.is_finished();
    println!("continued: {}", signal("-CONT"));
    assert!(!finished, "the copy did not notice");
    assert!(copy.join().unwrap(), "Finder gave up");
    let copied = format!("{place}/Downloads");
    assert!(run("diff", &["-r", source.to_str().unwrap(), &copied]));
    v.detach().unwrap();
    v.close().unwrap();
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

    let mut v = open_drive(id, OpenMode::Auto, |_| {}).unwrap();
    println!("{:?}", v.info().unwrap());
    match cmd {
        "finder" => return finder(v, id, tag),
        "stall" => return stall(v),
        "unplug" => return unplug(v),
        _ => {}
    }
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
        v = open_drive(id, OpenMode::Auto, |_| {}).unwrap();
    }
    assert!(!v.info().unwrap().read_only);
    verify(&mut *v, tag);
    v.close().unwrap();
}
