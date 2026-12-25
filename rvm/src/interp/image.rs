//! Bootstrap images (M7, docs/final-push.md): rvm without stock Guile.
//!
//! An image holds the exported CPS of every file rvm's compiler is made
//! of (the boot files and the modules `export/export.scm` loads) and of
//! the library's modules (what `tools/libraries.scm` loads), and
//! the Scheme sources of Guile's modules (`module/` of the pinned
//! release), gzip-compressed. Installing it fills the code cache, so the
//! compiler loads without exporting anything. An installed tera
//! (`Layout`) carries its image and installs it by itself when its cache
//! lacks the compiler; `unpack` gives the packager Guile's sources.
//!
//! Stages: stage 0 is built from a cache that stock Guile exported
//! (`RVM_EXPORTER=guile`); `restage` re-exports every file of an image
//! with rvm itself, running the compiler the image holds. Stage 1 =
//! restage(stage 0), stage 2 = restage(stage 1); a sound self-hosted
//! compiler gives byte-identical stages 1 and 2 (tools/bootstrap.sh).
//!
//! Format, before compression: the line `rvm-image 1`, then entries,
//! each a header line `KIND\tENV\tPATH\tLENGTH` and LENGTH bytes. KIND is
//! `src` (a Guile module source; PATH relative to the Guile data
//! directory), `home` (a source of this repository; PATH relative to it),
//! then `cps` (exported CPS of PATH, `guile:` or `home:` prefixed, started in
//! module ENV; boot files first, in manifest order), `prog` (likewise,
//! a file of the exporter's manifest), `mod` (likewise, another module of
//! the library) or `exp` (`export/export.scm`, the
//! exporter's program).

use super::load::{self, home};
use std::collections::HashSet;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

struct Entry {
    kind: String,
    env: String,
    path: String,
    data: Vec<u8>,
}

/// The entries of an image, one at a time: a whole image is 300 MB.
struct Entries {
    path: String,
    from: std::io::BufReader<flate2::read::GzDecoder<std::fs::File>>,
}

fn read_image(path: &Path) -> Result<Entries, String> {
    let name = path.display().to_string();
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {}", name, e))?;
    let mut entries = Entries { path: name, from: std::io::BufReader::new(flate2::read::GzDecoder::new(f)) };
    if entries.line()?.as_deref() != Some("rvm-image 1") {
        return Err(format!("{}: not an rvm image", entries.path));
    }
    Ok(entries)
}

impl Entries {
    /// The next line, without its end; None at the end of the image.
    fn line(&mut self) -> Result<Option<String>, String> {
        let mut line = Vec::new();
        self.from.read_until(b'\n', &mut line).map_err(|e| format!("{}: {}", self.path, e))?;
        match line.pop() {
            None => Ok(None),
            Some(b'\n') => String::from_utf8(line).map(Some).map_err(|e| format!("{}: {}", self.path, e)),
            Some(_) => Err(format!("{}: truncated image", self.path)),
        }
    }

    fn entry(&mut self) -> Result<Option<Entry>, String> {
        let Some(head) = self.line()? else { return Ok(None) };
        let bad = || format!("{}: bad image entry: {}", self.path, head);
        let [kind, env, path, len] = head.split('\t').collect::<Vec<_>>()[..] else { return Err(bad()) };
        let len: u64 = len.parse().map_err(|_| bad())?;
        let mut data = Vec::new();
        self.from.by_ref().take(len).read_to_end(&mut data).map_err(|e| format!("{}: {}", self.path, e))?;
        if data.len() as u64 != len {
            return Err(format!("{}: truncated image", self.path));
        }
        Ok(Some(Entry { kind: kind.into(), env: env.into(), path: path.into(), data }))
    }
}

impl Iterator for Entries {
    type Item = Result<Entry, String>;
    fn next(&mut self) -> Option<Self::Item> {
        self.entry().transpose()
    }
}

fn write_image(path: &Path, entries: &[Entry]) -> Result<(), String> {
    let mut raw = b"rvm-image 1\n".to_vec();
    for e in entries {
        raw.extend_from_slice(format!("{}\t{}\t{}\t{}\n", e.kind, e.env, e.path, e.data.len()).as_bytes());
        raw.extend_from_slice(&e.data);
    }
    let tmp = path.with_extension("tmp");
    let f = std::fs::File::create(&tmp).map_err(|e| format!("{}: {}", tmp.display(), e))?;
    // mtime 0 and no file name in the header: equal inputs give equal bytes.
    let mut gz = flate2::GzBuilder::new().mtime(0).write(f, flate2::Compression::best());
    gz.write_all(&raw).map_err(|e| e.to_string())?;
    gz.finish().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// `guile:REL` or `home:REL` for a source file, if it is in one of them.
pub fn tag(file: &Path) -> Option<String> {
    let data = PathBuf::from(load::guile_data());
    let data = std::fs::canonicalize(&data).unwrap_or(data);
    let home = std::fs::canonicalize(home()).unwrap_or_else(|_| PathBuf::from(home()));
    if let Ok(r) = file.strip_prefix(&data) {
        return Some(format!("guile:{}", r.display()));
    }
    if let Ok(r) = file.strip_prefix(&home) {
        return Some(format!("home:{}", r.display()));
    }
    None
}

fn untag(t: &str) -> PathBuf {
    if let Some(r) = t.strip_prefix("guile:") {
        PathBuf::from(load::guile_data()).join(r)
    } else if let Some(r) = t.strip_prefix("home:") {
        PathBuf::from(home()).join(r)
    } else {
        PathBuf::from(t)
    }
}

/// Every file under `dir` (Guile's modules include files that are not
/// `.scm`: sxml/sxml-match.ss, language/elisp/boot.el).
fn files_under(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files_under(&p, base, out);
        } else if let Ok(r) = p.strip_prefix(base) {
            out.push((r.display().to_string(), p.clone()));
        }
    }
}

/// The compiler's files and the library's: (kind, env, file), boot first.
fn compiled_files() -> Result<Vec<(&'static str, String, PathBuf)>, String> {
    let (boot, prog) = load::compiler_manifests();
    if boot.is_empty() || prog.is_empty() {
        return Err("the cache has no compiler manifests: run export/export.scm on rvm once \
                    (tools/bootstrap.sh does)"
            .into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut v = Vec::new();
    let libraries = PathBuf::from(format!("{}/tools/libraries.scm", home()));
    let mut mods = load::program_files(&libraries);
    if mods.is_empty() {
        return Err("run tools/libraries.scm once (tools/bootstrap.sh does)".into());
    }
    let libraries = std::fs::canonicalize(libraries).map_err(|e| e.to_string())?;
    mods.retain(|(f, _)| *f != libraries);
    for (kind, list) in [("cps", boot), ("prog", prog), ("mod", mods)] {
        for (f, env) in list {
            if seen.insert((f.clone(), env.clone())) {
                v.push((kind, env, f));
            }
        }
    }
    Ok(v)
}

/// Sources an image carries: all of Guile's modules, and the files of
/// this repository whose CPS it holds.
fn source_entries(cps: &[Entry]) -> Result<Vec<Entry>, String> {
    let data = PathBuf::from(load::guile_data());
    let mut files = Vec::new();
    files_under(&data.join("3.0"), &data, &mut files);
    if files.is_empty() {
        return Err(format!("no Guile sources under {}", data.display()));
    }
    files.sort();
    let mut out = Vec::new();
    for (rel, p) in files {
        out.push(Entry { kind: "src".into(), env: "-".into(), path: rel, data: std::fs::read(&p).map_err(|e| e.to_string())? });
    }
    let homes: std::collections::BTreeSet<&str> = cps.iter().filter_map(|e| e.path.strip_prefix("home:")).collect();
    for rel in homes {
        out.push(Entry {
            kind: "home".into(),
            env: "-".into(),
            path: rel.into(),
            data: std::fs::read(Path::new(home()).join(rel)).map_err(|e| e.to_string())?,
        });
    }
    Ok(out)
}

/// `rvm --image build OUT`: an image from the current code cache.
fn build(out: &Path) -> Result<(), String> {
    let mut cps = Vec::new();
    for (kind, env, f) in compiled_files()? {
        let body = load::cached_cps_body(&f, &env)
            .ok_or_else(|| format!("{} is not in the code cache (env {})", f.display(), env))?;
        let path = tag(&f).ok_or_else(|| format!("{}: neither a Guile nor an rvm file", f.display()))?;
        cps.push(Entry { kind: kind.into(), env, path, data: body.into_bytes() });
    }
    // The exporter's own program: an exporter process compiles it first.
    let exp = std::fs::canonicalize(Path::new(home()).join("export/export.scm")).map_err(|e| e.to_string())?;
    let body = load::cached_cps_body(&exp, "guile-user")
        .ok_or("export/export.scm is not in the code cache (run it on rvm once)")?;
    cps.push(Entry { kind: "exp".into(), env: "guile-user".into(), path: tag(&exp).unwrap(), data: body.into_bytes() });
    let mut all = source_entries(&cps)?;
    // Guile's procedure documentation, read by (ice-9 documentation).
    if let Ok(data) = std::fs::read(format!("{}/3.0/guile-procedures.txt", load::layout().pkglibdir)) {
        all.push(Entry { kind: "lib".into(), env: String::new(), path: "3.0/guile-procedures.txt".into(), data });
    }
    let n = cps.len();
    all.extend(cps);
    write_image(out, &all)?;
    eprintln!("{}: {} compiled files, {} sources", out.display(), n, all.len() - n);
    Ok(())
}

/// `tera --image unpack IMAGE PREFIX`: the files of Guile an install
/// under PREFIX needs (its modules and its procedure documentation),
/// where `Layout` looks for them. The packager's step (tools/install.sh).
fn unpack(image: &Path, prefix: &Path) -> Result<(), String> {
    for e in read_image(image)? {
        let e = e?;
        let p = match e.kind.as_str() {
            "src" => prefix.join("share/tera/guile").join(&e.path),
            "lib" => prefix.join("lib/tera/guile").join(&e.path),
            _ => continue,
        };
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, &e.data).map_err(|x| format!("{}: {}", p.display(), x))?;
    }
    Ok(())
}

/// Install an image into the current code cache: the compiler then
/// loads without exporting anything. An entry is taken only when the
/// source on disk is the one the image was made from. `note` goes into
/// the message, after the directory.
pub fn install(image: &Path, note: &str) -> Result<(), String> {
    let (mut boot, mut prog, mut installed, mut skipped) = (Vec::new(), Vec::new(), 0, 0);
    // The image's CPS is valid only for the source it was made from. The
    // sources come first: those that are the same on disk.
    let mut same = HashSet::new();
    for e in read_image(image)? {
        let e = e?;
        let of = match e.kind.as_str() {
            "src" => format!("guile:{}", e.path),
            "home" => format!("home:{}", e.path),
            "cps" | "prog" | "mod" | "exp" => e.path.clone(),
            _ => continue,
        };
        let file = untag(&of);
        if matches!(e.kind.as_str(), "src" | "home") {
            if std::fs::read(&file).is_ok_and(|have| have == e.data) {
                same.insert(of);
            }
            continue;
        }
        if !same.contains(&of) {
            skipped += 1;
            continue;
        }
        let body = std::str::from_utf8(&e.data).map_err(|e| e.to_string())?;
        load::install_cps(&file, &e.env, body)?;
        installed += 1;
        let canon = std::fs::canonicalize(&file).unwrap_or(file);
        match e.kind.as_str() {
            "cps" => boot.push((canon, e.env.clone())),
            "prog" => prog.push((canon, e.env.clone())),
            _ => {}
        }
    }
    load::write_compiler_manifests(&boot, &prog)?;
    eprintln!(
        "installed {} compiled files into {}{}{}",
        installed,
        load::cache_dir().display(),
        note,
        if skipped > 0 { format!(" ({} skipped: sources differ)", skipped) } else { String::new() },
    );
    Ok(())
}

/// `rvm --image restage IN OUT`: re-export every compiled file of IN
/// with rvm, running the compiler IN holds.
fn restage(input: &Path, out: &Path) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("rvm-restage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    // SAFETY: `rvm --image` runs before any other thread starts.
    unsafe { std::env::set_var("RVM_CACHE", &tmp) };
    install(input, "")?;
    let entries = read_image(input)?.collect::<Result<Vec<_>, _>>()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Each entry is re-exported by its own child process; run them on
    // all cores. Order in the output follows the input.
    let jobs = std::env::var("RVM_IMAGE_JOBS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
    let n = entries.len();
    let slots: Vec<std::sync::Mutex<Option<Result<Entry, String>>>> = (0..n).map(|_| std::sync::Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let entries = std::sync::Mutex::new(entries.into_iter().map(Some).collect::<Vec<_>>());
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let e = entries.lock().unwrap()[i].take().unwrap();
                *slots[i].lock().unwrap() = Some(restage_entry(&exe, &tmp, e));
            });
        }
    });
    let mut outv = Vec::with_capacity(n);
    for s in slots {
        outv.push(s.into_inner().unwrap().unwrap()?);
    }
    let _ = std::fs::remove_dir_all(&tmp);
    write_image(out, &outv)?;
    eprintln!("{}: restaged", out.display());
    Ok(())
}

fn restage_entry(exe: &Path, tmp: &Path, e: Entry) -> Result<Entry, String> {
    if !matches!(e.kind.as_str(), "cps" | "prog" | "mod" | "exp") {
        return Ok(e);
    }
    let file = untag(&e.path);
    let o = std::process::Command::new(exe)
        .env("RVM_CACHE", tmp)
        .env("RVM_EXPORTER", "rvm")
        .env("RVM_EXPORT_CHILD", "1")
        .env("RVM_EXPORT_CHAIN", std::fs::canonicalize(&file).unwrap_or(file.clone()))
        .arg(format!("{}/export/export.scm", home()))
        .arg("--env")
        .arg(&e.env)
        .arg(&file)
        .output()
        .map_err(|x| x.to_string())?;
    if !o.status.success() {
        return Err(format!("export of {} failed:\n{}", file.display(), String::from_utf8_lossy(&o.stderr)));
    }
    let text = String::from_utf8(o.stdout).map_err(|x| x.to_string())?;
    let body = match text.strip_prefix("; rvm-deps") {
        Some(r) => r.split_once('\n').map(|x| x.1).unwrap_or("").to_string(),
        None => text,
    };
    Ok(Entry { kind: e.kind, env: e.env, path: e.path, data: body.into_bytes() })
}

/// `rvm --image build|install|restage ...`.
pub fn command(args: &[String]) -> i32 {
    let r = match args {
        [c, out] if c == "build" => build(Path::new(out)),
        [c, img] if c == "install" => install(Path::new(img), ""),
        [c, i, o] if c == "restage" => restage(Path::new(i), Path::new(o)),
        [c, i, p] if c == "unpack" => unpack(Path::new(i), Path::new(p)),
        _ => Err("usage: tera --image build OUT | install IMAGE | restage IN OUT | unpack IMAGE PREFIX".into()),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tera --image: {}", e);
            1
        }
    }
}
