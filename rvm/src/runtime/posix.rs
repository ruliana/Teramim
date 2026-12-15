//! POSIX procedures (libguile/posix.c, filesys.c, stime.c, simpos.c,
//! gettext.c): processes, users, files and directories, time.
//!
//! Each wraps one libc call, raising `system-error` with errno as Guile
//! does. `primitive-fork` forks with the other threads stopped where the
//! collector can scan them; in the child they stay there.

use super::system::{str_arg, sys_error};
use super::{Builder, Ctx, Error, R, ALLOCATES, BLOCKS, PURE, VARIADIC, int_arg};
use crate::object::{self as o, EOF, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::ffi::{CStr, CString};
use std::sync::OnceLock;

fn errno_err(who: &str, args: Vec<Value>) -> Error {
    sys_error(who, std::io::Error::last_os_error(), args)
}

fn cstr(v: Value, who: &str, pos: usize) -> R<CString> {
    CString::new(str_arg(v, who, pos)?).map_err(|_| Error::wrong_type(who, pos, "string", v))
}

/// Text for a libc function that reads it in the locale's encoding.
fn locale_cstr(v: Value, who: &str, pos: usize) -> R<CString> {
    CString::new(super::i18n::locale_bytes(&str_arg(v, who, pos)?)).map_err(|_| Error::wrong_type(who, pos, "string", v))
}

static FDES_FINALIZERS: std::sync::Mutex<std::collections::BTreeMap<i32, Vec<&'static o::Root>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Descriptor `fd` is about to be closed and has finalizers: the error
/// that sends the closing primitive through `%rvm-close-finalizing`
/// (kernel.scm), which runs them and calls the primitive again.
pub fn fdes_finalizers_first(fd: i32) -> Option<Error> {
    if !FDES_FINALIZERS.lock().unwrap().contains_key(&fd) {
        return None;
    }
    crate::interp::globals::globals().lookup("%rvm-close-finalizing").map(Error::Redirect)
}

fn check(r: libc::c_int, who: &str, args: &[Value]) -> R<libc::c_int> {
    if r < 0 { Err(errno_err(who, args.to_vec())) } else { Ok(r) }
}

fn fix(x: i64) -> Value {
    Value::fix(x)
}

fn opt_int(a: &[Value], i: usize, who: &str, default: i64) -> R<i64> {
    match a.get(i) {
        Some(v) if *v != FALSE && *v != o::UNDEFINED => int_arg(*v, who, i + 1),
        _ => Ok(default),
    }
}

fn from_c(p: *const libc::c_char) -> Value {
    if p.is_null() {
        FALSE
    } else {
        o::string(&unsafe { CStr::from_ptr(p) }.to_string_lossy())
    }
}

fn strings(v: Value, who: &str) -> R<Vec<CString>> {
    super::proper_list(v, who, 1)?.into_iter().map(|s| cstr(s, who, 1)).collect()
}

// ---------------------------------------------------------------- time

/// Run `f` with the TZ environment variable set to `zone` (Guile's
/// `setzone`/`restorezone`).
fn with_zone<T>(zone: Option<String>, f: impl FnOnce() -> T) -> T {
    unsafe extern "C" {
        fn tzset();
    }
    match zone {
        // The zone is TZ as it is now, as with libc's localtime, which
        // libguile calls (localtime_r need not read TZ again).
        None => {
            unsafe { tzset() };
            f()
        }
        Some(z) => {
            let old = std::env::var_os("TZ");
            unsafe { std::env::set_var("TZ", z) };
            unsafe { tzset() };
            let r = f();
            match old {
                Some(o) => unsafe { std::env::set_var("TZ", o) },
                None => unsafe { std::env::remove_var("TZ") },
            }
            unsafe { tzset() };
            r
        }
    }
}

/// `#(sec min hour mday mon year wday yday isdst gmtoff zone)`; gmtoff is
/// seconds west of UTC, as Guile.
fn tm_vector(tm: &libc::tm, zone: Value) -> Value {
    o::vector(&[
        fix(tm.tm_sec as i64),
        fix(tm.tm_min as i64),
        fix(tm.tm_hour as i64),
        fix(tm.tm_mday as i64),
        fix(tm.tm_mon as i64),
        fix(tm.tm_year as i64),
        fix(tm.tm_wday as i64),
        fix(tm.tm_yday as i64),
        fix(tm.tm_isdst as i64),
        fix(-tm.tm_gmtoff),
        zone,
    ])
}

fn vector_tm(v: Value, who: &str) -> R<libc::tm> {
    if !o::is_vector(v) || o::len_of(v) < 11 {
        return Err(Error::wrong_type(who, 1, "vector", v));
    }
    let g = |i: usize| -> R<i32> { Ok(int_arg(o::get(v, i), who, 1)? as i32) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_sec = g(0)?;
    tm.tm_min = g(1)?;
    tm.tm_hour = g(2)?;
    tm.tm_mday = g(3)?;
    tm.tm_mon = g(4)?;
    tm.tm_year = g(5)?;
    tm.tm_wday = g(6)?;
    tm.tm_yday = g(7)?;
    tm.tm_isdst = g(8)?;
    tm.tm_gmtoff = -(int_arg(o::get(v, 9), who, 1)?) as libc::c_long;
    Ok(tm)
}

fn time_arg(v: Value, who: &str) -> R<libc::time_t> {
    match super::numbers::to_i128(v) {
        Some(i) => Ok(i as libc::time_t),
        None => Err(Error::wrong_type(who, 1, "integer", v)),
    }
}

fn zone_arg(a: &[Value], i: usize, who: &str) -> R<Option<String>> {
    match a.get(i) {
        Some(v) if *v != o::UNDEFINED => Ok(Some(str_arg(*v, who, i + 1)?)),
        _ => Ok(None),
    }
}

fn localtime(t: libc::time_t, zone: Option<String>) -> Value {
    with_zone(zone, || {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&t, &mut tm) };
        let name = from_c(tm.tm_zone);
        tm_vector(&tm, name)
    })
}

// ---------------------------------------------------------------- directories

static T_DIR: OnceLock<u16> = OnceLock::new();

fn dir_type() -> u16 {
    *T_DIR.get().unwrap()
}

fn print_dir(v: Value, _w: bool, out: &mut String) {
    let open = o::get_raw(v, 0) != 0;
    out.push_str(if open { "#<directory stream " } else { "#<directory stream (closed) " });
    out.push_str(&format!("{:x}>", v.0));
}

fn dir_arg(v: Value, who: &str) -> R<*mut libc::DIR> {
    if !o::is(v, dir_type()) {
        return Err(Error::wrong_type(who, 1, "directory stream", v));
    }
    let d = o::get_raw(v, 0) as *mut libc::DIR;
    if d.is_null() {
        return Err(Error::wrong_type(who, 1, "open directory stream", v));
    }
    Ok(d)
}

// ---------------------------------------------------------------- processes

fn wait_status(st: i32) -> Value {
    fix(st as i64)
}

/// Run `argv` and wait for it. `ports` takes the child's standard
/// descriptors from the current ports, /dev/null standing in for a port
/// with no descriptor (posix.c `scm_system_star`); a program that cannot
/// be started counts as exit status 127, as the shell reports it.
fn spawn_wait(c: &mut Ctx, argv: &[CString], ports: bool, who: &str, args: &[Value]) -> R<Value> {
    c.flush_all();
    let mut opened = vec![];
    let mut fd = |p: Value, out: bool, std: i32| {
        if !ports {
            return std;
        }
        super::ports::port_fd(p, out).unwrap_or_else(|| {
            // SAFETY: open(2) on a constant path.
            let fd = unsafe { libc::open(c"/dev/null".as_ptr(), if out { libc::O_WRONLY } else { libc::O_RDONLY } | libc::O_CLOEXEC) };
            opened.push(fd);
            fd
        })
    };
    let fds = [
        fd(super::ports::current_input(), false, 0),
        fd(super::ports::current_output(), true, 1),
        fd(super::ports::current_error(), true, 2),
    ];
    let spawned = do_spawn(&argv[0], argv, None, fds, true);
    for fd in opened {
        unsafe { libc::close(fd) };
    }
    let Ok(pid) = spawned else { return Ok(wait_status(127 << 8)) };
    let mut st = 0;
    loop {
        let w = crate::interp::thread::blocking(|| unsafe { libc::waitpid(pid, &mut st, 0) });
        if w >= 0 {
            break;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err(errno_err(who, args.to_vec()));
        }
    }
    Ok(wait_status(st))
}

/// Guile's `do_spawn` (posix.c): start `file` with stdin/stdout/stderr
/// taken from `fds`, closing every other inherited descriptor.
fn do_spawn(file: &CString, argv: &[CString], env: Option<&[CString]>, fds: [i32; 3], use_path: bool) -> Result<libc::pid_t, i32> {
    unsafe extern "C" {
        static environ: *const *const libc::c_char;
    }
    let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let envp: Vec<*const libc::c_char>;
    let envptr = match env {
        Some(e) => {
            envp = e.iter().map(|s| s.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
            envp.as_ptr()
        }
        None => unsafe { environ },
    };
    unsafe {
        let mut fa: libc::posix_spawn_file_actions_t = std::mem::zeroed();
        libc::posix_spawn_file_actions_init(&mut fa);
        // Move the fds out of the way first so 0/1/2 don't trample each other.
        let mut slots = Vec::new();
        let mut n = 3;
        while slots.len() < 3 {
            if !fds.contains(&n) {
                slots.push(n);
            }
            n += 1;
        }
        for i in 0..3 {
            libc::posix_spawn_file_actions_adddup2(&mut fa, fds[i], slots[i]);
        }
        for i in 0..3 {
            libc::posix_spawn_file_actions_adddup2(&mut fa, slots[i], i as i32);
        }
        let mut open: Vec<i32> = std::fs::read_dir("/proc/self/fd")
            .map(|d| d.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect())
            .unwrap_or_default();
        for &s in &slots {
            if !open.contains(&s) {
                open.push(s);
            }
        }
        for fd in open {
            if fd > 2 {
                libc::posix_spawn_file_actions_addclose(&mut fa, fd);
            }
        }
        let mut pid: libc::pid_t = 0;
        let r = if use_path {
            libc::posix_spawnp(&mut pid, file.as_ptr(), &fa, std::ptr::null(), ptrs.as_ptr() as *const *mut _, envptr as *const *mut _)
        } else {
            libc::posix_spawn(&mut pid, file.as_ptr(), &fa, std::ptr::null(), ptrs.as_ptr() as *const *mut _, envptr as *const *mut _)
        };
        libc::posix_spawn_file_actions_destroy(&mut fa);
        if r != 0 { Err(r) } else { Ok(pid) }
    }
}

fn fd_of(v: Value, who: &str, pos: usize) -> R<i32> {
    if v.is_fix() {
        return Ok(v.fix_val() as i32);
    }
    super::ports::open_file_fd(v).ok_or_else(|| Error::wrong_type(who, pos, "open file port", v))
}

/// A file named by a path, or by an open port or descriptor (filesys.c
/// accepts either for chdir, chmod, chown, readlink).
enum Target {
    Path(CString),
    Fd(i32),
}

fn target(v: Value, who: &str, pos: usize) -> R<Target> {
    if o::is_string(v) { Ok(Target::Path(cstr(v, who, pos)?)) } else { Ok(Target::Fd(fd_of(v, who, pos)?)) }
}

// ------------------------------------------------------------ C constants

macro_rules! cvars {
    ($($n:ident),* $(,)?) => { &[$((stringify!($n), libc::$n as i64)),*] };
}

/// The C constants runtime/cvars.scm defines, as this machine has them;
/// sorted by name.
static CVARS: &[(&str, i64)] = cvars![
    AF_INET, AF_INET6, AF_UNIX, AF_UNSPEC, AT_EACCESS, AT_EMPTY_PATH, AT_NO_AUTOMOUNT, AT_REMOVEDIR,
    AT_SYMLINK_FOLLOW, AT_SYMLINK_NOFOLLOW, E2BIG, EACCES, EADDRINUSE, EADDRNOTAVAIL, EADV, EAFNOSUPPORT,
    EAGAIN, EALREADY, EBADE, EBADF, EBADFD, EBADMSG, EBADR, EBADRQC, EBADSLT, EBFONT, EBUSY, ECANCELED,
    ECHILD, ECHRNG, ECOMM, ECONNABORTED, ECONNREFUSED, ECONNRESET, EDEADLK, EDEADLOCK, EDESTADDRREQ,
    EDOM, EDOTDOT, EDQUOT, EEXIST, EFAULT, EFBIG, EHOSTDOWN, EHOSTUNREACH, EHWPOISON, EIDRM, EILSEQ,
    EINPROGRESS, EINTR, EINVAL, EIO, EISCONN, EISDIR, EISNAM, EKEYEXPIRED, EKEYREJECTED, EKEYREVOKED,
    EL2HLT, EL2NSYNC, EL3HLT, EL3RST, ELIBACC, ELIBBAD, ELIBEXEC, ELIBMAX, ELIBSCN, ELNRNG, ELOOP,
    EMEDIUMTYPE, EMFILE, EMLINK, EMSGSIZE, EMULTIHOP, ENAMETOOLONG, ENAVAIL, ENETDOWN, ENETRESET,
    ENETUNREACH, ENFILE, ENOANO, ENOBUFS, ENOCSI, ENODATA, ENODEV, ENOENT, ENOEXEC, ENOKEY, ENOLCK,
    ENOLINK, ENOMEDIUM, ENOMEM, ENOMSG, ENONET, ENOPKG, ENOPROTOOPT, ENOSPC, ENOSR, ENOSTR, ENOSYS,
    ENOTBLK, ENOTCONN, ENOTDIR, ENOTEMPTY, ENOTNAM, ENOTRECOVERABLE, ENOTSOCK, ENOTSUP, ENOTTY, ENOTUNIQ,
    ENXIO, EOPNOTSUPP, EOVERFLOW, EOWNERDEAD, EPERM, EPFNOSUPPORT, EPIPE, EPROTO, EPROTONOSUPPORT,
    EPROTOTYPE, ERANGE, EREMCHG, EREMOTE, EREMOTEIO, ERESTART, ERFKILL, EROFS, ESHUTDOWN, ESOCKTNOSUPPORT,
    ESPIPE, ESRCH, ESRMNT, ESTALE, ESTRPIPE, ETIME, ETIMEDOUT, ETOOMANYREFS, ETXTBSY, EUCLEAN, EUNATCH,
    EUSERS, EWOULDBLOCK, EXDEV, EXFULL, EXIT_FAILURE, EXIT_SUCCESS, FD_CLOEXEC, F_DUPFD, F_GETFD,
    F_GETFL, F_GETOWN, F_OK, F_SETFD, F_SETFL, F_SETOWN, INADDR_ANY, INADDR_BROADCAST, INADDR_LOOPBACK,
    INADDR_NONE, IPPROTO_IP, IPPROTO_IPV6, IPPROTO_TCP, IPPROTO_UDP, IPV6_V6ONLY, IP_ADD_MEMBERSHIP,
    IP_DROP_MEMBERSHIP, IP_MULTICAST_IF, IP_MULTICAST_TTL, ITIMER_PROF, ITIMER_REAL, ITIMER_VIRTUAL,
    LC_ADDRESS, LC_ALL, LC_COLLATE, LC_CTYPE, LC_IDENTIFICATION, LC_MEASUREMENT, LC_MESSAGES, LC_MONETARY,
    LC_NAME, LC_NUMERIC, LC_PAPER, LC_TELEPHONE, LC_TIME, LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN, MSG_DONTROUTE,
    MSG_DONTWAIT, MSG_OOB, MSG_PEEK, O_APPEND, O_ASYNC, O_CLOEXEC, O_CREAT, O_DIRECT, O_DIRECTORY,
    O_EXCL, O_LARGEFILE, O_NDELAY, O_NOATIME, O_NOCTTY, O_NOFOLLOW, O_NONBLOCK, O_PATH, O_RDONLY,
    O_RDWR, O_SYNC, O_TMPFILE, O_TRUNC, O_WRONLY, PF_INET, PF_INET6, PF_UNIX, PF_UNSPEC, PIPE_BUF,
    PRIO_PGRP, PRIO_PROCESS, PRIO_USER, R_OK, SA_NOCLDSTOP, SA_RESTART, SEEK_CUR, SEEK_END, SEEK_SET,
    SIGABRT, SIGALRM, SIGBUS, SIGCHLD, SIGCONT, SIGFPE, SIGHUP, SIGILL, SIGINT, SIGIO, SIGIOT, SIGKILL,
    SIGPIPE, SIGPOLL, SIGPROF, SIGPWR, SIGQUIT, SIGSEGV, SIGSTKFLT, SIGSTKSZ, SIGSTOP, SIGSYS, SIGTERM,
    SIGTRAP, SIGTSTP, SIGTTIN, SIGTTOU, SIGURG, SIGUSR1, SIGUSR2, SIGVTALRM, SIGWINCH, SIGXCPU, SIGXFSZ,
    SIG_DFL, SIG_IGN, SOCK_CLOEXEC, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_RAW, SOCK_RDM, SOCK_SEQPACKET,
    SOCK_STREAM, SOL_SOCKET, SO_BROADCAST, SO_DEBUG, SO_DONTROUTE, SO_ERROR, SO_KEEPALIVE, SO_LINGER,
    SO_NO_CHECK, SO_OOBINLINE, SO_PRIORITY, SO_RCVBUF, SO_RCVTIMEO, SO_REUSEADDR, SO_REUSEPORT, SO_SNDBUF,
    SO_SNDTIMEO, SO_TYPE, TCP_CORK, TCP_NODELAY, WNOHANG, WUNTRACED, W_OK, X_OK,
];

/// `(%cvar name)`: the value of a variable libguile defines in C.
fn cvar(name: &str) -> Option<Value> {
    if name == "%host-type" {
        let vendor = if cfg!(target_arch = "x86_64") { "pc" } else { "unknown" };
        return Some(o::string(&format!("{}-{}-linux-gnu", std::env::consts::ARCH, vendor)));
    }
    let i = CVARS.binary_search_by(|e| e.0.as_bytes().cmp(name.as_bytes())).ok()?;
    Some(super::numbers::from_i128(CVARS[i].1 as i128).unwrap())
}

pub fn register(b: &mut Builder) {
    prim!(b, "%cvar", 1, 1, 0, |_c, a| {
        o::symbol_name(a[0]).and_then(cvar).ok_or_else(|| Error::wrong_type("%cvar", 1, "name of a C constant", a[0]))
    });
    T_DIR.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "directory-stream",
            scan: o::Scan::None,
            print: Some(print_dir),
            equal: None,
        })
    });

    // Processes and users.
    prim!(b, "getppid", 0, 0, PURE, |c, a| Ok(fix(unsafe { libc::getppid() } as i64)));
    prim!(b, "getgid", 0, 0, PURE, |c, a| Ok(fix(unsafe { libc::getgid() } as i64)));
    prim!(b, "getegid", 0, 0, PURE, |c, a| Ok(fix(unsafe { libc::getegid() } as i64)));
    prim!(b, "getpgrp", 0, 0, PURE, |c, a| Ok(fix(unsafe { libc::getpgrp() } as i64)));
    prim!(b, "getsid", 1, 1, 0, |c, a| {
        let r = unsafe { libc::getsid(int_arg(a[0], "getsid", 1)? as i32) };
        Ok(fix(check(r, "getsid", a)? as i64))
    });
    prim!(b, "setsid", 0, 0, 0, |c, a| Ok(fix(check(unsafe { libc::setsid() }, "setsid", a)? as i64)));
    prim!(b, "setpgid", 2, 2, 0, |c, a| {
        check(unsafe { libc::setpgid(int_arg(a[0], "setpgid", 1)? as i32, int_arg(a[1], "setpgid", 2)? as i32) }, "setpgid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setuid", 1, 1, 0, |c, a| {
        check(unsafe { libc::setuid(int_arg(a[0], "setuid", 1)? as u32) }, "setuid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setgid", 1, 1, 0, |c, a| {
        check(unsafe { libc::setgid(int_arg(a[0], "setgid", 1)? as u32) }, "setgid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "seteuid", 1, 1, 0, |c, a| {
        check(unsafe { libc::seteuid(int_arg(a[0], "seteuid", 1)? as u32) }, "seteuid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setegid", 1, 1, 0, |c, a| {
        check(unsafe { libc::setegid(int_arg(a[0], "setegid", 1)? as u32) }, "setegid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "getgroups", 0, 0, ALLOCATES, |c, a| {
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        let mut g = vec![0 as libc::gid_t; n.max(0) as usize];
        let n = check(unsafe { libc::getgroups(n, g.as_mut_ptr()) }, "getgroups", a)?;
        Ok(o::vector(&g[..n as usize].iter().map(|&x| fix(x as i64)).collect::<Vec<_>>()))
    });
    prim!(b, "getlogin", 0, 0, ALLOCATES, |c, a| Ok(from_c(unsafe { libc::getlogin() })));
    prim!(b, "getpw", 0, 1, ALLOCATES, |c, a| {
        let p = match a.first() {
            None => return Ok(FALSE), // endpwent
            Some(v) if v.is_fix() => unsafe { libc::getpwuid(v.fix_val() as u32) },
            Some(v) => unsafe { libc::getpwnam(cstr(*v, "getpw", 1)?.as_ptr()) },
        };
        if p.is_null() {
            return Err(Error::misc(Some("getpw"), "entry not found", vec![]));
        }
        let p = unsafe { &*p };
        Ok(o::vector(&[
            from_c(p.pw_name),
            from_c(p.pw_passwd),
            fix(p.pw_uid as i64),
            fix(p.pw_gid as i64),
            from_c(p.pw_gecos),
            from_c(p.pw_dir),
            from_c(p.pw_shell),
        ]))
    });
    prim!(b, "getgr", 0, 1, ALLOCATES, |c, a| {
        let g = match a.first() {
            None => return Ok(FALSE),
            Some(v) if v.is_fix() => unsafe { libc::getgrgid(v.fix_val() as u32) },
            Some(v) => unsafe { libc::getgrnam(cstr(*v, "getgr", 1)?.as_ptr()) },
        };
        if g.is_null() {
            return Err(Error::misc(Some("getgr"), "entry not found", vec![]));
        }
        let g = unsafe { &*g };
        let mut mem = Vec::new();
        let mut p = g.gr_mem;
        while !p.is_null() && !unsafe { *p }.is_null() {
            mem.push(from_c(unsafe { *p }));
            p = unsafe { p.add(1) };
        }
        Ok(o::vector(&[from_c(g.gr_name), from_c(g.gr_passwd), fix(g.gr_gid as i64), o::list(&mem)]))
    });
    prim!(b, "kill", 2, 2, 0, |c, a| {
        check(unsafe { libc::kill(int_arg(a[0], "kill", 1)? as i32, int_arg(a[1], "kill", 2)? as i32) }, "kill", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "raise", 1, 1, 0, |c, a| {
        check(unsafe { libc::raise(int_arg(a[0], "raise", 1)? as i32) }, "raise", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "nice", 1, 1, 0, |c, a| {
        unsafe { libc::nice(int_arg(a[0], "nice", 1)? as i32) };
        Ok(UNSPECIFIED)
    });
    prim!(b, "getpriority", 2, 2, 0, |c, a| {
        let r = unsafe { libc::getpriority(int_arg(a[0], "getpriority", 1)? as u32, int_arg(a[1], "getpriority", 2)? as u32) };
        Ok(fix(r as i64))
    });
    prim!(b, "setpriority", 3, 3, 0, |c, a| {
        check(
            unsafe {
                libc::setpriority(
                    int_arg(a[0], "setpriority", 1)? as u32,
                    int_arg(a[1], "setpriority", 2)? as u32,
                    int_arg(a[2], "setpriority", 3)? as i32,
                )
            },
            "setpriority",
            a,
        )?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "primitive-fork", 0, 0, BLOCKS, |c, a| {
        let who = "primitive-fork";
        if crate::heap::mutators() > 1 {
            // posix.c: the child has this thread only.
            let _ = super::ports::put_str(
                c,
                super::ports::current_warning(),
                "warning: call to primitive-fork while multiple threads are running;\n         further behavior unspecified.  See \"Processes\" in the\n         manual, for more information.\n",
            );
        }
        let jit = crate::jit::pause();
        // SAFETY: fork(2); the child continues on this thread alone.
        let pid = crate::interp::thread::exclusive(|| unsafe { libc::fork() });
        drop(jit);
        match pid {
            None => Err(Error::misc(Some(who), "cannot stop the other threads from here", vec![])),
            Some(-1) => Err(errno_err(who, vec![])),
            Some(0) => {
                crate::jit::after_fork();
                super::threads::after_fork();
                super::asyncs::after_fork();
                Ok(fix(0))
            }
            Some(pid) => Ok(fix(pid as i64)),
        }
    });
    prim!(b, "waitpid", 1, 2, BLOCKS, |c, a| {
        let pid = int_arg(a[0], "waitpid", 1)? as i32;
        let opts = opt_int(a, 1, "waitpid", 0)? as i32;
        let mut st = 0;
        let r = loop {
            let r = crate::interp::thread::blocking(|| unsafe { libc::waitpid(pid, &mut st, opts) });
            if r >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                break r;
            }
            // A signal: its handler runs, then the wait starts again.
            if let Some(e) = super::asyncs::eintr() {
                return Err(e);
            }
        };
        let r = check(r, "waitpid", a)?;
        Ok(o::cons(fix(r as i64), wait_status(st)))
    });
    prim!(b, "status:exit-val", 1, 1, PURE, |c, a| {
        let s = int_arg(a[0], "status:exit-val", 1)? as i32;
        Ok(if libc::WIFEXITED(s) { fix(libc::WEXITSTATUS(s) as i64) } else { FALSE })
    });
    prim!(b, "status:term-sig", 1, 1, PURE, |c, a| {
        let s = int_arg(a[0], "status:term-sig", 1)? as i32;
        Ok(if libc::WIFSIGNALED(s) { fix(libc::WTERMSIG(s) as i64) } else { FALSE })
    });
    prim!(b, "status:stop-sig", 1, 1, PURE, |c, a| {
        let s = int_arg(a[0], "status:stop-sig", 1)? as i32;
        Ok(if libc::WIFSTOPPED(s) { fix(libc::WSTOPSIG(s) as i64) } else { FALSE })
    });
    prim!(b, "system", 0, 1, BLOCKS, |c, a| {
        match a.first() {
            None | Some(&o::UNDEFINED) => Ok(TRUE),
            Some(&cmd) => {
                let argv = [CString::new("/bin/sh").unwrap(), CString::new("-c").unwrap(), cstr(cmd, "system", 1)?];
                spawn_wait(c, &argv, false, "system", a)
            }
        }
    });
    prim!(b, "spawn", 2, VARIADIC, BLOCKS, |c, a| {
        let file = cstr(a[0], "spawn", 1)?;
        let args = super::proper_list(a[1], "spawn", 2)?;
        if args.is_empty() {
            return Err(Error::wrong_type("spawn", 2, "non-empty list", a[1]));
        }
        let argv: Vec<CString> = args.iter().map(|v| cstr(*v, "spawn", 2)).collect::<R<_>>()?;
        let (mut env, mut fin, mut fout, mut ferr, mut path) = (None, None, None, None, true);
        let mut i = 2;
        while i < a.len() {
            let k = if o::is_keyword(a[i]) { o::symbol_name(o::get(a[i], 0)).unwrap_or("") } else { "" };
            let v = *a.get(i + 1).ok_or_else(|| Error::misc(Some("spawn"), "Odd length of keyword argument list", vec![]))?;
            match k {
                "environment" => env = Some(strings(v, "spawn")?),
                "input" => fin = Some(v),
                "output" => fout = Some(v),
                "error" => ferr = Some(v),
                "search-path?" => path = v != o::FALSE,
                _ => return Err(Error::misc(Some("spawn"), "Unrecognized keyword: ~S", vec![a[i]])),
            }
            i += 2;
        }
        c.flush_all();
        let fds = [
            fd_of(fin.unwrap_or_else(super::ports::current_input), "spawn", 3)?,
            fd_of(fout.unwrap_or_else(super::ports::current_output), "spawn", 3)?,
            fd_of(ferr.unwrap_or_else(super::ports::current_error), "spawn", 3)?,
        ];
        match do_spawn(&file, &argv, env.as_deref(), fds, path) {
            Ok(pid) => Ok(fix(pid as i64)),
            Err(e) => Err(sys_error("spawn", std::io::Error::from_raw_os_error(e), a.to_vec())),
        }
    });
    prim!(b, "system*", 0, VARIADIC, BLOCKS, |c, a| {
        let argv: Vec<CString> = a.iter().enumerate().map(|(i, v)| cstr(*v, "system*", i + 1)).collect::<R<_>>()?;
        if argv.is_empty() {
            return Err(Error::wrong_num_args(o::intern("system*")));
        }
        spawn_wait(c, &argv, true, "system*", a)
    });
    prim!(b, "environ", 0, 1, ALLOCATES, |c, a| {
        if let Some(&env) = a.first() {
            let new = strings(env, "environ")?;
            for (k, _) in std::env::vars_os() {
                unsafe { std::env::remove_var(k) };
            }
            for kv in new {
                let s = kv.to_string_lossy().into_owned();
                if let Some(i) = s.find('=') {
                    unsafe { std::env::set_var(&s[..i], &s[i + 1..]) };
                }
            }
            return Ok(UNSPECIFIED);
        }
        let v: Vec<Value> = std::env::vars_os()
            .map(|(k, v)| o::string(&format!("{}={}", k.to_string_lossy(), v.to_string_lossy())))
            .collect();
        Ok(o::list(&v))
    });
    prim!(b, "uname", 0, 0, ALLOCATES, |c, a| {
        let mut u: libc::utsname = unsafe { std::mem::zeroed() };
        check(unsafe { libc::uname(&mut u) }, "uname", a)?;
        Ok(o::vector(&[
            from_c(u.sysname.as_ptr()),
            from_c(u.nodename.as_ptr()),
            from_c(u.release.as_ptr()),
            from_c(u.version.as_ptr()),
            from_c(u.machine.as_ptr()),
        ]))
    });
    prim!(b, "gethostname", 0, 0, ALLOCATES, |c, a| {
        let mut buf = [0 as libc::c_char; 256];
        check(unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) }, "gethostname", a)?;
        Ok(from_c(buf.as_ptr()))
    });
    prim!(b, "sethostname", 1, 1, 0, |c, a| {
        let s = str_arg(a[0], "sethostname", 1)?;
        check(unsafe { libc::sethostname(s.as_ptr() as *const _, s.len()) }, "sethostname", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "getrlimit", 1, 1, ALLOCATES, |c, a| {
        let res = rlimit_resource(a[0])?;
        let mut r: libc::rlimit = unsafe { std::mem::zeroed() };
        check(unsafe { libc::getrlimit(res, &mut r) }, "getrlimit", a)?;
        let f = |x: libc::rlim_t| if x == libc::RLIM_INFINITY { FALSE } else { fix(x as i64) };
        Ok(o::list(&[f(r.rlim_cur), f(r.rlim_max)]))
    });
    prim!(b, "setrlimit", 3, 3, 0, |c, a| {
        let res = rlimit_resource(a[0])?;
        let f = |v: Value| -> R<libc::rlim_t> {
            if v == FALSE { Ok(libc::RLIM_INFINITY) } else { Ok(int_arg(v, "setrlimit", 2)? as libc::rlim_t) }
        };
        let r = libc::rlimit { rlim_cur: f(a[1])?, rlim_max: f(a[2])? };
        check(unsafe { libc::setrlimit(res, &r) }, "setrlimit", a)?;
        Ok(UNSPECIFIED)
    });

    // Time.
    prim!(b, "gettimeofday", 0, 0, ALLOCATES, |c, a| {
        let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        Ok(o::cons(fix(d.as_secs() as i64), fix(d.subsec_micros() as i64)))
    });
    prim!(b, "times", 0, 0, ALLOCATES, |c, a| {
        let mut t: libc::tms = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::times(&mut t) };
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as i64;
        let units = |x: libc::clock_t| fix((x as i64) * (1_000_000_000 / hz));
        Ok(o::vector(&[units(r), units(t.tms_utime), units(t.tms_stime), units(t.tms_cutime), units(t.tms_cstime)]))
    });
    prim!(b, "localtime", 1, 2, ALLOCATES, |c, a| Ok(localtime(time_arg(a[0], "localtime")?, zone_arg(a, 1, "localtime")?)));
    prim!(b, "gmtime", 1, 1, ALLOCATES, |c, a| {
        let t = time_arg(a[0], "gmtime")?;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::gmtime_r(&t, &mut tm) };
        Ok(tm_vector(&tm, o::string("GMT")))
    });
    prim!(b, "mktime", 1, 2, ALLOCATES, |c, a| {
        let mut tm = vector_tm(a[0], "mktime")?;
        let zone = zone_arg(a, 1, "mktime")?;
        let (t, v) = with_zone(zone, || {
            let t = unsafe { libc::mktime(&mut tm) };
            let name = from_c(tm.tm_zone);
            (t, tm_vector(&tm, name))
        });
        if t == -1 {
            return Err(errno_err("mktime", a.to_vec()));
        }
        Ok(o::cons(super::numbers::from_i128(t as i128)?, v))
    });
    prim!(b, "tzset", 0, 0, 0, |c, a| {
        unsafe extern "C" {
            fn tzset();
        }
        unsafe { tzset() };
        Ok(UNSPECIFIED)
    });
    prim!(b, "strftime", 2, 2, ALLOCATES, |c, a| {
        let fmt = locale_cstr(a[0], "strftime", 1)?;
        let tm = vector_tm(a[1], "strftime")?;
        let zone = o::get(a[1], 10);
        let zone = if o::is_string(zone) { Some(o::string_to_rust(zone)) } else { None };
        let mut cap = 256;
        loop {
            let mut buf = vec![0u8; cap];
            let n = with_zone(zone.clone(), || unsafe {
                libc::strftime(buf.as_mut_ptr() as *mut _, cap, fmt.as_ptr(), &tm)
            });
            if n > 0 || cap > 1 << 16 || fmt.as_bytes().is_empty() {
                return Ok(super::i18n::locale_text(&buf[..n], None));
            }
            cap *= 4;
        }
    });
    prim!(b, "strptime", 2, 2, ALLOCATES, |c, a| {
        let fmt = locale_cstr(a[0], "strptime", 1)?;
        let s = locale_cstr(a[1], "strptime", 2)?;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_isdst = -1;
        let end = unsafe { libc::strptime(s.as_ptr(), fmt.as_ptr(), &mut tm) };
        if end.is_null() {
            return Err(Error::misc(Some("strptime"), "parse error", vec![]));
        }
        let used = unsafe { end.offset_from(s.as_ptr()) } as usize;
        let chars = o::string_len(super::i18n::locale_text(&s.as_bytes()[..used], None));
        Ok(o::cons(tm_vector(&tm, FALSE), fix(chars as i64)))
    });
    // Files and directories.
    prim!(b, "umask", 0, 1, 0, |c, a| {
        let old = match a.first() {
            Some(v) if *v != o::UNDEFINED => unsafe { libc::umask(int_arg(*v, "umask", 1)? as libc::mode_t) },
            _ => {
                let m = unsafe { libc::umask(0) };
                unsafe { libc::umask(m) };
                m
            }
        };
        Ok(fix(old as i64))
    });
    prim!(b, "mkdir", 1, 2, 0, |c, a| {
        let p = cstr(a[0], "mkdir", 1)?;
        let mode = opt_int(a, 1, "mkdir", 0o777)?;
        check(unsafe { libc::mkdir(p.as_ptr(), mode as libc::mode_t) }, "mkdir", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "rmdir", 1, 1, 0, |c, a| {
        check(unsafe { libc::rmdir(cstr(a[0], "rmdir", 1)?.as_ptr()) }, "rmdir", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "rename-file", 2, 2, 0, |c, a| {
        check(unsafe { libc::rename(cstr(a[0], "rename-file", 1)?.as_ptr(), cstr(a[1], "rename-file", 2)?.as_ptr()) }, "rename-file", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "link", 2, 2, 0, |c, a| {
        check(unsafe { libc::link(cstr(a[0], "link", 1)?.as_ptr(), cstr(a[1], "link", 2)?.as_ptr()) }, "link", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "symlink", 2, 2, 0, |c, a| {
        check(unsafe { libc::symlink(cstr(a[0], "symlink", 1)?.as_ptr(), cstr(a[1], "symlink", 2)?.as_ptr()) }, "symlink", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "readlink", 1, 1, ALLOCATES, |c, a| {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: the buffer is PATH_MAX bytes; an empty path names the descriptor itself.
        let n = match target(a[0], "readlink", 1)? {
            Target::Path(p) => unsafe { libc::readlink(p.as_ptr(), buf.as_mut_ptr() as *mut _, buf.len()) },
            Target::Fd(fd) => unsafe { libc::readlinkat(fd, c"".as_ptr(), buf.as_mut_ptr() as *mut _, buf.len()) },
        };
        if n < 0 {
            return Err(errno_err("readlink", vec![a[0]]));
        }
        Ok(o::string(&String::from_utf8_lossy(&buf[..n as usize])))
    });
    prim!(b, "chdir", 1, 1, 0, |c, a| {
        let r = match target(a[0], "chdir", 1)? {
            Target::Path(p) => unsafe { libc::chdir(p.as_ptr()) },
            Target::Fd(fd) => unsafe { libc::fchdir(fd) },
        };
        check(r, "chdir", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chmod", 2, 2, 0, |c, a| {
        let mode = int_arg(a[1], "chmod", 2)? as libc::mode_t;
        let r = match target(a[0], "chmod", 1)? {
            Target::Path(p) => unsafe { libc::chmod(p.as_ptr(), mode) },
            Target::Fd(fd) => unsafe { libc::fchmod(fd, mode) },
        };
        check(r, "chmod", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chown", 3, 3, 0, |c, a| {
        let (u, g) = (int_arg(a[1], "chown", 2)? as u32, int_arg(a[2], "chown", 3)? as u32);
        let r = match target(a[0], "chown", 1)? {
            Target::Path(p) => unsafe { libc::chown(p.as_ptr(), u, g) },
            Target::Fd(fd) => unsafe { libc::fchown(fd, u, g) },
        };
        check(r, "chown", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "utime", 1, 6, 0, |c, a| {
        let file = target(a[0], "utime", 1)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let at = opt_int(a, 1, "utime", now)?;
        let mt = opt_int(a, 2, "utime", now)?;
        let atn = opt_int(a, 3, "utime", 0)?;
        let mtn = opt_int(a, 4, "utime", 0)?;
        let flags = opt_int(a, 5, "utime", 0)? as i32;
        let ts = [
            libc::timespec { tv_sec: at as libc::time_t, tv_nsec: atn as libc::c_long },
            libc::timespec { tv_sec: mt as libc::time_t, tv_nsec: mtn as libc::c_long },
        ];
        let r = match file {
            Target::Path(p) => unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr(), ts.as_ptr(), flags) },
            Target::Fd(fd) => unsafe { libc::futimens(fd, ts.as_ptr()) },
        };
        check(r, "utime", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "sync", 0, 0, 0, |c, a| {
        unsafe { libc::sync() };
        Ok(UNSPECIFIED)
    });
    prim!(b, "fsync", 1, 1, 0, |c, a| {
        check(unsafe { libc::fsync(int_arg(a[0], "fsync", 1)? as i32) }, "fsync", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "close-fdes", 1, 1, 0, |c, a| {
        let fd = int_arg(a[0], "close-fdes", 1)? as i32;
        if let Some(e) = fdes_finalizers_first(fd) {
            return Err(e);
        }
        check(unsafe { libc::close(fd) }, "close-fdes", a)?;
        Ok(UNSPECIFIED)
    });
    // (ice-9 fdes-finalizers), fdes-finalizers.c: procedures called with
    // the descriptor right before it is closed.
    b.begin_extension("scm_init_fdes_finalizers");
    prim!(b, "add-fdes-finalizer!", 2, 2, 0, |c, a| {
        let fd = int_arg(a[0], "add-fdes-finalizer!", 1)? as i32;
        crate::heap::publish(a[1]);
        FDES_FINALIZERS.lock().unwrap().entry(fd).or_default().push(o::root(a[1]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "remove-fdes-finalizer!", 2, 2, 0, |c, a| {
        let fd = int_arg(a[0], "remove-fdes-finalizer!", 1)? as i32;
        let mut g = FDES_FINALIZERS.lock().unwrap();
        if let Some(l) = g.get_mut(&fd) {
            if let Some(i) = l.iter().position(|r| r.get() == a[1]) {
                o::unroot(l.remove(i));
            }
            if l.is_empty() {
                g.remove(&fd);
            }
        }
        Ok(UNSPECIFIED)
    });
    b.end_extension();
    // (%fdes-finalizers-take! fd-or-file-port): the descriptor and its
    // finalizers, newest first as libguile conses them; it has none
    // afterwards.
    prim!(b, "%fdes-finalizers-take!", 1, 1, ALLOCATES, |c, a| {
        let fd = if super::ports::is_port(a[0]) { super::ports::fd_of(a[0]) } else { int_arg(a[0], "close-fdes", 1)? as i32 };
        let l = FDES_FINALIZERS.lock().unwrap().remove(&fd).unwrap_or_default();
        let vals: Vec<Value> = l.iter().rev().map(|r| r.get()).collect();
        let out = o::cons(fix(fd as i64), o::list(&vals));
        l.into_iter().for_each(o::unroot);
        Ok(out)
    });
    prim!(b, "open-fdes", 2, 3, 0, |c, a| {
        let p = cstr(a[0], "open-fdes", 1)?;
        let flags = int_arg(a[1], "open-fdes", 2)? as i32;
        let mode = opt_int(a, 2, "open-fdes", 0o666)? as libc::c_uint;
        Ok(fix(check(unsafe { libc::open(p.as_ptr(), flags, mode) }, "open-fdes", a)? as i64))
    });
    // The *at family (filesys.c): the first argument is a port or
    // descriptor open on a directory.
    prim!(b, "open-fdes-at", 3, 4, 0, |c, a| {
        let who = "open-fdes-at";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        let mode = opt_int(a, 3, who, 0o666)? as libc::c_uint;
        Ok(fix(check(unsafe { libc::openat(d, p.as_ptr(), int_arg(a[2], who, 3)? as i32, mode) }, who, a)? as i64))
    });
    prim!(b, "statat", 2, 3, ALLOCATES, |c, a| {
        let who = "statat";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        let nofollow = opt_int(a, 2, who, 0)? as i32 & libc::AT_SYMLINK_NOFOLLOW;
        let fl = libc::O_PATH | libc::O_CLOEXEC | if nofollow != 0 { libc::O_NOFOLLOW } else { 0 };
        let fd = check(unsafe { libc::openat(d, p.as_ptr(), fl) }, who, a)?;
        let m = super::system::fd_metadata(fd);
        unsafe { libc::close(fd) };
        m.map(|m| super::system::stat_vector(&m)).map_err(|e| sys_error(who, e, a.to_vec()))
    });
    prim!(b, "mkdirat", 2, 3, 0, |c, a| {
        let who = "mkdirat";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        check(unsafe { libc::mkdirat(d, p.as_ptr(), opt_int(a, 2, who, 0o777)? as libc::mode_t) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "delete-file-at", 2, 3, 0, |c, a| {
        let who = "delete-file-at";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        check(unsafe { libc::unlinkat(d, p.as_ptr(), opt_int(a, 2, who, 0)? as i32) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "rename-file-at", 4, 4, 0, |c, a| {
        let who = "rename-file-at";
        // #f for a directory means the current one.
        let dir = |v: Value, pos| if v == FALSE { Ok(libc::AT_FDCWD) } else { fd_of(v, who, pos) };
        let (d1, p1, d2, p2) = (dir(a[0], 1)?, cstr(a[1], who, 2)?, dir(a[2], 3)?, cstr(a[3], who, 4)?);
        check(unsafe { libc::renameat(d1, p1.as_ptr(), d2, p2.as_ptr()) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "symlinkat", 3, 3, 0, |c, a| {
        let who = "symlinkat";
        let (d, old, new) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?, cstr(a[2], who, 3)?);
        check(unsafe { libc::symlinkat(old.as_ptr(), d, new.as_ptr()) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chmodat", 3, 4, 0, |c, a| {
        let who = "chmodat";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        check(unsafe { libc::fchmodat(d, p.as_ptr(), int_arg(a[2], who, 3)? as libc::mode_t, opt_int(a, 3, who, 0)? as i32) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chown-at", 4, 5, 0, |c, a| {
        let who = "chown-at";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        let (u, g) = (int_arg(a[2], who, 3)? as u32, int_arg(a[3], who, 4)? as u32);
        check(unsafe { libc::fchownat(d, p.as_ptr(), u, g, opt_int(a, 4, who, 0)? as i32) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chroot", 1, 1, 0, |c, a| {
        check(unsafe { libc::chroot(cstr(a[0], "chroot", 1)?.as_ptr()) }, "chroot", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "mknod", 4, 4, 0, |c, a| {
        let who = "mknod";
        let ty = match o::string_or_symbol(a[1]).as_deref() {
            Some("directory") => libc::S_IFDIR,
            Some("regular") => libc::S_IFREG,
            Some("symlink") => libc::S_IFLNK,
            Some("block-special") => libc::S_IFBLK,
            Some("char-special") => libc::S_IFCHR,
            Some("fifo") => libc::S_IFIFO,
            Some("socket") => libc::S_IFSOCK,
            _ => return Err(Error::out_of_range(who, 2, a[1])),
        };
        let mode = ty | int_arg(a[2], who, 3)? as libc::mode_t;
        check(unsafe { libc::mknod(cstr(a[0], who, 1)?.as_ptr(), mode, int_arg(a[3], who, 4)? as libc::dev_t) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "copy-file", 2, 2, BLOCKS, |c, a| {
        let (from, to) = (str_arg(a[0], "copy-file", 1)?, str_arg(a[1], "copy-file", 2)?);
        std::fs::copy(&from, &to).map_err(|e| sys_error("copy-file", e, a.to_vec()))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "fcntl", 2, 3, 0, |c, a| {
        let who = "fcntl";
        let fd = fd_of(a[0], who, 1)?;
        let r = unsafe { libc::fcntl(fd, int_arg(a[1], who, 2)? as i32, opt_int(a, 2, who, 0)? as libc::c_int) };
        Ok(fix(check(r, who, a)? as i64))
    });
    prim!(b, "flock", 2, 2, BLOCKS, |c, a| {
        let fd = fd_of(a[0], "flock", 1)?;
        check(unsafe { libc::flock(fd, int_arg(a[1], "flock", 2)? as i32) }, "flock", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "sendfile", 3, 4, BLOCKS, |c, a| {
        let who = "sendfile";
        let (out, inp) = (fd_of(a[0], who, 1)?, fd_of(a[1], who, 2)?);
        let count = int_arg(a[2], who, 3)? as usize;
        let mut off = opt_int(a, 3, who, -1)? as libc::off_t;
        let offp = if off < 0 { std::ptr::null_mut() } else { &mut off as *mut libc::off_t };
        // filesys.c: keep going until COUNT bytes went out or the input ends.
        let mut total = 0usize;
        while total < count {
            let r = unsafe { libc::sendfile(out, inp, offp, count - total) };
            if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if r < 0 {
                return Err(errno_err(who, a.to_vec()));
            }
            if r == 0 {
                break;
            }
            total += r as usize;
        }
        Ok(fix(total as i64))
    });
    prim!(b, "tcgetpgrp", 1, 1, 0, |c, a| {
        let fd = fd_of(a[0], "tcgetpgrp", 1)?;
        Ok(fix(check(unsafe { libc::tcgetpgrp(fd) }, "tcgetpgrp", a)? as i64))
    });
    prim!(b, "tcsetpgrp", 2, 2, 0, |c, a| {
        let fd = fd_of(a[0], "tcsetpgrp", 1)?;
        check(unsafe { libc::tcsetpgrp(fd, int_arg(a[1], "tcsetpgrp", 2)? as i32) }, "tcsetpgrp", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setgroups", 1, 1, 0, |c, a| {
        if !o::is_vector(a[0]) {
            return Err(Error::wrong_type("setgroups", 1, "vector", a[0]));
        }
        let g: Vec<libc::gid_t> = (0..o::len_of(a[0])).map(|i| int_arg(o::get(a[0], i), "setgroups", 1).map(|x| x as libc::gid_t)).collect::<R<_>>()?;
        check(unsafe { libc::setgroups(g.len(), g.as_ptr()) }, "setgroups", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "getaffinity", 1, 1, ALLOCATES, |c, a| {
        // SAFETY: the set is plain bits, filled by the call.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        check(unsafe { libc::sched_getaffinity(int_arg(a[0], "getaffinity", 1)? as i32, std::mem::size_of::<libc::cpu_set_t>(), &mut set) }, "getaffinity", a)?;
        let n = libc::CPU_SETSIZE as usize;
        let bv = super::bitvectors::make(n);
        for i in 0..n {
            super::bitvectors::put(bv, i, unsafe { libc::CPU_ISSET(i, &set) });
        }
        Ok(bv)
    });
    prim!(b, "setaffinity", 2, 2, 0, |c, a| {
        if !super::bitvectors::is_bitvector(a[1]) {
            return Err(Error::wrong_type("setaffinity", 2, "bitvector", a[1]));
        }
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        for i in 0..super::bitvectors::len(a[1]).min(libc::CPU_SETSIZE as usize) {
            if super::bitvectors::get(a[1], i) {
                unsafe { libc::CPU_SET(i, &mut set) };
            }
        }
        check(unsafe { libc::sched_setaffinity(int_arg(a[0], "setaffinity", 1)? as i32, std::mem::size_of::<libc::cpu_set_t>(), &set) }, "setaffinity", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "crypt", 2, 2, ALLOCATES, |c, a| {
        #[link(name = "crypt")]
        unsafe extern "C" {
            fn crypt(key: *const libc::c_char, salt: *const libc::c_char) -> *mut libc::c_char;
        }
        // crypt(3) returns static storage: one caller at a time.
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let (key, salt) = (cstr(a[0], "crypt", 1)?, cstr(a[1], "crypt", 2)?);
        let _g = LOCK.lock().unwrap();
        let r = unsafe { crypt(key.as_ptr(), salt.as_ptr()) };
        if r.is_null() {
            return Err(errno_err("crypt", vec![]));
        }
        Ok(from_c(r))
    });
    prim!(b, "getpass", 1, 1, BLOCKS, |c, a| {
        unsafe extern "C" {
            fn getpass(prompt: *const libc::c_char) -> *mut libc::c_char;
        }
        let prompt = cstr(a[0], "getpass", 1)?;
        let r = unsafe { getpass(prompt.as_ptr()) };
        if r.is_null() {
            return Err(errno_err("getpass", vec![]));
        }
        let out = from_c(r);
        // posix.c: clear the static buffer.
        unsafe { libc::memset(r as *mut _, 0, libc::strlen(r)) };
        Ok(out)
    });
    // (%exec path? env args): execv, execvp or execve; returns only on failure.
    prim!(b, "%exec", 4, 4, BLOCKS, |c, a| {
        let who = o::string_or_symbol(a[0]).unwrap_or_default();
        let file = cstr(a[1], &who, 1)?;
        let argv = strings(a[3], &who)?;
        let mut av: Vec<*const libc::c_char> = argv.iter().map(|s| s.as_ptr()).collect();
        av.push(std::ptr::null());
        let env = if a[2] == TRUE || a[2] == FALSE { vec![] } else { strings(a[2], &who)? };
        let mut ev: Vec<*const libc::c_char> = env.iter().map(|s| s.as_ptr()).collect();
        ev.push(std::ptr::null());
        // SAFETY: NUL-terminated arrays of NUL-terminated strings that outlive the call.
        unsafe {
            if a[2] == TRUE {
                libc::execvp(file.as_ptr(), av.as_ptr());
            } else if a[2] == FALSE {
                libc::execv(file.as_ptr(), av.as_ptr());
            } else {
                libc::execve(file.as_ptr(), av.as_ptr(), ev.as_ptr());
            }
        }
        Err(errno_err(&who, vec![a[1]]))
    });
    prim!(b, "%mkstemp", 1, 1, ALLOCATES, |c, a| {
        let t = cstr(a[0], "mkstemp", 1)?;
        let mut buf = t.into_bytes_with_nul();
        let fd = check(unsafe { libc::mkstemp(buf.as_mut_ptr() as *mut _) }, "mkstemp", a)?;
        buf.pop();
        Ok(o::cons(fix(fd as i64), o::string(&String::from_utf8_lossy(&buf))))
    });
    prim!(b, "%pipe", 1, 1, ALLOCATES, |c, a| {
        let mut fds = [0i32; 2];
        check(unsafe { libc::pipe2(fds.as_mut_ptr(), int_arg(a[0], "pipe", 1)? as i32) }, "pipe", a)?;
        Ok(o::cons(fix(fds[0] as i64), fix(fds[1] as i64)))
    });
    prim!(b, "mkdtemp", 1, 1, ALLOCATES, |c, a| {
        let t = cstr(a[0], "mkdtemp", 1)?;
        let mut buf = t.into_bytes_with_nul();
        let r = unsafe { libc::mkdtemp(buf.as_mut_ptr() as *mut _) };
        if r.is_null() {
            return Err(errno_err("mkdtemp", a.to_vec()));
        }
        buf.pop();
        Ok(o::string(&String::from_utf8_lossy(&buf)))
    });
    prim!(b, "tmpnam", 0, 0, ALLOCATES, |c, a| {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        Ok(o::string(&format!("{}/guile-{}-{}", dir, std::process::id(), n)))
    });
    prim!(b, "lstat", 1, 2, ALLOCATES, |c, a| {
        let p = str_arg(a[0], "lstat", 1)?;
        let m = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                if a.get(1) == Some(&FALSE) {
                    return Ok(FALSE);
                }
                return Err(sys_error("lstat", e, vec![a[0]]));
            }
        };
        Ok(super::system::stat_vector(&m))
    });
    prim!(b, "opendir", 1, 1, ALLOCATES, |c, a| {
        let d = unsafe { libc::opendir(cstr(a[0], "opendir", 1)?.as_ptr()) };
        if d.is_null() {
            return Err(errno_err("opendir", a.to_vec()));
        }
        let v = o::alloc_object(dir_type(), 1, Value::fix(0));
        o::set_raw(v, 0, d as u64);
        Ok(v)
    });
    prim!(b, "directory-stream?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], dir_type()))));
    prim!(b, "readdir", 1, 1, ALLOCATES, |c, a| {
        let d = dir_arg(a[0], "readdir")?;
        unsafe { *libc::__errno_location() = 0 };
        let e = unsafe { libc::readdir(d) };
        if e.is_null() {
            if std::io::Error::last_os_error().raw_os_error().unwrap_or(0) != 0 {
                return Err(errno_err("readdir", a.to_vec()));
            }
            return Ok(EOF);
        }
        Ok(from_c(unsafe { (*e).d_name.as_ptr() }))
    });
    prim!(b, "rewinddir", 1, 1, 0, |c, a| {
        unsafe { libc::rewinddir(dir_arg(a[0], "rewinddir")?) };
        Ok(UNSPECIFIED)
    });
    prim!(b, "closedir", 1, 1, 0, |c, a| {
        if !o::is(a[0], dir_type()) {
            return Err(Error::wrong_type("closedir", 1, "directory stream", a[0]));
        }
        let d = o::get_raw(a[0], 0) as *mut libc::DIR;
        if !d.is_null() {
            unsafe { libc::closedir(d) };
            o::set_raw(a[0], 0, 0);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "strerror", 1, 1, ALLOCATES, |c, a| {
        let e = std::io::Error::from_raw_os_error(int_arg(a[0], "strerror", 1)? as i32).to_string();
        let e = match e.find(" (os error") {
            Some(i) => e[..i].to_string(),
            None => e,
        };
        Ok(o::string(&e))
    });
    prim!(b, "ttyname", 1, 1, ALLOCATES, |c, a| {
        let fd = fd_of(a[0], "ttyname", 1)?;
        let p = unsafe { libc::ttyname(fd) };
        if p.is_null() {
            return Err(errno_err("ttyname", a.to_vec()));
        }
        Ok(from_c(p))
    });
    prim!(b, "ctermid", 0, 0, ALLOCATES, |c, a| Ok(o::string("/dev/tty")));

    // Locale and gettext (no message catalogs: messages are returned as is).
    prim!(b, "setlocale", 1, 2, ALLOCATES, |c, a| {
        let cat = int_arg(a[0], "setlocale", 1)? as i32;
        let r = match a.get(1) {
            Some(v) if *v != o::UNDEFINED => unsafe { libc::setlocale(cat, cstr(*v, "setlocale", 2)?.as_ptr()) },
            _ => unsafe { libc::setlocale(cat, std::ptr::null()) },
        };
        if r.is_null() {
            return Err(Error::throw("system-error", Some("setlocale"), "~A", vec![o::string("Invalid argument")], Some(vec![fix(libc::EINVAL as i64)])));
        }
        let out = from_c(r);
        if matches!(a.get(1), Some(v) if *v != o::UNDEFINED) && (cat == libc::LC_ALL || cat == libc::LC_CTYPE) {
            // posix.c: the default port encoding and the encodings of the
            // current ports follow the locale.
            super::ports::locale_changed();
        }
        Ok(out)
    });
    prim!(b, "gettext", 1, 3, PURE, |c, a| Ok(a[0]));
    prim!(b, "ngettext", 3, 5, PURE, |c, a| {
        let n = super::numbers::to_i128(a[2]).unwrap_or(0);
        Ok(if n == 1 { a[0] } else { a[1] })
    });
    prim!(b, "textdomain", 0, 1, ALLOCATES, |c, a| Ok(a.first().copied().filter(|v| *v != o::UNDEFINED).unwrap_or_else(|| o::string("messages"))));
    prim!(b, "bindtextdomain", 1, 2, ALLOCATES, |c, a| Ok(a.get(1).copied().filter(|v| *v != o::UNDEFINED).unwrap_or(FALSE)));
    prim!(b, "bind-textdomain-codeset", 1, 2, ALLOCATES, |c, a| Ok(a.get(1).copied().filter(|v| *v != o::UNDEFINED).unwrap_or(FALSE)));

    b.begin_extension("scm_init_popen");
    prim!(b, "piped-process", 2, 4, BLOCKS, |c, a| {
        let file = cstr(a[0], "piped-process", 1)?;
        let mut argv = vec![file.clone()];
        for v in super::proper_list(a[1], "piped-process", 2)? {
            argv.push(cstr(v, "piped-process", 2)?);
        }
        let pair = |v: Option<&Value>| -> Option<(i32, i32)> {
            let v = *v?;
            if o::is_pair(v) { Some((o::get(v, 0).fix_val() as i32, o::get(v, 1).fix_val() as i32)) } else { None }
        };
        let (from, to) = (pair(a.get(2)), pair(a.get(3)));
        let err = super::ports::port_fd(super::ports::current_error(), true).unwrap_or(-1);
        let out = from.map(|p| p.1).or_else(|| super::ports::port_fd(super::ports::current_output(), true)).unwrap_or(-1);
        let inp = to.map(|p| p.0).or_else(|| super::ports::port_fd(super::ports::current_input(), false)).unwrap_or(-1);
        c.flush_all();
        let r = do_spawn(&file, &argv, None, [inp, out, err], true);
        unsafe {
            if let Some((_, w)) = from {
                libc::close(w);
            }
            if let Some((r, _)) = to {
                libc::close(r);
            }
        }
        match r {
            Ok(pid) => Ok(fix(pid as i64)),
            Err(e) if e == libc::EAGAIN || e == libc::ENOMEM || e == libc::ENOSYS => {
                Err(sys_error("piped-process", std::io::Error::from_raw_os_error(e), a.to_vec()))
            }
            Err(e) => {
                let msg = format!("In execvp of {}: {}\n", file.to_string_lossy(), std::io::Error::from_raw_os_error(e)
                    .to_string().split(" (os error").next().unwrap_or(""));
                if err >= 0 {
                    unsafe { libc::write(err, msg.as_ptr() as *const _, msg.len()) };
                }
                // Guile's compatibility shim: a child that exits with 127.
                let pid = unsafe { libc::fork() };
                if pid == 0 {
                    unsafe { libc::_exit(127) };
                }
                if pid < 0 {
                    return Err(errno_err("piped-process", a.to_vec()));
                }
                Ok(fix(pid as i64))
            }
        }
    });
    b.end_extension();
    let _ = NIL;
}

fn rlimit_resource(v: Value) -> R<libc::__rlimit_resource_t> {
    let name = o::symbol_name(v).unwrap_or("");
    let r = match name {
        "as" => libc::RLIMIT_AS,
        "core" => libc::RLIMIT_CORE,
        "cpu" => libc::RLIMIT_CPU,
        "data" => libc::RLIMIT_DATA,
        "fsize" => libc::RLIMIT_FSIZE,
        "memlock" => libc::RLIMIT_MEMLOCK,
        "msgqueue" => libc::RLIMIT_MSGQUEUE,
        "nice" => libc::RLIMIT_NICE,
        "nofile" => libc::RLIMIT_NOFILE,
        "nproc" => libc::RLIMIT_NPROC,
        "rss" => libc::RLIMIT_RSS,
        "rtprio" => libc::RLIMIT_RTPRIO,
        "sigpending" => libc::RLIMIT_SIGPENDING,
        "stack" => libc::RLIMIT_STACK,
        _ if v.is_fix() => v.fix_val() as libc::__rlimit_resource_t,
        _ => return Err(Error::wrong_type("getrlimit", 1, "resource", v)),
    };
    Ok(r)
}
