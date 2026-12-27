//! POSIX procedures (libguile/posix.c, filesys.c, stime.c, simpos.c,
//! gettext.c): processes, users, files and directories, time.
//!
//! Each wraps one libc call, raising `system-error` with errno as Guile
//! does. `primitive-fork` forks with the other threads stopped where the
//! collector can scan them; in the child they stay there.

use super::system::{str_arg, sys_error};
use super::{ALLOCATES, BLOCKS, Builder, Ctx, Error, PURE, R, READS_STATE, VARIADIC, int_arg};
use crate::interp::thread::{blocking, blocking_fd, blocking_open, blocking_sched};
use crate::object::{self as o, EOF, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::ffi::{CStr, CString};
use std::sync::OnceLock;

fn errno_err(who: &str, args: Vec<Value>) -> Error {
    sys_error(who, std::io::Error::last_os_error(), args)
}

fn cstr(v: Value, who: &str, pos: usize) -> R<CString> {
    CString::new(str_arg(v, who, pos)?).map_err(|_| nul_error(v))
}

/// Text for a libc function that reads it in the locale's encoding.
fn locale_cstr(v: Value, who: &str, pos: usize) -> R<CString> {
    CString::new(super::i18n::locale_bytes(&str_arg(v, who, pos)?)).map_err(|_| nul_error(v))
}

/// A string with a NUL cannot become a C string (scm_to_stringn).
pub fn nul_error(v: Value) -> Error {
    Error::misc(None, "string contains #\\nul character: ~S", vec![v])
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
    crate::interp::globals::globals().lookup("%rvm-close-finalizing").map(|f| Error::Redirect(f, FALSE))
}

/// `blocking` for `f`, waitpid(2) on `pid` with `options`. In turns the end
/// of one process is waited for as a descriptor.
fn waiting_for(pid: libc::pid_t, options: i32, f: impl FnMut() -> libc::c_int) -> libc::c_int {
    if options & libc::WNOHANG != 0 {
        return blocking_sched(f);
    }
    if crate::interp::schedule::turns() && pid > 0 {
        let fd = super::sys::pidfd_open(pid);
        if fd >= 0 {
            let mut f = f;
            let r = blocking_fd(fd, libc::POLLIN, &mut f);
            let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            unsafe {
                libc::close(fd);
                *super::sys::errno_ptr() = e;
            }
            return r;
        }
    }
    blocking(f)
}

/// `f`, which makes a blocking system call, started again after a signal interrupts it
/// once the signal's handler has run (libguile's SCM_SYSCALL).
fn restarting(mut f: impl FnMut() -> libc::c_int) -> R<libc::c_int> {
    loop {
        let r = f();
        if r >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Ok(r);
        }
        if let Some(e) = super::asyncs::eintr() {
            return Err(e);
        }
    }
}

fn check(r: libc::c_int, who: &str, args: &[Value]) -> R<libc::c_int> {
    if r < 0 { Err(errno_err(who, args.to_vec())) } else { Ok(r) }
}

fn fix(x: i64) -> Value {
    Value::fix(x)
}

fn opt_int(a: &[Value], i: usize, who: &str, default: i64) -> R<i64> {
    match a.get(i) {
        Some(v) if v.is_true() && *v != o::UNDEFINED => int_arg(*v, who, i + 1),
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

unsafe extern "C" {
    fn tzset();
}

/// Run `f`, a call of the C library, with the TZ environment variable set
/// to `zone` (Guile's `setzone`/`restorezone`), and the name of the zone
/// it leaves in the structure.
fn with_zone<T>(zone: Option<CString>, tm: &mut libc::tm, f: impl FnOnce(&mut libc::tm) -> T) -> (T, CString) {
    super::env::with(|env| {
        let old = zone.map(|z| {
            let old = env.get(b"TZ").map(|v| [b"TZ=", v].concat());
            env.put(CString::new([b"TZ=", z.as_bytes()].concat()).unwrap());
            CString::new(old.unwrap_or(b"TZ".into())).unwrap()
        });
        // SAFETY: the zone data is the C library's, used under the lock. The
        // zone is TZ as it is now, as with libc's localtime, which libguile
        // calls (localtime_r need not read TZ again).
        unsafe {
            tzset();
            let r = f(tm);
            let name = if tm.tm_zone.is_null() { CString::default() } else { CStr::from_ptr(tm.tm_zone).to_owned() };
            if let Some(old) = old {
                env.put(old);
                tzset();
            }
            (r, name)
        }
    })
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
    let g = |i: usize| -> R<i32> { Ok(super::c_int(o::get(v, i))?) };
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

fn zone_arg(a: &[Value], i: usize, who: &str) -> R<Option<CString>> {
    match a.get(i) {
        Some(v) if *v != o::UNDEFINED => Ok(Some(cstr(*v, who, i + 1)?)),
        _ => Ok(None),
    }
}

fn localtime(t: libc::time_t, zone: Option<CString>) -> Value {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let (_, name) = with_zone(zone, &mut tm, |tm| unsafe { libc::localtime_r(&t, tm) });
    tm_vector(&tm, from_c(name.as_ptr()))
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
    let _ = c.flush_all();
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
        let w = waiting_for(pid, 0, || unsafe { libc::waitpid(pid, &mut st, 0) });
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
    let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let envp: Vec<*const libc::c_char>;
    let envptr = match env {
        Some(e) => {
            envp = e.iter().map(|s| s.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
            envp.as_ptr()
        }
        None => super::env::array(),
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
        // A stream with no descriptor (-1: a string port) is /dev/null.
        for i in 0..3 {
            if fds[i] < 0 {
                libc::posix_spawn_file_actions_addopen(&mut fa, slots[i], c"/dev/null".as_ptr(), libc::O_RDWR, 0);
            } else {
                libc::posix_spawn_file_actions_adddup2(&mut fa, fds[i], slots[i]);
            }
        }
        for i in 0..3 {
            libc::posix_spawn_file_actions_adddup2(&mut fa, slots[i], i as i32);
        }
        let mut open: Vec<i32> = std::fs::read_dir("/dev/fd")
            .map(|d| d.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect())
            .unwrap_or_default();
        for &s in &slots {
            if !open.contains(&s) {
                open.push(s);
            }
        }
        for fd in open {
            // Only descriptors that are open now: the listing's own is not
            // (macOS fails the spawn on closing one that is not open).
            if fd > 2 && libc::fcntl(fd, libc::F_GETFD) != -1 {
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

include!(concat!(env!("OUT_DIR"), "/cvars.rs"));

/// A C constant by name, where this machine's headers define it.
pub fn cvar(name: &str) -> Option<i64> {
    CVARS.iter().find(|e| e.0 == name).map(|e| e.1)
}

pub fn register(b: &mut Builder) {
    // Guile defines a constant where the system headers do (build.rs).
    for &(name, v) in CVARS {
        super::define_value(name, super::numbers::from_i128(v as i128).unwrap());
    }
    super::define_value("%host-type", o::string(env!("RVM_HOST_TYPE")));
    T_DIR.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "directory-stream",
            scan: o::Scan::None,
            print: Some(print_dir),
            equal: None,
        })
    });

    // Processes and users.
    prim!(b, "getppid", 0, 0, 0, |c, a| Ok(fix(unsafe { libc::getppid() } as i64)));
    prim!(b, "getgid", 0, 0, 0, |c, a| Ok(fix(unsafe { libc::getgid() } as i64)));
    prim!(b, "getegid", 0, 0, 0, |c, a| Ok(fix(unsafe { libc::getegid() } as i64)));
    prim!(b, "getpgrp", 0, 0, 0, |c, a| Ok(fix(unsafe { libc::getpgrp() } as i64)));
    prim!(b, "getsid", 1, 1, 0, |c, a| {
        let r = unsafe { libc::getsid(super::c_int(a[0])?) };
        Ok(fix(check(r, "getsid", a)? as i64))
    });
    prim!(b, "setsid", 0, 0, 0, |c, a| Ok(fix(check(unsafe { libc::setsid() }, "setsid", a)? as i64)));
    prim!(b, "setpgid", 2, 2, 0, |c, a| {
        check(unsafe { libc::setpgid(super::c_int(a[0])?, super::c_int(a[1])?) }, "setpgid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setuid", 1, 1, 0, |c, a| {
        check(unsafe { libc::setuid(super::c_int(a[0])? as u32) }, "setuid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setgid", 1, 1, 0, |c, a| {
        check(unsafe { libc::setgid(super::c_int(a[0])? as u32) }, "setgid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "seteuid", 1, 1, 0, |c, a| {
        check(unsafe { libc::seteuid(super::c_int(a[0])? as u32) }, "seteuid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setegid", 1, 1, 0, |c, a| {
        check(unsafe { libc::setegid(super::c_int(a[0])? as u32) }, "setegid", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "getgroups", 0, 0, 0, |c, a| {
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        let mut g = vec![0 as libc::gid_t; n.max(0) as usize];
        let n = check(unsafe { libc::getgroups(n, g.as_mut_ptr()) }, "getgroups", a)?;
        Ok(o::vector(&g[..n as usize].iter().map(|&x| fix(x as i64)).collect::<Vec<_>>()))
    });
    prim!(b, "getlogin", 0, 0, 0, |c, a| Ok(from_c(unsafe { libc::getlogin() })));
    // Start over (with a true argument) or end a walk of getpwent, getgrent.
    prim!(b, "setpw", 0, 1, 0, |c, a| {
        // SAFETY: both take nothing and change only libc's own state.
        unsafe { if a.first().is_some_and(|v| v.is_true()) { libc::setpwent() } else { libc::endpwent() } };
        Ok(UNSPECIFIED)
    });
    prim!(b, "setgr", 0, 1, 0, |c, a| {
        // SAFETY: as above.
        unsafe { if a.first().is_some_and(|v| v.is_true()) { libc::setgrent() } else { libc::endgrent() } };
        Ok(UNSPECIFIED)
    });
    prim!(b, "getpw", 0, 1, 0, |c, a| {
        let p = match a.first() {
            None => unsafe { libc::getpwent() },
            Some(v) if v.is_fix() => unsafe { libc::getpwuid(v.fix_val() as u32) },
            Some(v) => unsafe { libc::getpwnam(cstr(*v, "getpw", 1)?.as_ptr()) },
        };
        if p.is_null() && a.is_empty() {
            return Ok(FALSE);
        }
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
    prim!(b, "getgr", 0, 1, 0, |c, a| {
        let g = match a.first() {
            None => unsafe { libc::getgrent() },
            Some(v) if v.is_fix() => unsafe { libc::getgrgid(v.fix_val() as u32) },
            Some(v) => unsafe { libc::getgrnam(cstr(*v, "getgr", 1)?.as_ptr()) },
        };
        if g.is_null() && a.is_empty() {
            return Ok(FALSE);
        }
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
        let (pid, sig) = (super::c_int(a[0])?, super::c_int(a[1])?);
        // SAFETY: plain system calls.
        let own = crate::interp::schedule::turns() && pid == unsafe { libc::getpid() };
        check(if own { super::asyncs::raise(sig) } else { unsafe { libc::kill(pid, sig) } }, "kill", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "raise", 1, 1, 0, |c, a| {
        check(super::asyncs::raise(super::c_int(a[0])?), "raise", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "nice", 1, 1, 0, |c, a| {
        unsafe { libc::nice(super::c_int(a[0])?) };
        Ok(UNSPECIFIED)
    });
    prim!(b, "getpriority", 2, 2, 0, |c, a| {
        let r = unsafe { libc::getpriority(super::c_int(a[0])? as _, super::c_int(a[1])? as _) };
        Ok(fix(r as i64))
    });
    prim!(b, "setpriority", 3, 3, 0, |c, a| {
        check(
            unsafe {
                libc::setpriority(
                    super::c_int(a[0])? as _,
                    super::c_int(a[1])? as _,
                    super::c_int(a[2])?,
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
        // SAFETY: fork(2); the child continues on this thread alone.
        fork_with(who, vec![], || unsafe { libc::fork() })
    });
    prim!(b, "waitpid", 1, 2, BLOCKS, |c, a| {
        let pid = super::c_int(a[0])?;
        let opts = opt_int(a, 1, "waitpid", 0)? as i32;
        let mut st = 0;
        let r = check(restarting(|| waiting_for(pid, opts, || unsafe { libc::waitpid(pid, &mut st, opts) }))?, "waitpid", a)?;
        Ok(o::cons(fix(r as i64), wait_status(st)))
    });
    prim!(b, "status:exit-val", 1, 1, PURE, |c, a| {
        let s = super::c_int(a[0])?;
        Ok(if libc::WIFEXITED(s) { fix(libc::WEXITSTATUS(s) as i64) } else { FALSE })
    });
    prim!(b, "status:term-sig", 1, 1, PURE, |c, a| {
        let s = super::c_int(a[0])?;
        Ok(if libc::WIFSIGNALED(s) { fix(libc::WTERMSIG(s) as i64) } else { FALSE })
    });
    prim!(b, "status:stop-sig", 1, 1, PURE, |c, a| {
        let s = super::c_int(a[0])?;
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
        let _ = c.flush_all();
        let fds = [
            fd_of(fin.unwrap_or_else(super::ports::current_input), "spawn", 3)?,
            fd_of(fout.unwrap_or_else(super::ports::current_output), "spawn", 3)?,
            fd_of(ferr.unwrap_or_else(super::ports::current_error), "spawn", 3)?,
        ];
        match do_spawn(&file, &argv, env.as_deref(), fds, path) {
            Ok(pid) => Ok(fix(pid as i64)),
            // "PROGRAM: strerror" (scm_spawn_process).
            Err(e) => Err(Error::throw(
                "system-error",
                Some("spawn"),
                "~A: ~A",
                vec![a[0], o::string(&super::system::strerror(e))],
                Some(vec![fix(e as i64)]),
            )),
        }
    });
    prim!(b, "system*", 0, VARIADIC, BLOCKS, |c, a| {
        let argv: Vec<CString> = a.iter().enumerate().map(|(i, v)| cstr(*v, "system*", i + 1)).collect::<R<_>>()?;
        if argv.is_empty() {
            return Err(Error::wrong_num_args(o::intern("system*")));
        }
        spawn_wait(c, &argv, true, "system*", a)
    });
    prim!(b, "environ", 0, 1, 0, |c, a| {
        if let Some(&env) = a.first() {
            let new = strings(env, "environ")?;
            super::env::with(|env| env.replace(new));
            return Ok(UNSPECIFIED);
        }
        let all = super::env::with(|env| env.entries());
        Ok(o::list(&all.into_iter().map(|e| super::i18n::locale_text(e.to_bytes(), None)).collect::<Vec<_>>()))
    });
    prim!(b, "getenv", 1, 1, ALLOCATES | READS_STATE, |c, a| {
        let k = cstr(a[0], "getenv", 1)?;
        let v = super::env::with(|env| env.get(k.as_bytes()));
        Ok(v.map_or(FALSE, |v| super::i18n::locale_text(v, None)))
    });
    prim!(b, "setenv", 2, 2, 0, |c, a| {
        let k = cstr(a[0], "setenv", 1)?;
        let v = if a[1].is_true() { Some(cstr(a[1], "setenv", 2)?) } else { None };
        let entry = v.map_or(k.as_bytes().to_vec(), |v| [k.as_bytes(), b"=", v.as_bytes()].concat());
        super::env::with(|env| env.put(CString::new(entry).unwrap()));
        Ok(UNSPECIFIED)
    });
    prim!(b, "putenv", 1, 1, 0, |c, a| {
        let entry = cstr(a[0], "putenv", 1)?;
        super::env::with(|env| env.put(entry));
        Ok(UNSPECIFIED)
    });
    prim!(b, "uname", 0, 0, 0, |c, a| {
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
    prim!(b, "gethostname", 0, 0, 0, |c, a| {
        let mut buf = [0 as libc::c_char; 256];
        check(unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) }, "gethostname", a)?;
        Ok(from_c(buf.as_ptr()))
    });
    prim!(b, "sethostname", 1, 1, 0, |c, a| {
        let s = str_arg(a[0], "sethostname", 1)?;
        check(unsafe { libc::sethostname(s.as_ptr() as *const _, s.len() as _) }, "sethostname", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "getrlimit", 1, 1, 0, |c, a| {
        let res = rlimit_resource(a[0])?;
        let mut r: libc::rlimit = unsafe { std::mem::zeroed() };
        check(unsafe { libc::getrlimit(res, &mut r) }, "getrlimit", a)?;
        let f = |x: libc::rlim_t| if x == libc::RLIM_INFINITY { FALSE } else { fix(x as i64) };
        Ok(o::list(&[f(r.rlim_cur), f(r.rlim_max)]))
    });
    prim!(b, "setrlimit", 3, 3, 0, |c, a| {
        let res = rlimit_resource(a[0])?;
        let f = |v: Value| -> R<libc::rlim_t> {
            if !v.is_true() { Ok(libc::RLIM_INFINITY) } else { Ok(int_arg(v, "setrlimit", 2)? as libc::rlim_t) }
        };
        let r = libc::rlimit { rlim_cur: f(a[1])?, rlim_max: f(a[2])? };
        check(unsafe { libc::setrlimit(res, &r) }, "setrlimit", a)?;
        Ok(UNSPECIFIED)
    });

    // Time.
    prim!(b, "gettimeofday", 0, 0, 0, |c, a| {
        let d = crate::interp::schedule::since_1970();
        Ok(o::cons(fix(d.as_secs() as i64), fix(d.subsec_micros() as i64)))
    });
    prim!(b, "times", 0, 0, 0, |c, a| {
        if crate::interp::schedule::turns() {
            let ns = |d: std::time::Duration| fix(d.as_nanos() as i64);
            let (all, own) = (crate::interp::schedule::elapsed(), crate::interp::schedule::worked());
            return Ok(o::vector(&[ns(all), ns(own), fix(0), fix(0), fix(0)]));
        }
        let mut t: libc::tms = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::times(&mut t) };
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as i64;
        let units = |x: libc::clock_t| fix((x as i64) * (1_000_000_000 / hz));
        Ok(o::vector(&[units(r), units(t.tms_utime), units(t.tms_stime), units(t.tms_cutime), units(t.tms_cstime)]))
    });
    prim!(b, "localtime", 1, 2, 0, |c, a| Ok(localtime(time_arg(a[0], "localtime")?, zone_arg(a, 1, "localtime")?)));
    prim!(b, "gmtime", 1, 1, ALLOCATES, |c, a| {
        let t = time_arg(a[0], "gmtime")?;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::gmtime_r(&t, &mut tm) };
        Ok(tm_vector(&tm, o::string("GMT")))
    });
    prim!(b, "mktime", 1, 2, 0, |c, a| {
        let mut tm = vector_tm(a[0], "mktime")?;
        let zone = zone_arg(a, 1, "mktime")?;
        let (t, name) = with_zone(zone, &mut tm, |tm| unsafe { libc::mktime(tm) });
        let v = tm_vector(&tm, from_c(name.as_ptr()));
        if t == -1 {
            return Err(errno_err("mktime", a.to_vec()));
        }
        Ok(o::cons(super::numbers::from_i128(t as i128)?, v))
    });
    prim!(b, "tzset", 0, 0, 0, |c, a| {
        super::env::with(|_| unsafe { tzset() });
        Ok(UNSPECIFIED)
    });
    prim!(b, "strftime", 2, 2, ALLOCATES | READS_STATE, |c, a| {
        let fmt = locale_cstr(a[0], "strftime", 1)?;
        let mut tm = vector_tm(a[1], "strftime")?;
        // The zone's name goes in the structure, as libguile's bdtime2c does.
        let zone = o::get(a[1], 10);
        let zone = if o::is_string(zone) { CString::new(o::string_to_rust(zone)).ok() } else { None };
        tm.tm_zone = zone.as_ref().map_or(std::ptr::null(), |z| z.as_ptr()) as _;
        let mut cap = 256;
        loop {
            let mut buf = vec![0u8; cap];
            let n = unsafe { libc::strftime(buf.as_mut_ptr() as *mut _, cap, fmt.as_ptr(), &tm) };
            if n > 0 || cap > 1 << 16 || fmt.as_bytes().is_empty() {
                return Ok(super::i18n::locale_text(&buf[..n], None));
            }
            cap *= 4;
        }
    });
    prim!(b, "strptime", 2, 2, ALLOCATES | READS_STATE, |c, a| {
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
            Some(v) if *v != o::UNDEFINED => unsafe { libc::umask(super::c_uint(*v)? as libc::mode_t) },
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
    prim!(b, "readlink", 1, 1, 0, |c, a| {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: the buffer is PATH_MAX bytes; an empty path names the descriptor itself.
        let n = match target(a[0], "readlink", 1)? {
            Target::Path(p) => unsafe { libc::readlink(p.as_ptr(), buf.as_mut_ptr() as *mut _, buf.len()) },
            Target::Fd(fd) => unsafe { super::sys::readlink_fd(fd, buf.as_mut_ptr(), buf.len()) as _ },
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
        let mode = super::c_int(a[1])? as libc::mode_t;
        let r = match target(a[0], "chmod", 1)? {
            Target::Path(p) => unsafe { libc::chmod(p.as_ptr(), mode) },
            Target::Fd(fd) => unsafe { libc::fchmod(fd, mode) },
        };
        check(r, "chmod", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chown", 3, 3, 0, |c, a| {
        let (u, g) = (super::c_int(a[1])? as u32, super::c_int(a[2])? as u32);
        let r = match target(a[0], "chown", 1)? {
            Target::Path(p) => unsafe { libc::chown(p.as_ptr(), u, g) },
            Target::Fd(fd) => unsafe { libc::fchown(fd, u, g) },
        };
        check(r, "chown", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "utime", 1, 6, 0, |c, a| {
        let file = target(a[0], "utime", 1)?;
        let now = crate::interp::schedule::since_1970().as_secs() as i64;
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
        check(unsafe { libc::fsync(super::c_int(a[0])?) }, "fsync", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "close-fdes", 1, 1, 0, |c, a| {
        let fd = super::c_int(a[0])?;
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
        let fd = super::c_int(a[0])?;
        FDES_FINALIZERS.lock().unwrap().entry(fd).or_default().push(o::root(a[1]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "remove-fdes-finalizer!", 2, 2, 0, |c, a| {
        let fd = super::c_int(a[0])?;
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
    prim!(b, "%fdes-finalizers-take!", 1, 1, 0, |c, a| {
        let fd = if super::ports::is_port(a[0]) { super::ports::fd_of(a[0]) } else { super::c_int(a[0])? };
        let l = FDES_FINALIZERS.lock().unwrap().remove(&fd).unwrap_or_default();
        let vals: Vec<Value> = l.iter().rev().map(|r| r.get()).collect();
        let out = o::cons(fix(fd as i64), o::list(&vals));
        l.into_iter().for_each(o::unroot);
        Ok(out)
    });
    prim!(b, "open-fdes", 2, 3, BLOCKS, |c, a| {
        let p = cstr(a[0], "open-fdes", 1)?;
        let flags = super::c_int(a[1])?;
        let mode = opt_int(a, 2, "open-fdes", 0o666)? as libc::c_uint;
        Ok(fix(check(restarting(|| blocking_open(&p, || unsafe { libc::open(p.as_ptr(), flags, mode) }))?, "open-fdes", a)? as i64))
    });
    // The *at family (filesys.c): the first argument is a port or
    // descriptor open on a directory.
    prim!(b, "open-fdes-at", 3, 4, BLOCKS, |c, a| {
        let who = "open-fdes-at";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        let mode = opt_int(a, 3, who, 0o666)? as libc::c_uint;
        let flags = super::c_int(a[2])?;
        Ok(fix(check(restarting(|| blocking(|| unsafe { libc::openat(d, p.as_ptr(), flags, mode) }))?, who, a)? as i64))
    });
    prim!(b, "statat", 2, 3, 0, |c, a| {
        let who = "statat";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        let flags = opt_int(a, 2, who, 0)? as i32 & libc::AT_SYMLINK_NOFOLLOW;
        // SAFETY: an all-zero stat is valid; fstatat fills it.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstatat(d, p.as_ptr(), &mut st, flags) }, who, a)?;
        Ok(super::system::stat_vector_c(&st))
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
        let dir = |v: Value, pos| if !v.is_true() { Ok(libc::AT_FDCWD) } else { fd_of(v, who, pos) };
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
        check(unsafe { libc::fchmodat(d, p.as_ptr(), super::c_int(a[2])? as libc::mode_t, opt_int(a, 3, who, 0)? as i32) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "chown-at", 4, 5, 0, |c, a| {
        let who = "chown-at";
        let (d, p) = (fd_of(a[0], who, 1)?, cstr(a[1], who, 2)?);
        let (u, g) = (super::c_int(a[2])? as u32, super::c_int(a[3])? as u32);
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
        let mode = ty | super::c_int(a[2])? as libc::mode_t;
        check(unsafe { libc::mknod(cstr(a[0], who, 1)?.as_ptr(), mode, int_arg(a[3], who, 4)? as libc::dev_t) }, who, a)?;
        Ok(UNSPECIFIED)
    });
    // filesys.c: #:copy-on-write always (a reflink, or an error), auto
    // (a reflink where the file system has them) or never.
    prim!(b, "copy-file", 2, VARIADIC, BLOCKS, |c, a| {
        let who = "copy-file";
        let (from, to) = (str_arg(a[0], who, 1)?, str_arg(a[1], who, 2)?);
        let mut cow = o::intern("auto");
        let mut i = 2;
        while i < a.len() {
            let v = *a.get(i + 1).ok_or_else(|| Error::misc(Some(who), "Odd length of keyword argument list", vec![]))?;
            if !(o::is_keyword(a[i]) && o::symbol_name(o::get(a[i], 0)) == Some("copy-on-write")) {
                return Err(Error::misc(Some(who), "Unrecognized keyword: ~S", vec![a[i]]));
            }
            cow = v;
            i += 2;
        }
        match o::symbol_name(cow) {
            Some("always") => reflink(&from, &to).map_err(|e| sys_error("copy-file: copy-on-write failed", e, vec![]))?,
            Some("auto" | "never") => {
                std::fs::copy(&from, &to).map_err(|e| sys_error(who, e, a[..2].to_vec()))?;
            }
            _ => return Err(Error::misc(Some(who), "invalid value for #:copy-on-write: ~S", vec![cow])),
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "fcntl", 2, 3, 0, |c, a| {
        let who = "fcntl";
        let fd = fd_of(a[0], who, 1)?;
        let r = unsafe { libc::fcntl(fd, super::c_int(a[1])?, opt_int(a, 2, who, 0)? as libc::c_int) };
        Ok(fix(check(r, who, a)? as i64))
    });
    prim!(b, "flock", 2, 2, BLOCKS, |c, a| {
        let fd = fd_of(a[0], "flock", 1)?;
        let op = super::c_int(a[1])?;
        check(restarting(|| blocking(|| unsafe { libc::flock(fd, op) }))?, "flock", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "sendfile", 3, 4, BLOCKS, |c, a| {
        let who = "sendfile";
        let (out, inp) = (fd_of(a[0], who, 1)?, fd_of(a[1], who, 2)?);
        let count = int_arg(a[2], who, 3)? as usize;
        let mut off = opt_int(a, 3, who, -1)? as libc::off_t;
        // filesys.c: keep going until COUNT bytes went out or the input
        // ends. A read and a write loop on every system: Linux's sendfile
        // is not Darwin's, and Guile has this loop for systems without one.
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0usize;
        while total < count {
            let n = buf.len().min(count - total);
            let r = blocking_fd(inp, libc::POLLIN, || unsafe {
                if off < 0 { libc::read(inp, buf.as_mut_ptr() as *mut _, n) } else { libc::pread(inp, buf.as_mut_ptr() as *mut _, n, off) }
            });
            if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if r < 0 {
                return Err(errno_err(who, a.to_vec()));
            }
            if r == 0 {
                break;
            }
            let mut sent = 0usize;
            while sent < r as usize {
                let w = blocking_fd(out, libc::POLLOUT, || unsafe { libc::write(out, buf.as_ptr().add(sent) as *const _, r as usize - sent) });
                if w < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if w < 0 {
                    return Err(errno_err(who, a.to_vec()));
                }
                sent += w as usize;
            }
            if off >= 0 {
                off += r as libc::off_t;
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
        check(unsafe { libc::tcsetpgrp(fd, super::c_int(a[1])?) }, "tcsetpgrp", a)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "setgroups", 1, 1, 0, |c, a| {
        if !o::is_vector(a[0]) {
            return Err(Error::wrong_type("setgroups", 1, "vector", a[0]));
        }
        let g: Vec<libc::gid_t> = (0..o::len_of(a[0])).map(|i| int_arg(o::get(a[0], i), "setgroups", 1).map(|x| x as libc::gid_t)).collect::<R<_>>()?;
        check(unsafe { libc::setgroups(g.len() as _, g.as_ptr()) }, "setgroups", a)?;
        Ok(UNSPECIFIED)
    });
    // Guile defines these where the system has sched_getaffinity.
    #[cfg(target_os = "linux")]
    {
    prim!(b, "getaffinity", 1, 1, 0, |c, a| {
        // SAFETY: the set is plain bits, filled by the call.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        check(unsafe { libc::sched_getaffinity(super::c_int(a[0])?, std::mem::size_of::<libc::cpu_set_t>(), &mut set) }, "getaffinity", a)?;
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
        check(unsafe { libc::sched_setaffinity(super::c_int(a[0])?, std::mem::size_of::<libc::cpu_set_t>(), &set) }, "setaffinity", a)?;
        Ok(UNSPECIFIED)
    });
    }
    prim!(b, "crypt", 2, 2, 0, |c, a| {
        #[cfg_attr(target_os = "linux", link(name = "crypt"))]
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
        let env = if a[2] == TRUE || !a[2].is_true() { vec![] } else { strings(a[2], &who)? };
        let mut ev: Vec<*const libc::c_char> = env.iter().map(|s| s.as_ptr()).collect();
        ev.push(std::ptr::null());
        // SAFETY: NUL-terminated arrays of NUL-terminated strings that outlive the call.
        unsafe {
            if a[2] == TRUE {
                libc::execvp(file.as_ptr(), av.as_ptr());
            } else if !a[2].is_true() {
                libc::execv(file.as_ptr(), av.as_ptr());
            } else {
                libc::execve(file.as_ptr(), av.as_ptr(), ev.as_ptr());
            }
        }
        Err(errno_err(&who, vec![a[1]]))
    });
    prim!(b, "%mkstemp", 1, 1, 0, |c, a| {
        let t = cstr(a[0], "mkstemp", 1)?;
        let mut buf = t.into_bytes_with_nul();
        let fd = check(unsafe { libc::mkstemp(buf.as_mut_ptr() as *mut _) }, "mkstemp", a)?;
        buf.pop();
        Ok(o::cons(fix(fd as i64), o::string(&String::from_utf8_lossy(&buf))))
    });
    prim!(b, "%pipe", 1, 1, 0, |c, a| {
        let mut fds = [0i32; 2];
        check(unsafe { super::sys::pipe2(fds.as_mut_ptr(), super::c_int(a[0])?) }, "pipe", a)?;
        Ok(o::cons(fix(fds[0] as i64), fix(fds[1] as i64)))
    });
    prim!(b, "mkdtemp", 1, 1, 0, |c, a| {
        let t = cstr(a[0], "mkdtemp", 1)?;
        let mut buf = t.into_bytes_with_nul();
        // POSIX wants six X's at the end; BSD's mkdtemp makes the directory
        // of that very name when there are none.
        if !buf[..buf.len() - 1].ends_with(b"XXXXXX") {
            unsafe { *super::sys::errno_ptr() = libc::EINVAL };
            return Err(errno_err("mkdtemp", a.to_vec()));
        }
        let r = unsafe { libc::mkdtemp(buf.as_mut_ptr() as *mut _) };
        if r.is_null() {
            return Err(errno_err("mkdtemp", a.to_vec()));
        }
        buf.pop();
        Ok(o::string(&String::from_utf8_lossy(&buf)))
    });
    prim!(b, "tmpnam", 0, 0, 0, |c, a| {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        Ok(o::string(&format!("{}/guile-{}-{}", dir, std::process::id(), n)))
    });
    prim!(b, "lstat", 1, 2, 0, |c, a| {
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
    prim!(b, "opendir", 1, 1, 0, |c, a| {
        let d = unsafe { libc::opendir(cstr(a[0], "opendir", 1)?.as_ptr()) };
        if d.is_null() {
            return Err(errno_err("opendir", a.to_vec()));
        }
        let v = o::alloc_object(dir_type(), 1, Value::fix(0));
        o::set_raw(v, 0, d as u64);
        Ok(v)
    });
    prim!(b, "directory-stream?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], dir_type()))));
    prim!(b, "readdir", 1, 1, 0, |c, a| {
        let d = dir_arg(a[0], "readdir")?;
        unsafe { *super::sys::errno_ptr() = 0 };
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
    prim!(b, "strerror", 1, 1, ALLOCATES | READS_STATE, |c, a| {
        Ok(o::string(&super::system::strerror(super::c_int(a[0])?)))
    });
    prim!(b, "ttyname", 1, 1, 0, |c, a| {
        let fd = fd_of(a[0], "ttyname", 1)?;
        let p = unsafe { libc::ttyname(fd) };
        if p.is_null() {
            return Err(errno_err("ttyname", a.to_vec()));
        }
        Ok(from_c(p))
    });
    prim!(b, "ctermid", 0, 0, 0, |c, a| Ok(o::string("/dev/tty")));

    // Locale and gettext (no message catalogs: messages are returned as is).
    prim!(b, "setlocale", 1, 2, 0, |c, a| {
        let cat = super::c_int(a[0])?;
        let r = match a.get(1) {
            Some(v) if *v != o::UNDEFINED => {
                let name = cstr(*v, "setlocale", 2)?;
                let mut r = std::ptr::null_mut();
                for n in super::sys::locale_names(&name) {
                    r = unsafe { libc::setlocale(cat, n.as_ptr()) };
                    if !r.is_null() {
                        break;
                    }
                }
                r
            }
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
    prim!(b, "gettext", 1, 3, 0, |c, a| Ok(a[0]));
    prim!(b, "ngettext", 3, 5, 0, |c, a| {
        let n = super::numbers::to_i128(a[2]).unwrap_or(0);
        Ok(if n == 1 { a[0] } else { a[1] })
    });
    prim!(b, "textdomain", 0, 1, 0, |c, a| Ok(a.first().copied().filter(|v| *v != o::UNDEFINED).unwrap_or_else(|| o::string("messages"))));
    prim!(b, "bindtextdomain", 1, 2, 0, |c, a| Ok(a.get(1).copied().filter(|v| *v != o::UNDEFINED).unwrap_or(FALSE)));
    prim!(b, "bind-textdomain-codeset", 1, 2, 0, |c, a| Ok(a.get(1).copied().filter(|v| *v != o::UNDEFINED).unwrap_or(FALSE)));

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
        let _ = c.flush_all();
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

    // Guile 3.0.12's (system linux) loads this on Linux only.
    #[cfg(target_os = "linux")]
    {
        b.begin_extension("scm_init_linux_builtins");
        prim!(b, "clone", 1, 1, BLOCKS, |c, a| {
            let flags = super::to_ulong(a[0])?;
            // SAFETY: clone(2) with no new stack: a fork whose sharing
            // the flags choose (libguile/linux.c passes zeros the same way).
            fork_with("clone", a.to_vec(), || unsafe {
                libc::syscall(libc::SYS_clone, flags as libc::c_ulong, 0usize, 0usize, 0usize, 0usize) as libc::pid_t
            })
        });
        prim!(b, "unshare", 1, 1, BLOCKS, |c, a| {
            let flags = super::c_int(a[0])?;
            let r = blocking_sched(|| unsafe { libc::unshare(flags) });
            check(r, "unshare", a)?;
            Ok(UNSPECIFIED)
        });
        b.end_extension();
    }
    let _ = NIL;
}

/// A copy of `from` at `to` sharing its blocks (FICLONE; clonefile on
/// macOS), with the mode of `from`.
fn reflink(from: &str, to: &str) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;
        let src = std::fs::File::open(from)?;
        let mode = src.metadata()?.permissions().mode() & 0o7777;
        let dst = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(to)?;
        // SAFETY: two open descriptors.
        if unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE, src.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let (f, t) = (CString::new(from)?, CString::new(to)?);
        // SAFETY: two NUL-terminated paths.
        if unsafe { libc::clonefile(f.as_ptr(), t.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Runs `f` (fork(2) or clone(2)) with the other threads stopped where
/// the collector can scan them; the child continues on this thread alone.
/// Every lock is taken once they are stopped: a thread that waits for one
/// does not stop.
fn fork_with(who: &str, args: Vec<Value>, f: impl FnOnce() -> libc::pid_t) -> R<Value> {
    let pid = crate::interp::thread::exclusive(|| {
        super::threads::wait_started();
        let prefetch = crate::interp::load::hold_prefetch();
        let jit = crate::jit::pause();
        let (events, forkers) = super::tasks::hold();
        crate::heap::fork(|| {
            // The last one: a thread may allocate with another lock held.
            let lock = crate::AllocatorForkLock::take();
            let pid = f();
            if pid == 0 {
                lock.child();
                jit.child();
                events.child();
                forkers.child();
                prefetch.child();
                crate::interp::schedule::child();
            }
            pid
        })
    });
    match pid {
        None => Err(Error::misc(Some(who), "cannot stop the other threads from here", vec![])),
        Some(-1) => Err(errno_err(who, args)),
        Some(0) => {
            super::threads::after_fork();
            super::asyncs::after_fork();
            Ok(fix(0))
        }
        Some(pid) => Ok(fix(pid as i64)),
    }
}

/// The type of getrlimit's resource argument: glibc's enum, Darwin's int.
#[cfg(target_os = "linux")]
type RlimitResource = libc::__rlimit_resource_t;
#[cfg(target_os = "macos")]
type RlimitResource = libc::c_int;

fn rlimit_resource(v: Value) -> R<RlimitResource> {
    // `RLIMIT_<NAME>` where the system has it (Guile: where the headers do).
    let named = o::symbol_name(v).and_then(|n| cvar(&format!("RLIMIT_{}", n.to_uppercase())));
    match named {
        Some(r) => Ok(r as RlimitResource),
        None if v.is_fix() => Ok(v.fix_val() as RlimitResource),
        None => Err(Error::wrong_type("getrlimit", 1, "resource", v)),
    }
}
