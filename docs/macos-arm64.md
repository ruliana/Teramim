# macOS arm64: what breaks, why, and the fixes

Status 2026-12-16: tera does not build on macOS arm64. Nothing here is
built yet; this is the map to pick from.

## How this was measured

One CI run on a GitHub `macos-15` runner (Apple Silicon, stable Rust,
libunistring from Homebrew), `cargo build --release` on main at
`2abe87e`: run 49693169606 on branch `claude/project-thread-pnxn5c`
(temporary workflow, deleted after). Result: **129 compile errors in 8
files**, all in the `rvm` crate. Every dependency (Cranelift, mimalloc,
dashu, rustyline, flate2) builds. (M12's note said 63; today's main
gives 129.)

What this run cannot show: link errors and run-time failures, because
compilation stops first. The "Run-time problems" section comes from
reading the code, not from running it. A second CI round after the
compile fixes gives the real list.

## Compile errors, grouped by cause

| # | Cause | Errors | Files |
|---|-------|-------:|-------|
| C1 | Hard-coded table of glibc/Linux C constants | 77 | posix.rs, sockets.rs |
| C2 | Fibers' event loop is epoll (Linux only) | 22 | epoll.rs |
| C3 | Linux-only system calls | 18 | posix.rs, asyncs.rs, sockets.rs, i18n.rs, heap/tree.rs |
| C4 | Integer widths differ (glibc vs Darwin signatures) | 6 | posix.rs |
| C5 | `errno` read through glibc's `__errno_location` | 4 | asyncs.rs, posix.rs, foreign.rs |
| C6 | glibc struct layouts assumed | 2 | regex.rs, sockets.rs |

### C1. Constant tables (77)

`CVARS` in posix.rs (and the socket table in sockets.rs) lists names
from the libc crate: errno values (`EADV`, `EBADE`, ...), `O_PATH`,
`O_TMPFILE`, `O_DIRECT`, `LC_PAPER`, `RLIMIT_NICE`, `SIGPWR`,
`SIGSTKFLT`, `SOCK_CLOEXEC`, `SOCK_NONBLOCK`, `TCP_CORK`, `SO_PRIORITY`,
`AT_EMPTY_PATH`, `POLLRDHUP`, ... Darwin does not have them.

Guile's rule is "a constant is defined if the system headers define
it" (configure plus `#ifdef`). Guile on a Mac has no `O_PATH` either.

- **A. Build-time probe (take).** build.rs writes a C file with one
  `#ifdef NAME` line per name, compiles it with the system C compiler,
  and emits the table. Each platform gets exactly its own constants and
  values, as Guile does. One list of names, no per-OS lists. Cost: about
  60 lines in build.rs; needs a C compiler, which the build already
  needs for mimalloc.
- B. Per-OS name lists with `cfg`. Two lists to keep in step by hand.
  Rejected: the special case stays special.

### C2. epoll (22)

epoll.rs implements Fibers' C extension (`init_fibers_epoll`) on
`epoll_*`. macOS has kqueue. Upstream Fibers uses libevent on
non-Linux systems.

- **A. One native events backend on the `polling` crate (take).**
  Implement Fibers' `events-impl` interface (create, add!, wake!, run)
  once in Rust over `polling` (epoll on Linux, kqueue on macOS/BSD,
  used by smol/async-io). Deletes epoll.rs; one Rust file, one Scheme
  file for every platform. Cost: one dependency; the claim "the
  unmodified Fibers library runs" holds only if the `init_fibers_epoll`
  names are kept as a thin layer over the same backend.
- B. Add kqueue.rs plus a kqueue `events-impl`. Two backends to test
  and keep in step.
- C. `poll(2)` everywhere. No dependency, but O(n) per wait: a server
  with many idle connections gets slower on Linux too.

### C3. Linux-only system calls (18)

| Call | Errors | Fix (one path for every platform unless said) |
|------|-------:|-----|
| `sched_getaffinity`/`setaffinity`, `cpu_set_t`, `CPU_*` | 10 | Guile defines `getaffinity`/`setaffinity` only where the system has them, and Fibers' affinity.scm already handles their absence. Register them only where they exist: the one `cfg`, justified because callers see it (`defined?`), exactly as in Guile. |
| `pipe2` | 2 | `pipe` + `fcntl`. Loses atomic close-on-exec on Linux; low risk because `posix_spawn` already closes every fd the child should not keep. |
| `nl_langinfo_l` | 2 | Exists on macOS; the libc crate does not bind it. Declare it ourselves. No branch. |
| `accept4` | 1 | `accept` + `fcntl` for the flags, as for `pipe2`. |
| `sendfile` | 1 | Darwin's has another signature and only sends to sockets. Read/write loop everywhere, which is Guile's own code when there is no Linux `sendfile`. Loses zero-copy for large files on Linux. |
| `pthread_getcpuclockid` | 1 | Fiber preemption ticks on the thread's CPU time. macOS has no per-thread CPU clock readable from another thread (only Mach `thread_info`). **Take:** tick on wall time only while the thread runs Scheme; the VM already marks blocking and native sections. No OS clock at all. Needs the Fibers test-suite to confirm fairness is unchanged. Alternative: Mach `thread_info` under `cfg`. |
| `MAP_FIXED_NOREPLACE` | 1 | Drop the flag, pass the address as a hint, keep the existing assert that the kernel gave that address. Linux and macOS both honour a free hint. |

### C4. Integer widths (6)

`getpriority`/`setpriority` take `i32` on Darwin (`u32` on glibc),
`sethostname`/`setgroups` take an `int` length, glibc's
`__rlimit_resource_t` does not exist. Fix: cast with `as _` and let the
signature decide. No branch.

### C5. errno (4)

`__errno_location` is glibc's; Darwin's is `__error`. Reading errno is
already portable (`io::Error::last_os_error()`); only setting it (the
signal handler restores it, `readdir` clears it) needs the pointer.
Fix: one `errno_ptr()` function, the only `cfg` of this kind, used by
the four sites. (The `errno` crate does the same with a dependency.)

### C6. glibc struct layouts (2)

- regex.rs reads `re_nsub` through a copy of glibc's `regex_t`; Darwin's
  `regex_t` is smaller (`re_nsub` at offset 8, not 48), so the size
  assert fails at compile time. Fix: the field offset in one place,
  with a compile-time check against `size_of::<libc::regex_t>()`. The
  libc crate hides the field on both systems, so there is no portable
  path short of a C shim.
- sockets.rs reads the address family as the first 2 bytes of a
  `sockaddr`. BSD `sockaddr`s start with a 1-byte length, then a 1-byte
  family. Line 120 writes `AF_UNIX` the same way. Fix: read and write
  the `ss_family`/`sun_family` fields instead of byte offsets: correct
  on both, no branch.

## Run-time problems (from reading the code; not run yet)

| # | Problem | Effect on macOS | Fix |
|---|---------|-----------------|-----|
| R1 | Outbound FFI (`pointer->procedure`) calls every C function as `fn(u64, ...)` with all registers filled. Apple's arm64 ABI puts **all variadic arguments on the stack**. | Any foreign call with 2+ arguments gets garbage. Compiles fine, fails silently. | **Take:** a Cranelift stub per signature, built with the host calling convention, like `procedure->pointer` callbacks already are (foreign.rs `trampoline`). Deletes the `call!` macro and the x86/arm `cfg`s; Cranelift knows Apple's stack-argument packing. Alternative: libffi (what Guile uses; also handles all-float and >16-byte structs that tera refuses on AArch64 today), at the cost of a C dependency and a slower call. |
| R2 | `posix_spawn` closes inherited fds by listing `/proc/self/fd`. | No `/proc`: the listing fails silently, children inherit every fd. | List `/dev/fd`, which exists on both. |
| R3 | `%host-type` is built as `ARCH-VENDOR-linux-gnu`. | Wrong host type. | Use the build's target triple (`TARGET` in build.rs). |
| R4 | JIT memory: cranelift-jit maps RW, then `mprotect` to RX, page-rounded, with an icache flush; tera never patches code. | Works for normal (non-hardened) binaries on Apple Silicon. A notarized, hardened-runtime binary needs the `allow-unsigned-executable-memory` entitlement (or `MAP_JIT` + `pthread_jit_write_protect_np`). | Nothing for local builds. Decide only if tera is ever shipped notarized. |
| R5 | 16 KiB pages. | No 4 KiB assumption found in the heap, fibers or JIT. Only `RVM_JIT_TIMES` multiplies `/proc/self/statm` by 4 KiB (and `/proc` is absent). | `getrusage` or drop the RSS figure. |
| R6 | The heap reserves 256 GiB at a fixed 64 GiB address. | Should fit macOS's 47-bit address space above the shared cache; unverified. | Check in the first run. |
| R7 | Fiber stacks are released with `MADV_DONTNEED`. | macOS keeps the pages counted until pressure: higher RSS, not wrong. | `MADV_FREE` on both, or accept. |
| R8 | Platform libraries: regex (Apple's), iconv (Apple's libiconv, separate library), locale names, `strerror` texts; libunistring needs Homebrew. | Guile on a Mac shows the same differences, but `tests/guile-suite/reference.txt` was recorded with Linux Guile. | macOS needs its own known-differences file in the suite ratchet. Likely link errors: build.rs finds `/opt/homebrew/lib/libunistring.dylib` but emits `-l unistring` without a search path, which Apple's linker does not search by default (fix: emit `rustc-link-search` for the directory it found, every platform); iconv may need `-liconv`. The next CI round shows both. |

## Order, if picked

1. One PR for C1-C6 (compile), plus R2, R3 and the FFI stub (R1), and a
   `macos-15` entry in the CI `platform` matrix (the repository is
   public, so macOS runners cost nothing).
2. Then whatever the first macOS run of the test-suite shows (links,
   R6, R8), with a macOS known-differences file.

Branches this adds: two `cfg`s (affinity registration, errno pointer)
and one offset (regex). Everything else becomes one path for every
platform.
