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
    println!("cargo:rustc-env=RVM_HOST_TYPE={}", host_type());
    println!("cargo:rustc-env=RVM_PRIMS_HASH={:016x}", h);
    link_libraries();
    build_regex();
    build_mi_fork();
    probe_constants("cvars.txt", "cvars.rs", "CVARS");
    probe_constants("langinfo.txt", "langinfo.rs", "NL_ITEMS");
}

/// The libraries that a user's machine may lack, or have in another
/// version, go into the binary: libunistring (src/runtime/unicode.rs) and,
/// on Linux, libcrypt (macOS has crypt(3) in its libc). A distribution
/// without the archives (Fedora) links its own shared ones.
fn link_libraries() {
    let macos = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|t| t == "macos");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let dirs = [
        format!("/usr/lib/{arch}-linux-gnu"),
        "/usr/lib64".into(),
        "/usr/lib".into(),
        "/usr/local/lib".into(),
        "/opt/homebrew/lib".into(),
    ];
    for name in if macos { &["unistring"][..] } else { &["unistring", "crypt"] } {
        // By path: ld64 prefers a dylib of the same name in any directory.
        match dirs.iter().map(|d| format!("{d}/lib{name}.a")).find(|f| Path::new(f).exists()) {
            Some(archive) => println!("cargo:rustc-link-arg={archive}"),
            None => println!("cargo:rustc-link-lib=dylib={name}"),
        }
    }
    if macos {
        println!("cargo:rustc-link-lib=iconv");
        // libunistring's locale-name lookup reads the user's preferences.
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    } else {
        println!("cargo:rerun-if-changed=c/glibc.c");
        // An object, not an archive: a linker that reads archives in order
        // (GNU ld, on ARM) is past it when aws-lc asks for its functions.
        for object in cc::Build::new().file("c/glibc.c").opt_level(2).compile_intermediates() {
            println!("cargo:rustc-link-arg={}", object.display());
        }
    }
}

fn probe_constants(list: &str, out_name: &str, table: &str) {
    use std::io::Write;
    println!("cargo:rerun-if-changed={list}");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let names = std::fs::read_to_string(list).unwrap();
    let mut c = String::from("#define _GNU_SOURCE 1\n#define _DARWIN_C_SOURCE 1\n");
    for h in [
        "stdio.h", "stdlib.h", "errno.h", "fcntl.h", "signal.h", "unistd.h", "limits.h", "locale.h", "poll.h", "netdb.h",
        "sys/types.h", "sys/stat.h", "sys/socket.h", "sys/resource.h", "sys/wait.h", "sys/time.h", "sys/un.h",
        "netinet/in.h", "netinet/tcp.h", "arpa/inet.h", "langinfo.h",
    ] {
        c += &format!("#include <{}>\n", h);
    }
    c += "int main(void) {\n";
    for n in names.lines().filter(|l| !l.is_empty()) {
        c += &format!("#ifdef {n}\n  printf(\"{n} %lld\\n\", (long long)({n}));\n#endif\n");
    }
    c += "  return 0;\n}\n";
    let src = out.join(format!("{out_name}.c"));
    std::fs::write(&src, c).unwrap();
    let exe = out.join(format!("{out_name}-probe"));
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let st = std::process::Command::new(&cc).arg("-o").arg(&exe).arg(&src).status().expect("cannot run the C compiler");
    assert!(st.success(), "the C constants probe does not compile");
    let run = std::process::Command::new(&exe).output().expect("cannot run the C constants probe");
    assert!(run.status.success(), "the C constants probe failed");
    let mut f = std::fs::File::create(out.join(out_name)).unwrap();
    writeln!(f, "static {table}: &[(&str, i64)] = &[").unwrap();
    for l in String::from_utf8(run.stdout).unwrap().lines() {
        let (n, v) = l.split_once(' ').unwrap();
        writeln!(f, "    (\"{n}\", {v}),").unwrap();
    }
    writeln!(f, "];").unwrap();
}

/// Guile's `%host-type`: CPU-VENDOR-OS from the target triple (the CPU
/// name as Guile spells it by configure: arm64 is aarch64).
fn host_type() -> String {
    let t = std::env::var("TARGET").unwrap();
    let mut p: Vec<&str> = t.split('-').collect();
    if p.len() == 3 {
        p.insert(1, "unknown");
    }
    if matches!(p[0], "x86_64" | "i686") && p[1] == "unknown" {
        p[1] = "pc";
    }
    let os = match p[2] {
        "darwin" => "darwin",
        o => o,
    };
    format!("{}-{}-{}{}", p[0], p[1], os, if p.len() > 3 { format!("-{}", p[3]) } else { String::new() })
}

/// The fork lock of mimalloc (c/mi_fork.c); not with the system
/// allocator of the `tsan` build.
fn build_mi_fork() {
    println!("cargo:rerun-if-changed=c/mi_fork.c");
    if std::env::var_os("CARGO_FEATURE_TSAN").is_some() {
        return;
    }
    let inc = std::env::var("DEP_MIMALLOC_INCLUDE_DIR").expect("libmimalloc-sys include dir");
    cc::Build::new().include(&inc).file("c/mi_fork.c").opt_level(2).compile("tera_mi_fork");
}

/// gnulib's regex (c/regex/README.md): the same engine on every platform.
fn build_regex() {
    let dir = Path::new("c/regex");
    let mut cc = cc::Build::new();
    cc.include(dir).define("HAVE_CONFIG_H", None).define("_GNU_SOURCE", None).warnings(false).opt_level(2);
    for f in ["regex.c", "localeinfo.c", "tera_regex.c", "malloc/dynarray_at_failure.c", "malloc/dynarray_emplace_enlarge.c",
              "malloc/dynarray_finalize.c", "malloc/dynarray_resize.c", "malloc/dynarray_resize_clear.c"] {
        cc.file(dir.join(f));
    }
    cc.compile("tera_regex");
    println!("cargo:rerun-if-changed=c/regex");
}
