# Releasing Teramim

A version tag publishes a GitHub Release. The tag runs all of CI
(`.github/workflows/ci.yml`). When every job passes and the last
completed run of workflow "Nightly" on main passed, job `release`
publishes:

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
2. Start the release, either way:
   - On GitHub: Actions, workflow "CI", "Run workflow" on branch main
     ([direct link](https://github.com/ruliana/teramim/actions/workflows/ci.yml)).
     The Release creates the tag `vVERSION` on that commit.
   - From a clone: tag main and push the tag:

         git checkout main && git pull
         git tag v1.0.0 && git push origin v1.0.0

3. The Release appears when the run finishes (about an hour), at
   https://github.com/ruliana/teramim/releases.

A pushed tag `vVERSION-SUFFIX` (`v1.1.0-rc1`) makes a prerelease. A tag
that does not match the version fails job `release`, and so does a
version that already has a Release. A failed run publishes nothing:
re-run its failed jobs, or fix the cause and start again (a pushed tag
must be deleted first: `git push origin :v1.0.0`). When the nightly run is
what failed: fix it on main, start "Nightly" by hand on main (its input
sets the seconds per job), then re-run job `release`.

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
- Archives that CI builds on pull requests are kept for one day; only a
  tag publishes them.
