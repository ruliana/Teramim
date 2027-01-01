//! Sockets, the network database and descriptor polling (libguile's
//! socket.c, net_db.c, poll.c and filesys.c's `select`).
//!
//! A socket is a file port, unbuffered and named `socket`. A socket
//! address is a vector: `#(AF_INET address port)`, `#(AF_INET6 address
//! port flowinfo scope-id)` or `#(AF_UNIX path)`, addresses and ports in
//! host byte order.

use super::asyncs::{self, Interrupted, wait};
use super::bytevectors as bv;
use super::system::{str_arg, sys_error};
use super::{ALLOCATES, BLOCKS, Builder, Error, PURE, R, READS_STATE, VARIADIC, int_arg, ports};
use crate::interp::thread::{blocking, blocking_fd, blocking_fds, blocking_sched};
use crate::object::{self as o, FALSE, NIL, TRUE, UNDEFINED, UNSPECIFIED, Value};
use crate::prim;
use std::ffi::{CStr, CString};

fn is_fifo(fd: i32) -> bool {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::fstat(fd, &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFIFO }
}

fn errno_err(who: &str) -> Error {
    sys_error(who, std::io::Error::last_os_error(), vec![])
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn opt(a: &[Value], i: usize) -> Option<Value> {
    a.get(i).copied().filter(|&v| v != UNDEFINED)
}

fn opt_int(a: &[Value], i: usize, who: &str) -> R<i64> {
    opt(a, i).map_or(Ok(0), |v| int_arg(v, who, i + 1))
}

/// The descriptor of an open file port (SCM_VALIDATE_OPFPORT).
fn sock_fd(v: Value, who: &str) -> R<i32> {
    ports::open_file_fd(v).ok_or_else(|| Error::wrong_type(who, 1, "open file port", v))
}

/// The bytes to receive into.
fn mut_bytes_arg<'a>(v: Value, who: &str) -> R<&'a mut [u8]> {
    Ok(bv::bytes(bv::mut_bv_arg(v, who, 1)?))
}

fn bytes_arg<'a>(v: Value, who: &str) -> R<&'a mut [u8]> {
    if bv::is_bv(v) { Ok(bv::bytes(v)) } else { Err(Error::wrong_type(who, 1, "bytevector", v)) }
}

/// A call that sends or receives, with `flags`.
fn transfer(fd: i32, events: libc::c_short, flags: i32, mut f: impl FnMut() -> isize) -> Result<isize, Interrupted> {
    wait(|| if flags & libc::MSG_DONTWAIT != 0 { blocking_sched(&mut f) } else { blocking_fd(fd, events, &mut f) })
}

/// `f` with descriptor `fd`, which has `flags`, not waiting. (macOS has no
/// flag of send(2) for that: it ignores MSG_DONTWAIT.)
fn without_waiting<T>(fd: i32, flags: i32, f: impl FnOnce() -> T) -> T {
    // SAFETY: fcntl(2) with an integer.
    let set = |flags: i32| unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    set(flags | libc::O_NONBLOCK);
    let r = f();
    let e = errno();
    set(flags);
    // SAFETY: the calling thread's errno.
    unsafe { *super::sys::errno_ptr() = e };
    r
}

/// `transfer` for `f`, which sends the part of `len` bytes that starts at an
/// offset. In turns it may not wait, as a send does for room for all of them:
/// it sends what there is room for, until all are sent or an async comes, which
/// is when a send that waits returns too.
fn send(fd: i32, flags: i32, len: usize, f: impl Fn(usize) -> isize) -> Result<isize, Interrupted> {
    // SAFETY: fcntl(2) without an argument.
    let state = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    let waits = flags & libc::MSG_DONTWAIT == 0 && state & libc::O_NONBLOCK == 0;
    if !(crate::interp::schedule::turns() && waits) {
        return transfer(fd, libc::POLLOUT, flags, || f(0));
    }
    let mut sent = 0;
    loop {
        match transfer(fd, libc::POLLOUT, flags, || without_waiting(fd, state, || f(sent))) {
            Ok(-1) if errno() == libc::EAGAIN => blocking_sched(crate::interp::schedule::turn),
            Err(_) | Ok(-1) if sent > 0 => return Ok(sent as isize),
            Ok(n) if n >= 0 && sent + (n as usize) < len => sent += n as usize,
            Ok(n) if n >= 0 => return Ok(sent as isize + n),
            r => return r,
        }
    }
}

/// connect(2). In turns it does not wait itself: the socket is writable
/// once the connection is made, or was refused. After an async (AGAIN) too:
/// the connection goes on being made, and macOS says so (EALREADY, or
/// EISCONN whether it is made or not).
fn connect(who: &str, a: &[Value], mut again: bool) -> R<Value> {
    let fd = sock_fd(a[0], who)?;
    let (addr, _) = address_args(a[1], &a[2..], 2, who)?;
    // SAFETY: fcntl(2) without an argument.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: connect(2) reads the address.
    let call = || unsafe { libc::connect(fd, addr.ptr(), addr.len) };
    let made = |r: i32, again: bool| {
        if r < 0 && (errno() == libc::EALREADY || again && errno() == libc::EISCONN) { connected(fd) } else { Ok(r) }
    };
    let r = if flags & libc::O_NONBLOCK != 0 {
        Ok(call())
    } else if crate::interp::schedule::turns() {
        without_waiting(fd, flags, || match call() {
            -1 if errno() == libc::EINPROGRESS => connected(fd),
            r => made(r, again),
        })
    } else {
        wait(|| {
            let r = blocking(call);
            again |= r < 0 && errno() == libc::EINTR;
            r
        })
        .and_then(|r| made(r, again))
    };
    match r {
        Err(Interrupted) => Err(asyncs::resume("%rvm-connect-rest", a)),
        // A non-blocking socket that has not connected yet.
        Ok(-1) if matches!(errno(), libc::EINPROGRESS | libc::EAGAIN) => Ok(FALSE),
        Ok(-1) => Err(errno_err(who)),
        Ok(_) => Ok(TRUE),
    }
}

/// The result of the connection that socket `fd` is making.
fn connected(fd: i32) -> Result<i32, Interrupted> {
    let mut pfd = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
    // SAFETY: poll(2) on one local pollfd.
    wait(|| blocking_fds(&[pfd], -1, |millis| unsafe { libc::poll(&mut pfd, 1, millis) }))?;
    let (mut e, mut len) = (0i32, 4);
    // SAFETY: SO_ERROR is an int.
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut e).cast(), &mut len) };
    unsafe { *super::sys::errno_ptr() = e };
    Ok(if e == 0 { 0 } else { -1 })
}

// ---------------------------------------------------------------- addresses

const SUN_PATH: usize = std::mem::offset_of!(libc::sockaddr_un, sun_path);

/// A C socket address: its bytes, at least as long as the largest
/// address structure, and the length the system call gets.
struct Sockaddr {
    bytes: Vec<u8>,
    len: libc::socklen_t,
}

impl Sockaddr {
    fn of<T>(x: &T) -> Sockaddr {
        let n = std::mem::size_of::<T>();
        // SAFETY: reads the bytes of a plain C structure.
        let bytes = unsafe { std::slice::from_raw_parts(x as *const T as *const u8, n) }.to_vec();
        Sockaddr { bytes, len: n as libc::socklen_t }
    }
    fn ptr(&self) -> *const libc::sockaddr {
        self.bytes.as_ptr() as *const libc::sockaddr
    }
}

fn ipv6_bytes(v: Value, who: &str, pos: usize) -> R<[u8; 16]> {
    let bad = || Error::out_of_range(who, pos, v);
    if !super::numbers::is_exact_integer(v) {
        return Err(Error::wrong_type(who, pos, "exact integer", v));
    }
    let text = super::numbers::number_to_string(v, 16)?;
    Ok(u128::from_str_radix(&text, 16).map_err(|_| bad())?.to_be_bytes())
}

fn ipv6_value(b: &[u8; 16]) -> Value {
    let n = super::numbers::parse(&u128::from_be_bytes(*b).to_string(), 10).expect("an integer");
    super::numbers::val(n)
}

fn ulong(v: Value, who: &str, pos: usize) -> R<u64> {
    super::to_ulong(v).map_err(|_| Error::wrong_type(who, pos, "unsigned integer", v))
}

fn inet(addr: u64, port: i64) -> Sockaddr {
    // SAFETY: an all-zero sockaddr_in is valid.
    let mut s: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    s.sin_family = libc::AF_INET as libc::sa_family_t;
    s.sin_addr.s_addr = (addr as u32).to_be();
    s.sin_port = (port as u16).to_be();
    Sockaddr::of(&s)
}

fn inet6(addr: [u8; 16], port: i64, flowinfo: u64, scope: u64) -> Sockaddr {
    // SAFETY: an all-zero sockaddr_in6 is valid.
    let mut s: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
    s.sin6_family = libc::AF_INET6 as libc::sa_family_t;
    s.sin6_addr.s6_addr = addr;
    s.sin6_port = (port as u16).to_be();
    s.sin6_flowinfo = flowinfo as u32;
    s.sin6_scope_id = scope as u32;
    Sockaddr::of(&s)
}

/// A path of any length, NUL bytes included (Linux's abstract sockets).
fn unix(path: &[u8]) -> Sockaddr {
    let mut bytes = vec![0u8; (SUN_PATH + path.len() + 1).max(std::mem::size_of::<libc::sockaddr_un>())];
    // SAFETY: an all-zero sockaddr_un is valid; its family sits where the system puts it.
    let mut head: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    head.sun_family = libc::AF_UNIX as libc::sa_family_t;
    bytes[..SUN_PATH].copy_from_slice(unsafe { std::slice::from_raw_parts(&head as *const _ as *const u8, SUN_PATH) });
    bytes[SUN_PATH..SUN_PATH + path.len()].copy_from_slice(path);
    Sockaddr { bytes, len: (SUN_PATH + path.len()) as libc::socklen_t }
}

/// socket.c's scm_fill_sockaddr: family, address and the arguments after
/// it; returns the address and how many of `args` it took.
fn fill_sockaddr(fam: i64, address: Value, args: &[Value], pos: usize, who: &str) -> R<(Sockaddr, usize)> {
    let port = |args: &[Value]| match args.first() {
        Some(&p) => int_arg(p, who, pos + 1),
        None => Err(Error::wrong_type_pos(who, pos + 1, NIL)),
    };
    match fam as i32 {
        libc::AF_INET => Ok((inet(ulong(address, who, pos)?, port(args)?), 1)),
        libc::AF_INET6 => {
            let p = port(args)?;
            let flowinfo = args.get(1).map_or(Ok(0), |&v| ulong(v, who, pos + 2))?;
            let scope = args.get(2).map_or(Ok(0), |&v| ulong(v, who, pos + 3))?;
            Ok((inet6(ipv6_bytes(address, who, pos)?, p, flowinfo, scope), args.len().min(3)))
        }
        libc::AF_UNIX => Ok((unix(str_arg(address, who, pos)?.as_bytes()), 0)),
        _ => Err(Error::throw("out-of-range", Some(who), "Value out of range: ~S", vec![Value::fix(fam)], Some(vec![Value::fix(fam)]))),
    }
}

/// socket.c's scm_to_sockaddr: an address vector.
fn to_sockaddr(v: Value) -> R<Sockaddr> {
    let who = "scm_to_sockaddr";
    if !o::is_vector(v) {
        return Err(Error::wrong_type_pos(who, 1, v));
    }
    let n = o::len_of(v);
    let at = |i: usize| o::get(v, i);
    let shape = |want: usize, what: &str| {
        if n == want { Ok(()) } else { Err(Error::misc(Some(who), &format!("invalid {} address representation: ~A", what), vec![v])) }
    };
    let fam = if n > 0 { int_arg(at(0), who, 1)? } else { -1 };
    match fam as i32 {
        libc::AF_INET => {
            shape(3, "inet")?;
            Ok(inet(ulong(at(1), who, 1)?, int_arg(at(2), who, 1)?))
        }
        libc::AF_INET6 => {
            shape(5, "inet6")?;
            Ok(inet6(ipv6_bytes(at(1), who, 1)?, int_arg(at(2), who, 1)?, ulong(at(3), who, 1)?, ulong(at(4), who, 1)?))
        }
        libc::AF_UNIX => {
            shape(2, "unix")?;
            Ok(unix(str_arg(at(1), who, 1)?.as_bytes()))
        }
        _ => Err(Error::misc(Some(who), "unrecognised address family: ~A", vec![Value::fix(fam)])),
    }
}

/// The address a procedure was given: a vector alone, or a family, an
/// address and more. Returns how many of `rest` belong to the address.
fn address_args(first: Value, rest: &[Value], pos: usize, who: &str) -> R<(Sockaddr, usize)> {
    match rest.first() {
        None => Ok((to_sockaddr(first)?, 0)),
        Some(&address) => {
            let (s, n) = fill_sockaddr(int_arg(first, who, pos)?, address, &rest[1..], pos + 1, who)?;
            Ok((s, n + 1))
        }
    }
}

/// Room for any address the system returns.
struct Storage {
    s: libc::sockaddr_storage,
    len: libc::socklen_t,
}

impl Storage {
    fn new() -> Storage {
        // SAFETY: an all-zero sockaddr_storage is valid (family AF_UNSPEC).
        Storage { s: unsafe { std::mem::zeroed() }, len: std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t }
    }
    fn ptr(&mut self) -> *mut libc::sockaddr {
        &mut self.s as *mut libc::sockaddr_storage as *mut libc::sockaddr
    }
    fn family(&self) -> i32 {
        self.s.ss_family as i32
    }
    fn value(&self, who: &str) -> R<Value> {
        // SAFETY: `len` bytes of the storage were filled by the system.
        from_sockaddr(unsafe { std::slice::from_raw_parts(&self.s as *const _ as *const u8, std::mem::size_of_val(&self.s)) }, self.len as usize, who)
    }
}

/// socket.c's _scm_from_sockaddr.
fn from_sockaddr(raw: &[u8], len: usize, who: &str) -> R<Value> {
    // SAFETY: the bytes are at least a `sockaddr` long (the storage is larger).
    let fam = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const libc::sockaddr) }.sa_family as i32;
    let f = Value::fix(fam as i64);
    match fam {
        libc::AF_INET => {
            // SAFETY: the bytes hold a sockaddr_in.
            let s: libc::sockaddr_in = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const _) };
            Ok(o::vector(&[f, super::numbers::from_u64(u32::from_be(s.sin_addr.s_addr) as u64), Value::fix(u16::from_be(s.sin_port) as i64)]))
        }
        libc::AF_INET6 => {
            // SAFETY: the bytes hold a sockaddr_in6.
            let s: libc::sockaddr_in6 = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const _) };
            Ok(o::vector(&[
                f,
                ipv6_value(&s.sin6_addr.s6_addr),
                Value::fix(u16::from_be(s.sin6_port) as i64),
                super::numbers::from_u64(s.sin6_flowinfo as u64),
                super::numbers::from_u64(s.sin6_scope_id as u64),
            ]))
        }
        libc::AF_UNIX => {
            let path = if len <= SUN_PATH { FALSE } else { o::string(&String::from_utf8_lossy(&raw[SUN_PATH..len.min(raw.len())])) };
            Ok(o::vector(&[f, path]))
        }
        _ => Err(Error::misc(Some(who), "unrecognised address family: ~A", vec![f])),
    }
}

// ---------------------------------------------------------------- net_db.c

unsafe extern "C" {
    fn gethostbyname(name: *const libc::c_char) -> *mut libc::hostent;
    fn gethostbyaddr(addr: *const libc::c_void, len: libc::socklen_t, ty: libc::c_int) -> *mut libc::hostent;
    fn gethostent() -> *mut libc::hostent;
    fn sethostent(stay: libc::c_int);
    fn endhostent();
    fn getnetbyname(name: *const libc::c_char) -> *mut Netent;
    fn getnetbyaddr(net: u32, ty: libc::c_int) -> *mut Netent;
    fn getnetent() -> *mut Netent;
    fn setnetent(stay: libc::c_int);
    fn endnetent();
    fn inet_pton(family: libc::c_int, src: *const libc::c_char, dst: *mut libc::c_void) -> libc::c_int;
    fn inet_ntop(family: libc::c_int, src: *const libc::c_void, dst: *mut libc::c_char, size: libc::socklen_t) -> *const libc::c_char;
    fn getprotoent() -> *mut libc::protoent;
    fn setprotoent(stay: libc::c_int);
    fn endprotoent();
    fn hstrerror(e: libc::c_int) -> *const libc::c_char;
}

#[repr(C)]
struct Netent {
    n_name: *mut libc::c_char,
    n_aliases: *mut *mut libc::c_char,
    n_addrtype: libc::c_int,
    n_net: u32,
}

fn c_string(p: *const libc::c_char) -> Value {
    // SAFETY: a NUL-terminated string from the C library.
    o::string(&unsafe { CStr::from_ptr(p) }.to_string_lossy())
}

/// A NULL-terminated array of C strings, as a list.
fn c_strings(mut p: *mut *mut libc::c_char) -> Value {
    let mut out = Vec::new();
    // SAFETY: the array ends with a null pointer.
    unsafe {
        while !p.is_null() && !(*p).is_null() {
            out.push(c_string(*p));
            p = p.add(1);
        }
    }
    o::list(&out)
}

fn cstr(v: Value, who: &str, pos: usize) -> R<CString> {
    CString::new(str_arg(v, who, pos)?).map_err(|_| Error::wrong_type(who, pos, "string", v))
}

/// `set*ent` with an argument, `end*ent` without (net_db.c).
fn set_or_end(a: &[Value], set: unsafe extern "C" fn(libc::c_int), end: unsafe extern "C" fn()) -> R<Value> {
    // SAFETY: the C library's database iterators.
    match opt(a, 0) {
        Some(stay) => unsafe { set(stay.is_true() as libc::c_int) },
        None => unsafe { end() },
    }
    Ok(UNSPECIFIED)
}

/// net_db.c's SCM_SYSERROR_MSG for a missing entry.
fn no_such(who: &str, what: &str, arg: Value) -> Error {
    Error::throw("system-error", Some(who), &format!("no such {} ~A", what), vec![arg], Some(vec![Value::fix(errno() as i64)]))
}

// ---------------------------------------------------------------- registration

/// A socket option that is a yes or no.
fn is_flag_option(level: i32, name: i32) -> bool {
    (level == libc::SOL_SOCKET
        && [libc::SO_REUSEADDR, libc::SO_KEEPALIVE, libc::SO_BROADCAST, libc::SO_OOBINLINE, libc::SO_DONTROUTE, libc::SO_DEBUG].contains(&name))
        || (level == libc::IPPROTO_TCP && name == libc::TCP_NODELAY)
}

pub fn register(b: &mut Builder) {
    prim!(b, "socket", 3, 3, 0, |_c, a| {
        let (fam, style, proto) = (super::c_int(a[0])?, super::c_int(a[1])?, super::c_int(a[2])?);
        // SAFETY: socket(2).
        let fd = unsafe { libc::socket(fam, style, proto) };
        if fd < 0 {
            return Err(errno_err("socket"));
        }
        Ok(ports::socket_port(fd))
    });
    prim!(b, "socketpair", 3, 3, 0, |_c, a| {
        let (fam, style, proto) = (super::c_int(a[0])?, super::c_int(a[1])?, super::c_int(a[2])?);
        let mut fds = [0i32; 2];
        // SAFETY: socketpair(2) fills the two descriptors.
        if unsafe { libc::socketpair(fam, style, proto, fds.as_mut_ptr()) } < 0 {
            return Err(errno_err("socketpair"));
        }
        Ok(o::cons(ports::socket_port(fds[0]), ports::socket_port(fds[1])))
    });
    prim!(b, "getsockopt", 3, 3, 0, |_c, a| {
        let fd = sock_fd(a[0], "getsockopt")?;
        let (level, name) = (super::c_int(a[1])?, super::c_int(a[2])?);
        // The largest option value: a timeval.
        let mut val = [0i64; 2];
        let mut len = std::mem::size_of_val(&val) as libc::socklen_t;
        // SAFETY: getsockopt(2) writes at most `len` bytes.
        if unsafe { libc::getsockopt(fd, level, name, val.as_mut_ptr() as *mut libc::c_void, &mut len) } < 0 {
            return Err(errno_err("getsockopt"));
        }
        let ints = [val[0] as i32, (val[0] >> 32) as i32];
        Ok(if name == libc::SO_RCVTIMEO || name == libc::SO_SNDTIMEO {
            o::cons(Value::fix(val[0]), Value::fix(val[1]))
        } else if level == libc::SOL_SOCKET && name == libc::SO_LINGER {
            o::cons(Value::fix(ints[0] as i64), Value::fix(ints[1] as i64))
        } else if is_flag_option(level, name) {
            // BSD answers with the option's bit (TCP_NODELAY is 4), Linux with 1.
            Value::fix((ints[0] != 0) as i64)
        } else {
            Value::fix(ints[0] as i64)
        })
    });
    prim!(b, "setsockopt", 4, 4, 0, |_c, a| {
        let who = "setsockopt";
        let fd = sock_fd(a[0], who)?;
        let (level, name) = (super::c_int(a[1])?, super::c_int(a[2])?);
        let pair = |v: Value| if o::is_pair(v) { Ok((o::get(v, 0), o::get(v, 1))) } else { Err(Error::wrong_type_pos(who, 4, v)) };
        let mut bytes = Vec::new();
        if level == libc::SOL_SOCKET && name == libc::SO_LINGER {
            let (on, secs) = pair(a[3])?;
            bytes.extend_from_slice(&(super::c_int(on)?).to_ne_bytes());
            bytes.extend_from_slice(&(super::c_int(secs)?).to_ne_bytes());
        } else if level == libc::IPPROTO_IP && (name == libc::IP_ADD_MEMBERSHIP || name == libc::IP_DROP_MEMBERSHIP) {
            let (multi, interface) = pair(a[3])?;
            bytes.extend_from_slice(&(ulong(multi, who, 4)? as u32).to_be_bytes());
            bytes.extend_from_slice(&(ulong(interface, who, 4)? as u32).to_be_bytes());
        } else if name == libc::SO_RCVTIMEO || name == libc::SO_SNDTIMEO {
            let (secs, usecs) = pair(a[3])?;
            bytes.extend_from_slice(&(ulong(secs, who, 4)? as i64).to_ne_bytes());
            bytes.extend_from_slice(&(ulong(usecs, who, 4)? as i64).to_ne_bytes());
        } else {
            bytes.extend_from_slice(&(super::c_int(a[3])?).to_ne_bytes());
        }
        // SAFETY: setsockopt(2) reads `bytes`.
        if unsafe { libc::setsockopt(fd, level, name, bytes.as_ptr() as *const libc::c_void, bytes.len() as libc::socklen_t) } < 0 {
            return Err(errno_err(who));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "shutdown", 2, 2, 0, |_c, a| {
        let fd = sock_fd(a[0], "shutdown")?;
        // SAFETY: shutdown(2).
        if unsafe { libc::shutdown(fd, super::c_int(a[1])?) } < 0 {
            return Err(errno_err("shutdown"));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "connect", 2, VARIADIC, BLOCKS, |_c, a| connect("connect", a, false));
    prim!(b, "%rvm-connect-rest", 2, VARIADIC, BLOCKS, |_c, a| connect("connect", a, true));
    prim!(b, "bind", 2, VARIADIC, 0, |_c, a| {
        let fd = sock_fd(a[0], "bind")?;
        let (addr, _) = address_args(a[1], &a[2..], 2, "bind")?;
        // SAFETY: bind(2) reads the address.
        if unsafe { libc::bind(fd, addr.ptr(), addr.len) } < 0 {
            return Err(errno_err("bind"));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "listen", 2, 2, 0, |_c, a| {
        let fd = sock_fd(a[0], "listen")?;
        // SAFETY: listen(2).
        if unsafe { libc::listen(fd, super::c_int(a[1])?) } < 0 {
            return Err(errno_err("listen"));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "accept", 1, 2, BLOCKS | ALLOCATES, |_c, a| {
        let fd = sock_fd(a[0], "accept")?;
        let flags = opt_int(a, 1, "accept")? as i32;
        let mut addr = Storage::new();
        // SAFETY: accept4(2) fills the address storage.
        let new = wait(|| blocking_fd(fd, libc::POLLIN, || unsafe { super::sys::accept4(fd, addr.ptr(), &mut addr.len, flags) }))?;
        if new < 0 {
            // A non-blocking socket with no connection waiting.
            if matches!(errno(), libc::EAGAIN) {
                return Ok(FALSE);
            }
            return Err(errno_err("accept"));
        }
        Ok(o::cons(ports::socket_port(new), addr.value("accept")?))
    });
    prim!(b, "getsockname", 1, 1, 0, |_c, a| {
        let fd = sock_fd(a[0], "getsockname")?;
        let mut addr = Storage::new();
        // SAFETY: getsockname(2) fills the address storage.
        if unsafe { libc::getsockname(fd, addr.ptr(), &mut addr.len) } < 0 {
            return Err(errno_err("getsockname"));
        }
        addr.value("getsockname")
    });
    prim!(b, "getpeername", 1, 1, 0, |_c, a| {
        let fd = sock_fd(a[0], "getpeername")?;
        let mut addr = Storage::new();
        // SAFETY: getpeername(2) fills the address storage.
        if unsafe { libc::getpeername(fd, addr.ptr(), &mut addr.len) } < 0 {
            return Err(errno_err("getpeername"));
        }
        addr.value("getpeername")
    });
    prim!(b, "recv!", 2, 3, BLOCKS, |_c, a| {
        let fd = sock_fd(a[0], "recv!")?;
        let flags = opt_int(a, 2, "recv!")? as i32;
        let buf = mut_bytes_arg(a[1], "recv!")?;
        // SAFETY: recv(2) writes at most the buffer's length.
        let n = transfer(fd, libc::POLLIN, flags, || unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), flags) })?;
        if n < 0 {
            return Err(errno_err("recv!"));
        }
        Ok(Value::fix(n as i64))
    });
    prim!(b, "send", 2, 3, BLOCKS, |_c, a| {
        let fd = sock_fd(a[0], "send")?;
        let flags = opt_int(a, 2, "send")? as i32;
        let buf = bytes_arg(a[1], "send")?;
        // SAFETY: send(2) reads the buffer.
        let n = send(fd, flags, buf.len(), |at| unsafe { libc::send(fd, buf[at..].as_ptr() as *const libc::c_void, buf.len() - at, flags) })?;
        if n < 0 {
            return Err(errno_err("send"));
        }
        Ok(Value::fix(n as i64))
    });
    prim!(b, "recvfrom!", 2, 5, BLOCKS | ALLOCATES, |_c, a| {
        let who = "recvfrom!";
        let fd = sock_fd(a[0], who)?;
        let flags = opt_int(a, 2, who)? as i32;
        let buf = mut_bytes_arg(a[1], who)?;
        let end = match opt(a, 4) {
            Some(v) => super::index_arg(v, buf.len() + 1, who, 5)?,
            None => buf.len(),
        };
        let start = match opt(a, 3) {
            Some(v) => super::index_arg(v, end + 1, who, 4)?,
            None => 0,
        };
        let mut addr = Storage::new();
        let part = &mut buf[start..end];
        // SAFETY: recvfrom(2) writes at most the slice and the address storage.
        let n = transfer(fd, libc::POLLIN, flags, || unsafe { libc::recvfrom(fd, part.as_mut_ptr() as *mut libc::c_void, part.len(), flags, addr.ptr(), &mut addr.len) })?;
        if n < 0 {
            return Err(errno_err(who));
        }
        // A stream socket usually returns no address.
        let from = if addr.family() == libc::AF_UNSPEC { FALSE } else { addr.value(who)? };
        Ok(o::cons(Value::fix(n as i64), from))
    });
    prim!(b, "sendto", 3, VARIADIC, BLOCKS, |_c, a| {
        let who = "sendto";
        let fd = sock_fd(a[0], who)?;
        // An address vector is followed by the flags alone.
        let (addr, used) = if o::is_vector(a[2]) { (to_sockaddr(a[2])?, 0) } else { address_args(a[2], &a[3..], 3, who)? };
        let flags = match a.get(3 + used) {
            Some(&v) => ulong(v, who, 5)? as i32,
            None => 0,
        };
        let buf = bytes_arg(a[1], who)?;
        // SAFETY: sendto(2) reads the buffer and the address.
        let n = send(fd, flags, buf.len(), |at| unsafe { libc::sendto(fd, buf[at..].as_ptr() as *const libc::c_void, buf.len() - at, flags, addr.ptr(), addr.len) })?;
        if n < 0 {
            return Err(errno_err(who));
        }
        Ok(Value::fix(n as i64))
    });
    prim!(b, "make-socket-address", 2, VARIADIC, ALLOCATES, |_c, a| {
        let who = "make-socket-address";
        let (addr, _) = fill_sockaddr(int_arg(a[0], who, 1)?, a[1], &a[2..], 2, who)?;
        from_sockaddr(&addr.bytes, addr.len as usize, who)
    });

    prim!(b, "inet-pton", 2, 2, ALLOCATES, |_c, a| {
        let who = "inet-pton";
        let fam = super::c_int(a[0])?;
        if fam != libc::AF_INET && fam != libc::AF_INET6 {
            return Err(Error::out_of_range(who, 1, a[0]));
        }
        let text = cstr(a[1], who, 2)?;
        let mut dst = [0u8; 16];
        // SAFETY: inet_pton(3) writes 4 or 16 bytes.
        match unsafe { inet_pton(fam, text.as_ptr(), dst.as_mut_ptr() as *mut libc::c_void) } {
            -1 => Err(errno_err(who)),
            0 => Err(Error::misc(Some(who), "Bad address", vec![])),
            _ if fam == libc::AF_INET => Ok(super::numbers::from_u64(u32::from_be_bytes([dst[0], dst[1], dst[2], dst[3]]) as u64)),
            _ => Ok(ipv6_value(&dst)),
        }
    });
    prim!(b, "inet-ntop", 2, 2, ALLOCATES, |_c, a| {
        let who = "inet-ntop";
        let fam = super::c_int(a[0])?;
        let src = match fam {
            libc::AF_INET => {
                let mut b = [0u8; 16];
                b[..4].copy_from_slice(&(ulong(a[1], who, 2)? as u32).to_be_bytes());
                b
            }
            libc::AF_INET6 => ipv6_bytes(a[1], who, 2)?,
            _ => return Err(Error::out_of_range(who, 1, a[0])),
        };
        let mut dst = [0 as libc::c_char; 46];
        // SAFETY: inet_ntop(3) writes a NUL-terminated string within `dst`.
        if unsafe { inet_ntop(fam, src.as_ptr() as *const libc::c_void, dst.as_mut_ptr(), dst.len() as libc::socklen_t) }.is_null() {
            return Err(errno_err(who));
        }
        Ok(c_string(dst.as_ptr()))
    });
    // Classful network and host parts of an IPv4 address (inet_netof(3)).
    fn class_bits(addr: u32) -> u32 {
        match addr >> 24 {
            0..=127 => 24,
            128..=191 => 16,
            _ => 8,
        }
    }
    prim!(b, "inet-netof", 1, 1, PURE, |_c, a| {
        let addr = ulong(a[0], "inet-netof", 1)? as u32;
        Ok(Value::fix((addr >> class_bits(addr)) as i64))
    });
    prim!(b, "inet-lnaof", 1, 1, PURE, |_c, a| {
        let addr = ulong(a[0], "inet-lnaof", 1)? as u32;
        Ok(Value::fix((addr & ((1u32 << class_bits(addr)) - 1)) as i64))
    });
    prim!(b, "inet-makeaddr", 2, 2, ALLOCATES, |_c, a| {
        let (net, host) = (ulong(a[0], "inet-makeaddr", 1)? as u32, ulong(a[1], "inet-makeaddr", 2)? as u32);
        let bits = match net {
            0..=0x7f => 24,
            0x80..=0xffff => 16,
            _ => 8,
        };
        Ok(super::numbers::from_u64(((net << bits) | host) as u64))
    });

    // --- net_db.c
    prim!(b, "getaddrinfo", 1, 6, BLOCKS | ALLOCATES, |_c, a| {
        let who = "getaddrinfo";
        let name = if !a[0].is_true() { None } else { Some(cstr(a[0], who, 1)?) };
        let service = match opt(a, 1) {
            Some(v) if v.is_true() => Some(cstr(v, who, 2)?),
            _ => None,
        };
        // SAFETY: an all-zero addrinfo is the empty hint.
        let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
        hints.ai_flags = opt_int(a, 2, who)? as i32;
        hints.ai_family = opt_int(a, 3, who)? as i32;
        hints.ai_socktype = opt_int(a, 4, who)? as i32;
        hints.ai_protocol = opt_int(a, 5, who)? as i32;
        let mut res: *mut libc::addrinfo = std::ptr::null_mut();
        let ptr = |s: &Option<CString>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: getaddrinfo(3) with NUL-terminated strings; the result is freed below.
        let err = blocking_sched(|| unsafe { libc::getaddrinfo(ptr(&name), ptr(&service), &hints, &mut res) });
        if err != 0 {
            return Err(Error::KeyArgs(o::intern("getaddrinfo-error"), o::list(&[Value::fix(err as i64)])));
        }
        let mut out = Vec::new();
        let mut p = res;
        // SAFETY: walks the list getaddrinfo returned.
        let converted = unsafe {
            loop {
                if p.is_null() {
                    break Ok(());
                }
                let ai = &*p;
                let raw = std::slice::from_raw_parts(ai.ai_addr as *const u8, ai.ai_addrlen as usize);
                let mut padded = raw.to_vec();
                padded.resize(raw.len().max(std::mem::size_of::<libc::sockaddr_in6>()), 0);
                match from_sockaddr(&padded, raw.len(), who) {
                    Ok(addr) => out.push(o::vector(&[
                        Value::fix(ai.ai_flags as i64),
                        Value::fix(ai.ai_family as i64),
                        Value::fix(ai.ai_socktype as i64),
                        Value::fix(ai.ai_protocol as i64),
                        addr,
                        if ai.ai_canonname.is_null() { FALSE } else { c_string(ai.ai_canonname) },
                    ])),
                    Err(e) => break Err(e),
                }
                p = ai.ai_next;
            }
        };
        // SAFETY: frees what getaddrinfo allocated.
        unsafe { libc::freeaddrinfo(res) };
        converted?;
        Ok(o::list(&out))
    });
    prim!(b, "gai-strerror", 1, 1, ALLOCATES | READS_STATE, |_c, a| {
        // SAFETY: gai_strerror(3) returns a static string.
        Ok(c_string(unsafe { libc::gai_strerror(super::c_int(a[0])?) }))
    });
    prim!(b, "gethost", 0, 1, BLOCKS | ALLOCATES, |_c, a| {
        let who = "gethost";
        // SAFETY: the C library's host database; the entry is read at once.
        let entry = unsafe {
            match opt(a, 0) {
                None => gethostent(),
                Some(v) if o::is_string(v) => {
                    let name = cstr(v, who, 1)?;
                    blocking_sched(|| gethostbyname(name.as_ptr()))
                }
                Some(v) => {
                    let addr = (ulong(v, who, 1)? as u32).to_be();
                    blocking_sched(|| gethostbyaddr(&addr as *const u32 as *const libc::c_void, 4, libc::AF_INET))
                }
            }
        };
        if entry.is_null() {
            // net_db.c's scm_resolv_error.
            // SAFETY: h_errno of this thread.
            let h = unsafe { *super::sys::h_errno_ptr() };
            let key = match h {
                1 => "host-not-found",
                2 => "try-again",
                3 => "no-recovery",
                4 => "no-data",
                _ => return Err(errno_err(who)),
            };
            // SAFETY: hstrerror(3) returns a static string.
            let msg = c_string(unsafe { hstrerror(h) });
            return Err(Error::KeyArgs(o::intern(key), o::list(&[o::string(who), msg, opt(a, 0).unwrap_or(FALSE)])));
        }
        // SAFETY: a hostent from the C library.
        let e = unsafe { &*entry };
        let mut addrs = Vec::new();
        let mut p = e.h_addr_list;
        // SAFETY: the address list ends with a null pointer; each has h_length bytes.
        unsafe {
            while !p.is_null() && !(*p).is_null() {
                if e.h_length == 4 {
                    let raw = std::slice::from_raw_parts(*p as *const u8, 4);
                    addrs.push(super::numbers::from_u64(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as u64));
                }
                p = p.add(1);
            }
        }
        Ok(o::vector(&[c_string(e.h_name), c_strings(e.h_aliases), Value::fix(e.h_addrtype as i64), Value::fix(e.h_length as i64), o::list(&addrs)]))
    });
    prim!(b, "getnet", 0, 1, BLOCKS | ALLOCATES, |_c, a| {
        let who = "getnet";
        // SAFETY: the C library's network database.
        let entry = unsafe {
            match opt(a, 0) {
                None => getnetent(),
                Some(v) if o::is_string(v) => getnetbyname(cstr(v, who, 1)?.as_ptr()),
                Some(v) => getnetbyaddr(ulong(v, who, 1)? as u32, libc::AF_INET),
            }
        };
        if entry.is_null() {
            return match opt(a, 0) {
                None => Ok(FALSE),
                Some(v) => Err(no_such(who, "network", v)),
            };
        }
        // SAFETY: a netent from the C library.
        let e = unsafe { &*entry };
        Ok(o::vector(&[c_string(e.n_name), c_strings(e.n_aliases), Value::fix(e.n_addrtype as i64), super::numbers::from_u64(e.n_net as u64)]))
    });
    prim!(b, "getproto", 0, 1, BLOCKS | ALLOCATES, |_c, a| {
        let who = "getproto";
        // SAFETY: the C library's protocol database.
        let entry = unsafe {
            match opt(a, 0) {
                None => getprotoent(),
                Some(v) if o::is_string(v) => libc::getprotobyname(cstr(v, who, 1)?.as_ptr()),
                Some(v) => libc::getprotobynumber(ulong(v, who, 1)? as i32),
            }
        };
        if entry.is_null() {
            return match opt(a, 0) {
                None => Ok(FALSE),
                Some(v) => Err(no_such(who, "protocol", v)),
            };
        }
        // SAFETY: a protoent from the C library.
        let e = unsafe { &*entry };
        Ok(o::vector(&[c_string(e.p_name), c_strings(e.p_aliases), Value::fix(e.p_proto as i64)]))
    });
    prim!(b, "getserv", 0, 2, BLOCKS | ALLOCATES, |_c, a| {
        let who = "getserv";
        // SAFETY: the C library's service database.
        let entry = unsafe {
            match opt(a, 0) {
                None => libc::getservent(),
                Some(v) => {
                    let proto = cstr(opt(a, 1).unwrap_or(UNDEFINED), who, 2)?;
                    if o::is_string(v) {
                        libc::getservbyname(cstr(v, who, 1)?.as_ptr(), proto.as_ptr())
                    } else {
                        libc::getservbyport((int_arg(v, who, 1)? as u16).to_be() as i32, proto.as_ptr())
                    }
                }
            }
        };
        if entry.is_null() {
            return match opt(a, 0) {
                None => Ok(FALSE),
                Some(v) => Err(no_such(who, "service", v)),
            };
        }
        // SAFETY: a servent from the C library.
        let e = unsafe { &*entry };
        Ok(o::vector(&[c_string(e.s_name), c_strings(e.s_aliases), Value::fix(u16::from_be(e.s_port as u16) as i64), c_string(e.s_proto)]))
    });
    prim!(b, "sethost", 0, 1, 0, |_c, a| set_or_end(a, sethostent, endhostent));
    prim!(b, "setnet", 0, 1, 0, |_c, a| set_or_end(a, setnetent, endnetent));
    prim!(b, "setproto", 0, 1, 0, |_c, a| set_or_end(a, setprotoent, endprotoent));
    prim!(b, "setserv", 0, 1, 0, |_c, a| set_or_end(a, libc::setservent, libc::endservent));

    // --- filesys.c: (select reads writes excepts [secs [usecs]])
    prim!(b, "select", 3, 5, BLOCKS | ALLOCATES, |_c, a| {
        let who = "select";
        // Each set is a list or a vector of ports and descriptors, and
        // comes back in the same shape.
        // One entry per descriptor, whatever sets it is in: macOS poll answers
        // through kqueue, where two entries for one descriptor and filter
        // replace each other and the first never reports.
        let mut fds: Vec<libc::pollfd> = Vec::new();
        // (item, entry, events it asked, buffered already)
        let mut sets: Vec<Vec<(Value, usize, i16, bool)>> = Vec::new();
        let mut ready_now = false;
        // What puts a descriptor in each set, besides what was asked (Linux's
        // select): one that failed can be read and written without waiting,
        // one that hung up can be read, and neither is an exceptional condition.
        // (macOS gives POLLHUP in place of POLLOUT for what can be written
        // because it hung up or failed.)
        let hung_up = if cfg!(target_os = "macos") { libc::POLLHUP } else { 0 };
        let also = [libc::POLLHUP | libc::POLLERR, libc::POLLERR | hung_up, 0];
        for (i, events) in [libc::POLLIN, libc::POLLOUT, libc::POLLPRI].into_iter().enumerate() {
            let items = if o::is_vector(a[i]) { (0..o::len_of(a[i])).map(|k| o::get(a[i], k)).collect() } else { super::proper_list(a[i], who, i + 1)? };
            let mut set = Vec::new();
            for x in items {
                let fd = match ports::open_file_fd(x) {
                    Some(fd) => fd,
                    None if x.is_fix() => x.fix_val() as i32,
                    None => return Err(Error::wrong_type_pos(who, i + 1, x)),
                };
                // Buffered input can be read, and a buffer with room written, without the descriptor.
                let (_, unread, room) = if ports::is_port(x) { ports::poll_state(x) } else { (false, 0, 0) };
                let buffered = (i == 0 && unread > 0) || (i == 1 && room > 1);
                ready_now |= buffered;
                let at = match fds.iter().position(|f| f.fd == fd) {
                    Some(at) => {
                        fds[at].events |= events;
                        at
                    }
                    None => {
                        fds.push(libc::pollfd { fd, events, revents: 0 });
                        fds.len() - 1
                    }
                };
                set.push((x, at, events, buffered));
            }
            sets.push(set);
        }
        let timeout = match opt(a, 3) {
            _ if ready_now => 0,
            None => -1,
            Some(v) if !v.is_true() => -1,
            Some(v) => {
                let secs = super::numbers::to_f64(v, who)?;
                let usecs = opt_int(a, 4, who)? as f64;
                ((secs * 1000.0) + usecs / 1000.0).ceil().max(0.0) as i32
            }
        };
        // An async ends it with nothing ready, as in Guile: the caller looks
        // at the time again.
        let (at, n) = (fds.as_mut_ptr() as usize, fds.len() as libc::nfds_t);
        // SAFETY: poll(2) on the local array.
        let r = wait(|| blocking_fds(&fds.clone(), timeout, |timeout| unsafe { libc::poll(at as *mut libc::pollfd, n, timeout) })).unwrap_or_else(|Interrupted| {
            fds.iter_mut().for_each(|f| f.revents = 0);
            0
        });
        if r < 0 {
            return Err(errno_err(who));
        }
        let mut out = Vec::new();
        for (i, set) in sets.iter().enumerate() {
            let ready: Vec<Value> = set
                .iter()
                .filter(|&&(_, k, ev, buffered)| {
                    // macOS sets POLLPRI on a pipe that has data to read, which has no exceptional condition,
                    // and on what hung up.
                    let no_condition = || fds[k].revents & hung_up != 0 || is_fifo(fds[k].fd);
                    let ev = if ev == libc::POLLPRI && no_condition() { 0 } else { ev };
                    buffered || fds[k].revents & (ev | also[i]) != 0
                })
                .map(|&(x, ..)| x)
                .collect();
            out.push(if o::is_vector(a[i]) { o::vector(&ready) } else { o::list(&ready) });
        }
        Ok(o::list(&out))
    });

    // --- poll.c, for (ice-9 poll)
    b.begin_extension("scm_init_poll");
    prim!(b, "primitive-poll", 4, 4, BLOCKS, |_c, a| {
        let who = "primitive-poll";
        const SIZE: usize = std::mem::size_of::<libc::pollfd>();
        let fds = bytes_arg(a[0], who)?;
        let n = int_arg(a[1], who, 2)? as usize;
        let limit = asyncs::Limit::arg(a[3])?;
        if fds.len() < n * SIZE {
            return Err(Error::out_of_range(who, 2, a[1]));
        }
        if !o::is_vector(a[2]) {
            return Err(Error::wrong_type_pos(who, 3, a[2]));
        }
        if o::len_of(a[2]) < n {
            return Err(Error::out_of_range(who, 3, a[2]));
        }
        // What each port can do from its buffers alone.
        let buffered = |i: usize| -> i16 {
            let port = o::get(a[2], i);
            if !ports::is_port(port) {
                return 0;
            }
            let (closed, unread, room) = ports::poll_state(port);
            if closed {
                return libc::POLLERR;
            }
            // Writing the last byte of the buffer would flush the port.
            (if unread > 0 { libc::POLLIN } else { 0 }) | (if room > 1 { libc::POLLOUT } else { 0 })
        };
        let events = |fds: &[u8], i: usize| i16::from_ne_bytes([fds[i * SIZE + 4], fds[i * SIZE + 5]]);
        let any = (0..n).any(|i| buffered(i) & events(fds, i) != 0);
        // SAFETY: poll(2) on `n` pollfd structures inside the bytevector.
        let waited: Vec<libc::pollfd> =
            (0..n).map(|i| unsafe { (fds.as_ptr().add(i * SIZE) as *const libc::pollfd).read_unaligned() }).collect();
        // SAFETY: as above.
        let r = wait(|| blocking_fds(&waited, if any { 0 } else { limit.millis() }, |millis| unsafe { libc::poll(fds.as_mut_ptr() as *mut libc::pollfd, n as libc::nfds_t, millis) }));
        let mut rv = r.map_err(|_| asyncs::resume(who, &[a[0], a[1], a[2], limit.value()]))?;
        if rv < 0 {
            return Err(errno_err(who));
        }
        if any {
            for i in 0..n {
                let more = buffered(i) & events(fds, i);
                if more != 0 {
                    let at = i * SIZE + 6;
                    let had = i16::from_ne_bytes([fds[at], fds[at + 1]]);
                    if had == 0 {
                        rv += 1;
                    }
                    fds[at..at + 2].copy_from_slice(&(had | more).to_ne_bytes());
                }
            }
        }
        Ok(Value::fix(rv as i64))
    });
    b.end_extension();
    super::define_extension_value("scm_init_poll", "%sizeof-struct-pollfd", Value::fix(std::mem::size_of::<libc::pollfd>() as i64));
    for name in ["POLLIN", "POLLPRI", "POLLOUT", "POLLRDHUP", "POLLERR", "POLLHUP", "POLLNVAL"] {
        if let Some(v) = super::posix::cvar(name) {
            super::define_extension_value("scm_init_poll", name, Value::fix(v));
        }
    }
}

