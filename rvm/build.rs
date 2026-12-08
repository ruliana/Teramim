// Hash of the Rust sources that implement Scheme primitives. When rvm
// is its own exporter, Guile's compiler runs on these primitives and
// folds constants with them, so exported CPS depends on them: the code
// cache key (interp/load.rs, `stamp`) includes this hash.
use std::path::Path;

fn walk(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, files);
        } else if p.extension().is_some_and(|x| x == "rs") {
            files.push(p);
        }
    }
}

fn main() {
    let mut files = Vec::new();
    for d in ["src/runtime", "src/object"] {
        walk(Path::new(d), &mut files);
        println!("cargo:rerun-if-changed={}", d);
    }
    files.push("src/printer.rs".into());
    println!("cargo:rerun-if-changed=src/printer.rs");
    files.sort();
    let mut h: u64 = 0xcbf29ce484222325;
    for f in &files {
        for b in f.to_string_lossy().bytes().chain(std::fs::read(f).unwrap_or_default()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    println!("cargo:rustc-env=RVM_PRIMS_HASH={:016x}", h);
}
