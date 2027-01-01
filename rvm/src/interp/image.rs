//! Bootstrap images (M7, docs/final-push.md): rvm without stock Guile.
//!
//! An image holds the exported CPS of every file rvm's compiler is made
//! of (the boot files and the modules `export/export.scm` loads) and of
//! the library's modules (what `export/libraries.scm` loads), and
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
//! `update` makes the image of this tree from one of an earlier tree, and
//! exports only what the change between them reaches.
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
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

struct Entry {
    kind: String,
    env: String,
    path: String,
    data: Vec<u8>,
}

impl Entry {
    /// Whether this is the CPS of a file, not a source.
    fn compiled(&self) -> bool {
        matches!(self.kind.as_str(), "cps" | "prog" | "mod" | "exp")
    }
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
    let n = entries.iter().filter(|e| e.compiled()).count();
    let tmp = path.with_extension("tmp");
    let f = std::fs::File::create(&tmp).map_err(|e| format!("{}: {}", tmp.display(), e))?;
    // mtime 0 and no file name in the header: equal inputs give equal bytes.
    let mut gz = flate2::GzBuilder::new().mtime(0).write(f, flate2::Compression::best());
    gz.write_all(&raw).map_err(|e| e.to_string())?;
    gz.finish().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    eprintln!("{}: {} compiled files, {} sources", path.display(), n, entries.len() - n);
    Ok(())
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
    let libraries = PathBuf::from(format!("{}/export/libraries.scm", home()));
    let mut mods = load::program_files(&libraries);
    if mods.is_empty() {
        return Err("run export/libraries.scm once (tools/bootstrap.sh does)".into());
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
    write_image(out, &cached_entries()?)
}

/// The entries of an image from the current code cache.
fn cached_entries() -> Result<Vec<Entry>, String> {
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
    all.extend(cps);
    Ok(all)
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
            _ if e.compiled() => e.path.clone(),
            _ => continue,
        };
        let file = untag(&of);
        if matches!(e.kind.as_str(), "src" | "home") {
            if std::fs::read(&file).is_ok_and(|have| have == e.data) {
                same.insert(of);
            }
            continue;
        }
        if same.contains(&of) {
            let body = std::str::from_utf8(&e.data).map_err(|e| e.to_string())?;
            load::install_cps(&file, &e.env, body)?;
            installed += 1;
        } else {
            skipped += 1;
        }
        // Skipped or not, the compiler needs it, if it is still there.
        let Ok(canon) = std::fs::canonicalize(&file) else { continue };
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
    let tmp = OwnCache::new()?;
    install(input, "")?;
    let mut entries = read_image(input)?.collect::<Result<Vec<_>, _>>()?;
    export_again(&tmp.0, &mut entries, |_| true)?;
    write_image(out, &entries)
}

/// `tera --image update BASE OUT`: the image of this tree, from the image
/// of an earlier one. The files that changed are exported, by the compiler
/// this tree has with them (`RVM_STAGE0` exports those it cannot start
/// without), then the files that import one whose code changed, until no
/// code changes. With a compiler that changed, every file is.
fn update(base: &Path, out: &Path) -> Result<(), String> {
    let tmp = OwnCache::new()?;
    install(base, "")?;
    let loaded = std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .arg(Path::new(home()).join("export/libraries.scm"))
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if !loaded.success() {
        return Err("the library does not load".into());
    }
    let mut entries = cached_entries()?;
    let old: HashMap<String, Vec<u8>> = read_image(base)?
        .filter_map(|e| e.ok().filter(|e| e.kind == "home").map(|e| (e.path, e.data)))
        .collect();
    let of_tree = |e: &&Entry| e.kind == "home";
    let mut changed: HashSet<String> = entries
        .iter()
        .filter(of_tree)
        .filter(|e| old.get(&e.path) != Some(&e.data))
        .map(|e| format!("home:{}", e.path))
        .collect();
    // (A module of ours that is gone uncovers Guile's.)
    let here: HashSet<&str> = entries.iter().filter(of_tree).map(|e| e.path.as_str()).collect();
    changed.extend(old.keys().filter(|p| !here.contains(p.as_str())).map(|p| format!("home:{}", p)));
    let compiler = load::PASSES.iter().chain(&["export/export.scm"]).any(|f| changed.contains(&format!("home:{}", f)));
    let mut reached: HashSet<String> = importers(&entries, &changed);
    reached.extend(changed);
    let concerned = reached.clone();
    let mut all = compiler;
    while all || !reached.is_empty() {
        changed = export_again(&tmp.0, &mut entries, |e| all || reached.contains(&e.path))?;
        changed.retain(|f| concerned.contains(f));
        reached = importers(&entries, &changed);
        all = false;
    }
    write_image(out, &entries)
}

/// The files that import one of `files`, directly or not: whose text names
/// its module, `(web client)`, or its file, `"web/client`.
fn importers(entries: &[Entry], files: &HashSet<String>) -> HashSet<String> {
    let texts: Vec<(String, String)> = entries
        .iter()
        .filter_map(|e| {
            let tag = match e.kind.as_str() {
                "src" => "guile",
                "home" => "home",
                _ => return None,
            };
            let text = String::from_utf8_lossy(&e.data);
            Some((format!("{}:{}", tag, e.path), text.split_whitespace().collect::<Vec<_>>().join(" ")))
        })
        .collect();
    let named = |file: &str| -> Option<[String; 2]> {
        let dirs = ["home:runtime/lib/", "home:runtime/modules/", "guile:3.0/"];
        let name = dirs.iter().find_map(|d| file.strip_prefix(d))?.strip_suffix(".scm")?;
        Some([format!("({})", name.replace('/', " ")), format!("\"{}", name)])
    };
    let mut found = HashSet::new();
    let mut names: Vec<_> = files.iter().filter_map(|f| named(f)).collect();
    while let Some(name) = names.pop() {
        for (file, text) in &texts {
            if !found.contains(file) && name.iter().any(|n| text.contains(n.as_str())) {
                found.insert(file.clone());
                names.extend(named(file));
            }
        }
    }
    found
}

/// A code cache for this process and its children, removed at the end.
struct OwnCache(PathBuf);

impl OwnCache {
    fn new() -> Result<OwnCache, String> {
        let tmp = std::env::temp_dir().join(format!("rvm-restage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        // SAFETY: `rvm --image` runs before any other thread starts.
        unsafe { std::env::set_var("RVM_CACHE", &tmp) };
        Ok(OwnCache(tmp))
    }
}

impl Drop for OwnCache {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Export the compiled files among `entries` that `wanted` names again,
/// with the compiler in the cache `tmp`, and put them there once all are
/// done. Returns those whose code is another now.
fn export_again(tmp: &Path, entries: &mut [Entry], wanted: impl Fn(&Entry) -> bool + Sync) -> Result<HashSet<String>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Each entry is re-exported by its own child process; run them on
    // all cores.
    let jobs = std::env::var("RVM_IMAGE_JOBS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
    let work = crate::sync::Mutex::new(entries.iter_mut().filter(|e| e.compiled() && wanted(e)));
    let done = crate::sync::Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1) {
            sc.spawn(|| loop {
                let Some(e) = work.lock().unwrap().next() else { break };
                let new = export_entry(&exe, tmp, e);
                done.lock().unwrap().push((e, new));
            });
        }
    });
    let mut changed = HashSet::new();
    for (e, new) in done.into_inner().unwrap() {
        let new = new?;
        if e.data != new.as_bytes() {
            load::install_cps(&untag(&e.path), &e.env, &new)?;
            e.data = new.into_bytes();
            changed.insert(e.path.clone());
        }
    }
    Ok(changed)
}

/// The CPS that `exe` exports for the file of `e`.
fn export_entry(exe: &Path, tmp: &Path, e: &Entry) -> Result<String, String> {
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
    Ok(match text.strip_prefix("; rvm-deps") {
        Some(r) => r.split_once('\n').map(|x| x.1).unwrap_or("").to_string(),
        None => text,
    })
}

/// `rvm --image build|install|restage|update|unpack ...`.
pub fn command(args: &[String]) -> i32 {
    let r = match args {
        [c, out] if c == "build" => build(Path::new(out)),
        [c, img] if c == "install" => install(Path::new(img), ""),
        [c, i, o] if c == "restage" => restage(Path::new(i), Path::new(o)),
        [c, b, o] if c == "update" => update(Path::new(b), Path::new(o)),
        [c, i, p] if c == "unpack" => unpack(Path::new(i), Path::new(p)),
        _ => Err("usage: tera --image build OUT | install IMAGE | restage IN OUT | update BASE OUT | unpack IMAGE PREFIX".into()),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tera --image: {}", e);
            1
        }
    }
}
