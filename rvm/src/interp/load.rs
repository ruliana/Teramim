//! Loading source files (kernel): `%search-load-path` and `%compile-file`,
//! the Rust halves of Guile's `primitive-load` and `primitive-load-path`
//! (the Scheme halves are in `runtime/kernel.scm`).
//!
//! There is no `eval` before M6, so a source file is exported to CPS by
//! stock Guile (`export/export.scm`), like Guile's own auto-compilation.
//! Exports are cached on disk, keyed by the file's path and checked
//! against its modification time and size, the exporter and the
//! optimization level.

use super::globals::globals;
use crate::object::{self as o, FALSE, Value};
use crate::runtime::{Builder, Error, R};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const HOME: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

/// Guile's default load path for the pinned release.
pub fn default_load_path() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    if let Ok(p) = std::env::var("GUILE_LOAD_PATH") {
        v.extend(p.split(':').filter(|s| !s.is_empty()).map(String::from));
    }
    let prefix = std::env::var("RVM_GUILE_DATA").unwrap_or_else(|_| "/usr/share/guile".into());
    for d in ["3.0", "site/3.0", "site", ""] {
        let p = if d.is_empty() { prefix.clone() } else { format!("{}/{}", prefix, d) };
        v.push(p);
    }
    v
}

fn string_list(v: Value) -> Vec<String> {
    o::list_to_vec(v)
        .unwrap_or_default()
        .into_iter()
        .filter(|&x| o::is_string(x))
        .map(o::string_to_rust)
        .collect()
}

/// Find `name` in `%load-path` with each of `%load-extensions`, as
/// Guile's `scm_search_path`.
pub fn search_load_path(name: &str) -> Option<PathBuf> {
    let exts = globals()
        .lookup("%load-extensions")
        .map(string_list)
        .unwrap_or_else(|| vec![".scm".into(), "".into()]);
    let try_exts = |base: &Path| -> Option<PathBuf> {
        for e in &exts {
            let p = PathBuf::from(format!("{}{}", base.display(), e));
            if p.is_file() {
                return Some(p);
            }
        }
        None
    };
    if Path::new(name).is_absolute() {
        return try_exts(Path::new(name));
    }
    let dirs = globals()
        .lookup("%load-path")
        .map(string_list)
        .unwrap_or_else(default_load_path);
    for d in dirs {
        if let Some(p) = try_exts(&Path::new(&d).join(name)) {
            return Some(p);
        }
    }
    None
}

fn fnv(data: &[u8], mut h: u64) -> u64 {
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn cache_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RVM_CACHE") {
        return PathBuf::from(d);
    }
    if let Ok(d) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(d).join("rvm");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".cache").join("rvm")
}

fn exporter() -> PathBuf {
    PathBuf::from(format!("{}/export/export.scm", HOME))
}

/// Run the exporter on `file`, starting in module `env`.
pub fn export(file: &Path, env: &str) -> Result<String, String> {
    let out = Command::new("guile")
        .env("GUILE_AUTO_COMPILE", "0")
        .arg("--no-auto-compile")
        .arg(exporter())
        .arg("--env")
        .arg(env)
        .arg(file)
        .output()
        .map_err(|e| format!("cannot run guile: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "guile export of {} failed:\n{}",
            file.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

/// Exported CPS for `file`, from the cache or a fresh export.
pub fn exported(file: &Path, env: &str) -> Result<String, String> {
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {}", file.display(), e))?;
    let meta = std::fs::metadata(&file).map_err(|e| e.to_string())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let exp = std::fs::read(exporter()).unwrap_or_default();
    let level = std::env::var("RVM_OPT_LEVEL").unwrap_or_else(|_| "2".into());
    let mut h = fnv(&exp, 0xcbf29ce484222325);
    h = fnv(level.as_bytes(), h);
    h = fnv(env.as_bytes(), h);
    let stamp = format!("; rvm-cps {} {} {:016x}\n", mtime, meta.len(), h);
    let key = fnv(file.to_string_lossy().as_bytes(), h);
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let dir = cache_dir();
    let cached = dir.join(format!("{}-{:016x}.cps", name, key));
    if std::env::var("RVM_NO_CACHE").is_err() {
        if let Ok(text) = std::fs::read_to_string(&cached) {
            if text.starts_with(&stamp) {
                return Ok(text);
            }
        }
    }
    let body = export(&file, env)?;
    let text = format!("{}{}", stamp, body);
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!(".{}-{:016x}.{}.tmp", name, key, std::process::id()));
    if std::fs::write(&tmp, &text).is_ok() {
        let _ = std::fs::rename(&tmp, &cached);
    }
    Ok(text)
}

/// Compile exported CPS text; returns the entry thunk of its last
/// program (there is one per file).
pub fn compile_text(text: &str) -> Result<Value, String> {
    let t0 = std::time::Instant::now();
    let forms = crate::ir::sexp::read_all(text)?;
    let t1 = std::time::Instant::now();
    let opts = crate::passes::Options::from_env();
    let mut thunk = FALSE;
    let mut tp = std::time::Duration::ZERO;
    for form in &forms {
        let a = std::time::Instant::now();
        let prog = crate::ir::cps::parse_program(form).map_err(|e| format!("bad CPS: {}", e))?;
        tp += a.elapsed();
        thunk = super::load_program(prog, opts).map_err(|e| format!("compile error: {}", e))?;
    }
    if std::env::var_os("RVM_TIME").is_some() {
        eprintln!(
            "[time] read {:?} cps {:?} compile {:?} ({} bytes)",
            t1 - t0,
            tp,
            t1.elapsed() - tp,
            text.len()
        );
    }
    Ok(thunk)
}

/// Export (or fetch from the cache) and compile `file`.
pub fn compile_file(file: &Path, env: &str) -> Result<Value, String> {
    let text = exported(file, env)?;
    compile_text(&text)
}

/// Compile runtime/kernel.scm (top-level names resolve in the root module).
pub fn compile_kernel(file: &Path) -> Result<Value, String> {
    use std::sync::atomic::Ordering::Relaxed;
    let text = exported(file, "guile")?;
    crate::passes::toplevel::KERNEL_MODE.store(true, Relaxed);
    let r = compile_text(&text);
    crate::passes::toplevel::KERNEL_MODE.store(false, Relaxed);
    r
}

pub fn register(b: &mut Builder) {
    use crate::prim;
    prim!(b, "%search-load-path", 1, 1, 0, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("%search-load-path", 1, "string", a[0]));
        }
        Ok(match search_load_path(&o::string_to_rust(a[0])) {
            Some(p) => o::string(&p.to_string_lossy()),
            None => FALSE,
        })
    });
    // (%compile-file path env) => thunk. ENV is the starting module's
    // name as a string ("guile" or "guile-user").
    prim!(b, "%compile-file", 2, 2, 0, |_c, a| {
        let path = o::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type("%compile-file", 1, "string", a[0]))?;
        let env = o::string_or_symbol(a[1]).unwrap_or_else(|| "guile-user".into());
        compile_file(Path::new(&path), &env).map_err(|e| Error::misc(Some("primitive-load"), "~A", vec![o::string(&e)]))
    });
    // Variables of libguile/load.c and friends.
    use crate::runtime::define_value;
    let strs = |v: &[String]| o::list(&v.iter().map(|s| o::string(s)).collect::<Vec<_>>());
    define_value("%load-path", strs(&default_load_path()));
    define_value("%load-extensions", strs(&[".scm".into(), "".into()]));
    define_value("%load-compiled-path", o::NIL);
    define_value("%load-compiled-extensions", strs(&[".go".into()]));
    define_value("%load-hook", FALSE);
    define_value("%load-should-auto-compile", FALSE);
    define_value("%fresh-auto-compile", FALSE);
    let features = [
        "record", "defmacro", "debug-extensions", "values", "array-for-each", "array", "sort",
        "regex", "popen", "fork", "EIDs", "posix", "readlink-port", "chdir-port", "inexact",
        "complex", "random", "i/o-extensions", "i18n", "current-time", "delay", "threads",
        "char-ready?", "system",
    ];
    define_value("*features*", o::list(&features.iter().map(|f| o::intern(f)).collect::<Vec<_>>()));
    define_value("most-positive-fixnum", Value::fix(o::FIX_MAX));
    define_value("most-negative-fixnum", Value::fix(o::FIX_MIN));
    let data = std::env::var("RVM_GUILE_DATA").unwrap_or_else(|_| "/usr/share/guile".into());
    let dirs: [(&'static str, String); 5] = [
        ("%package-data-dir", data.clone()),
        ("%library-dir", format!("{}/3.0", data)),
        ("%site-dir", format!("{}/site/3.0", data)),
        ("%global-site-dir", format!("{}/site", data)),
        ("%site-ccache-dir", "/usr/lib/guile/3.0/site-ccache".into()),
    ];
    for (name, d) in dirs {
        DIRS.lock().unwrap().push((name, d));
    }
    prim!(b, "%package-data-dir", 0, 0, 0, |_c, a| Ok(dir("%package-data-dir")));
    prim!(b, "%library-dir", 0, 0, 0, |_c, a| Ok(dir("%library-dir")));
    prim!(b, "%site-dir", 0, 0, 0, |_c, a| Ok(dir("%site-dir")));
    prim!(b, "%global-site-dir", 0, 0, 0, |_c, a| Ok(dir("%global-site-dir")));
    prim!(b, "%site-ccache-dir", 0, 0, 0, |_c, a| Ok(dir("%site-ccache-dir")));
    let _: fn(&str) -> R<()> = |_| Ok(());
}

static DIRS: std::sync::Mutex<Vec<(&'static str, String)>> = std::sync::Mutex::new(Vec::new());

fn dir(name: &str) -> Value {
    for (n, d) in DIRS.lock().unwrap().iter() {
        if *n == name {
            return o::string(d);
        }
    }
    FALSE
}
