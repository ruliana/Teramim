//! The epoll primitives of the Fibers library (its C extension
//! `fibers-epoll`, extensions/epoll.c), so that the unmodified library
//! runs: `(dynamic-call "init_fibers_epoll" ...)` defines these
//! (kernel.scm `dynamic-call`). File descriptors in and out; the
//! library's `(fibers epoll)` wraps them.

use super::system::sys_error;
use super::{BLOCKS, Builder, Error, R, int_arg};
use crate::object::{UNDEFINED, UNSPECIFIED, Value};
use crate::runtime::bytevectors as bv;
use crate::prim;

const INIT: &str = "init_fibers_epoll";

fn errno_err(who: &str) -> Error {
    sys_error(who, std::io::Error::last_os_error(), vec![])
}

fn fd_arg(v: Value, who: &str, pos: usize) -> R<i32> {
    Ok(int_arg(v, who, pos)? as i32)
}

pub fn register(b: &mut Builder) {
    b.begin_extension(INIT);
    prim!(b, "primitive-epoll-create", 1, 1, 0, |c, a| {
        let flags = if a[0].is_true() { libc::EPOLL_CLOEXEC } else { 0 };
        // SAFETY: epoll_create1 takes flags only.
        let fd = unsafe { libc::epoll_create1(flags) };
        if fd < 0 {
            return Err(errno_err("epoll-create"));
        }
        Ok(Value::fix(fd as i64))
    });
    // The fd itself is the event's data.
    prim!(b, "primitive-epoll-ctl", 3, 4, 0, |c, a| {
        let who = "primitive-epoll-ctl";
        let (epfd, op, fd) = (fd_arg(a[0], who, 1)?, fd_arg(a[1], who, 2)?, fd_arg(a[2], who, 3)?);
        let events = match a.get(3).copied().filter(|&v| v != UNDEFINED) {
            Some(v) => int_arg(v, who, 4)? as u32,
            None if op == libc::EPOLL_CTL_DEL => 0,
            None => return Err(Error::misc(Some(who), "missing events arg", vec![])),
        };
        let mut ev = libc::epoll_event { events, u64: fd as u32 as u64 };
        // SAFETY: epoll_ctl reads one event.
        if unsafe { libc::epoll_ctl(epfd, op, fd, &mut ev) } != 0 {
            return Err(errno_err(who));
        }
        Ok(UNSPECIFIED)
    });
    // (primitive-epoll-wait epfd wakefd wokefd eventsv timeout): wait at
    // most `timeout` internal time units (negative: forever) and write
    // the events into the bytevector; the number written. A byte written
    // to `wakefd` ends the wait, and so does an async for this thread;
    // the wake pipe's own event (`wokefd`) is drained and left out.
    prim!(b, "primitive-epoll-wait", 5, 5, BLOCKS, |c, a| {
        let who = "primitive-epoll-wait";
        let (epfd, wakefd, wokefd) = (fd_arg(a[0], who, 1)?, fd_arg(a[1], who, 2)?, fd_arg(a[2], who, 3)?);
        if !bv::is_bv(a[3]) {
            return Err(Error::wrong_type(who, 2, "bytevector", a[3]));
        }
        let buf = bv::bytes(a[3]);
        let size = std::mem::size_of::<libc::epoll_event>();
        if buf.len() % size != 0 {
            return Err(Error::out_of_range(who, 2, a[3]));
        }
        let events = buf.as_mut_ptr() as *mut libc::epoll_event;
        let max = (buf.len() / size) as i32;
        let timeout = int_arg(a[4], who, 5)?;
        let millis = if timeout < 0 { -1 } else { (timeout / 1_000_000).min(i32::MAX as i64) as i32 };
        let mut n = if millis == 0 {
            // SAFETY: epoll_wait writes at most `max` events.
            unsafe { libc::epoll_wait(epfd, events, max, 0) }
        } else {
            let _s = super::asyncs::sleeping(Box::new(move || {
                // SAFETY: one byte to the wake pipe; a full pipe is awake.
                unsafe { libc::write(wakefd, [0u8].as_ptr() as *const libc::c_void, 1) };
            }));
            if super::asyncs::interrupted() {
                return Ok(Value::fix(0));
            }
            // SAFETY: as above; the bytevector does not move.
            crate::interp::thread::blocking(|| unsafe { libc::epoll_wait(epfd, events, max, millis) })
        };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                return Ok(Value::fix(0));
            }
            return Err(errno_err(who));
        }
        // SAFETY: the kernel wrote `n` events.
        let evs = unsafe { std::slice::from_raw_parts_mut(events, n as usize) };
        if let Some(i) = evs.iter().position(|e| e.u64 as i32 == wokefd) {
            evs.copy_within(i + 1.., i);
            n -= 1;
            let mut zeroes = [0u8; 32];
            // SAFETY: drain the non-blocking wake pipe; errors end it.
            while unsafe { libc::read(wokefd, zeroes.as_mut_ptr() as *mut libc::c_void, 32) } == 32 {}
        }
        Ok(Value::fix(n as i64))
    });
    prim!(b, "primitive-epoll-wake", 1, 1, 0, |c, a| {
        let fd = fd_arg(a[0], "primitive-epoll-wake", 1)?;
        // SAFETY: one byte to a pipe.
        let r = unsafe { libc::write(fd, [0u8].as_ptr() as *const libc::c_void, 1) };
        let e = std::io::Error::last_os_error().raw_os_error();
        if r <= 0 && e != Some(libc::EAGAIN) {
            return Err(errno_err("primitive-epoll-wake"));
        }
        Ok(UNSPECIFIED)
    });
    b.end_extension();
    let ev = std::mem::size_of::<libc::epoll_event>();
    for (name, v) in [
        ("%sizeof-struct-epoll-event", ev as i64),
        ("%offsetof-struct-epoll-event-fd", std::mem::offset_of!(libc::epoll_event, u64) as i64),
        ("EPOLLIN", libc::EPOLLIN as i64),
        ("EPOLLOUT", libc::EPOLLOUT as i64),
        ("EPOLLRDHUP", libc::EPOLLRDHUP as i64),
        ("EPOLLPRI", libc::EPOLLPRI as i64),
        ("EPOLLERR", libc::EPOLLERR as i64),
        ("EPOLLHUP", libc::EPOLLHUP as i64),
        ("EPOLLET", libc::EPOLLET as u32 as i64),
        ("EPOLLONESHOT", libc::EPOLLONESHOT as i64),
        ("EPOLL_CTL_ADD", libc::EPOLL_CTL_ADD as i64),
        ("EPOLL_CTL_MOD", libc::EPOLL_CTL_MOD as i64),
        ("EPOLL_CTL_DEL", libc::EPOLL_CTL_DEL as i64),
    ] {
        super::define_extension_value(INIT, name, Value::fix(v));
    }
}
