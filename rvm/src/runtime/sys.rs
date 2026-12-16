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
