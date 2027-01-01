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
use crate::runtime::{Builder, Error, R, READS_STATE, cost};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where this tera lives (decided once, from the executable's place).
///
/// Installed (`PREFIX/bin/tera` with `PREFIX/share/tera` next to it,
/// what `make install` and the release archives lay out): everything
/// is under the prefix, Guile's modules included. Otherwise this is a
/// build in the source tree, which borrows the installed Guile's
/// modules.
pub struct Layout {
    /// `runtime/`, `export/` and, when installed, the bootstrap image.
    pub home: String,
    /// Guile's data directory (its modules are under `3.0/`).
    pub guile_data: String,
    /// Guile's library directory (`3.0/guile-procedures.txt`, read by
    /// (ice-9 documentation)).
    pub pkglibdir: String,
    /// What `%guile-build-info` reports as the prefix.
    pub prefix: String,
    /// The directory the site directories are under (`site/3.0`,
    /// `site`): Guile's own, so libraries installed for Guile under the
    /// same prefix are found.
    pub site_base: String,
    /// In a bundle (bundle.rs), where the compiled code of its files is, each
    /// under the file's name below the prefix. It is all the code there is,
    /// it is never out of date, and other files are evaluated.
    pub code: Option<PathBuf>,
}

/// `Layout::code` below the prefix.
pub const CODE: &str = "share/tera/code";

pub fn layout() -> &'static Layout {
    static L: std::sync::OnceLock<Layout> = std::sync::OnceLock::new();
    L.get_or_init(|| {
        let prefix = std::env::current_exe()
            .ok()
            .and_then(|e| std::fs::canonicalize(e).ok())
            .and_then(|e| Some(e.parent()?.parent()?.to_path_buf()));
        if let Some(p) = prefix.filter(|p| p.join("share/tera/runtime/kernel.scm").is_file()) {
            let p = p.display().to_string();
            return Layout {
                home: format!("{}/share/tera", p),
                guile_data: format!("{}/share/tera/guile", p),
                pkglibdir: format!("{}/lib/tera/guile", p),
                site_base: format!("{}/share/guile", p),
                code: Some(Path::new(&p).join(CODE)).filter(|d| d.is_dir()),
                prefix: p,
            };
        }
        let system = ["/usr/share/guile", "/usr/local/share/guile", "/opt/homebrew/share/guile"]
            .iter()
            .find(|d| Path::new(d).join("3.0/ice-9/boot-9.scm").is_file())
            .unwrap_or(&"/usr/share/guile");
        let guile_data = system.to_string();
        let pkglibdir = ["/usr/lib/x86_64-linux-gnu/guile", "/usr/lib/aarch64-linux-gnu/guile", "/usr/lib64/guile", "/usr/local/lib/guile", "/opt/homebrew/lib/guile"]
            .iter()
            .find(|d| Path::new(d).join("3.0/guile-procedures.txt").is_file())
            .unwrap_or(&"/usr/lib/guile");
        Layout {
            home: concat!(env!("CARGO_MANIFEST_DIR"), "/..").into(),
            site_base: guile_data.clone(),
            guile_data,
            pkglibdir: pkglibdir.to_string(),
            prefix: "/usr".into(),
            code: None,
        }
    })
}

pub fn home() -> &'static str {
    &layout().home
}

pub fn guile_data() -> String {
    layout().guile_data.clone()
}

/// The load path without what the program adds: Guile's for the pinned
/// release, and ours in front.
fn library_path() -> [String; 6] {
    // Modules of ours that replace Guile's. `runtime/lib` holds the ones
    // only Teramim can run ((system vm debug): they need its
    // primitives); `runtime/modules` the ones stock Guile loads too when
    // it exports a file (ice-9 futures: section 10.5).
    let l = layout();
    [
        format!("{}/runtime/lib", l.home),
        format!("{}/runtime/modules", l.home),
        format!("{}/3.0", l.guile_data),
        format!("{}/site/3.0", l.site_base),
        format!("{}/site", l.site_base),
        l.site_base.clone(),
    ]
}

/// The directories that the environment variable `name` lists.
fn env_dirs(name: &str) -> Vec<String> {
    std::env::var(name).unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(String::from).collect()
}

/// The load path at the start. (A bundle has all of its modules: what the
/// user set for other programs is not for it.)
pub fn default_load_path() -> Vec<String> {
    let mut v = library_path().to_vec();
    if layout().code.is_none() {
        v.splice(2..2, env_dirs("GUILE_LOAD_PATH"));
    }
    v
}

/// Where the code that libraries ship is, at the start: below the prefix
/// as in Guile, whose name the build files of libraries spell out.
fn default_compiled_path() -> Vec<String> {
    let mut v = env_dirs("GUILE_LOAD_COMPILED_PATH");
    v.push(site_ccache_dir());
    v
}

fn site_ccache_dir() -> String {
    format!("{}/lib/guile/3.0/site-ccache", layout().prefix)
}

/// `env` for `file` compiled with the load path `path`. What a file of the
/// program compiles to depends on the directories the program adds: which
/// file an import with macros names, and the name the file itself has. So
/// they are a part of the environment (a comment to export.scm, `#|NAME
/// PATH|#`), and with it of the file's name in the cache.
///
/// A path that finds the same files for it compiles it to the same code.
/// So an entry from another path serves when it was made from the files
/// that this path finds: `guix -L DIR` has a new path for each DIR, and all
/// of Guix is as it was.
pub fn env_on_path(file: &Path, env: String, path: &[String]) -> String {
    if library_file(file) {
        return env;
    }
    let Ok(file) = std::fs::canonicalize(file) else { return env };
    let dirs = directories(path);
    let own = library_path();
    let hash = |h: u64, p: &Path| fnv(b":", fnv(p.as_os_str().as_encoded_bytes(), h));
    let name = name_on(&dirs, &file).map_or(0, |n| hash(0xcbf29ce484222325, n) as u32);
    let on_path = dirs.iter().filter(|d| !own.iter().any(|o| Path::new(o) == *d)).fold(0xcbf29ce484222325, |h, d| hash(h, d)) as u32;
    let with = |on_path: u32| format!("{env} #|{name:08x} {on_path:08x}|#");
    let Ok((_, st)) = stamp(&file, &with(on_path)) else { return env };
    if cps_path(&st).exists() {
        return with(on_path);
    }
    let group = format!("{}-{:08x}", st.name, st.key >> 32);
    let same = |other: &&u32| stamp(&file, &with(**other)).is_ok_and(|(_, st)| made_from_files_on(&dirs, &st));
    with(*cached_paths().get(&group).into_iter().flatten().find(same).unwrap_or(&on_path))
}

/// The directories of a load path that are there, each once.
fn directories(path: &[String]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for d in path.iter().filter_map(|d| std::fs::canonicalize(d).ok()) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// The name of `file` on a load path of `dirs`.
fn name_on<'a>(dirs: &[PathBuf], file: &'a Path) -> Option<&'a Path> {
    dirs.iter().find_map(|d| file.strip_prefix(d).ok())
}

/// Whether the entry of `st` is valid, and each file it was made from is the
/// one that `dirs` have under the name it was imported by.
fn made_from_files_on(dirs: &[PathBuf], st: &Stamp) -> bool {
    use std::io::BufRead;
    let Ok(f) = std::fs::File::open(cps_path(st)) else { return false };
    let mut lines = std::io::BufReader::new(f).lines().map_while(Result::ok);
    let (Some(first), Some(deps), Some(body)) = (lines.next(), lines.next(), lines.next()) else { return false };
    // (What stands for a file that does not compile does not say which
    // files it looked for.)
    st.strip_str(&format!("{first}\n")).is_some()
        && code_of_file(&body).is_ok()
        && deps_valid(&deps)
        && deps.split('\t').skip(1).collect::<Vec<_>>().chunks(2).all(|c| {
            let Some(name) = c[1].splitn(4, ' ').nth(3) else { return false };
            let found = dirs.iter().map(|d| d.join(name)).find(|f| f.exists());
            found.is_some_and(|f| std::fs::canonicalize(f).is_ok_and(|f| f == Path::new(c[0])))
        })
}

/// What the cache had when this process first asked: for the files of each
/// `NAME-GROUP` (`Stamp::key`) the load paths of its entries.
fn cached_paths() -> &'static std::collections::HashMap<String, Vec<u32>> {
    static PATHS: std::sync::OnceLock<std::collections::HashMap<String, Vec<u32>>> = std::sync::OnceLock::new();
    PATHS.get_or_init(|| {
        let mut all: std::collections::HashMap<String, Vec<u32>> = Default::default();
        for e in std::fs::read_dir(cache_dir()).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let parts = || {
                let (group, on_path) = n.strip_suffix(".cps")?.split_at_checked(n.len() - 12)?;
                Some((group.to_string(), u32::from_str_radix(on_path, 16).ok()?))
            };
            if let Some((group, on_path)) = parts() {
                all.entry(group).or_default().push(on_path);
            }
        }
        all
    })
}

/// Whether `file` comes with Teramim: the compiler, one of our modules or
/// one of Guile's.
fn library_file(file: &Path) -> bool {
    // The directories as the load path has them, and as they are.
    static DIRS: std::sync::OnceLock<[Vec<PathBuf>; 2]> = std::sync::OnceLock::new();
    let [named, real] = DIRS.get_or_init(|| {
        let named = [format!("{}/runtime", home()), format!("{}/export", home()), format!("{}/3.0", layout().guile_data)].map(PathBuf::from);
        let real = named.iter().filter_map(|d| std::fs::canonicalize(d).ok()).collect();
        [named.into(), real]
    });
    let within = |f: &Path, dirs: &[PathBuf]| dirs.iter().any(|d| f.starts_with(d));
    let plain = !file.components().any(|c| c == std::path::Component::ParentDir);
    plain && within(file, named) || std::fs::canonicalize(file).is_ok_and(|f| within(&f, real))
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

/// The copies of the files that can be read only once.
static READ_ONCE: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());

/// The file to compile when the program names `file`. Compiling reads a
/// file several times, in two processes, and the error report reads it
/// again. A pipe (`tera -s /dev/stdin`, `tera <(...)`) gives its text only
/// once, so it is copied into the code cache, under a name made of the
/// text. Called once for each load; `copy_of` then finds the copy.
pub fn readable_again(file: &Path) -> PathBuf {
    READ_ONCE.lock().unwrap().retain(|(f, _)| f != file);
    if std::fs::metadata(file).map_or(true, |m| m.is_file() || m.is_dir()) {
        return file.to_path_buf();
    }
    let copy = || -> std::io::Result<PathBuf> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let text = std::fs::read(file)?;
        // Taking the compiler from the image settles where the cache is.
        compiler_ready();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let dir = cache_dir();
        let path = dir.join(format!("{:016x}-{}", fnv(&text, 0xcbf29ce484222325), name));
        let tmp = dir.join(format!(".{}.{}.tmp", name, std::process::id()));
        std::fs::create_dir_all(&dir)?;
        // Only for the user: a text in a pipe was for nobody else to read.
        let _ = std::fs::remove_file(&tmp);
        std::fs::File::options().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(&text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    };
    // Without a copy, the error is the one of reading the file.
    let Ok(path) = copy() else { return file.to_path_buf() };
    READ_ONCE.lock().unwrap().push((file.to_path_buf(), path.clone()));
    path
}

/// The copy that `readable_again` made of `file`, or `file`.
fn copy_of(file: &str) -> String {
    let all = READ_ONCE.lock().unwrap();
    all.iter().find(|(f, _)| f == Path::new(file)).map_or_else(|| file.to_string(), |(_, c)| c.to_string_lossy().into_owned())
}

/// The directory of the code cache.
pub fn cache_dir() -> PathBuf {
    STAND_IN.get().cloned().unwrap_or_else(chosen_cache_dir)
}

/// The cache directory of a process whose own cannot take the compiler.
static STAND_IN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The user's private directory for `STAND_IN`: code that runs is read
/// from it, so nobody else may own it or write to it.
fn stand_in_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: geteuid has no conditions.
    let uid = unsafe { libc::geteuid() };
    let dir = std::env::temp_dir().join(format!("tera-cache-{uid}"));
    let made = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() && m.uid() == uid && m.mode() & 0o022 == 0 => Ok(dir),
        _ => Err(made.err().unwrap_or_else(|| std::io::ErrorKind::PermissionDenied.into())),
    }
}

/// Whether the image's files fit in `dir`, found out without unpacking
/// them.
fn takes_image(dir: &Path) -> std::io::Result<()> {
    /// The files and what is compiled from them: 75 to 95 MB.
    const ROOM: u64 = 100 << 20;
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".probe.{}", std::process::id()));
    std::fs::write(&probe, b"").and_then(|_| std::fs::remove_file(&probe))?;
    let path = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes())?;
    // SAFETY: a NUL-terminated path and a buffer of the call's type.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    let known = unsafe { libc::statvfs(path.as_ptr(), &mut s) } == 0;
    #[allow(clippy::unnecessary_cast)] // u32 on macOS
    let free = s.f_bavail as u64 * s.f_frsize as u64;
    if known && free < ROOM { Err(std::io::Error::from_raw_os_error(libc::ENOSPC)) } else { Ok(()) }
}

fn chosen_cache_dir() -> PathBuf {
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
    PathBuf::from(format!("{}/export/export.scm", home()))
}

/// Whether a valid exported-CPS cache entry exists for `file`.
fn cps_cached(file: &Path, env: &str) -> bool {
    let Ok((_, st)) = stamp(file, env) else { return false };
    read_entry(&cps_path(&st)).is_some_and(|text| st.strip_str(&text).is_some())
}

/// The boot manifest and the exporter's program manifest: the files
/// rvm's compiler is made of.
pub fn compiler_manifests() -> (Vec<(PathBuf, String)>, Vec<(PathBuf, String)>) {
    (read_manifest(&manifest_path()), program_files(&exporter()))
}

/// The files `program` loaded after boot last time, with their envs.
pub fn program_files(program: &Path) -> Vec<(PathBuf, String)> {
    read_manifest(&program_manifest_path(&program.to_string_lossy()))
}

/// Write both manifests (bootstrap image install).
pub fn write_compiler_manifests(boot: &[(PathBuf, String)], prog: &[(PathBuf, String)]) -> Result<(), String> {
    let text = |l: &[(PathBuf, String)]| -> String { l.iter().map(|(f, env)| format!("{}\t{}\n", env, f.display())).collect() };
    write_entry(&manifest_path(), text(boot).as_bytes())?;
    write_entry(&program_manifest_path(&exporter().to_string_lossy()), text(prog).as_bytes())
}

/// The CPS of `file`'s valid exported-CPS cache entry, without the stamp
/// and dependency lines.
pub fn cached_cps_body(file: &Path, env: &str) -> Option<String> {
    let (_, st) = stamp(file, env).ok()?;
    let text = read_entry(&cps_path(&st))?;
    let rest = st.strip_str(&text)?;
    if !deps_valid(rest) {
        return None;
    }
    Some(match rest.strip_prefix("; rvm-deps") {
        Some(r) => r.split_once('\n').map(|x| x.1).unwrap_or("").to_string(),
        None => rest.to_string(),
    })
}

/// Write an exported-CPS cache entry for `file` (bootstrap image).
pub fn install_cps(file: &Path, env: &str, body: &str) -> Result<(), String> {
    let (_, st) = stamp(file, env)?;
    write_entry(&cps_path(&st), format!("{}; rvm-deps\n{}", st.line(), body).as_bytes())
}

/// Whether rvm's own compiler can run without exporting any of its
/// files: every file the boot and `export/export.scm` loaded last time
/// (their manifests) has a cache entry, from earlier runs or from a
/// bootstrap image.
fn compiler_ready() -> bool {
    // Asked again while the answer is no: a cold start becomes ready.
    static READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering::Relaxed;
    if READY.load(Relaxed) {
        return true;
    }
    let ready = compiler_cached() || (image_taken() && compiler_cached());
    READY.store(ready, Relaxed);
    ready
}

fn compiler_cached() -> bool {
    let (boot, prog) = compiler_manifests();
    !prog.is_empty() && !boot.is_empty() && boot.iter().chain(prog.iter()).all(|(f, env)| cps_cached(f, env))
}

/// An installed tera carries the compiler and the library compiled, as a
/// bootstrap image. A cache that lacks one of their files (first run,
/// new version, trimmed) takes them all from there, once per process.
/// A cache that cannot take them (a read-only or full disk, no home
/// directory) leaves its place to a directory under the temporary one.
/// Whether there is an image and the cache has its files now.
fn image_taken() -> bool {
    static TAKEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TAKEN.get_or_init(|| {
        let image = PathBuf::from(format!("{}/tera.rvi", home()));
        if !image.is_file() {
            return false;
        }
        let dir = cache_dir();
        let mut instead = String::new();
        if let Err(e) = takes_image(&dir) {
            instead = format!(", not {}: {}", dir.display(), e);
            match stand_in_dir().and_then(|d| takes_image(&d).map(|_| d)) {
                Ok(d) => drop(STAND_IN.set(d)),
                Err(t) => {
                    eprintln!(
                        "tera: no place for the code cache (set RVM_CACHE to a directory with 100 MB free)\n\
                         tera: {}: {}\ntera: {}: {}",
                        dir.display(),
                        e,
                        std::env::temp_dir().display(),
                        t
                    );
                    std::process::exit(2);
                }
            }
            if compiler_cached() {
                return true;
            }
        }
        match super::image::install(&image, &instead) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("tera: {}: {}", image.display(), e);
                false
            }
        }
    })
}

/// Which exporter runs: rvm itself (self-hosted, the default since M7)
/// or the one of stage 0 (`RVM_EXPORTER=guile`, the bootstrap). A run
/// that is itself an exporter (`RVM_EXPORT_CHILD`) uses rvm only when
/// the whole compiler is cached; otherwise exporting a file of the
/// compiler would start another exporter that needs that same file.
fn self_hosted() -> bool {
    match std::env::var("RVM_EXPORTER").as_deref() {
        Ok("guile") => false,
        Ok("rvm") => true,
        _ => std::env::var_os("RVM_EXPORT_CHILD").is_none() || compiler_ready(),
    }
}

/// The exporter for files of the compiler while there is no compiler
/// (stage 0): the program `RVM_STAGE0` names, an earlier tera with its own
/// library (tools/lab/builds.py), or else stock Guile.
fn stage0() -> Option<std::ffi::OsString> {
    std::env::var_os("RVM_STAGE0")
}

fn stage0_available() -> bool {
    stage0().is_some() || guile_available()
}

fn guile_available() -> bool {
    static G: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *G.get_or_init(|| {
        Command::new("guile")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// The first line, after the headers, of an export that has the evaluator run
/// a file that does not compile: why, written as `(KEY . ARGS)` (export.scm,
/// `evaluated-text`).
const EVALUATED: &str = "; rvm-evaluated ";

/// Starts the error of who needs the code of such a file.
const COMPILE_ERROR: &str = "\u{0}rvm-error ";

/// Whether the export `text` is the code of the file.
fn code_of_file(text: &str) -> Result<(), String> {
    let mut headers = text.lines().take_while(|l| l.starts_with("; rvm-"));
    match headers.find_map(|l| l.strip_prefix(EVALUATED)) {
        Some(why) => Err(format!("{}{}", COMPILE_ERROR, why)),
        None => Ok(()),
    }
}

/// Run the exporter on `file`, starting in module `env`.
pub fn export(file: &Path, env: &str) -> Result<String, String> {
    if layout().code.is_some() {
        return Err(format!("{} is not compiled in this bundle", file.display()));
    }
    // The files the exporters up the process chain are exporting: a
    // self-hosted export of one of them would start an exporter that
    // needs that same file (the exporter's own program, export.scm, in
    // a cold cache), forever.
    let canon = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let chain = std::env::var("RVM_EXPORT_CHAIN").unwrap_or_default();
    let cycle = chain.split('\n').any(|f| Path::new(f) == canon);
    let self_hosted = self_hosted() && !cycle;
    if !self_hosted && !stage0_available() {
        if cycle {
            return Err(format!(
                "cannot compile {}: compiling it needs it compiled (the code cache lacks it), \
                 and stock Guile is not installed",
                file.display()
            ));
        }
        return Err(format!(
            "cannot compile {}: rvm's compiler is not in the code cache and stock Guile 3.0.12 \
             is not installed; install a bootstrap image (tera --image install FILE)",
            file.display()
        ));
    }
    // While the compiler is not cached, one exporter at a time: each
    // would otherwise export the compiler's files for itself (the
    // prefetch threads run up to four).
    static COLD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _cold = (self_hosted && !compiler_ready()).then(|| COLD.lock().unwrap_or_else(|e| e.into_inner()));
    // Across processes too (parallel test runs on a cold cache): the
    // first exporter fills the cache with the compiler, the others wait
    // and then find it there. Released when the file closes.
    let _cold_file = _cold.as_ref().and_then(|_| {
        let _ = std::fs::create_dir_all(cache_dir());
        let f = std::fs::File::options().create(true).append(true).open(cache_dir().join(".cold.lock")).ok()?;
        use std::os::fd::AsRawFd;
        // SAFETY: flock on a file descriptor this function owns.
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
        Some(f)
    });
    // Cold start: stock Guile exports only the compiler. Compile the
    // exporter's own program first, so that the exporter of `file` finds
    // the compiler cached and compiles the modules `file` imports itself
    // (they need not load in stock Guile).
    if _cold.is_some() && !compiler_ready() && canon != exporter() {
        run_exporter(true, &chain, &exporter(), "guile-user")?;
    }
    run_exporter(self_hosted, &chain, &canon, env)
}

thread_local! {
    /// Directories the program asking this thread for a compile added to
    /// `%load-path` (`tera -L DIR FILE`, `add-to-load-path`): the
    /// exporter is another process and must find the file's imports.
    static PROGRAM_LOAD_PATH: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The same for `%load-compiled-path` (`tera -C DIR FILE`).
    static PROGRAM_COMPILED_PATH: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn run_exporter(self_hosted: bool, chain: &str, canon: &Path, env: &str) -> Result<String, String> {
    let file = canon;
    let mut cmd = if self_hosted {
        let mut c = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
        // The compiler runs with default settings: debugging and test
        // knobs meant for the program (RVM_SCHEDULE,
        // ...) would make every export crawl and change nothing it
        // produces. Keep only what decides where code lives and how the
        // program is compiled.
        const KEEP: &[&str] = &[
            "RVM_CACHE",
            "RVM_CACHE_LIMIT",
            "RVM_NO_CODE_CACHE",
            "RVM_NO_PREFETCH",
            "RVM_GUILE_SRCDIR",
            "RVM_OPT_LEVEL",
            "RVM_STAGE0",
        ];
        for (k, _) in std::env::vars_os() {
            let k = k.to_string_lossy();
            if k.starts_with("RVM_") && !KEEP.contains(&k.as_ref()) {
                c.env_remove(k.as_ref());
            }
        }
        // The exporter itself always runs compiled.
        c.env_remove("GUILE_AUTO_COMPILE");
        c.env("RVM_EXPORT_CHILD", "1");
        c.env("RVM_EXPORT_CHAIN", format!("{}{}{}", chain, if chain.is_empty() { "" } else { "\n" }, canon.display()));
        c.env("RVM_CACHE", cache_dir()).arg(exporter());
        c
    } else if let Some(tera) = stage0() {
        // With its own cache, and nothing of what this one was told.
        let mut c = Command::new(tera);
        for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("RVM_")) {
            c.env_remove(k);
        }
        c
    } else {
        let mut c = Command::new("guile");
        c.env("GUILE_AUTO_COMPILE", "0").arg("--no-auto-compile").arg(exporter());
        c
    };
    for (name, added) in [("GUILE_LOAD_PATH", &PROGRAM_LOAD_PATH), ("GUILE_LOAD_COMPILED_PATH", &PROGRAM_COMPILED_PATH)] {
        let mut dirs = added.with(|p| p.borrow().clone());
        if !dirs.is_empty() {
            dirs.extend(std::env::var(name).ok());
            cmd.env(name, dirs.join(":"));
        }
    }
    let out = cmd
        .arg("--env")
        .arg(env)
        .arg(file)
        .output()
        .map_err(|e| format!("cannot run the exporter: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "{} export of {} failed:\n{}",
            if self_hosted { "rvm" } else { "stage 0" },
            file.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

/// Cache identity of a source file: what a valid cache entry starts with
/// (the file's version and the hash of what else the export depends on),
/// the file-name key and the base name.
struct Stamp {
    file: PathBuf,
    /// Hash of the compiler, the optimization level and the start module.
    how: u64,
    /// Names the entry. The upper half is the same for every load path that
    /// has the file under this name, the lower half is the path's
    /// (`env_on_path`).
    key: u64,
    /// Hash of the path and start module only.
    path_key: u64,
    name: String,
}

/// Our files that decide, with export/export.scm, what a file compiles to.
pub const PASSES: [&str; 14] = [
    "runtime/modules/rvm/lower.scm",
    "runtime/modules/rvm/lower-effects.scm",
    "runtime/modules/rvm/lower-types.scm",
    "runtime/modules/language/cps/simplify.scm",
    "runtime/modules/language/cps/switch.scm",
    "runtime/modules/language/cps/type-fold.scm",
    "runtime/modules/language/cps/cse.scm",
    "runtime/modules/language/cps/dce.scm",
    "runtime/modules/language/cps/specialize-numbers.scm",
    "runtime/modules/language/cps/rotate-loops.scm",
    "runtime/modules/language/cps/licm.scm",
    "runtime/modules/language/tree-il/peval.scm",
    "runtime/modules/language/tree-il/fix-letrec.scm",
    "runtime/modules/language/tree-il/letrectify.scm",
];

fn stamp(file: &Path, env: &str) -> Result<(PathBuf, Stamp), String> {
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {}", file.display(), e))?;
    static EXP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    // The exporter and the pipeline module it shares with (rvm compile).
    let exp = *EXP.get_or_init(|| {
        let h = fnv(&std::fs::read(exporter()).unwrap_or_default(), 0xcbf29ce484222325);
        // A self-hosted export folds constants with rvm's primitives.
        let h = fnv(env!("RVM_PRIMS_HASH").as_bytes(), h);
        PASSES.iter().fold(h, |h, f| fnv(&std::fs::read(Path::new(home()).join(f)).unwrap_or_default(), h))
    });
    let level = std::env::var("RVM_OPT_LEVEL").unwrap_or_else(|_| "3".into());
    let (group, on_path) = match env.strip_suffix("|#").and_then(|e| e.rsplit_once(' ')) {
        Some((group, p)) => (group, u32::from_str_radix(p, 16).map_err(|e| e.to_string())?),
        None => (env, 0),
    };
    let h = fnv(level.as_bytes(), exp);
    let key = fnv(file.to_string_lossy().as_bytes(), fnv(group.as_bytes(), h)) >> 32 << 32 | on_path as u64;
    let h = fnv(env.as_bytes(), h);
    let path_key = fnv(env.as_bytes(), fnv(file.to_string_lossy().as_bytes(), 0xcbf29ce484222325));
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Ok((file.clone(), Stamp { file, how: h, key, path_key, name }))
}

impl Stamp {
    /// The first line of an entry made from the file as it is now.
    fn line(&self) -> String {
        format!("; rvm-cps\t{:016x}\t{}\n", self.how, Version::of(&self.file))
    }

    /// What follows the first line of `entry`, if that line describes the
    /// file on disk.
    fn strip<'a>(&self, entry: &'a [u8]) -> Option<&'a [u8]> {
        let rest = entry.strip_prefix(b"; rvm-cps\t")?;
        let end = rest.iter().position(|&b| b == b'\n')?;
        let (how, version) = std::str::from_utf8(&rest[..end]).ok()?.split_once('\t')?;
        (how == format!("{:016x}", self.how) && version.parse::<Version>().ok()?.holds(&self.file)).then(|| &rest[end + 1..])
    }

    fn strip_str<'a>(&self, entry: &'a str) -> Option<&'a str> {
        self.strip(entry.as_bytes()).map(|rest| &entry[entry.len() - rest.len()..])
    }
}

/// The version of a source file in the cache: its content, and the
/// modification time at which that content was read, which saves reading
/// the file again while it has not been written. Written
/// `MTIME SIZE CHECKSUM`; a missing file is a version too.
#[derive(PartialEq, Clone, Copy)]
struct Version {
    mtime: u128,
    len: u64,
    content: u64,
}

impl Version {
    /// Modification time and size.
    fn meta(f: &Path) -> (u128, u64) {
        let Ok(m) = std::fs::metadata(f) else { return (0, u64::MAX) };
        let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        (mtime.map_or(0, |d| d.as_nanos()), m.len())
    }

    /// The file as it is now. Remembered: a file is a dependency of many.
    fn of(f: &Path) -> Version {
        type Seen = std::collections::HashMap<PathBuf, Version>;
        static SEEN: std::sync::LazyLock<std::sync::Mutex<Seen>> = std::sync::LazyLock::new(Default::default);
        let (mtime, len) = Version::meta(f);
        if let Some(v) = SEEN.lock().unwrap().get(f).filter(|v| (v.mtime, v.len) == (mtime, len)) {
            return *v;
        }
        let v = Version { mtime, len, content: std::fs::read(f).map_or(0, |b| checksum(&b)) };
        SEEN.lock().unwrap().insert(f.to_path_buf(), v);
        v
    }

    /// Whether `f` still has this content.
    fn holds(&self, f: &Path) -> bool {
        let (mtime, len) = Version::meta(f);
        len == self.len && (mtime == self.mtime || Version::of(f).content == self.content)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} {} {:016x}", self.mtime, self.len, self.content)
    }
}

impl std::str::FromStr for Version {
    type Err = ();
    fn from_str(s: &str) -> Result<Version, ()> {
        let mut w = s.split(' ');
        let mut next = || w.next().ok_or(());
        Ok(Version {
            mtime: next()?.parse().map_err(drop)?,
            len: next()?.parse().map_err(drop)?,
            content: u64::from_str_radix(next()?, 16).map_err(drop)?,
        })
    }
}

fn cps_path(st: &Stamp) -> PathBuf {
    cache_dir().join(format!("{}-{:016x}.cps", st.name, st.key))
}

/// The exported-CPS entry of a file, if it is valid.
fn cached_export(st: &Stamp) -> Option<String> {
    let look = || {
        // Asked each time: taking the image may change the directory.
        let cached = cps_path(st);
        let text = read_entry(&cached)?;
        st.strip_str(&text).is_some_and(deps_valid).then(|| {
            touch(&cached);
            text
        })
    };
    let ours = || super::image::tag(&st.file).is_some();
    look().or_else(|| if ours() && image_taken() { look() } else { None })
}

/// Exported CPS for `file`: from the cache, from what its library shipped,
/// or a fresh export.
pub fn exported(file: &Path, env: &str) -> Result<String, String> {
    let (_, st) = stamp(file, env)?;
    match cached_export(&st).or_else(|| take_shipped(file, env, &st)) {
        Some(text) => Ok(text),
        None => export_now(&st, env),
    }
}

fn export_now(st: &Stamp, env: &str) -> Result<String, String> {
    // The version read here, or an older one, is what gets compiled: a
    // file edited meanwhile does not match its entry.
    let line = st.line();
    let body = export(&st.file, env)?;
    Ok(store_export(st, &line, &body))
}

/// Put what the exporter wrote for a file in the cache; `line` is the
/// file's version when the export began (`Stamp::line`). Returns the entry.
fn store_export(st: &Stamp, line: &str, body: &str) -> String {
    // The exporter's first line names the files the expansion loaded;
    // the cache records their version next to the stamp.
    let (deps, body) = match body.strip_prefix("; rvm-deps") {
        Some(rest) => {
            let (line, body) = rest.split_once('\n').unwrap_or((rest, ""));
            (deps_line(line.split('\t').filter(|f| !f.is_empty())), body)
        }
        None => (deps_line(std::iter::empty()), body),
    };
    let text = format!("{}{}{}", line, deps, body);
    let _ = write_entry(&cps_path(st), text.as_bytes());
    text
}

/// `; rvm-deps` line of a cache entry: each file with its version and,
/// after another space, its name on the load path of the exporter that this
/// thread starts. (Not the program's `%load-path`: the program's own file is
/// exported while the VM starts.)
fn deps_line<'a>(files: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::from("; rvm-deps");
    let dirs = directories(&[PROGRAM_LOAD_PATH.with_borrow(Vec::clone), default_load_path()].concat());
    for f in files {
        let f = Path::new(f);
        out.push_str(&format!("\t{}\t{}", f.display(), Version::of(f)));
        if let Some(name) = std::fs::canonicalize(f).ok().as_deref().and_then(|f| name_on(&dirs, f)) {
            out.push_str(&format!(" {}", name.display()));
        }
    }
    out.push('\n');
    out
}

/// Whether the dependency line at the start of `rest` (after the stamp)
/// still describes the files on disk.  No line: valid (older entries).
fn deps_valid(rest: &str) -> bool {
    let Some(line) = rest.strip_prefix("; rvm-deps") else { return true };
    let line = line.split('\n').next().unwrap_or("");
    let fields: Vec<&str> = line.split('\t').skip(1).collect();
    fields.chunks(2).all(|c| c.len() == 2 && c[1].parse::<Version>().is_ok_and(|v| v.holds(Path::new(c[0]))))
}

// -------------------------------------------------------- shipped code
//
// A library can ship what its files compile to (`tera-guild compile -o`),
// in the places where Guile looks for its .go files. Such a file is an
// exported-CPS entry that does not depend on where the library is: it
// names the files it was made from as `%load-path` finds them. When it
// describes the files that are here, it becomes the entry of the cache,
// and all that follows is as if the compiler had just run. Otherwise it is
// as if it were not there. What it says of the files is their content, not
// their time: unpacking and copying keep the one and not the other.

/// Follows the dependencies of an entry that came with its library.
const SHIPPED: &str = "; rvm-shipped\n";

/// The content of a file, as shipped code writes it.
fn content(f: &Path) -> String {
    let v = Version::of(f);
    format!("{} {:016x}", v.len, v.content)
}

/// The name `%load-path` finds `file` under.
pub fn load_path_name(file: &Path) -> Option<String> {
    let file = std::fs::canonicalize(file).ok()?;
    let dirs = globals().lookup("%load-path").map(string_list).unwrap_or_default();
    dirs.iter().find_map(|d| {
        let name = file.strip_prefix(std::fs::canonicalize(d).ok()?).ok()?.to_str()?.to_string();
        let found = std::fs::canonicalize(search_load_path(&name)?).ok()?;
        (found == file).then_some(name)
    })
}

/// The exported CPS that came with the library of `file`, now in the
/// cache. `file` is as `%load-path` named it: a link in a directory of
/// links stands for the name it has there.
fn take_shipped(file: &Path, env: &str, st: &Stamp) -> Option<String> {
    // Only what a module is compiled to, whoever imports it. A REPL takes
    // it too ("live"): the library is not the program being written.
    let start = env.split(" #|").next()?;
    if start.strip_prefix("live ").unwrap_or(start) != "guile" || library_file(file) {
        return None;
    }
    let paths = |name| globals().lookup(name).map(string_list).unwrap_or_default();
    let name = paths("%load-path").iter().find_map(|d| Some(file.strip_prefix(d).ok()?.with_extension("go")))?;
    paths("%load-compiled-path").iter().find_map(|d| {
        let go = Path::new(d).join(&name);
        let code = std::fs::read(&go).ok()?;
        match shipped_entry(&code, st) {
            Ok(body) => Some(store_export(st, &st.line(), &body)),
            Err(why) => {
                if std::env::var_os("RVM_TIME").is_some() {
                    eprintln!("[shipped] {}: {}", go.display(), why);
                }
                None
            }
        }
    })
}

/// What the exporter would write for the file of `st`, from shipped code.
fn shipped_entry(code: &[u8], st: &Stamp) -> Result<String, String> {
    let text = text_of_code(code)?;
    let mut lines = text.splitn(3, '\n');
    let mut line = |head| lines.next().and_then(|l| l.strip_prefix(head)).ok_or("no list of sources");
    if line("; rvm-source\t")? != content(&st.file) {
        return Err("the source is another version".into());
    }
    let mut deps = String::from("; rvm-deps");
    let fields: Vec<&str> = line("; rvm-deps")?.split('\t').skip(1).collect();
    for dep in fields.chunks(2) {
        let found = search_load_path(dep[0]).and_then(|f| std::fs::canonicalize(f).ok());
        match found.filter(|f| dep.get(1).is_some_and(|c| *c == content(f))) {
            Some(f) => deps.push_str(&format!("\t{}", f.display())),
            None => return Err(format!("{} is another version", dep[0])),
        }
    }
    let body = lines.next().unwrap_or("");
    let name = body.split_once(HERE).and_then(|(_, rest)| rest.split_once("\")")).map(|(name, _)| name);
    let body = match name {
        Some(name) => body.replace(&format!("{HERE}{name}\")"), &quoted(&st.file.to_string_lossy())).into(),
        None => std::borrow::Cow::Borrowed(body),
    };
    Ok(format!("{}\n{}{}", deps, SHIPPED, body))
}

/// What stands for the absolute name of the file itself, which the macro
/// `current-filename` writes into the code, in code that goes elsewhere:
/// `(%%rvm:here%% "NAME")`. Shipped code gets the name in the place where it
/// is found (`shipped_entry`), a bundle's below its prefix (`here`).
const HERE: &str = "(%%rvm:here%% \"";

/// `s` as `write` writes it, for a file name.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Exported CPS of `file` that does not say where the file is. NAME is for
/// the constants, SOURCE for the table of source lines.
fn without_place(text: &str, file: &Path, name: &str, source: &str) -> String {
    let there = quoted(&file.to_string_lossy());
    let name = quoted(name);
    let here = format!("{HERE}{})", &name[1..]);
    let source = quoted(source);
    text.split_inclusive('\n')
        .map(|l| l.replace(&there, if l.starts_with("(sources") { &source } else { &here }))
        .collect()
}

/// The literal of `HERE`.
fn here(a: &[Value]) -> Value {
    let name = o::string_to_rust(a[0]);
    o::literal_string(&format!("{}/{}", layout().prefix, name))
}

// ------------------------------------------------------------- bundles

/// The code of `file`, which starts in module `env`, for a bundle where
/// the file is `name` below the prefix; and a warning when the code says
/// something about this machine.
pub fn code_for_bundle(file: &Path, env: &str, name: &str) -> Result<(Vec<u8>, Option<String>), String> {
    if library_file(file) {
        let kernel = is_kernel_file(file);
        let code = || load_code(file, env, kernel).map(|(_, code)| code.to_vec());
        if code().is_none() {
            compile_file(file, env)?;
        }
        return Ok((code().ok_or_else(|| format!("{} is not in the code cache", file.display()))?, None));
    }
    let env = &env_now(file, env.into());
    let (canon, st) = stamp(file, env)?;
    let text = exported(file, env)?;
    code_of_file(&text)?;
    let body = st.strip_str(&text).map_or(text.as_str(), |t| std::str::from_utf8(skip_headers(t.as_bytes())).unwrap_or(t));
    let source = name.strip_prefix("share/guile/site/3.0/").unwrap_or(name);
    let body = without_place(body, &canon, name, source);
    let dir = canon.parent().map(|d| d.to_string_lossy().into_owned()).filter(|d| d.len() > 1 && body.contains(d.as_str()));
    let warning = dir.map(|d| format!("the code of {} has the name of a directory of this machine: {}", file.display(), d));
    let opts = crate::passes::Options::from_env();
    let mut w = crate::code::cache::Writer::new();
    for p in parse_text(&body)? {
        super::run::compile_unit(p, opts, Some(&mut w)).map_err(|e| format!("compile error: {}", e))?;
    }
    if !w.ok {
        return Err(format!("{} has a constant that compiled code cannot hold", file.display()));
    }
    Ok((w.finish(), warning))
}

/// The name of a file of Teramim below its prefix.
pub fn library_name(file: &Path) -> Option<String> {
    let file = std::fs::canonicalize(file).ok()?;
    let below = |dir: &str, name: &str| {
        let rest = file.strip_prefix(std::fs::canonicalize(dir).ok()?).ok()?;
        Some(format!("{}/{}", name, rest.to_str()?))
    };
    library_file(&file).then(|| below(&guile_data(), "share/tera/guile").or_else(|| below(home(), "share/tera")))?
}

/// The compiled code of `file` in the bundle that this is.
fn bundled_code(code: &Path, file: &Path) -> Option<PathBuf> {
    static PREFIX: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| std::fs::canonicalize(&layout().prefix).ok());
    let file = std::fs::canonicalize(file).ok()?;
    Some(code.join(file.strip_prefix(PREFIX.as_ref()?).ok()?)).filter(|f| f.is_file())
}

/// The program of the bundle that this is, and what runs after it.
pub fn bundled_program() -> Vec<(PathBuf, String)> {
    let mut files = layout().code.as_ref().map_or(Vec::new(), |c| read_manifest(&c.join("program")));
    files.retain(|(_, env)| env.starts_with("guile-user"));
    files
}

/// Compile `file` and write what a library ships of it to `out`, a file or
/// the directory that will be on `%load-compiled-path`.
fn ship(file: &Path, env: &str, out: &Path) -> Result<(), String> {
    let (_, st) = stamp(file, env)?;
    let parts = |entry: String| -> Option<(String, String)> {
        let (deps, body) = st.strip_str(&entry)?.strip_prefix("; rvm-deps")?.split_once('\n')?;
        Some((deps.into(), body.into()))
    };
    // What another build of the library shipped is not compiled here.
    let ours = cached_export(&st).and_then(parts).filter(|(_, body)| !body.starts_with(SHIPPED));
    let (deps, body) = match ours {
        Some(p) => p,
        None => parts(export_now(&st, env)?).ok_or_else(|| format!("{} changed meanwhile", file.display()))?,
    };
    code_of_file(&body)?;
    let mut text = format!("; rvm-source\t{}\n; rvm-deps", content(&st.file));
    // (Teramim's own files come with the runtime: `CODE_FORMAT`.)
    for f in deps.split('\t').skip(1).step_by(2).map(Path::new).filter(|f| !library_file(f)) {
        let name = load_path_name(f).ok_or_else(|| {
            format!("{} depends on {}, which is not in a directory of %load-path (-L)", file.display(), f.display())
        })?;
        text.push_str(&format!("\t{}\t{}", name, content(f)));
    }
    text.push('\n');
    text.push_str(&match load_path_name(&st.file) {
        Some(name) => without_place(&body, &st.file, &name, &name),
        None => body,
    });
    let mut out = out.to_path_buf();
    if out.is_dir() {
        let name = load_path_name(&st.file)
            .ok_or_else(|| format!("{} is not in a directory of %load-path (-L)", file.display()))?;
        out.push(Path::new(&name).with_extension("go"));
    }
    use std::io::Write;
    // (Equal sources give equal bytes: no time and no name in the header.)
    let mut gz = flate2::GzBuilder::new().mtime(0).write(CODE_HEADER.as_bytes().to_vec(), flate2::Compression::default());
    let code = gz.write_all(text.as_bytes()).and_then(|_| gz.finish());
    let tmp = out.with_extension(format!("tmp.{}", std::process::id()));
    let dir = out.parent().filter(|d| !d.as_os_str().is_empty()).map_or(Ok(()), std::fs::create_dir_all);
    dir.and(code).and_then(|code| std::fs::write(&tmp, code)).and_then(|_| std::fs::rename(&tmp, &out)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {}", out.display(), e)
    })
}

/// The lines of `file`'s exported-CPS cache entry that say what it was
/// made from (stamp and dependencies), if it is valid.
fn cached_source(file: &Path, env: &str) -> Option<String> {
    let (_, st) = stamp(file, env).ok()?;
    let text = read_entry(&cps_path(&st))?;
    let rest = st.strip_str(&text)?;
    let deps = rest.strip_prefix("; rvm-deps").map_or(0, |_| rest.find('\n').map_or(rest.len(), |n| n + 1));
    Some(text[..text.len() - rest.len() + deps].to_string())
}

// --------------------------------------------------------- cache entries
//
// Every file of the cache ends with a checksum of the rest, written and
// checked here and nowhere else: an entry that a crash, a full disk or a
// bad sector damaged is an absent entry, and is rebuilt.

/// Four lanes of multiply-xor over 8-byte words (start-up checks a few
/// megabytes of compiled code: this runs at memory speed). Guards
/// against damage, not against an adversary.
pub fn checksum(b: &[u8]) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let word = |c: &[u8]| u64::from_le_bytes(c.try_into().unwrap());
    let mut h = [K, K.rotate_left(16), K.rotate_left(32), K.rotate_left(48)];
    let mut blocks = b.chunks_exact(32);
    for c in &mut blocks {
        for i in 0..4 {
            h[i] = (h[i] ^ word(&c[8 * i..8 * i + 8])).wrapping_mul(K).rotate_left(29);
        }
    }
    let mut x = h[0] ^ h[1].rotate_left(17) ^ h[2].rotate_left(31) ^ h[3].rotate_left(47) ^ b.len() as u64;
    for &byte in blocks.remainder() {
        x = (x ^ byte as u64).wrapping_mul(K).rotate_left(29);
    }
    (x ^ (x >> 32)).wrapping_mul(K)
}

/// The content of a cache file whose checksum holds.
fn checked(bytes: &[u8]) -> Option<&[u8]> {
    let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
    (checksum(body).to_le_bytes() == sum).then_some(body)
}

/// A text entry (exported CPS, a manifest), if it is there and whole.
fn read_entry(path: &Path) -> Option<String> {
    let mut bytes = std::fs::read(path).ok()?;
    let n = checked(&bytes)?.len();
    bytes.truncate(n);
    String::from_utf8(bytes).ok()
}

/// What a file of the cache holds: the bytes, then their checksum.
pub fn with_checksum(bytes: &[u8]) -> Vec<u8> {
    [bytes, &checksum(bytes).to_le_bytes()].concat()
}

/// Write a cache file, atomically. Who
/// can do without the entry drops the error.
fn write_entry(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = cache_dir();
    let base = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = dir.join(format!(".{}.{}.tmp", base, std::process::id()));
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(&dir)?;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.write_all(&checksum(bytes).to_le_bytes())?;
        std::fs::rename(&tmp, path)
    };
    let written = write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {}", path.display(), e)
    });
    maybe_trim();
    written
}

// ------------------------------------------------------------ cache size

/// The cache's size limit in bytes: `RVM_CACHE_LIMIT` megabytes,
/// default 4096: a large program must fit (Guix takes about 1 GB).
fn cache_limit() -> u64 {
    std::env::var("RVM_CACHE_LIMIT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(4096)
        .saturating_mul(1 << 20)
}

/// Mark a cache entry as used (least-recently-used eviction goes by
/// mtime); skipped when it was marked in the last minute.
fn touch(path: &Path) {
    let now = std::time::SystemTime::now();
    let old = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if old.map_or(true, |t| now.duration_since(t).map_or(false, |d| d.as_secs() >= 60)) {
        if let Ok(f) = std::fs::File::options().append(true).open(path) {
            let _ = f.set_modified(now);
        }
    }
}

/// After every 32nd write of this process (and its first), evict the
/// least recently used entries while the cache is over its limit.
fn maybe_trim() {
    static WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 32 == 0 {
        trim_cache(cache_limit());
    }
}

/// Entries of the cache: (path, size, mtime).
fn cache_entries() -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(cache_dir()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with('.') {
                continue;
            }
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    v.push((e.path(), m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
                }
            }
        }
    }
    v
}

/// Evict least recently used entries until the cache holds at most 80%
/// of `limit` (hysteresis: not every write trims). Returns bytes freed.
pub fn trim_cache(limit: u64) -> u64 {
    let mut es = cache_entries();
    let total: u64 = es.iter().map(|e| e.1).sum();
    if total <= limit {
        return 0;
    }
    es.sort_by_key(|e| e.2);
    let target = limit / 5 * 4;
    let mut size = total;
    // Never evict rvm's compiler (boot files and the exporter's): without
    // it every export falls back to stock Guile, one file at a time. A
    // run may load the compiler from .rvc only, so its .cps ages.
    let (boot, prog) = compiler_manifests();
    let mut keep = std::collections::HashSet::new();
    for (f, env) in boot.iter().chain(prog.iter()) {
        if let Ok((_, st)) = stamp(f, env) {
            keep.insert(format!("{}-{:016x}.cps", st.name, st.key));
            keep.insert(format!("{}-{}-", st.name, file_key(&st, false)));
            keep.insert(format!("{}-{}-", st.name, file_key(&st, true)));
        }
    }
    let exp_manifest = program_manifest_path(&exporter().to_string_lossy());
    for (p, len, _) in es {
        if size <= target {
            break;
        }
        let n = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if n == "boot-manifest" || p == exp_manifest || keep.contains(&n) {
            continue;
        }
        if n.ends_with(".rvc") && n.rsplitn(2, '-').nth(1).is_some_and(|pre| keep.contains(&format!("{}-", pre))) {
            continue;
        }
        if std::fs::remove_file(&p).is_ok() {
            size -= len;
        }
    }
    total - size
}

/// `rvm --cache show|clear|trim`.
pub fn cache_command(args: &[String]) -> i32 {
    // Output to a closed pipe (`| head`) is not an error here.
    macro_rules! out {
        ($($a:tt)*) => {{
            use std::io::Write;
            let _ = writeln!(std::io::stdout(), $($a)*);
        }};
    }
    let dir = cache_dir();
    match args.first().map(|s| s.as_str()) {
        None | Some("show") => {
            let es = cache_entries();
            let size: u64 = es.iter().map(|e| e.1).sum();
            let count = |ext: &str| es.iter().filter(|e| e.0.extension().is_some_and(|x| x == ext)).count();
            out!("cache:    {}", dir.display());
            out!("size:     {:.1} MB of {:.0} MB (RVM_CACHE_LIMIT)", size as f64 / 1e6 / 1.048576, cache_limit() as f64 / 1048576.0);
            out!("entries:  {} exported (.cps), {} compiled (.rvc), {} other", count("cps"), count("rvc"), es.len() - count("cps") - count("rvc"));
            out!("compiler: {}", if compiler_ready() { "cached (self-hosted exports)" } else { "not cached (stage 0 needs Guile or an image)" });
            0
        }
        Some("clear") => {
            let mut n = 0;
            for (p, _, _) in cache_entries() {
                if std::fs::remove_file(&p).is_ok() {
                    n += 1;
                }
            }
            out!("removed {} entries from {}", n, dir.display());
            0
        }
        Some("trim") => {
            let freed = trim_cache(cache_limit());
            out!("freed {:.1} MB", freed as f64 / 1048576.0);
            0
        }
        // Read every entry as a run would (checksum, then the decoder
        // or the CPS parser) and remove the damaged ones; a run does the
        // same for the entries it needs. tests/fuzz/cache.sh drives the
        // decoders through this.
        Some("verify") => {
            let es = cache_entries();
            let mut bad = 0;
            for (p, _, _) in &es {
                if let Err(e) = verify_entry(p) {
                    bad += 1;
                    out!("damaged: {} ({})", p.display(), e);
                    let _ = std::fs::remove_file(p);
                }
            }
            out!("{} entries, {} damaged (removed)", es.len(), bad);
            0
        }
        Some(other) => {
            eprintln!("tera --cache: unknown command {} (show, clear, trim, verify)", other);
            2
        }
    }
}

/// The lines `; rvm-...` an entry starts with (stamp, build, dependencies).
fn skip_headers(mut b: &[u8]) -> &[u8] {
    while b.starts_with(b"; rvm-") {
        let n = b.iter().position(|&c| c == b'\n').map_or(b.len(), |i| i + 1);
        b = &b[n..];
    }
    b
}

fn verify_entry(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let body = skip_headers(checked(&bytes).ok_or("checksum")?);
    match path.extension().and_then(|x| x.to_str()) {
        Some("rvc") => crate::code::cache::decode(body).map(drop).map_err(String::from),
        Some("cps") => parse_text(std::str::from_utf8(body).map_err(|e| e.to_string())?).map(drop),
        _ => Ok(()),
    }
}

// ------------------------------------------------------ compiled-code cache

/// Whether the compiled-code cache is in use: off with
/// `RVM_NO_CODE_CACHE` and the debugging options that change or inspect
/// the backend's output.
fn code_cache_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let o = crate::passes::Options::from_env();
        std::env::var_os("RVM_NO_CODE_CACHE").is_none()
            && o.slot_reuse
            && !o.dump
            && !o.check
    })
}

/// Identity of this rvm build: the executable's size and mtime.
fn build_id() -> u64 {
    static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        let m = exe.as_ref().and_then(|e| std::fs::metadata(e).ok());
        let mtime = m
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let len = m.map(|m| m.len()).unwrap_or(0);
        fnv(format!("{} {}", mtime, len).as_bytes(), 0xcbf29ce484222325)
    })
}

/// Cache file of a source file's compiled code: `NAME-FILEKEY-VERSIONKEY.rvc`,
/// where FILEKEY names the source (path, start module, kernel mode) and
/// VERSIONKEY what compiled it (`Stamp::how` and the rvm build). The entry
/// is the header returned, then the source's version and dependencies
/// (`cached_source`), then the code.
fn code_cache_path(st: &Stamp, kernel: bool) -> (PathBuf, Vec<u8>) {
    let header = format!("; rvm-code {:016x} {}\n", build_id(), kernel as u8).into_bytes();
    let k = fnv(&header, st.key);
    (cache_dir().join(format!("{}-{}-{:016x}.rvc", st.name, file_key(st, kernel), k)), header)
}

fn file_key(st: &Stamp, kernel: bool) -> String {
    format!("{:08x}", fnv(&[kernel as u8], st.path_key) as u32)
}

/// Decoded compiled units of `file`, if a valid cache entry exists.
/// A cache file mapped read-only (cache files are replaced by rename,
/// never rewritten in place). Reading it into a buffer copied every byte
/// through fresh anonymous pages.
struct Mapped(&'static [u8]);

impl Mapped {
    fn open(path: &Path) -> Option<Mapped> {
        use std::os::fd::AsRawFd;
        let f = std::fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len() as usize;
        if len == 0 {
            return Some(Mapped(&[]));
        }
        let p = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0)
        };
        if p == libc::MAP_FAILED {
            return None;
        }
        Some(Mapped(unsafe { std::slice::from_raw_parts(p as *const u8, len) }))
    }

    /// Map the file for good (see `load_code`), its pages dropped.
    fn keep(self) {
        if !self.0.is_empty() {
            unsafe { libc::madvise(self.0.as_ptr() as *mut libc::c_void, self.0.len(), libc::MADV_DONTNEED) };
        }
        std::mem::forget(self);
    }

    /// The entry's content, if its checksum holds.
    fn body(&self) -> Option<&[u8]> {
        checked(self.0)
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            unsafe { libc::munmap(self.0.as_ptr() as *mut libc::c_void, self.0.len()) };
        }
    }
}

/// Whether `file` is compiled, in the cache or by its library.
fn has_code(file: &Path, env: &str, st: &Stamp) -> bool {
    cached_export(st).is_some() || load_code(&st.file, env, false).is_some() || take_shipped(file, env, st).is_some()
}

fn load_code(file: &Path, env: &str, kernel: bool) -> Option<Units> {
    let path;
    let bytes;
    let body = if let Some(code) = &layout().code {
        path = bundled_code(code, file)?;
        bytes = Mapped::open(&path)?;
        bytes.body()?
    } else {
        if !code_cache_on() {
            return None;
        }
        let (_, st) = stamp(file, env).ok()?;
        let header;
        (path, header) = code_cache_path(&st, kernel);
        bytes = Mapped::open(&path)?;
        let body = st.strip(bytes.body()?.strip_prefix(header.as_slice())?)?;
        // The files the expansion depended on (copied from the CPS entry).
        match body.strip_prefix(b"; rvm-deps") {
            Some(rest) => {
                let end = rest.iter().position(|&b| b == b'\n')?;
                let line = std::str::from_utf8(&body[..10 + end + 1]).ok()?;
                if !deps_valid(line) {
                    return None;
                }
                &rest[end + 1..]
            }
            None => body,
        }
    };
    match crate::code::cache::decode(body) {
        Ok(u) => {
            touch(&path);
            // Functions are read from the file when first needed:
            // it stays mapped (cache files are replaced by rename, so its
            // bytes never change), and its pages read so far are dropped.
            let body: &'static [u8] = unsafe { std::slice::from_raw_parts(body.as_ptr(), body.len()) };
            bytes.keep();
            Some((u, body))
        }
        Err(e) => {
            if std::env::var_os("RVM_TIME").is_some() {
                eprintln!("[cache] {}: {}", path.display(), e);
            }
            None
        }
    }
}

fn store_code(file: &Path, env: &str, kernel: bool, w: crate::code::cache::Writer) {
    if !w.ok {
        if std::env::var_os("RVM_TIME").is_some() {
            eprintln!("[cache] {} not cacheable", file.display());
        }
        return;
    }
    let Ok((_, st)) = stamp(file, env) else { return };
    let (path, mut bytes) = code_cache_path(&st, kernel);
    // Compiled from that entry; without it, nothing says from what.
    let Some(source) = cached_source(file, env) else { return };
    bytes.extend_from_slice(source.as_bytes());
    bytes.extend_from_slice(&w.finish());
    let _ = write_entry(&path, &bytes);
    // Remove this file's entries by other rvm builds.
    let prefix = format!("{}-{}-", st.name, file_key(&st, kernel));
    if let Ok(rd) = std::fs::read_dir(cache_dir()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(&prefix) && n.ends_with(".rvc") && e.path() != path {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Read and parse exported CPS text (no heap access: runs on any thread).
pub fn parse_text(text: &str) -> Result<Vec<crate::ir::cps::Program>, String> {
    crate::ir::cps::parse_programs(text).map_err(|e| format!("bad CPS: {}", e))
}

/// Export (or fetch from the cache) and parse `file`.
fn export_and_parse(file: &Path, env: &str) -> Result<Vec<crate::ir::cps::Program>, String> {
    let text = exported(file, env)?;
    parse_text(&text)
}

// ------------------------------------------------------------ prefetching
//
// Boot loads the same files every run. Each run records the files it
// compiles before the program starts (a manifest in the cache); the next
// run reads and parses them on worker threads while the kernel boots.

/// A file ready to compile (CPS) or to install (compiled-code cache).
pub enum Ready {
    Cps(Vec<crate::ir::cps::Program>),
    Code(Units),
}

/// The units of a compiled file and its bytes, mapped for good.
type Units = (Vec<crate::code::cache::Unit>, &'static [u8]);

type Parsed = Result<Ready, String>;

/// Compiled units from the cache, else the parsed CPS.
fn fetch(file: &Path, env: &str, kernel: bool) -> Parsed {
    if let Some(u) = load_code(file, env, kernel) {
        return Ok(Ready::Code(u));
    }
    export_and_parse(file, env).map(Ready::Cps)
}
type Key = (PathBuf, String);

struct Prefetch {
    ready: std::collections::HashMap<Key, Option<Parsed>>,
}

static PREFETCH: std::sync::Mutex<Option<Prefetch>> = std::sync::Mutex::new(None);
static PREFETCH_CV: std::sync::Condvar = std::sync::Condvar::new();
/// Shared by the prefetch threads while each works on a file, and taken
/// alone across `fork`: a child must find no lock held by a thread it does
/// not have.
static PREFETCHING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// The prefetch threads held still between two files (across `fork`).
pub struct PrefetchHeld(std::sync::RwLockWriteGuard<'static, ()>);

pub fn hold_prefetch() -> PrefetchHeld {
    PrefetchHeld(PREFETCHING.write().unwrap_or_else(|e| e.into_inner()))
}

impl PrefetchHeld {
    /// In the child of the fork: nobody will bring the files not read yet,
    /// so the loader reads them itself.
    pub fn child(self) {
        std::mem::forget(self.0);
        // SAFETY: the child has one thread.
        unsafe {
            crate::jit::reset(&PREFETCHING, std::sync::RwLock::new(()));
            crate::jit::reset(&PREFETCH_CV, std::sync::Condvar::new());
        }
        if let Some(p) = PREFETCH.lock().unwrap().as_mut() {
            p.ready.retain(|_, r| r.is_some());
        }
    }
}
static LOADED: std::sync::Mutex<Vec<Key>> = std::sync::Mutex::new(Vec::new());
static RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn manifest_path() -> PathBuf {
    layout().code.as_ref().map_or_else(|| cache_dir().join("boot-manifest"), |c| c.join("boot"))
}

/// Files a manifest lists, in order. A manifest that names a file that is
/// gone (Guile moved or upgraded, a module deleted) is stale, as if
/// missing: a frozen exporter manifest naming one would otherwise keep
/// `compiler_ready` false for good, and every export would fall to stock
/// Guile.
fn read_manifest(path: &Path) -> Vec<Key> {
    let Some(text) = read_entry(path) else { return Vec::new() };
    let keys: Vec<Key> = text
        .lines()
        .filter_map(|l| l.split_once('\t'))
        // (A bundle's lists name files below its prefix.)
        .map(|(env, f)| (Path::new(&layout().prefix).join(f), env.to_string()))
        .collect();
    if keys.iter().all(|(f, _)| f.exists()) { keys } else { Vec::new() }
}

/// The manifest of the files `program` loaded after boot last time.
fn program_manifest_path(program: &str) -> PathBuf {
    if let Some(code) = &layout().code {
        return code.join("program");
    }
    let canon = std::fs::canonicalize(program).unwrap_or_else(|_| PathBuf::from(program));
    cache_dir().join(format!("prog-{:016x}", fnv(canon.to_string_lossy().as_bytes(), 0xcbf29ce484222325)))
}

/// Files the program has loaded after boot, and its manifest's path.
struct ProgramLoads {
    path: PathBuf,
    /// Last run's list.
    old: Vec<Key>,
    /// This run's loads after boot, in order.
    now: Vec<Key>,
    /// The same, to look one up.
    seen: std::collections::HashSet<Key>,
    /// Whether the file holds `now` (rewritten once `now` stops being a
    /// prefix of `old`).
    diverged: bool,
    /// Never rewrite the file: an exporter's manifest is the compiler's
    /// file list, and what else an export loads depends on the file
    /// being exported (its imports, `eval` at expansion time). Rewriting
    /// it per export would make `compiler_ready` depend on the last file
    /// exported. Written only when missing.
    frozen: bool,
}
static PROGRAM_LOADS: std::sync::Mutex<Option<ProgramLoads>> = std::sync::Mutex::new(None);

/// Only the kernel's own files are compiled in kernel mode.
fn is_kernel_file(f: &Path) -> bool {
    f.parent() == Some(HOME_CANON.as_path())
        && matches!(f.file_name().and_then(|n| n.to_str()), Some("kernel.scm" | "cvars.scm"))
}

/// Start reading and parsing the files the last run's boot loaded, then
/// the modules `program` loaded after boot (`(system base compile)` and
/// friends for the REPL: about a hundred files).
pub fn start_prefetch(program: Option<&str>) {
    if std::env::var_os("RVM_NO_PREFETCH").is_some() {
        return;
    }
    // (Another Teramim with this cache has its own files.)
    let mut keys = read_manifest(&manifest_path());
    keys.retain(|k| library_file(&k.0));
    let nboot = keys.len();
    if let Some(prog) = program {
        let path = program_manifest_path(prog);
        let more = read_manifest(&path);
        *PROGRAM_LOADS.lock().unwrap() =
            Some(ProgramLoads {
                path,
                frozen: layout().code.is_some() || !more.is_empty() && std::env::var_os("RVM_EXPORT_CHILD").is_some(),
                old: more.clone(),
                now: Vec::new(),
                seen: Default::default(),
                diverged: false,
            });
        let seen: std::collections::HashSet<Key> = keys.iter().cloned().collect();
        keys.extend(more.into_iter().filter(|k| !seen.contains(k)));
    }
    if keys.is_empty() {
        return;
    }
    {
        let mut g = PREFETCH.lock().unwrap();
        let mut ready = std::collections::HashMap::new();
        for k in &keys {
            ready.insert(k.clone(), None);
        }
        *g = Some(Prefetch { ready });
    }
    // Boot's files first, then the program's; largest first within
    // each, so the long ones start early.
    let size = |k: &Key| std::fs::metadata(&k.0).map(|m| m.len()).unwrap_or(0);
    let mut order: Vec<(usize, u64, Key)> =
        keys.into_iter().enumerate().map(|(i, k)| ((i >= nboot) as usize, size(&k), k)).collect();
    order.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    // The program's files are only read from the compiled-code cache:
    // exporting one here could outlive the run (an orphaned exporter)
    // and do work for a file this run never loads.
    // An exporter's program files are the compiler itself (its manifest
    // is frozen): export those here, in parallel, on a cold cache. Only
    // files of the library: another may have come compiled, which the
    // loader finds out (`take_shipped` reads Scheme values).
    let compiler = std::env::var_os("RVM_EXPORT_CHILD").is_some()
        && PROGRAM_LOADS.lock().unwrap().as_ref().is_some_and(|p| p.frozen);
    let queue = std::sync::Arc::new(std::sync::Mutex::new(
        order.into_iter().map(|(prog, _, k)| (prog == 1 && !(compiler && library_file(&k.0)), k)).collect::<Vec<_>>(),
    ));
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
    // (None in turns: the numbers of the files that they open are seen by
    // the program, in its own.)
    let n = if super::schedule::turns() { 0 } else { n };
    let mut fetchers = 0;
    for _ in 0..n {
        let q = queue.clone();
        let fetcher = crate::runtime::asyncs::helper_thread("prefetch", move || loop {
            let k = {
                let mut q = q.lock().unwrap();
                if q.is_empty() {
                    break;
                }
                q.remove(0)
            };
            let (prog, k) = k;
            cost::now(cost::Doing::Loading);
            let _working = PREFETCHING.read().unwrap_or_else(|e| e.into_inner());
            let kernel = is_kernel_file(&k.0);
            let r = if prog {
                load_code(&k.0, &k.1, kernel).map(|u| Ok(Ready::Code(u)))
            } else {
                Some(fetch(&k.0, &k.1, kernel))
            };
            let mut g = PREFETCH.lock().unwrap();
            if let Some(p) = g.as_mut() {
                match r {
                    Some(r) => {
                        p.ready.insert(k, Some(r));
                    }
                    // Not cached: the loader fetches it if it needs it.
                    None => {
                        p.ready.remove(&k);
                    }
                }
            }
            PREFETCH_CV.notify_all();
        });
        fetchers += fetcher.is_ok() as usize;
    }
    if fetchers == 0 {
        // Or the system has no more threads: the loader reads every file.
        *PREFETCH.lock().unwrap() = None;
    }
}

/// The parsed programs of `file`: from the prefetcher when it has (or is
/// working on) the file, else read here.
fn parsed(file: &Path, env: &str, kernel: bool) -> Parsed {
    let canon = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let key = (canon, env.to_string());
    if RECORDING.load(std::sync::atomic::Ordering::Relaxed) {
        LOADED.lock().unwrap().push(key.clone());
    } else if let Some(p) = PROGRAM_LOADS.lock().unwrap().as_mut() {
        // The manifest holds the last run's loads: rewritten when this
        // run departs from it, appended to after that.
        if !p.frozen && p.seen.insert(key.clone()) {
            p.now.push(key.clone());
            let n = p.now.len();
            // From the first file that differs from the last run's list,
            // the manifest is this run's list so far (the program may
            // exit at any point).
            p.diverged |= p.old.get(n - 1) != Some(&key);
            if p.diverged {
                let text: String = p.now.iter().map(|(f, env)| format!("{}\t{}\n", env, f.display())).collect();
                let _ = write_entry(&p.path, text.as_bytes());
            }
        }
    }
    let mut g = PREFETCH.lock().unwrap();
    loop {
        let slot = g.as_mut().and_then(|p| p.ready.get_mut(&key));
        match slot {
            None => break,
            Some(Some(_)) => {
                let r = g.as_mut().unwrap().ready.remove(&key).unwrap().unwrap();
                return r;
            }
            Some(None) => g = PREFETCH_CV.wait(g).unwrap(),
        }
    }
    drop(g);
    fetch(file, env, kernel)
}

/// Boot is over: save the manifest if this run's boot list differs.
pub fn finish_boot() {
    crate::code::cache::finish_boot();
    RECORDING.store(false, std::sync::atomic::Ordering::Relaxed);
    let keys = std::mem::take(&mut *LOADED.lock().unwrap());
    if std::env::var_os("RVM_NO_BOOT").is_some() || layout().code.is_some() {
        return;
    }
    let text: String = keys.iter().map(|(f, env)| format!("{}\t{}\n", env, f.display())).collect();
    let path = manifest_path();
    if read_entry(&path).as_deref() != Some(text.as_str()) {
        let _ = write_entry(&path, text.as_bytes());
    }
}

/// Compile or install a ready file; returns the entry thunk of its last
/// unit. Freshly compiled files are added to the compiled-code cache.
fn compile_ready(ready: Ready, file: Option<(&Path, &str, bool)>) -> Result<Value, String> {
    let t0 = std::time::Instant::now();
    let mut thunk = FALSE;
    match ready {
        Ready::Code((units, src)) => {
            for u in units {
                match crate::code::cache::instantiate(u, src) {
                    Ok(t) => thunk = t,
                    // Only before the first unit ran: fall back to the CPS.
                    Err(e) => match file {
                        Some((f, env, kernel)) if thunk == FALSE => {
                            if std::env::var_os("RVM_TIME").is_some() {
                                eprintln!("[cache] {}: {}", f.display(), e);
                            }
                            return compile_ready(Ready::Cps(export_and_parse(f, env)?), Some((f, env, kernel)));
                        }
                        _ => return Err(e),
                    },
                }
            }
        }
        Ready::Cps(progs) => {
            let opts = crate::passes::Options::from_env();
            let mut w = match file {
                Some(_) if code_cache_on() => Some(crate::code::cache::Writer::new()),
                _ => None,
            };
            let units = progs
                .into_iter()
                .map(|p| super::run::compile_unit(p, opts, w.as_mut()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("compile error: {}", e))?;
            if let (Some(w), Some((f, env, kernel))) = (w, file) {
                store_code(f, env, kernel, w);
                // From the cache only the functions that run take memory.
                if let Some(u) = load_code(f, env, kernel) {
                    drop(units);
                    return compile_ready(Ready::Code(u), file);
                }
            }
            for u in units {
                thunk = super::run::install(u, opts);
            }
        }
    }
    if let Some((file, ..)) = file {
        cost::took(&format!("load {}", file.display()), t0.elapsed());
    }
    Ok(thunk)
}

/// Compile exported CPS text; returns the entry thunk of its last
/// program (there is one per file).
pub fn compile_text(text: &str) -> Result<Value, String> {
    compile_ready(Ready::Cps(parse_text(text)?), None)
}

/// The version of what compiled code may say: the text of the lowered CPS,
/// the operations and primitives it names, and what the compiler copied
/// into it from Teramim's own modules. A release runs the code of every
/// earlier one of the same format. The number changes when that would not
/// hold (docs/releasing.md); `ir::ops` has a test for the names.
const CODE_FORMAT: u32 = 1;

/// The first line of compiled code as a bytevector or a file; the text of
/// the lowered CPS follows (runtime/modules/rvm/compile.scm), compressed
/// in a file that a library ships.
static CODE_HEADER: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("tera-code {} {}\n", CODE_FORMAT, env!("CARGO_PKG_VERSION")));

/// The text after the first line of compiled code that this tera can run.
fn text_of_code(code: &[u8]) -> Result<String, String> {
    let release = |v: &str| v.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<u32>>>();
    let end = code.iter().position(|&b| b == b'\n').unwrap_or(0);
    let head = std::str::from_utf8(&code[..end]).ok().and_then(|l| l.strip_prefix("tera-code "));
    let (format, by) = head.and_then(|l| l.split_once(' ')).ok_or("compiled by Guile, not tera")?;
    // A newer release may name primitives that this one lacks.
    if format != CODE_FORMAT.to_string() || release(by) > release(env!("CARGO_PKG_VERSION")) {
        return Err("compiled by another version of tera".into());
    }
    let mut body = &code[end + 1..];
    let mut text = String::new();
    let read = if body.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(body).read_to_string(&mut text)
    } else {
        body.read_to_string(&mut text)
    };
    read.map(|_| text).map_err(|e| e.to_string())
}

/// Compile what `compile` or `compile-file` made.
fn thunk_of_code(who: &str, code: &[u8]) -> Result<Value, Error> {
    text_of_code(code)
        .and_then(|text| compile_text(&text))
        .map_err(|e| Error::misc(Some(who), "code cannot be loaded: ~A", vec![o::string(&e)]))
}

/// Export (or fetch from the caches) and compile `file`.
pub fn compile_file(file: &Path, env: &str) -> Result<Value, String> {
    let _doing = cost::during(cost::Doing::Loading);
    let t0 = std::time::Instant::now();
    let ready = parsed(file, env, false)?;
    cost::took(&format!("read {}", file.display()), t0.elapsed());
    compile_ready(ready, Some((file, env, false)))
}

/// The units of the main program, one thunk each, compiled lazily: unit
/// `i` is compiled only after unit `i - 1` ran, as before the cache.
pub fn program_units(file: &Path, env: &str) -> Result<Vec<Ready>, String> {
    Ok(match fetch(file, env, false)? {
        Ready::Code((units, src)) => units.into_iter().map(|u| Ready::Code((vec![u], src))).collect(),
        Ready::Cps(progs) => progs.into_iter().map(|p| Ready::Cps(vec![p])).collect(),
    })
}

/// Compile or install one unit of the main program. Compiled units are
/// collected in `w` and stored once the last one is compiled.
pub fn program_unit(r: Ready, w: &mut Option<crate::code::cache::Writer>, opts: crate::passes::Options) -> Result<Value, String> {
    match r {
        Ready::Code((mut u, src)) => crate::code::cache::instantiate(u.pop().ok_or("empty unit")?, src),
        Ready::Cps(mut p) => {
            let p = p.pop().ok_or("empty unit")?;
            Ok(super::run::install(super::run::compile_unit(p, opts, w.as_mut())?, opts))
        }
    }
}

pub fn store_program(file: &Path, env: &str, w: crate::code::cache::Writer) {
    store_code(file, env, false, w)
}

pub fn code_cache_enabled() -> bool {
    code_cache_on()
}

/// Compile runtime/kernel.scm (top-level names resolve in the root module).
pub fn compile_kernel(file: &Path) -> Result<Value, String> {
    use std::sync::atomic::Ordering::Relaxed;
    let ready = parsed(file, "guile", true)?;
    crate::passes::toplevel::KERNEL_MODE.store(true, Relaxed);
    let r = compile_ready(ready, Some((file, "guile", true)));
    crate::passes::toplevel::KERNEL_MODE.store(false, Relaxed);
    r
}

static HOME_CANON: std::sync::LazyLock<PathBuf> =
    std::sync::LazyLock::new(|| std::fs::canonicalize(format!("{}/runtime", home())).unwrap_or_default());

/// The arguments `path env live?` of `%rvm-compile-file`: the path and the
/// environment as the cache names it.
fn to_compile(who: &str, a: &[Value]) -> Result<(String, String), Error> {
    let path = o::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type(who, 1, "string", a[0]))?;
    let path = copy_of(&path);
    let env = o::string_or_symbol(a[1]).unwrap_or_else(|| "guile-user".into());
    let env = if a[2] != FALSE && !library_file(Path::new(&path)) { format!("live {}", env) } else { env };
    let env = env_now(Path::new(&path), env);
    Ok((path, env))
}

/// `env` as the cache names it for `file` with the program's load path. An
/// exporter that this thread starts from here on searches there.
fn env_now(file: &Path, env: String) -> String {
    let now = |name| globals().lookup(name).map(string_list).unwrap_or_default();
    let path_now = now("%load-path");
    let env = env_on_path(file, env, &path_now);
    let added = |now: Vec<String>, start: Vec<String>| now.into_iter().filter(|d| !start.contains(d)).collect();
    PROGRAM_LOAD_PATH.set(added(path_now, default_load_path()));
    PROGRAM_COMPILED_PATH.set(added(now("%load-compiled-path"), default_compiled_path()));
    env
}

/// The error of a file that does not compile goes to Scheme as a value, which
/// `%rvm-raise-written` raises.
fn or_compile_error(who: &str, r: Result<Value, String>) -> Result<Value, Error> {
    match r {
        Err(e) if e.starts_with(COMPILE_ERROR) => Ok(o::string(&e[COMPILE_ERROR.len()..])),
        r => r.map_err(|e| Error::misc(Some(who), "~A", vec![o::string(&e)])),
    }
}

fn file_names(keys: &[Key]) -> Value {
    o::list(&keys.iter().map(|(f, _)| o::string(&f.to_string_lossy())).collect::<Vec<_>>())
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
    // The exporter's own files are loaded: stop adding to its program
    // manifest (the compiler's file list), so the modules the exported
    // file imports are not taken for parts of the compiler. Returns
    // whether the manifest was still being written (a cold cache).
    prim!(b, "%rvm-end-program-manifest", 0, 0, 0, |_c, _a| {
        let mut g = PROGRAM_LOADS.lock().unwrap();
        Ok(match g.as_mut() {
            Some(p) if !p.frozen => {
                p.frozen = true;
                o::TRUE
            }
            _ => FALSE,
        })
    });
    // (%rvm-no-code? path env live?): whether the file is to be evaluated
    // from source, because `%rvm-compile-file` has no compiled form of it
    // and is not to make one. In a bundle; and in an exporter, for the
    // files of the program: the ones that it found by reading are compiled
    // ahead (export.scm, `export-imports!`), and an exporter started for
    // each of the others would start more, hundreds for modules that import
    // each other. A file of the library is compiled there, unless an
    // exporter up the process chain is compiling it.
    prim!(b, "%rvm-no-code?", 3, 3, 0, |_c, a| {
        if let Some(code) = &layout().code {
            let path = o::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type("%rvm-no-code?", 1, "string", a[0]))?;
            return Ok(Value::bool(bundled_code(code, Path::new(&path)).is_none()));
        }
        let Ok(chain) = std::env::var("RVM_EXPORT_CHAIN") else { return Ok(o::FALSE) };
        let (path, env) = to_compile("%rvm-no-code?", a)?;
        let Ok((canon, st)) = stamp(Path::new(&path), &env) else { return Ok(o::FALSE) };
        // Not while a file the evaluator is made of is being compiled
        // (a stale cache): evaluating would need that file.
        const EVALUATOR: [&str; 3] = ["/ice-9/ports.scm", "/ice-9/eval.scm", "/rvm/memoize.scm"];
        let files: Vec<&str> = chain.split('\n').collect();
        Ok(Value::bool(
            (!library_file(&canon) || files.iter().any(|f| Path::new(f) == canon))
                && !files.iter().any(|f| EVALUATOR.iter().any(|e| f.ends_with(e)))
                && self_hosted()
                // (A restage re-exports files whose compiled form exists.)
                && !has_code(Path::new(&path), &env, &st),
        ))
    });
    // (%rvm-live-file path) => (ABSOLUTE-PATH SECONDS NANOSECONDS), the
    // file and its modification time, or #f for a file of the library.
    prim!(b, "%rvm-live-file", 1, 1, crate::runtime::ALLOCATES | READS_STATE, |_c, a| {
        use std::os::unix::fs::MetadataExt;
        let path = o::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type("%rvm-live-file", 1, "string", a[0]))?;
        let Ok(path) = std::fs::canonicalize(&path) else { return Ok(o::FALSE) };
        match std::fs::metadata(&path) {
            Ok(m) if !library_file(&path) => Ok(o::list(&[
                o::string(&path.to_string_lossy()),
                Value::fix(m.mtime()),
                Value::fix(m.mtime_nsec()),
            ])),
            _ => Ok(o::FALSE),
        }
    });
    // (%rvm-compile-file path env live?) => the thunk: the code of the file,
    // or one that has the evaluator run a file that does not compile
    // (export.scm, `evaluated-text`). ENV is the starting module's
    // name as a string ("guile" or "guile-user"). LIVE? compiles a file of
    // the program so that its functions can be replaced and keep their
    // arguments (export.scm); the library is always compiled for speed.
    prim!(b, "%rvm-compile-file", 3, 3, 0, |_c, a| {
        let (path, env) = to_compile("%rvm-compile-file", a)?;
        compile_file(Path::new(&path), &env).map_err(|e| Error::misc(Some("primitive-load"), "~A", vec![o::string(&e)]))
    });
    // (%rvm-compiles? path env live?): #t, or the written `(KEY . ARGS)` of
    // the error that the compiler gave.
    prim!(b, "%rvm-compiles?", 3, 3, 0, |_c, a| {
        let (path, env) = to_compile("%rvm-compiles?", a)?;
        or_compile_error("compile", exported(Path::new(&path), &env).and_then(|t| code_of_file(&t)).map(|_| o::TRUE))
    });
    // (%rvm-ship-file path env live? out): what a library ships of PATH, to
    // the file OUT. #t, or an error as `%rvm-compiles?` gives it.
    prim!(b, "%rvm-ship-file", 4, 4, 0, |_c, a| {
        let (path, env) = to_compile("%rvm-ship-file", a)?;
        let out = o::string_or_symbol(a[3]).ok_or_else(|| Error::wrong_type("%rvm-ship-file", 4, "string", a[3]))?;
        or_compile_error("compile", ship(Path::new(&path), &env, Path::new(&out)).map(|_| o::TRUE))
    });
    // (%rvm-write-bundle out program entry first later data) => warnings.
    // ENTRY is a file or #f, FIRST and LATER lists of files, DATA a list of
    // files and their names in turn (bundle.rs, `Contents`).
    prim!(b, "%rvm-write-bundle", 6, 6, 0, |_c, a| {
        let files = |v| string_list(v).into_iter().map(PathBuf::from).collect::<Vec<_>>();
        let what = super::bundle::Contents {
            program: o::string_to_rust(a[1]).into(),
            entry: o::is_string(a[2]).then(|| o::string_to_rust(a[2]).into()),
            first: files(a[3]),
            later: files(a[4]),
            data: string_list(a[5]).chunks(2).map(|c| (c[0].clone().into(), c[1].clone())).collect(),
        };
        let r = super::bundle::write(&what, Path::new(&o::string_to_rust(a[0])));
        or_compile_error("bundle", r.map(|w| o::list(&w.iter().map(|w| o::string(w)).collect::<Vec<_>>())))
    });
    // The files that the start of tera loads, and those that a compiler does.
    prim!(b, "%rvm-boot-files", 0, 0, 0, |_c, _a| Ok(file_names(&compiler_manifests().0)));
    prim!(b, "%rvm-compiler-files", 0, 0, 0, |_c, _a| Ok(file_names(&compiler_manifests().1)));
    crate::object::register_literal_ctor("here", here);
    // (%rvm-export-begin path env live?) => what `%rvm-export-store` needs
    // once the file that `%rvm-compile-file` would take from the cache
    // under these arguments is exported; #f if it is there already, or if
    // it cannot be put there (the exporter exports a file's imports ahead:
    // export.scm, `export-imports!`).
    prim!(b, "%rvm-export-begin", 3, 3, 0, |_c, a| {
        let (path, env) = to_compile("%rvm-export-begin", a)?;
        let Ok((_, st)) = stamp(Path::new(&path), &env) else { return Ok(FALSE) };
        Ok(if has_code(Path::new(&path), &env, &st) || !compiler_ready() { FALSE } else { o::string(&st.line()) })
    });
    // (%rvm-export-store path env live? begun text): TEXT is the export.
    prim!(b, "%rvm-export-store", 5, 5, 0, |_c, a| {
        let (path, env) = to_compile("%rvm-export-store", a)?;
        if let Ok((_, st)) = stamp(Path::new(&path), &env) {
            store_export(&st, &o::string_to_rust(a[3]), &o::string_to_rust(a[4]));
        }
        Ok(o::UNSPECIFIED)
    });
    // (%rvm-end-stress): the schedule ends here. The report of an uncaught
    // error (kernel.scm, `%rvm-print-error`) is runtime code run after the
    // program, whose events the schedule is about: like boot, it has none.
    prim!(b, "%rvm-end-stress", 0, 0, 0, |_c, _a| {
        super::schedule::program_runs(false);
        Ok(o::UNSPECIFIED)
    });
    // (%rvm-module-file? path): the file's first form is define-module,
    // library or define-library (or the file cannot be read here).
    prim!(b, "%rvm-module-file?", 1, 1, 0, |_c, a| {
        let Some(path) = o::string_or_symbol(a[0]).map(|p| copy_of(&p)) else { return Ok(o::TRUE) };
        use std::io::Read;
        // The start of the file most often has all of the form.
        const START: u64 = 8 << 10;
        let form = |limit: u64| {
            let mut text = Vec::with_capacity(START as usize);
            std::fs::File::open(&path).and_then(|f| f.take(limit).read_to_end(&mut text)).map_err(|e| e.to_string())?;
            crate::ir::sexp::Reader::new(std::str::from_utf8(&text).map_err(|e| e.to_string())?).read()
        };
        let first = match form(START) {
            Ok(Some(f)) => Ok(Some(f)),
            _ => form(u64::MAX),
        };
        Ok(Value::bool(match first {
            Ok(Some(crate::ir::sexp::Sexp::List(items, _))) => {
                matches!(items.first().and_then(|x| x.sym()), Some("define-module" | "library" | "define-library"))
            }
            Ok(_) => false,
            Err(_) => true,
        }))
    });
    // (%rvm-one-module-file? path): at most one top-level define-module
    // (counted at the start of a line). Guile's compiler resolves the
    // names of a file with more in the wrong module (docs/guile-bugs.md,
    // G20), so such a file is evaluated.
    prim!(b, "%rvm-one-module-file?", 1, 1, 0, |_c, a| {
        let Some(path) = o::string_or_symbol(a[0]) else { return Ok(o::TRUE) };
        let Ok(text) = std::fs::read(readable_again(Path::new(&path))) else { return Ok(o::TRUE) };
        let text = String::from_utf8_lossy(&text);
        Ok(Value::bool(text.lines().filter(|l| l.starts_with("(define-module")).count() <= 1))
    });
    define_value("%code-header", o::string(&CODE_HEADER));
    // The thunk of compiled code, from a bytevector and from a file.
    prim!(b, "%load-code", 2, 2, 0, |_c, a| {
        let who = o::string_to_rust(a[0]);
        let bv = crate::runtime::bytevectors::bv_arg(a[1], &who, 1)?;
        // A copy: compiling allocates, and other threads can write to it.
        thunk_of_code(&who, &crate::runtime::bytevectors::bytes(bv).to_vec())
    });
    prim!(b, "%load-code-file", 2, 2, 0, |_c, a| {
        let who = o::string_to_rust(a[0]);
        if !o::is_string(a[1]) {
            return Err(Error::wrong_type(&who, 1, "string", a[1]));
        }
        let code = std::fs::read(o::string_to_rust(a[1])).map_err(|e| crate::runtime::system::sys_error(&who, e, vec![a[1]]))?;
        thunk_of_code(&who, &code)
    });
    // Variables of libguile/load.c and friends.
    use crate::runtime::define_value;
    let strs = |v: &[String]| o::list(&v.iter().map(|s| o::string(s)).collect::<Vec<_>>());
    define_value("%load-path", strs(&default_load_path()));
    define_value("%load-extensions", strs(&[".scm".into(), "".into()]));
    define_value("%load-compiled-path", strs(&default_compiled_path()));
    define_value("%load-compiled-extensions", strs(&[".go".into()]));
    define_value("%load-hook", FALSE);
    define_value("%load-should-auto-compile", FALSE);
    // Guile object files never load here: boot-9's `load` is to take no
    // .go file in the fallback directory below as fresh.
    define_value("%fresh-auto-compile", o::TRUE);
    // Where `compile-file` writes when given no output file (Guile's
    // FALLBACK_DIR, under this cache).
    let machine = if cfg!(target_endian = "little") { "LE" } else { "BE" };
    let fallback = cache_dir().join("ccache").join(format!("3.0-{machine}-{}-4.8", std::mem::size_of::<usize>()));
    define_value("%compile-fallback-path", o::string(&fallback.to_string_lossy()));
    let features = [
        "record", "defmacro", "debug-extensions", "values", "array-for-each", "array", "sort",
        "socket", "net-db", "ITIMER_VIRTUAL", "ITIMER_PROF",
        "regex", "popen", "fork", "EIDs", "posix", "readlink-port", "chdir-port", "inexact",
        "complex", "random", "i/o-extensions", "i18n", "current-time", "delay", "networking", "threads",
        "char-ready?", "system",
    ];
    define_value("*features*", o::list(&features.iter().map(|f| o::intern(f)).collect::<Vec<_>>()));
    define_value("most-positive-fixnum", Value::fix(o::FIX_MAX));
    define_value("most-negative-fixnum", Value::fix(o::FIX_MIN));
    let l = layout();
    let data = l.guile_data.clone();
    let dirs: [(&'static str, String); 5] = [
        ("%package-data-dir", data.clone()),
        ("%library-dir", format!("{}/3.0", data)),
        ("%site-dir", format!("{}/site/3.0", l.site_base)),
        ("%global-site-dir", format!("{}/site", l.site_base)),
        ("%site-ccache-dir", site_ccache_dir()),
    ];
    for (name, d) in dirs {
        DIRS.lock().unwrap().push((name, d));
    }
    // libguile/libpath.h's build information (the keys Guile defines).
    let prefix = &l.prefix;
    let datadir = std::path::Path::new(&data).parent().map(|p| p.display().to_string()).unwrap_or_default();
    let pkglibdir = l.pkglibdir.clone();
    let libdir = std::path::Path::new(&pkglibdir).parent().map(|p| p.display().to_string()).unwrap_or_default();
    let info: Vec<(&str, String)> = vec![
        ("guileversion", "3.0.12".into()),
        ("libguileinterface", "9:0:8".into()),
        ("buildstamp", "rvm".into()),
        // `tera --version` and `--help` name the packager (ice-9 command-line).
        ("packager", "Teramim".into()),
        ("packager-version", env!("CARGO_PKG_VERSION").into()),
        ("packager-bug-address", "https://github.com/ruliana/Teramim/issues".into()),
        ("CFLAGS", "".into()),
        ("LIBS", "".into()),
        ("extensiondir", format!("{}/3.0/extensions", pkglibdir)),
        ("pkgincludedir", format!("{}/include/guile", prefix)),
        ("pkglibdir", pkglibdir.clone()),
        ("pkgdatadir", data.clone()),
        ("includedir", format!("{}/include", prefix)),
        ("mandir", format!("{}/man", datadir)),
        ("infodir", format!("{}/info", datadir)),
        ("ccachedir", format!("{}/3.0/ccache", pkglibdir)),
        ("libdir", libdir.clone()),
        ("localstatedir", "/var".into()),
        ("sharedstatedir", format!("{}/com", prefix)),
        ("sysconfdir", "/etc".into()),
        ("datadir", datadir.clone()),
        ("libexecdir", libdir.clone()),
        ("sbindir", format!("{}/sbin", prefix)),
        ("bindir", format!("{}/bin", prefix)),
        ("exec_prefix", prefix.clone()),
        ("prefix", prefix.clone()),
        ("top_srcdir", std::env::var("RVM_GUILE_SRCDIR").unwrap_or_else(|_| "/usr/src/guile".into())),
        ("srcdir", std::env::var("RVM_GUILE_SRCDIR").map(|d| format!("{}/libguile", d)).unwrap_or_else(|_| "/usr/src/guile/libguile".into())),
    ];
    define_value(
        "%guile-build-info",
        o::list(&info.iter().map(|(k, v)| o::cons(o::intern(k), o::string(v))).collect::<Vec<_>>()),
    );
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
