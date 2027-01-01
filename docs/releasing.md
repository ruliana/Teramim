# Releasing Teramim

A release publishes files that already exist: those that CI built and
tested on main, for one commit. Workflow "Release"
(`.github/workflows/release.yml`) builds nothing. It first asks
`tools/tested.sh` whether CI and a "Nightly" run passed on that same
commit, stops within a minute if not, and then publishes:

- `tera-VERSION-TARGET.tar.gz` for `x86_64-unknown-linux-gnu`,
  `aarch64-unknown-linux-gnu` and `aarch64-apple-darwin`, the archives
  that jobs `fresh-machine`, `platform` and `macos` unpacked and tested
  (an installed tree under `tera-VERSION-TARGET/`)
- `tera.rvi`, the bootstrap image, for `make install IMAGE=tera.rvi`
  on a machine without Guile
- `teramim-vscode.vsix`, the VS Code extension (`editors/vscode`), which
  job `vscode` tested
- `SHA256SUMS`

## Cut a release

1. Set `version` in `rvm/Cargo.toml` (and the `rvm` entry of
   `rvm/Cargo.lock`) and merge to main. `tera --version` prints it.
2. Start "Nightly" on main
   ([direct link](https://github.com/ruliana/teramim/actions/workflows/nightly.yml)).
   Its input sets the seconds per job. Not needed when a scheduled run
   passed on this commit.
   It also races main against the last release. What is slower or larger is
   in the issue "Slower or larger than the last release", and does not hold
   up a release.
   Meanwhile run Guix's tests on the archive that CI built (too long for CI:
   Guix compiles for an hour with Guile, and half an hour with tera, which
   needs 16 GB): `TERA=.../bin/tera LIMIT=3000 tests/corpus/run.py guix`.
3. When CI and that run are green, start the release, either way:
   - On GitHub: Actions, workflow "Release", "Run workflow" on branch main
     ([direct link](https://github.com/ruliana/teramim/actions/workflows/release.yml)).
     When main has moved on since, give the tested commit in `commit`.
     The Release creates the tag `vVERSION` on that commit.
   - From a clone: tag the commit and push the tag:

         git tag v1.0.0 COMMIT && git push origin v1.0.0

4. The Release appears a minute or two later, at
   https://github.com/ruliana/teramim/releases.

5. The Release starts workflow "Benchmarks", which takes about two hours:
   it measures the published Linux x86-64 archive against Guile, adds
   the results to the Release as `bench.json`, and publishes the site
   again. Every benchmark number on the site and the README's table come
   from that file (`site/build.py`); nobody edits them. When the run
   fails, or an output was wrong, the numbers stay those of the release
   before: start it again from
   [the workflow's page](https://github.com/ruliana/teramim/actions/workflows/bench.yml)
   with the tag.

To see whether a commit is ready: `tools/tested.sh COMMIT`.

A pushed tag `vVERSION-SUFFIX` (`v1.1.0-rc1`) makes a prerelease. A tag
that does not match the version fails, and so does a version that already
has a Release. A failed run publishes nothing: fix the cause and start
again (a pushed tag must be deleted first: `git push origin :v1.0.0`).
When CI or the nightly run failed on the commit, the fix is a new commit
on main, and that one needs both.

## Compiled code

Libraries ship what `tera-guild compile -o` writes, and a release runs the
code of every earlier one of the same format (`CODE_FORMAT` in
`rvm/src/interp/load.rs`). `tests/shipped.sh` runs code of the first
release that had the format (`tests/shipped/format-N`) and compares what
code may name with `tests/shipped/names.txt`.

Add one to `CODE_FORMAT` when older code would not run, or would run
wrong:

- an operation or a primitive of `names.txt` is removed, or means
  something else or takes other arguments (one more optional argument is
  no reason: change the line);
- the text of the CPS changes so that the older one is not read, or read
  as something else;
- a macro or a small procedure of a module of Teramim's or Guile's, copied
  into the code that uses it, relies on something that changes: the fields
  of a record, a private name;
- the compiler made wrong code, and the fix must reach libraries that are
  already compiled.

Libraries are then compiled from source until they ship new files. With
the change, replace `tests/shipped/format-N` by the next: compile its `src`
again, with `tera-guild compile -L src -o compiled src/old/*.scm`. Never do
that without the change: the old files are the test.

## Platform notes

- Linux builds come from Ubuntu 24.04. They need glibc 2.35 or later and
  no other library: libunistring and libcrypt are in the binary, and
  `rvm/c/glibc.c` has what they and Rust's library would ask of a newer
  glibc. `install-check.sh` fails when the binary names a later version, and
  CI runs bundles on Ubuntu 22.04 and Debian 12.
- The macOS build links libunistring statically and needs macOS 15
  (Homebrew's `libunistring.a` targets it). It is signed ad hoc with the
  hardened runtime and the JIT entitlement (`tools/codesign-macos.sh`),
  not notarized: notarizing needs a Developer ID (`CODESIGN_IDENTITY`)
  and is not set up.
- CI keeps the archives of a commit on main for 30 days, which is how
  long it can be released, and those of a pull request for one day.
