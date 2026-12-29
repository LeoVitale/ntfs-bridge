use std::path::Path;

/// Compiles the bundled ntfs-3g library. Windows has its own NTFS driver, so
/// nothing is built there.
fn main() {
    println!("cargo:rerun-if-changed=csrc");
    println!("cargo:rerun-if-changed=vendor");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        return;
    }
    let lib = Path::new("vendor/ntfs-3g/libntfs-3g");
    let sources = std::fs::read_dir(lib)
        .expect("vendored ntfs-3g sources")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "c"));
    // bridge.c puts its own function in the place of this one.
    let (security, sources): (Vec<_>, Vec<_>) = sources.partition(|p| p.ends_with("security.c"));
    let mut library = cc::Build::new();
    library
        .define("HAVE_CONFIG_H", None)
        .define("_FILE_OFFSET_BITS", "64")
        .define("_GNU_SOURCE", None)
        .define("_DARWIN_C_SOURCE", None)
        .include("csrc")
        .include("vendor/ntfs-3g/include/ntfs-3g")
        .flag_if_supported("-fno-strict-aliasing")
        .warnings(false);
    let security = library
        .clone()
        .files(security)
        .define("ntfs_open_secure", "ntfs_open_secure_strictly")
        .compile_intermediates();
    library.files(sources).objects(security).compile("ntfs3g");
    let mut bridge = cc::Build::new();
    if std::env::var("CARGO_FEATURE_FAULTS").is_ok() {
        bridge.define("NB_FAULTS", None);
    }
    bridge
        .file("csrc/bridge.c")
        .file("csrc/blocks.c")
        .define("HAVE_CONFIG_H", None)
        .define("_FILE_OFFSET_BITS", "64")
        .define("_GNU_SOURCE", None)
        .define("_DARWIN_C_SOURCE", None)
        .include("csrc")
        .include("vendor/ntfs-3g/include/ntfs-3g")
        .flag_if_supported("-fno-strict-aliasing")
        .compile("ntfsbridge");
    // bridge.c depends on ntfs3g, so it must come first for GNU ld.
    println!("cargo:rustc-link-lib=static=ntfs3g");
}
