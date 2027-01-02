//! The few system facilities that differ between Linux and macOS and that
//! the libc crate does not bridge. Everything else in the runtime is
//! written once against POSIX; what is here has one reason each.

use libc::c_int;

/// The address of the calling thread's `errno` (glibc: `__errno_location`,
/// Darwin: `__error`).
pub fn errno_ptr() -> *mut c_int {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::__errno_location()
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::__error()
    }
}

/// The address of `h_errno` (glibc: a per-thread one behind
/// `__h_errno_location`; Darwin: the plain global).
pub fn h_errno_ptr() -> *mut c_int {
    #[cfg(target_os = "linux")]
    unsafe {
        unsafe extern "C" {
            fn __h_errno_location() -> *mut c_int;
        }
        __h_errno_location()
    }
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            static mut h_errno: c_int;
        }
        &raw mut h_errno
    }
}

/// A child of `posix_spawn` closes the descriptors above 2 that the actions
/// did not make. Darwin has a flag for that. It fails the spawn when it is
/// told to close one that is not open, as when another thread closed it in
/// between; glibc does not mind.
pub unsafe fn spawn_closes_rest(actions: &mut libc::posix_spawn_file_actions_t, attributes: &mut libc::posix_spawnattr_t) {
    #[cfg(target_os = "linux")]
    {
        let _ = attributes;
        for fd in std::fs::read_dir("/dev/fd").into_iter().flatten().filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()) {
            if fd > 2 {
                unsafe { libc::posix_spawn_file_actions_addclose(actions, fd) };
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = actions;
        unsafe { libc::posix_spawnattr_setflags(attributes, libc::POSIX_SPAWN_CLOEXEC_DEFAULT as _) };
    }
}

/// What a descriptor that poll(2) calls writable takes without a wait: a
/// pipe says so when it has room for this, a socket when it has for more.
pub const WRITTEN_AT_ONCE: usize = libc::PIPE_BUF;

/// Whether poll(2) says that a read of `fd` would not wait. On Darwin it
/// says nothing when the last writer of a named pipe is gone. (A pipe
/// without a name and a kqueue are S_IFIFO there too, with no links.)
pub fn polls(fd: c_int) -> bool {
    if cfg!(target_os = "linux") {
        return true;
    }
    // SAFETY: fstat(2) into a local.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::fstat(fd, &mut st) != 0 || st.st_mode & libc::S_IFMT != libc::S_IFIFO || st.st_nlink == 0 }
}

/// `pipe2(2)`; Darwin has no such call, so the flags are set after the
/// fact there (a window in which another thread's `fork` can inherit the
/// descriptors).
pub unsafe fn pipe2(fds: *mut c_int, flags: c_int) -> c_int {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::pipe2(fds, flags)
    }
    #[cfg(target_os = "macos")]
    unsafe {
        if libc::pipe(fds) != 0 {
            return -1;
        }
        for i in 0..2 {
            if set_flags(*fds.add(i), flags) != 0 {
                let e = *errno_ptr();
                libc::close(*fds);
                libc::close(*fds.add(1));
                *errno_ptr() = e;
                return -1;
            }
        }
        0
    }
}

/// `accept4(2)`: FLAGS are `SOCK_CLOEXEC | SOCK_NONBLOCK` where the system
/// has them (Darwin defines neither, so Scheme code passes 0 there).
pub unsafe fn accept4(fd: c_int, addr: *mut libc::sockaddr, len: *mut libc::socklen_t, flags: c_int) -> c_int {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::accept4(fd, addr, len, flags)
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let _ = flags;
        libc::accept(fd, addr, len)
    }
}

/// Close-on-exec and non-blocking (`O_CLOEXEC`, `O_NONBLOCK`) on `fd`.
#[cfg(target_os = "macos")]
unsafe fn set_flags(fd: c_int, flags: c_int) -> c_int {
    unsafe {
        if flags & libc::O_CLOEXEC != 0 && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            return -1;
        }
        if flags & libc::O_NONBLOCK != 0 {
            let f = libc::fcntl(fd, libc::F_GETFL);
            if f < 0 || libc::fcntl(fd, libc::F_SETFL, f | libc::O_NONBLOCK) != 0 {
                return -1;
            }
        }
        0
    }
}

unsafe extern "C" {
    /// In `langinfo.h` on both systems; the libc crate binds it for glibc only.
    pub fn nl_langinfo_l(item: libc::nl_item, loc: libc::locale_t) -> *mut libc::c_char;
}

/// A clock of one thread's processor time, readable from another thread
/// (the preemption ticker, asyncs.rs).
#[cfg(target_os = "linux")]
pub type ThreadClock = libc::clockid_t;
#[cfg(target_os = "macos")]
pub type ThreadClock = libc::mach_port_t;

/// A descriptor that is ready to read once child `pid` has ended; -1 where
/// the system has none (Darwin).
pub fn pidfd_open(pid: libc::pid_t) -> c_int {
    #[cfg(target_os = "linux")]
    // SAFETY: takes numbers; the descriptor is the caller's.
    return unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as c_int };
    #[cfg(target_os = "macos")]
    {
        let _ = pid;
        -1
    }
}

/// The calling thread's own clock.
pub fn thread_clock() -> ThreadClock {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut c = 0;
        libc::pthread_getcpuclockid(libc::pthread_self(), &mut c);
        c
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::mach_thread_self()
    }
}

/// Processor time in nanoseconds; None for a thread that is gone.
pub fn cpu_ns(clock: ThreadClock) -> Option<u64> {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        (libc::clock_gettime(clock, &mut ts) == 0).then(|| ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let mut info: libc::thread_basic_info = std::mem::zeroed();
        let mut n = libc::THREAD_BASIC_INFO_COUNT;
        let r = libc::thread_info(clock, libc::THREAD_BASIC_INFO as _, &mut info as *mut _ as *mut _, &mut n);
        let us = |t: libc::time_value_t| t.seconds as u64 * 1_000_000 + t.microseconds as u64;
        (r == 0).then(|| (us(info.user_time) + us(info.system_time)) * 1000)
    }
}

/// `readlinkat(fd, "")`: the target of the symbolic link a descriptor
/// stands for. Darwin cannot read a link through a descriptor, so the
/// descriptor's path (`F_GETPATH`) is read instead: a regular file's
/// gives EINVAL, as on Linux.
pub unsafe fn readlink_fd(fd: c_int, buf: *mut u8, len: usize) -> isize {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::readlinkat(fd, c"".as_ptr(), buf as *mut _, len)
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let mut path = [0 as libc::c_char; libc::PATH_MAX as usize];
        if libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr()) < 0 {
            return -1;
        }
        libc::readlink(path.as_ptr(), buf as *mut _, len)
    }
}

/// A codeset name as glibc spells it, which is how Guile and its callers
/// know it: Apple's `ISO8859-1` is `ISO-8859-1`, its `US-ASCII` glibc's
/// `ANSI_X3.4-1968`.
pub fn codeset(raw: &str) -> String {
    if let Some(n) = raw.strip_prefix("ISO8859-") {
        return format!("ISO-8859-{n}");
    }
    if raw == "US-ASCII" {
        return "ANSI_X3.4-1968".into();
    }
    raw.into()
}

/// The names the C library may know the locale `name` by: the name itself,
/// then, for `lang_TERRITORY.codeset`, the codeset in Apple's spelling
/// (glibc takes `fr_FR.utf8` and `fr_FR.iso88591`, Apple `fr_FR.UTF-8` and
/// `fr_FR.ISO8859-1`).
pub fn locale_names(name: &std::ffi::CStr) -> Vec<std::ffi::CString> {
    let mut names = vec![name.to_owned()];
    let s = name.to_string_lossy();
    if let Some((lang, rest)) = s.split_once('.') {
        let (cs, modifier) = rest.split_once('@').map_or((rest, ""), |(c, m)| (c, m));
        let key: String = cs.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        let apple = if key == "utf8" {
            Some("UTF-8".to_string())
        } else if let Some(n) = key.strip_prefix("iso8859") {
            (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| format!("ISO8859-{n}"))
        } else if key == "usascii" || key == "ascii" {
            Some("US-ASCII".to_string())
        } else {
            key.strip_prefix("koi8").filter(|n| matches!(*n, "r" | "u")).map(|n| format!("KOI8-{}", n.to_ascii_uppercase()))
        };
        if let Some(a) = apple {
            let full = if modifier.is_empty() { format!("{lang}.{a}") } else { format!("{lang}.{a}@{modifier}") };
            if let Ok(c) = std::ffi::CString::new(full) {
                if c.as_c_str() != name {
                    names.push(c);
                }
            }
        }
    }
    names
}

/// Apple's `langinfo.h` has no GROUPING, MON_GROUPING or monetary items,
/// which glibc answers through `nl_langinfo`: the data is in `localeconv`.
/// The bytes `nl_langinfo` would give for the item called `name` in the
/// locale `loc` (the global one for None); None where the system's
/// `nl_langinfo` has the item itself.
#[cfg(target_os = "macos")]
pub fn lconv_item(name: &str, loc: Option<libc::locale_t>) -> Option<Vec<u8>> {
    // SAFETY: localeconv's structure and strings are read before the
    // locale is put back; they belong to the locale.
    unsafe {
        let old = loc.map(|l| libc::uselocale(l));
        let lc = &*libc::localeconv();
        let s = |p: *const libc::c_char| std::ffi::CStr::from_ptr(p).to_bytes().to_vec();
        // A char field is a one-character string; zero is the empty one.
        let c = |v: libc::c_char| if v == 0 { Vec::new() } else { vec![v as u8] };
        let r = match name {
            "GROUPING" => Some(s(lc.grouping)),
            "MON_GROUPING" => Some(s(lc.mon_grouping)),
            "INT_CURR_SYMBOL" => Some(s(lc.int_curr_symbol)),
            "MON_DECIMAL_POINT" => Some(s(lc.mon_decimal_point)),
            "MON_THOUSANDS_SEP" => Some(s(lc.mon_thousands_sep)),
            "POSITIVE_SIGN" => Some(s(lc.positive_sign)),
            "NEGATIVE_SIGN" => Some(s(lc.negative_sign)),
            "INT_FRAC_DIGITS" => Some(c(lc.int_frac_digits)),
            "FRAC_DIGITS" => Some(c(lc.frac_digits)),
            "P_CS_PRECEDES" => Some(c(lc.p_cs_precedes)),
            "P_SEP_BY_SPACE" => Some(c(lc.p_sep_by_space)),
            "N_CS_PRECEDES" => Some(c(lc.n_cs_precedes)),
            "N_SEP_BY_SPACE" => Some(c(lc.n_sep_by_space)),
            "P_SIGN_POSN" => Some(c(lc.p_sign_posn)),
            "N_SIGN_POSN" => Some(c(lc.n_sign_posn)),
            "INT_P_CS_PRECEDES" => Some(c(lc.int_p_cs_precedes)),
            "INT_P_SEP_BY_SPACE" => Some(c(lc.int_p_sep_by_space)),
            "INT_N_CS_PRECEDES" => Some(c(lc.int_n_cs_precedes)),
            "INT_N_SEP_BY_SPACE" => Some(c(lc.int_n_sep_by_space)),
            "INT_P_SIGN_POSN" => Some(c(lc.int_p_sign_posn)),
            "INT_N_SIGN_POSN" => Some(c(lc.int_n_sign_posn)),
            _ => None,
        };
        if let Some(old) = old {
            libc::uselocale(old);
        }
        r
    }
}

#[cfg(not(target_os = "macos"))]
pub fn lconv_item(_name: &str, _loc: Option<libc::locale_t>) -> Option<Vec<u8>> {
    None
}

// ---------------------------------------------------------------- memory

/// Bytes of memory this process can have: the machine's, or the least
/// that the control groups it is in allow, and swap.
pub fn memory() -> usize {
    // SAFETY: sysconf has no conditions; -1 (unknown) counts as no limit.
    let (pages, page) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    let machine = if pages > 0 && page > 0 { pages as usize * page as usize } else { usize::MAX };
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    // Lines `ID:CONTROLLERS:PATH`; version 2 has no controllers. A path
    // that is not visible from inside a container is at the root there.
    let mut least = machine;
    for line in read("/proc/self/cgroup").lines() {
        let mut f = line.splitn(3, ':').skip(1);
        let (Some(controllers), Some(path)) = (f.next(), f.next()) else { continue };
        let (root, file) = match controllers {
            "" => ("/sys/fs/cgroup", "memory.max"),
            c if c.split(',').any(|c| c == "memory") => ("/sys/fs/cgroup/memory", "memory.limit_in_bytes"),
            _ => continue,
        };
        for dir in std::path::Path::new(path).ancestors() {
            let limit = read(&format!("{}{}/{}", root, dir.display(), file));
            least = least.min(limit.trim().parse().unwrap_or(usize::MAX));
        }
    }
    // macOS makes swap files as it needs them.
    let swap = if cfg!(target_os = "macos") {
        machine
    } else {
        let kb = |l: &str| l.strip_prefix("SwapTotal:")?.trim().strip_suffix(" kB")?.parse::<usize>().ok();
        read("/proc/meminfo").lines().find_map(kb).unwrap_or(0) << 10
    };
    least.saturating_add(swap)
}

/// Bytes of a thread's VM stack, and of its machine stack: 1 GiB, about 22
/// million calls. Less where a runaway recursion would take the memory
/// before it gets to its error (down to 256 MiB), or where the process has
/// a limit on its addresses (`ulimit -v`).
pub fn stack_bytes() -> usize {
    static BYTES: crate::sync::OnceLock<usize> = crate::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        // SAFETY: a plain query into a local.
        let addresses = unsafe {
            let mut r: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_AS, &mut r);
            r.rlim_cur as usize
        };
        (memory() / 8).clamp(256 << 20, 1 << 30).min(addresses / 16).next_multiple_of(1 << 16)
    })
}

/// Free the whole pages from `low` to `high` and drop their contents (on
/// macOS only `MADV_FREE` frees).
pub fn give_back(low: usize, high: usize) {
    const HOW: libc::c_int = if cfg!(target_os = "linux") { libc::MADV_DONTNEED } else { libc::MADV_FREE };
    const PAGE: usize = 1 << 14;
    let (low, high) = (low.next_multiple_of(PAGE), high & !(PAGE - 1));
    if low < high {
        // SAFETY: the caller's memory, whose contents it needs no more.
        unsafe { libc::madvise(low as *mut libc::c_void, high - low, HOW) };
    }
}

/// `bytes` of fresh zero memory straight from the kernel: no page is
/// resident until written. Big zeroed tables and stacks come from here,
/// not from the allocator, which may hand back used memory and zero it
/// by writing every page (the 8 MiB code table did, in 1 run in 3).
pub fn map_zeroed(bytes: usize) -> std::io::Result<*mut u8> {
    // SAFETY: a fresh anonymous private mapping.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED { Err(std::io::Error::last_os_error()) } else { Ok(p as *mut u8) }
}

// ---------------------------------------------------------------- machine code

/// Executable memory for generated code: `size` bytes, readable,
/// writable and executable (macOS: MAP_JIT, written only between
/// `code_writable(true)` and `code_writable(false)` on the writing thread).
pub fn map_code(size: usize) -> Option<*mut u8> {
    #[cfg(target_os = "macos")]
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT;
    #[cfg(not(target_os = "macos"))]
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    // SAFETY: a fresh anonymous mapping.
    let p = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC, flags, -1, 0) };
    (p != libc::MAP_FAILED).then_some(p as *mut u8)
}

/// Make code memory writable (true) or executable (false) for this
/// thread. Only Apple's arm64 machines keep the two apart.
pub fn code_writable(on: bool) {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn pthread_jit_write_protect_np(enabled: c_int);
        }
        // SAFETY: switches this thread's view of MAP_JIT memory.
        unsafe { pthread_jit_write_protect_np(!on as c_int) }
    }
    let _ = on;
}

/// After writing `n` bytes of code at `p`: make the instruction stream see
/// them (x86-64 keeps its caches coherent).
#[cfg(target_arch = "x86_64")]
pub fn flush_icache(_: *const u8, _: usize) {}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
pub fn flush_icache(p: *const u8, n: usize) {
    unsafe extern "C" {
        fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
    }
    // SAFETY: the range is mapped.
    unsafe { sys_icache_invalidate(p as *mut libc::c_void, n) }
}

#[cfg(all(target_arch = "aarch64", not(target_os = "macos")))]
pub fn flush_icache(p: *const u8, n: usize) {
    // Clean the data cache to the point of unification, then invalidate
    // the instruction cache, line by line (sizes from CTR_EL0).
    let ctr: u64;
    // SAFETY: reading CTR_EL0 is allowed at EL0 on Linux.
    unsafe { std::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr) };
    let dline = 4usize << ((ctr >> 16) & 15);
    let iline = 4usize << (ctr & 15);
    let (start, end) = (p as usize, p as usize + n);
    let mut a = start & !(dline - 1);
    while a < end {
        // SAFETY: cache maintenance on mapped memory.
        unsafe { std::arch::asm!("dc cvau, {0}", in(reg) a) };
        a += dline;
    }
    unsafe { std::arch::asm!("dsb ish") };
    let mut a = start & !(iline - 1);
    while a < end {
        unsafe { std::arch::asm!("ic ivau, {0}", in(reg) a) };
        a += iline;
    }
    unsafe { std::arch::asm!("dsb ish", "isb") };
}
