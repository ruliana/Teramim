# Teramim

## Rust VM for Guile CPS

An alternate Guile backend: stock Guile compiles Scheme to CPS, and a Rust VM
runs it. See [docs/architecture.md](docs/architecture.md) and
[docs/milestone-1.md](docs/milestone-1.md). Every change follows
[docs/principles.md](docs/principles.md): keep the codebase lean, and
make the special case the normal case.

    cd rvm && cargo build --release
    rvm/target/release/tera tests/diff/fib.scm
    tests/run-diff.sh      # differential tests against stock Guile
    RVM_OPT_LEVEL=2 tests/run-diff.sh   # same, at Guile -O2 (default is -O3)
    bench/run.sh           # speed vs Guile

The command is `tera` and takes `guile`'s options (`tera --help`);
`tools/tera-guild` has the `guild` commands that make sense here.

A build in the source tree needs Guile 3.0.9 installed: it borrows
Guile's modules, and stock Guile compiles the compiler the first time.

## Install

    make install PREFIX=$HOME/.local     # default /usr/local; DESTDIR is honoured
    make dist                            # build/tera-VERSION-TARGET.tar.gz

`make install` lays out `bin/tera`, `bin/tera-guild`, `share/tera`
(the runtime, Guile's modules, the bootstrap image) and the site
directory `share/guile/site/3.0`, which is Guile's own, so libraries
installed for Guile under the same prefix are found. Nothing named
`guile` or `guild` is installed. The installed tree needs no Guile and
can be moved; a release archive is that tree. The first run of a user
takes the compiler from the image (a few seconds); compiled code is
kept in `~/.cache/rvm`.

On a machine without Guile, build with an image from a release:
`make install IMAGE=tera.rvi`.

## License

Teramim is free software under the GNU Lesser General Public License,
version 3 or (at your option) any later version, the same terms as
Guile: see [COPYING.LESSER](COPYING.LESSER), which builds on the GNU
General Public License in [COPYING](COPYING). Copyright (C) 2026 Ronie
Uliana. Before 2026-12-08 the repository was MIT-licensed.

Files copied or adapted from Guile 3.0.9 keep their original copyright
notices. Guile's own test-suite (GPL) is downloaded by
`tests/guile-suite/fetch.sh` for testing only and is not part of the
repository or of any package.
