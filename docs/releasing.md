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
3. When CI and that run are green, start the release, either way:
   - On GitHub: Actions, workflow "Release", "Run workflow" on branch main
     ([direct link](https://github.com/ruliana/teramim/actions/workflows/release.yml)).
     When main has moved on since, give the tested commit in `commit`.
     The Release creates the tag `vVERSION` on that commit.
   - From a clone: tag the commit and push the tag:

         git tag v1.0.0 COMMIT && git push origin v1.0.0

4. The Release appears a minute or two later, at
   https://github.com/ruliana/teramim/releases.

To see whether a commit is ready: `tools/tested.sh COMMIT`.

A pushed tag `vVERSION-SUFFIX` (`v1.1.0-rc1`) makes a prerelease. A tag
that does not match the version fails, and so does a version that already
has a Release. A failed run publishes nothing: fix the cause and start
again (a pushed tag must be deleted first: `git push origin :v1.0.0`).
When CI or the nightly run failed on the commit, the fix is a new commit
on main, and that one needs both.

## Platform notes

- Linux builds come from Ubuntu 24.04. They need glibc 2.35 or later
  (the 2.39 symbols Rust's standard library uses are weak), and
  `libunistring.so.5` and `libcrypt.so.1`.
- The macOS build links libunistring statically and needs macOS 15
  (Homebrew's `libunistring.a` targets it). It is signed ad hoc with the
  hardened runtime and the JIT entitlement (`tools/codesign-macos.sh`),
  not notarized: notarizing needs a Developer ID (`CODESIGN_IDENTITY`)
  and is not set up.
- `libgnutls` (`libgnutls.so.30`, `libgnutls.30.dylib`) is needed only by
  programs that use `https` or `(gnutls)`: the module opens it when it
  loads (`runtime/lib/gnutls.scm`). It is not in the archives.
- CI keeps the archives of a commit on main for 30 days, which is how
  long it can be released, and those of a pull request for one day.
