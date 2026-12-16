# macOS arm64

Status 2026-12-16: tera builds and runs on macOS arm64 (macos-15 runner,
CI job `macos`). Linux x86-64 and AArch64 are unchanged.

## What was measured

| | Result |
|---|---|
| Build, `main` before the port | 129 compile errors in 8 files, then 3 link errors |
| Build now | green, no `cfg` for any constant list |
| Differential tests (`tests/install-check.sh`, 105 programs) | 101 pass; 4 skipped (below) |
| Guile test files `posix filesys socket ports strings numbers` | 29513 of 29533 reference lines match (99.93%); the 20 others: 13 excluded object-layout lines on every platform, 7 Linux-only tests |
| Full Guile suite ratchet | not run on macOS: the reference and the known differences are Linux's |

The 7 Linux-only lines: `getaffinity`/`setaffinity` (Guile defines them
only where the system has `sched_getaffinity`, as here), `ls /proc/self/fd`,
`readlink` of a port (reads `/proc`), glibc's `crypt` salt error and glibc's
`mkdtemp` message.

`tests/diff/skip-darwin.txt` lists the 4 differential tests skipped on
macOS because the C library answers differently (locale data, `regcomp`
error texts, `iconv` transliteration, the last digit of `ctan`).

## What was wrong, and the fix for each cause

| Cause | Fix |
|---|---|
| A table of glibc constants (77 errors; and hard-coded glibc values for `nl_langinfo` items, which compiled but answered wrongly) | `build.rs` writes a C program with one `#ifdef` per name (`rvm/cvars.txt`, `rvm/langinfo.txt`), runs it, and generates the tables. Guile's rule, one list for every platform. |
| epoll (22) | `runtime/epoll.rs` keeps the epoll interface the Fibers library expects; on macOS a kqueue backend sits behind it. Not the `polling` crate: the library's interface is epoll's (a descriptor, flags, a bytevector of events), and `polling` hides the descriptor. |
| Linux-only calls (`pipe2`, `accept4`, per-thread CPU clock, `errno`, `h_errno`, `nl_langinfo_l`) | `runtime/sys.rs`: one function each, the system's own where it exists, the fallback where not (`pipe` and `fcntl`; Mach `thread_info` for the CPU clock). |
| `sendfile`, `O_PATH`, `clog10` | A read/write loop everywhere; `fstatat`; the formula everywhere. |
| Integer widths, `RLIMIT_*` names | `as _`; the names come from the probe. |
| glibc struct layouts (`regex_t`, `sockaddr` family byte) | `re_nsub` offset per system (one constant); the family is read through `libc::sockaddr`. |
| Variadic calls in the FFI (broken on Apple: variadic arguments go on the stack) | On AArch64 the foreign function is called through a plain C function type with every register argument; only x86-64 keeps the variadic type (it needs `%al`). No call stubs. |
| `posix_spawn` failed on closing a descriptor that was not open | Close only descriptors for which `fcntl(F_GETFD)` succeeds. |
| Heap reserve at a 64 GiB hint: macOS answers with another address | The range starts at 1 TiB (`heap/tree.rs`). |
| `fork`: the child unlocked the JIT lock, which named the parent's waiting threads; macOS traps in libdispatch when waking a thread that does not exist | The child starts the JIT and ticker locks and condition variables over (`jit::Paused::child`). Linux woke nothing there. |
| `libunistring` is in Homebrew's directory, which Apple's linker does not search | `build.rs` emits the search path. |

## What is left

- A macOS ratchet needs its own reference and known-differences files:
  a full suite run on a macOS runner, then `triage.py`.
- The JIT writes code with `mprotect` (W^X by remapping), which is fine for
  an unsigned local build. A notarized, hardened-runtime binary needs the
  `allow-unsigned-executable-memory` entitlement or `MAP_JIT` with
  `pthread_jit_write_protect_np`. Not done.
- The release archive on macOS links Homebrew's `libunistring` dynamically
  (`make dist` does not bundle it).
- Struct arguments larger than 16 bytes and all-float structs in the FFI
  are refused on AArch64 (as before), Apple included.
- Apple stack arguments beyond the eight registers are packed by size, not
  in 8-byte slots: a foreign call with more than eight integer arguments
  whose stack arguments are narrower than 8 bytes gets them wrong.
- Heap range at 1 TiB needs a 41-bit address space: fine on 48-bit Linux,
  not on kernels with 39 bits.
