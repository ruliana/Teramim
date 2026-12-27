//! The epoll primitives of the Fibers library (its C extension
//! `fibers-epoll`, extensions/epoll.c), so that the unmodified library
//! runs: `(dynamic-call "init_fibers_epoll" ...)` defines these
//! (kernel.scm `dynamic-call`). File descriptors in and out; the
//! library's `(fibers epoll)` wraps them.
//!
//! The interface is epoll's. Linux has epoll; macOS has kqueue, which
//! `backend` makes look like it (one-shot and edge-triggered, an event
//! per descriptor and direction). The events cross to Scheme as `Event`
//! records on both systems, with the flag values of Linux's epoll.h.

use super::system::sys_error;
use super::{BLOCKS, Builder, Error, int_arg};
use crate::object::{UNDEFINED, UNSPECIFIED, Value};
use crate::runtime::bytevectors as bv;
use crate::prim;

const INIT: &str = "init_fibers_epoll";

const EPOLLIN: u32 = 0x1;
const EPOLLPRI: u32 = 0x2;
const EPOLLOUT: u32 = 0x4;
const EPOLLERR: u32 = 0x8;
const EPOLLHUP: u32 = 0x10;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_DEL: i32 = 2;
const EPOLL_CTL_MOD: i32 = 3;

/// What the library reads from the events bytevector.
#[repr(C)]
#[derive(Clone, Copy)]
struct Event {
    events: u32,
    fd: i32,
}

/// The set of events is itself a descriptor that is ready when one is.
fn readable(fd: i32) -> libc::pollfd {
    libc::pollfd { fd, events: libc::POLLIN, revents: 0 }
}

#[cfg(target_os = "linux")]
mod backend {
    use super::*;
    use std::io::{Error, Result};

    pub fn create(cloexec: bool) -> Result<i32> {
        // SAFETY: epoll_create1 takes flags only.
        let fd = unsafe { libc::epoll_create1(if cloexec { libc::EPOLL_CLOEXEC } else { 0 }) };
        if fd < 0 { Err(Error::last_os_error()) } else { Ok(fd) }
    }

    /// The fd itself is the event's data.
    pub fn ctl(ep: i32, op: i32, fd: i32, events: u32) -> Result<()> {
        let mut ev = libc::epoll_event { events, u64: fd as u32 as u64 };
        // SAFETY: epoll_ctl reads one event.
        if unsafe { libc::epoll_ctl(ep, op, fd, &mut ev) } != 0 { Err(Error::last_os_error()) } else { Ok(()) }
    }

    pub fn wait(ep: i32, out: &mut [Event], millis: i32) -> Result<usize> {
        let mut buf = vec![libc::epoll_event { events: 0, u64: 0 }; out.len()];
        // SAFETY: epoll_wait writes at most `buf.len()` events.
        let n = crate::interp::thread::blocking_fds(&[readable(ep)], millis, |millis| unsafe { libc::epoll_wait(ep, buf.as_mut_ptr(), buf.len() as i32, millis) });
        if n < 0 {
            return Err(Error::last_os_error());
        }
        for (o, e) in out.iter_mut().zip(&buf[..n as usize]) {
            *o = Event { events: e.events, fd: e.u64 as i32 };
        }
        Ok(n as usize)
    }
}

#[cfg(target_os = "macos")]
mod backend {
    use super::*;
    use std::io::{Error, Result};

    pub fn create(cloexec: bool) -> Result<i32> {
        // SAFETY: kqueue takes nothing.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        if cloexec {
            // SAFETY: a descriptor just made.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        Ok(fd)
    }

    fn change(kq: i32, fd: i32, filter: i16, flags: u16, udata: u32) -> Result<()> {
        // SAFETY: an all-zero kevent is valid; the call reads one change.
        let mut ke: libc::kevent = unsafe { std::mem::zeroed() };
        ke.ident = fd as usize;
        ke.filter = filter;
        ke.flags = flags;
        ke.udata = udata as usize as *mut libc::c_void;
        // SAFETY: with no room for events the call only applies the change.
        if unsafe { libc::kevent(kq, &ke, 1, std::ptr::null_mut(), 0, std::ptr::null()) } != 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// A descriptor has one registration per direction; `events` says
    /// which are armed. `udata` keeps the flags, for `wait`.
    pub fn ctl(kq: i32, op: i32, fd: i32, events: u32) -> Result<()> {
        let dirs = [(libc::EVFILT_READ, EPOLLIN | EPOLLRDHUP | EPOLLPRI), (libc::EVFILT_WRITE, EPOLLOUT)];
        let gone = |e: &Error| e.raw_os_error() == Some(libc::ENOENT);
        let mut missing = 0;
        for (filter, mask) in dirs {
            if op != EPOLL_CTL_DEL && events & mask != 0 {
                let mut fl = libc::EV_ADD | libc::EV_ENABLE;
                if events & EPOLLONESHOT != 0 {
                    fl |= libc::EV_ONESHOT;
                }
                if events & EPOLLET != 0 {
                    fl |= libc::EV_CLEAR;
                }
                change(kq, fd, filter, fl, events & (EPOLLONESHOT | EPOLLET))?;
            } else {
                match change(kq, fd, filter, libc::EV_DELETE, 0) {
                    Err(e) if gone(&e) => missing += 1,
                    r => r?,
                }
            }
        }
        // epoll_ctl(DEL) of a descriptor that is not registered fails.
        if op == EPOLL_CTL_DEL && missing == 2 { Err(Error::from_raw_os_error(libc::ENOENT)) } else { Ok(()) }
    }

    pub fn wait(kq: i32, out: &mut [Event], millis: i32) -> Result<usize> {
        let mut buf: Vec<libc::kevent> = vec![unsafe { std::mem::zeroed() }; out.len()];
        let n = crate::interp::thread::blocking_fds(&[readable(kq)], millis, |millis| {
            let ts = libc::timespec { tv_sec: (millis / 1000) as _, tv_nsec: (millis % 1000) as i64 * 1_000_000 };
            let tsp = if millis < 0 { std::ptr::null() } else { &ts as *const _ };
            // SAFETY: the kernel writes at most `buf.len()` events.
            unsafe { libc::kevent(kq, std::ptr::null(), 0, buf.as_mut_ptr(), buf.len() as i32, tsp) }
        });
        if n < 0 {
            return Err(Error::last_os_error());
        }
        for (o, k) in out.iter_mut().zip(&buf[..n as usize]) {
            let eof = k.flags & libc::EV_EOF != 0;
            let mut events = match k.filter {
                libc::EVFILT_READ => EPOLLIN | if eof { EPOLLRDHUP | EPOLLHUP } else { 0 },
                _ => EPOLLOUT | if eof { EPOLLHUP } else { 0 },
            };
            if k.flags & libc::EV_ERROR != 0 {
                events |= EPOLLERR;
            }
            let fd = k.ident as i32;
            // A one-shot registration disarms the whole descriptor in
            // epoll: drop the other direction too.
            if k.udata as usize as u32 & EPOLLONESHOT != 0 {
                let other = if k.filter == libc::EVFILT_READ { libc::EVFILT_WRITE } else { libc::EVFILT_READ };
                let _ = change(kq, fd, other, libc::EV_DELETE, 0);
            }
            *o = Event { events, fd };
        }
        Ok(n as usize)
    }
}

fn errno_err(who: &str, e: std::io::Error) -> Error {
    sys_error(who, e, vec![])
}

pub fn register(b: &mut Builder) {
    b.begin_extension(INIT);
    prim!(b, "primitive-epoll-create", 1, 1, 0, |c, a| match backend::create(a[0].is_true()) {
        Ok(fd) => Ok(Value::fix(fd as i64)),
        Err(e) => Err(errno_err("epoll-create", e)),
    });
    prim!(b, "primitive-epoll-ctl", 3, 4, 0, |c, a| {
        let who = "primitive-epoll-ctl";
        let (epfd, op, fd) = (super::c_int(a[0])?, super::c_int(a[1])?, super::c_int(a[2])?);
        let events = match a.get(3).copied().filter(|&v| v != UNDEFINED) {
            Some(v) => super::c_int(v)? as u32,
            None if op == EPOLL_CTL_DEL => 0,
            None => return Err(Error::misc(Some(who), "missing events arg", vec![])),
        };
        backend::ctl(epfd, op, fd, events).map_err(|e| errno_err(who, e))?;
        Ok(UNSPECIFIED)
    });
    // (primitive-epoll-wait epfd wakefd wokefd eventsv timeout): wait at
    // most `timeout` internal time units (negative: forever) and write
    // the events into the bytevector; the number written. A byte written
    // to `wakefd` ends the wait, and so does an async for this thread;
    // the wake pipe's own event (`wokefd`) is drained and left out.
    prim!(b, "primitive-epoll-wait", 5, 5, BLOCKS, |c, a| {
        let who = "primitive-epoll-wait";
        let (epfd, wakefd, wokefd) = (super::c_int(a[0])?, super::c_int(a[1])?, super::c_int(a[2])?);
        if !bv::is_bv(a[3]) {
            return Err(Error::wrong_type(who, 2, "bytevector", a[3]));
        }
        let buf = bv::bytes(a[3]);
        let size = std::mem::size_of::<Event>();
        if buf.len() % size != 0 {
            return Err(Error::out_of_range(who, 2, a[3]));
        }
        // SAFETY: the bytevector holds whole `Event`s; it does not move.
        let evs = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut Event, buf.len() / size) };
        let timeout = int_arg(a[4], who, 5)?;
        let millis = if timeout < 0 { -1 } else { (timeout / 1_000_000).min(i32::MAX as i64) as i32 };
        let r = if millis == 0 {
            backend::wait(epfd, evs, 0)
        } else {
            let _s = super::asyncs::sleeping(Box::new(move || {
                // SAFETY: one byte to the wake pipe; a full pipe is awake.
                unsafe { libc::write(wakefd, [0u8].as_ptr() as *const libc::c_void, 1) };
            }));
            if super::asyncs::interrupted() {
                return Ok(Value::fix(0));
            }
            backend::wait(epfd, evs, millis)
        };
        let mut n = match r {
            Ok(n) => n,
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => return Ok(Value::fix(0)),
            Err(e) => return Err(errno_err(who, e)),
        };
        if let Some(i) = evs[..n].iter().position(|e| e.fd == wokefd) {
            evs.copy_within(i + 1..n, i);
            n -= 1;
            let mut zeroes = [0u8; 32];
            // SAFETY: drain the non-blocking wake pipe; errors end it.
            while unsafe { libc::read(wokefd, zeroes.as_mut_ptr() as *mut libc::c_void, 32) } == 32 {}
        }
        Ok(Value::fix(n as i64))
    });
    prim!(b, "primitive-epoll-wake", 1, 1, 0, |c, a| {
        let fd = super::c_int(a[0])?;
        // SAFETY: one byte to a pipe.
        let r = unsafe { libc::write(fd, [0u8].as_ptr() as *const libc::c_void, 1) };
        let e = std::io::Error::last_os_error();
        if r <= 0 && e.raw_os_error() != Some(libc::EAGAIN) {
            return Err(errno_err("primitive-epoll-wake", e));
        }
        Ok(UNSPECIFIED)
    });
    b.end_extension();
    for (name, v) in [
        ("%sizeof-struct-epoll-event", std::mem::size_of::<Event>() as i64),
        ("%offsetof-struct-epoll-event-fd", std::mem::offset_of!(Event, fd) as i64),
        ("EPOLLIN", EPOLLIN as i64),
        ("EPOLLOUT", EPOLLOUT as i64),
        ("EPOLLRDHUP", EPOLLRDHUP as i64),
        ("EPOLLPRI", EPOLLPRI as i64),
        ("EPOLLERR", EPOLLERR as i64),
        ("EPOLLHUP", EPOLLHUP as i64),
        ("EPOLLET", EPOLLET as i64),
        ("EPOLLONESHOT", EPOLLONESHOT as i64),
        ("EPOLL_CTL_ADD", EPOLL_CTL_ADD as i64),
        ("EPOLL_CTL_MOD", EPOLL_CTL_MOD as i64),
        ("EPOLL_CTL_DEL", EPOLL_CTL_DEL as i64),
    ] {
        super::define_extension_value(INIT, name, Value::fix(v));
    }
}
