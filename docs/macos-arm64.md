# macOS arm64

Status 2026-12-16: tera works on macOS arm64 (macos-15 runner, CI job
`macos`). Linux x86-64 and AArch64 are unchanged and pass the same tests.

The job runs, on the installed tree: `tests/install-check.sh` (no library
outside the system, hardened runtime with the JIT entitlement, a user's
dylib loads, script/REPL/`-c`/site directory/moved tree), the whole
differential suite, and the whole Guile suite against the same reference
as Linux (`tests/guile-suite/check.sh`: ratchet, with
`known-differences.txt` and `known-differences-darwin.txt`).

## Results

| | Result |
|---|---|
| Differential tests | all pass, none skipped. Three have a macOS recording (`tests/diff/recorded-darwin/`) because Apple's C library gives another answer, each checked by hand (below) |
| Guile suite | 42735 of 42948 reference lines match (99.50%), the same bar as Linux's known differences plus the 15 lines in `known-differences-darwin.txt` |
| AArch64 FFI structs | `tests/diff/ffi-structs.scm`, same recording on x86-64, AArch64 Linux and macOS |

## What is genuinely different on macOS

`known-differences-darwin.txt` holds only lines the operating system
cannot or does not do:

- Abstract `AF_UNIX` addresses, `sched_getaffinity`/`sched_setaffinity` and
  `O_PATH` do not exist on macOS.
- Guile's own tests for glibc's `crypt` salt error and `ls /proc/self/fd`
  only run on Linux/glibc (they are `unresolved` elsewhere in Guile).
- Apple's `fr_FR` locale: collation is byte order (4 text-collation lines),
  and the ISO-8859-1 currency symbol is "Eu", not "EUR" (2 lines).

The three macOS recordings: `i18n` (Apple's C locale has an empty
`CRNCYSTR`; glibc has "-"), `i18n-locales` ("Eu"; Apple capitalizes French
weekday names), `numbers-corner` (Apple's `ctan` is more accurate in the
last digit).

## What was wrong, and the fix for each cause

| Cause | Fix |
|---|---|
| A table of glibc constants | `build.rs` writes a C program with one `#ifdef` per name (`rvm/cvars.txt`, `rvm/langinfo.txt`), runs it, and generates the tables. |
| epoll | `runtime/epoll.rs` keeps the epoll interface the Fibers library expects; on macOS a kqueue backend sits behind it. |
| Linux-only calls (`pipe2`, `accept4`, per-thread CPU clock, `errno`, `h_errno`, `nl_langinfo_l`) | `runtime/sys.rs`: one function each, the system's own where it exists. |
| Apple's `regcomp` is not glibc's (rejects `(|x)`, which Guile's Elisp lexer uses; other error texts) | Guile uses gnulib's regex on every platform; it is vendored in `rvm/c/regex` and built by `build.rs` with a `tera_` prefix. Same engine and answers on all systems. |
| Locale and codeset spellings (`fr_FR.iso88591`, `ISO-8859-1`) | `sys::locale_names` and `sys::codeset` map glibc's spellings to the system's. |
| `langinfo.h` lacks GROUPING, MON_*, INT_* ... | `sys::lconv_item` reads them from `localeconv` under `uselocale`. |
| `newlocale` with no base copies the global locale | `make-locale` always starts from "C". |
| Apple's `iconv` transliterates silently (an A with acute becomes `'A`) | `encode_with` accepts a conversion only if it reads back to the same character. |
| `mkdtemp` with no `X`s creates the directory; BSD `getsockopt` returns the option bit; `readlink` of a descriptor | `mkdtemp` needs six `X`s; flag options are normalized to 0/1; `F_GETPATH`. |
| `strftime` zone | `tm_zone` is set from the zone name, not through the environment. |
| macOS `poll` answers through kqueue: two entries for one descriptor replace each other | `select` makes one `pollfd` per descriptor (the REPL server's test puts the socket in the read and exceptional sets). |
| Variadic calls in the FFI (Apple: variadic arguments go on the stack) | On AArch64 the foreign function is called through a plain C function type. |
| FFI structs by value on AArch64 (HFA in float registers, up to 16 bytes in integer registers, larger by address, indirect result in x8, stack copies) | `Plan` in `runtime/foreign.rs`, for calls and for callbacks. |
| Apple packs narrow stack arguments by size | `stack_place` in `foreign.rs`. |
| `posix_spawn` closing a descriptor that was not open | Close only descriptors for which `fcntl(F_GETFD)` succeeds. |
| Heap reserve at a 64 GiB hint | The range starts at 1 TiB on macOS (`heap/tree.rs`). |
| `fork`: the child unlocked a lock with waiters of the parent; macOS traps in libdispatch | The child starts the JIT and ticker locks over (`jit::Paused::child`). |
| A dying thread's handler called `display-error`, which did not exist (all platforms) | Added; `tests/diff/display-error.scm`. |
| Notarized, hardened-runtime binaries refuse JIT memory and unknown dylibs | `tools/codesign-macos.sh` signs with the runtime flag and `tools/macos-entitlements.plist` (`allow-unsigned-executable-memory`, `disable-library-validation`); `make install` runs it. Checked in `install-check.sh`. |
| `libunistring` is Homebrew's and not on a user's machine | `build.rs` links `libunistring.a` into the binary by path (ld64 prefers a dylib). `install-check.sh` fails on any library outside `/usr/lib` and `/System`. |

## Limits

- The heap range starts at 1 TiB, so it needs an address space of more than 40 bits (macOS arm64 gives 47; some Linux kernels give 39).
- Notarization itself (an Apple Developer ID) is outside the repository:
  `CODESIGN_IDENTITY=... make install` signs with it.
- French collation needs a different implementation than `strcoll` (CoreFoundation or ICU) to match glibc.
