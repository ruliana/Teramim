# Vendored regex

gnulib `lib/regex.c` and its helpers (commit 97f07f576bd18ea9f0d84617f184146d0fc3e835,
LGPL-2.1-or-later, the code of glibc's regex), built by `rvm/build.rs`
on every platform with `config.h`. Guile builds with the same code where
the C library's regex is not good enough; macOS's rejects patterns glibc
accepts (`(|x)`, empty alternatives), so tera brings its own.

`libc-config.h`, `cdefs.h`, `intprops*.h`, `attribute.h`, `gettext.h`,
`stdcountof.h`, `stdckdint.h`, `dynarray.h`, `malloc/`, `verify.h` are
gnulib's support files, unchanged. The only local files are `config.h`, `uchar.h`
and `tera_regex.c`.
