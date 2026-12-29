//! Bundles (`tera bundle`, docs/manual.md): a program as one file that runs
//! on a machine without Teramim. The file is a shell script with a
//! compressed archive behind it: a tree like an installed one, with the
//! files of the runtime and of the library that the program uses, its own
//! modules in the site directory, and `share/tera/code`, the compiled code
//! of each (load.rs, `Layout::code`). The script unpacks the tree once, in
//! the user's cache directory, and runs its `bin/tera`.
//!
//! Which modules those are, (teramim bundle) finds out.

use super::load;
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The program's own files, by the tree's prefix: its site directory.
const SITE: &str = "share/guile/site/3.0";

/// What to put into a bundle.
pub struct Contents {
    pub program: PathBuf,
    /// A file of one form to run after the program (`-e`).
    pub entry: Option<PathBuf>,
    /// The modules that loading the program loads, and the ones it may load
    /// later.
    pub first: Vec<PathBuf>,
    pub later: Vec<PathBuf>,
    /// Files the program reads, with their names next to it.
    pub data: Vec<(PathBuf, String)>,
}

/// The files of a tree: name below the prefix, content, executable or not.
#[derive(Default)]
struct Tree(BTreeMap<String, (Vec<u8>, bool)>);

impl Tree {
    fn add(&mut self, name: String, content: Vec<u8>) -> Result<(), String> {
        match self.0.get(&name) {
            Some((had, _)) if *had != content => {
                Err(format!("two different files would be {} in the bundle", name.strip_prefix(SITE).unwrap_or(&name)))
            }
            _ => {
                self.0.insert(name, (content, false));
                Ok(())
            }
        }
    }

    /// The tree as a tar archive, below the directory `top`.
    fn tar(&self, top: &str) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for (name, (content, executable)) in &self.0 {
            let name = format!("{top}/{name}");
            // A name past 100 bytes is cut at a `/` into two fields.
            let cut = if name.len() <= 100 {
                Some(("", name.as_str()))
            } else {
                name.match_indices('/').map(|(i, _)| (&name[..i], &name[i + 1..])).find(|(a, b)| a.len() <= 155 && b.len() <= 100)
            };
            let (dir, base) = cut.ok_or_else(|| format!("the name is too long for a bundle: {name}"))?;
            let mut h = [0u8; 512];
            let mut put = |at: usize, text: &str| h[at..at + text.len()].copy_from_slice(text.as_bytes());
            put(0, base);
            put(100, if *executable { "0000755\0" } else { "0000644\0" });
            put(108, "0000000\0");
            put(116, "0000000\0");
            put(124, &format!("{:011o}\0", content.len()));
            put(136, "00000000000\0");
            put(148, "        ");
            put(156, "0");
            put(257, "ustar\x0000");
            put(345, dir);
            let sum: u32 = h.iter().map(|&b| b as u32).sum();
            h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            out.extend_from_slice(&h);
            out.extend_from_slice(content);
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.resize(out.len() + 1024, 0);
        Ok(out)
    }
}

/// The name of `file` below the prefix of the bundle: that of a file of
/// Teramim below its own prefix, the name on the load path of another.
fn name_in_bundle(file: &Path) -> Result<String, String> {
    if let Some(name) = load::library_name(file) {
        return Ok(name);
    }
    let name = load::load_path_name(file).ok_or_else(|| format!("{} is not in a directory of %load-path (-L)", file.display()))?;
    Ok(format!("{SITE}/{name}"))
}

/// Write the bundle to `out`. Returns warnings.
pub fn write(what: &Contents, out: &Path) -> Result<Vec<String>, String> {
    let read = |f: &Path| std::fs::read(f).map_err(|e| format!("{}: {}", f.display(), e));
    let mut tree = Tree::default();
    let mut warnings = Vec::new();
    // Adds a file and its code; returns its line in a list of files to load.
    let mut code = |tree: &mut Tree, file: &Path, env: &str, name: String| -> Result<String, String> {
        let (code, warning) = load::code_for_bundle(file, env, &name)?;
        warnings.extend(warning);
        tree.add(format!("{}/{name}", load::CODE), load::with_checksum(&code))?;
        let line = format!("{env}\t{name}\n");
        tree.add(name, read(file)?)?;
        Ok(line)
    };
    let mut boot = String::new();
    for (file, env) in load::compiler_manifests().0 {
        boot += &code(&mut tree, &file, &env, name_in_bundle(&file)?)?;
    }
    let base = what.program.file_name().ok_or("no program")?.to_string_lossy().into_owned();
    // (As a file that is loaded: the entry may use any definition.)
    let env = if what.entry.is_some() { "guile-user ()" } else { "guile-user" };
    let mut program = code(&mut tree, &what.program, env, format!("{SITE}/{base}"))?;
    if let Some(entry) = &what.entry {
        program += &code(&mut tree, entry, "guile-user", "share/tera/entry.scm".into())?;
    }
    for file in &what.first {
        program += &code(&mut tree, file, "guile", name_in_bundle(file)?)?;
    }
    for file in &what.later {
        code(&mut tree, file, "guile", name_in_bundle(file)?)?;
    }
    for (file, name) in &what.data {
        tree.add(format!("{SITE}/{name}"), read(file)?)?;
    }
    for (list, text) in [("boot", boot), ("program", program)] {
        tree.add(format!("{}/{list}", load::CODE), load::with_checksum(text.as_bytes()))?;
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    tree.0.insert("bin/tera".into(), (read(&exe)?, true));

    let name = out.file_name().ok_or("no name for the bundle")?.to_string_lossy();
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    // The directory it unpacks to is named after what is in it. (The code
    // comes from the rest, and has bytes that mean nothing.)
    let made_from = Tree(tree.0.iter().filter(|(n, _)| !n.starts_with(load::CODE)).map(|(n, f)| (n.clone(), f.clone())).collect());
    let dir = format!("{name}-{:016x}", load::checksum(&made_from.tar("")?));
    let tar = tree.tar(&dir)?;
    let mut gz = flate2::GzBuilder::new().mtime(0).write(launcher(&dir).into_bytes(), flate2::Compression::best());
    let bytes = gz.write_all(&tar).and_then(|_| gz.finish()).map_err(|e| e.to_string())?;
    let tmp = out.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|_| std::fs::rename(&tmp, out))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {}", out.display(), e)
        })?;
    Ok(warnings)
}

/// The script in front of the archive. Two that start at once both unpack,
/// and the first to finish gives the tree its name.
fn launcher(dir: &str) -> String {
    let script = |lines: usize| {
        format!(
            r#"#!/bin/sh
# A program with the parts of Teramim {version} it uses (LGPL 3 or later,
# https://github.com/ruliana/Teramim). It unpacks itself once.
name={dir}
own=${{XDG_CACHE_HOME:-${{HOME:-/nonexistent}}/.cache}}/tera-bundles
tmp=${{TMPDIR:-/tmp}}/tera-bundles-$(id -u)
for at in "$own" "$tmp"; do
  if [ "$at" = "$tmp" ]; then
    # Code runs from there: nobody else may have made the directory.
    (umask 077; mkdir "$at") 2>/dev/null
    [ -O "$at" ] && [ ! -L "$at" ] || continue
  fi
  if [ ! -x "$at/$name/bin/tera" ]; then
    mkdir -p "$at" 2>/dev/null
    new=$(mktemp -d "$at/.new.XXXXXX" 2>/dev/null) || continue
    if tail -n +{start} "$0" | gzip -dc | tar -xf - -C "$new"; then
      mv "$new/$name" "$at/" 2>/dev/null
    fi
    rm -rf "$new"
  fi
  [ -x "$at/$name/bin/tera" ] && exec "$at/$name/bin/tera" "$0" "$@"
done
echo "$0: cannot unpack into $own or $tmp" >&2
exit 71
"#,
            version = env!("CARGO_PKG_VERSION"),
            start = lines + 1,
        )
    };
    script(script(0).lines().count())
}
