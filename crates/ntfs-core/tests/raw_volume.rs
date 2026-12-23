#![cfg(unix)]
//! The engine against real NTFS images.

mod common;
use common::*;
use ntfs_core::*;
use std::fs;

fn code<T>(r: Result<T>) -> &'static str {
    r.err().map_or("ok", |e| e.code)
}

#[test]
fn new_volume_is_empty_and_writable() {
    let fx = Fixture::new();
    let mut v = fx.open();
    let info = v.info().unwrap();
    assert_eq!(info.label, "Viagem");
    assert!(info.total > 60 << 20 && info.free < info.total);
    assert!(names(&mut *v, "/").is_empty());
}

#[test]
fn files_of_every_size_survive_reopening() {
    let fx = Fixture::new();
    // resident, around the 4 KB cluster, around the 1 MB buffer, large
    let sizes = [0, 1, 600, 4095, 4096, 4097, 65536, 65537, (1 << 20) - 1, (1 << 20) + 1, 9_000_001];
    let mut v = fx.open();
    for (i, size) in sizes.iter().enumerate() {
        let src = fx.local(&format!("f{size}.bin"), &pattern(*size, i as u32));
        put(&mut *v, &src, "/").unwrap();
    }
    v.close().unwrap();
    fx.verify();
    let mut v = fx.open();
    for (i, size) in sizes.iter().enumerate() {
        let path = format!("/f{size}.bin");
        assert_eq!(v.stat(&path).unwrap().size, *size as u64);
        assert!(content(&mut *v, &path) == pattern(*size, i as u32), "{path}");
    }
}

#[test]
fn another_ntfs_implementation_reads_the_files() {
    if std::process::Command::new("ntfscat").arg("-V").output().is_err() {
        assert!(std::env::var_os("REQUIRE_NTFSPROGS").is_none());
        return;
    }
    let fx = Fixture::new();
    let data = pattern(3_000_000, 7);
    let src = fx.local("relatório.bin", &data);
    let mut v = fx.open();
    put(&mut *v, &src, "/").unwrap();
    v.close().unwrap();
    let out = std::process::Command::new("ntfscat")
        .env("LC_ALL", "C.UTF-8")
        .arg(&fx.image)
        .arg("/relatório.bin")
        .output()
        .unwrap();
    assert!(out.stdout == data, "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn trees_round_trip_with_dates() {
    let fx = Fixture::new();
    fx.local("src/Fotos/2026/praia.jpg", &pattern(200_000, 1));
    fx.local("src/Fotos/2026/vazio.txt", b"");
    fx.local("src/Fotos/.DS_Store", b"x");
    fs::create_dir_all(fx.dir.path().join("src/Fotos/sem nada")).unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    let photo = fx.dir.path().join("src/Fotos/2026/praia.jpg");
    fs::File::options().write(true).open(&photo).unwrap().set_modified(old).unwrap();

    let mut v = fx.open();
    put(&mut *v, &fx.dir.path().join("src/Fotos"), "/").unwrap();
    v.close().unwrap();
    fx.verify();

    let mut v = fx.open();
    assert_eq!(names(&mut *v, "/Fotos"), ["2026", "sem nada"]);
    assert_eq!(v.stat("/Fotos/2026/praia.jpg").unwrap().modified_ms, 1_500_000_000_000);
    let out = fx.dir.path().join("out");
    fs::create_dir(&out).unwrap();
    export(&mut *v, &["/Fotos".into()], &out, Conflict::Ask, &Ctl::default()).unwrap();
    let copied = out.join("Fotos/2026/praia.jpg");
    assert!(fs::read(&copied).unwrap() == pattern(200_000, 1));
    assert_eq!(fs::metadata(&copied).unwrap().modified().unwrap(), old);
    assert!(out.join("Fotos/sem nada").is_dir());
}

#[test]
fn many_files_in_one_folder() {
    let fx = Fixture::new();
    for i in 0..600 {
        fx.local(&format!("lote/arquivo número {i:04}.txt"), format!("conteúdo {i}").as_bytes());
    }
    let mut v = fx.open();
    put(&mut *v, &fx.dir.path().join("lote"), "/").unwrap();
    v.close().unwrap();
    fx.verify();
    let mut v = fx.open();
    assert_eq!(v.list("/lote").unwrap().len(), 600);
    assert_eq!(content(&mut *v, "/lote/arquivo número 0599.txt"), "conteúdo 599".as_bytes());
    let free = v.info().unwrap().free;
    delete(&mut *v, &["/lote".into()], &Ctl::default()).unwrap();
    assert!(names(&mut *v, "/").is_empty());
    assert!(v.info().unwrap().free >= free);
    v.close().unwrap();
    fx.verify();
}

#[test]
fn rename_move_and_case_change() {
    let fx = Fixture::new();
    let mut v = fx.open();
    v.create_folder("/A").unwrap();
    v.create_folder("/A/dentro").unwrap();
    v.create_folder("/B").unwrap();
    put(&mut *v, &fx.local("nota.txt", b"oi"), "/A").unwrap();
    v.move_entry("/A/nota.txt", "/B/recado.txt").unwrap();
    assert_eq!(content(&mut *v, "/B/recado.txt"), b"oi");
    v.move_entry("/A", "/B/A").unwrap(); // folder with contents
    v.move_entry("/B/recado.txt", "/B/Recado.TXT").unwrap();
    assert_eq!(names(&mut *v, "/B"), ["A", "Recado.TXT"]);
    assert_eq!(names(&mut *v, "/B/A"), ["dentro"]);
    assert_eq!(code(v.move_entry("/B", "/B/A/B")), "into_itself");
    assert_eq!(code(v.move_entry("/B/recado.txt", "/B/a")), "exists");
    v.close().unwrap();
    fx.verify();
    assert_eq!(names(&mut *fx.open(), "/B"), ["A", "Recado.TXT"]);
}

#[test]
fn names_follow_windows_rules() {
    let fx = Fixture::new();
    let mut v = fx.open();
    for bad in ["a:b", "a?", "fim.", "fim ", "NUL", "com1.txt", "a\\b"] {
        assert_eq!(code(v.create_folder(&format!("/{bad}"))), "bad_name", "{bad}");
    }
    v.create_folder("/Projeto").unwrap();
    assert_eq!(code(v.create_folder("/PROJETO")), "exists");
    // decomposed, as macOS file pickers return it
    v.create_folder("/Cafe\u{301}").unwrap();
    assert_eq!(names(&mut *v, "/"), ["Café", "Projeto"]);
    v.create_folder("/日本語 🎉").unwrap();
    v.create_folder(&format!("/{}", "x".repeat(255))).unwrap();
    assert_eq!(code(v.create_folder(&format!("/{}", "x".repeat(256)))), "bad_name");
    v.close().unwrap();
    fx.verify();
}

#[test]
fn conflicts() {
    let fx = Fixture::new();
    let mut v = fx.open();
    let src = fx.local("nota.txt", b"um");
    put(&mut *v, &src, "/").unwrap();
    fs::write(&src, b"dois").unwrap();
    let run = |v: &mut dyn Volume, c| import(v, std::slice::from_ref(&src), "/", c, &Ctl::default());
    let e = run(&mut *v, Conflict::Ask).unwrap_err();
    assert_eq!((e.code, e.detail.as_str()), ("exists", "nota.txt"));
    run(&mut *v, Conflict::Skip).unwrap();
    assert_eq!(content(&mut *v, "/nota.txt"), b"um");
    run(&mut *v, Conflict::KeepBoth).unwrap();
    assert_eq!(content(&mut *v, "/nota (2).txt"), b"dois");
    run(&mut *v, Conflict::Replace).unwrap();
    assert_eq!(content(&mut *v, "/nota.txt"), b"dois");
    assert_eq!(names(&mut *v, "/"), ["nota (2).txt", "nota.txt"]);
    v.close().unwrap();
    fx.verify();
}

#[test]
fn cancelling_leaves_no_trace_and_keeps_the_old_file() {
    let fx = Fixture::new();
    let mut v = fx.open();
    let src = fx.local("filme.mp4", b"original");
    put(&mut *v, &src, "/").unwrap();
    let free = v.info().unwrap().free;
    fs::write(&src, pattern(8 << 20, 3)).unwrap();
    let ctl = Ctl { cancel_after: Some(3 << 20), ..Default::default() };
    assert_eq!(code(import(&mut *v, &[src], "/", Conflict::Replace, &ctl)), "cancelled");
    assert_eq!(names(&mut *v, "/"), ["filme.mp4"]);
    assert_eq!(content(&mut *v, "/filme.mp4"), b"original");
    assert_eq!(v.info().unwrap().free, free);
    v.close().unwrap();
    fx.verify();
    // a cancelled job is not a damaged volume
    assert!(!fx.open().info().unwrap().read_only);
}

#[test]
fn full_volume_is_refused_before_copying() {
    let fx = Fixture::new();
    let mut v = fx.open();
    let big = fx.dir.path().join("grande.bin");
    fs::File::create(&big).unwrap().set_len(200 << 20).unwrap();
    assert_eq!(code(put(&mut *v, &big, "/")), "no_space");
    assert!(names(&mut *v, "/").is_empty());
}

#[test]
fn filling_the_volume_mid_write_is_cleaned_up() {
    let fx = Fixture::new();
    let mut v = fx.open();
    let free = v.info().unwrap().free;
    v.begin().unwrap();
    let r = v.write_new("/x", 0, 0, &mut std::io::repeat(7));
    assert_eq!(code(r), "no_space");
    v.commit().unwrap();
    assert!(names(&mut *v, "/").is_empty());
    assert!(v.info().unwrap().free + (1 << 20) >= free);
    v.close().unwrap();
    fx.verify();
}

#[test]
fn unplugging_mid_change_is_detected() {
    let fx = Fixture::new();
    let mut v = fx.open();
    v.begin().unwrap();
    v.mkdir("/metade").unwrap();
    let snapshot = fs::read(&fx.image).unwrap(); // the drive as pulled out here
    v.commit().unwrap();
    v.close().unwrap();
    fs::write(&fx.image, snapshot).unwrap();

    let info = fx.try_open(OpenMode::Auto).unwrap().info().unwrap();
    assert_eq!((info.read_only, info.read_only_reason), (true, Some("unclean")));

    let mut v = fx.try_open(OpenMode::ForceWrite).unwrap();
    assert!(!v.info().unwrap().read_only);
    v.create_folder("/depois").unwrap();
    v.close().unwrap();
    // still flagged: only chkdsk can say it is healthy
    assert!(fx.try_open(OpenMode::Auto).unwrap().info().unwrap().read_only);
}

#[test]
fn read_only_volume_refuses_changes() {
    let fx = Fixture::new();
    let f = fs::File::open(&fx.image).unwrap();
    let before = fs::read(&fx.image).unwrap();
    let mut v: Box<dyn Volume> = Box::new(RawVolume::open(f.into(), OpenMode::Auto).unwrap());
    assert_eq!(code(v.create_folder("/a")), "read_only");
    v.close().unwrap();
    assert!(fs::read(&fx.image).unwrap() == before);
}

#[test]
fn other_formats_are_named() {
    let fx = Fixture::new();
    let mut img = fs::read(&fx.image).unwrap();
    img[3..11].copy_from_slice(b"-FVE-FS-");
    fs::write(&fx.image, &img).unwrap();
    assert_eq!(code(fx.try_open(OpenMode::Auto)), "bitlocker");
    img[3..11].copy_from_slice(b"EXFAT   ");
    fs::write(&fx.image, &img).unwrap();
    assert_eq!(code(fx.try_open(OpenMode::Auto)), "not_ntfs");
}

#[test]
fn damaged_metadata_never_crashes() {
    // Scribble over the file table and directory data, then use the volume.
    let fx = Fixture::new();
    let mut v = fx.open();
    for i in 0..20 {
        put(&mut *v, &fx.local(&format!("d{i}.txt"), &pattern(5000, i)), "/").unwrap();
    }
    v.close().unwrap();
    let clean = fs::read(&fx.image).unwrap();
    let mft = 4096 * u64::from_le_bytes(clean[0x30..0x38].try_into().unwrap()) as usize;
    let noise = pattern(4 * 400, 99);
    for round in noise.chunks(4 * 10) {
        let mut img = clean.clone();
        for w in round.chunks(4) {
            let at = u32::from_le_bytes(w.try_into().unwrap()) as usize % (100 * 1024);
            img[mft + at] ^= w[0] | 1;
        }
        fs::write(&fx.image, img).unwrap();
        if let Ok(mut v) = fx.try_open(OpenMode::Auto) {
            for e in v.list("/").unwrap_or_default() {
                let _ = v.read(&format!("/{}", e.name), &mut |_| Ok(()));
            }
        }
    }
}
