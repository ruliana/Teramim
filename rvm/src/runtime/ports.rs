//! Ports plugin (libguile ports.c, fports.c, strports.c, ioext.c,
//! r6rs-ports.c, the output half of print.c).
//!
//! A port is a heap object with only `Value` fields, so the collector
//! needs nothing special. Ports are byte streams with a read buffer and a
//! write buffer (bytevectors) and an encoding that turns bytes into
//! characters, as in Guile 3:
//!
//! - file ports (`K_FD`) read and write a file descriptor through the
//!   buffers; standard output is buffered in the thread's `Ctx` instead,
//!   standard error is unbuffered;
//! - string ports keep UTF-8 bytes (positions are byte offsets, as Guile);
//! - bytevector ports (R6RS) keep raw bytes;
//! - custom binary ports (R6RS) and soft ports call Scheme procedures.
//!   Primitives cannot call Scheme, so when such a port's read buffer is
//!   empty the primitive answers `Error::Redirect` to a Scheme slow path
//!   that fills the buffer and retries; output is handed to Scheme after
//!   the primitive returns (`Ctx::drain`).
//!
//! As in Guile 3.0.9, most port procedures belong to the `(ice-9 ports)`
//! module (`load-extension ... "scm_init_ice_9_ports"`); a few that
//! boot-9.scm needs early are also bound in the root module.

use super::bytevectors as bv;
use super::{ALLOCATES, BLOCKS, Builder, Ctx, Error, PURE, R, VARIADIC, int_arg};
use crate::object::{self as o, EOF, FALSE, NIL, TRUE, UNDEFINED, UNSPECIFIED, Value, hashtab as ht};
use crate::{prim, printer};
use std::sync::OnceLock;

static T_PORT: OnceLock<u16> = OnceLock::new();

// Flags.
const F_IN: i64 = 1;
const F_OUT: i64 = 2;
const F_CLOSED: i64 = 4;
/// A custom or soft port's source reported end of file; the next read
/// returns it.
const F_EOF: i64 = 8;
const K_STRING: i64 = 0;
const K_FD: i64 = 1 << 4;
const K_VOID: i64 = 2 << 4;
const K_BV: i64 = 3 << 4;
const K_CUSTOM: i64 = 4 << 4;
const K_SOFT: i64 = 5 << 4;
const K_MASK: i64 = 7 << 4;
const E_SHIFT: i64 = 8;
const E_MASK: i64 = 7 << E_SHIFT;
const F_LINEBUF: i64 = 1 << 12;
const F_UNBUF: i64 = 1 << 13;
/// Conversion strategy: error (else substitute; escape is substitute on input).
const F_CONV_ERROR: i64 = 1 << 14;
const F_CONV_ESCAPE: i64 = 1 << 15;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Enc {
    Utf8 = 0,
    Latin1 = 1,
    Ascii = 2,
    U16le = 3,
    U16be = 4,
    U32le = 5,
    U32be = 6,
}

// Field indices.
const FLAGS: usize = 0;
const FD: usize = 1;
const RBUF: usize = 2;
const RPOS: usize = 3;
const REND: usize = 4;
const WBUF: usize = 5;
const WEND: usize = 6;
const NAME: usize = 7;
const LINE: usize = 8;
const COL: usize = 9;
const PROPS: usize = 10;
const REVEALED: usize = 11;
/// Custom ports: `#(id read! write! get-position set-position! close)`;
/// soft ports: Guile's procedure vector.
const PROCS: usize = 12;
const UNREAD: usize = 13;
/// Stream offset of `RBUF[0]` (input) or of `WBUF[0]` (output).
const BASE: usize = 14;
const NFIELDS: usize = 15;

const FD_BUF: usize = 16 * 1024;

struct Fluids {
    input: &'static o::Root,
    output: &'static o::Root,
    error: &'static o::Root,
    warning: &'static o::Root,
    load: &'static o::Root,
}
static FLUIDS: OnceLock<Fluids> = OnceLock::new();
/// Buffered file output ports (weak keys), flushed at exit.
static FD_PORTS: OnceLock<&'static o::Root> = OnceLock::new();

fn ty() -> u16 {
    *T_PORT.get().unwrap()
}

pub fn is_port(v: Value) -> bool {
    o::is(v, ty())
}

fn flags(p: Value) -> i64 {
    o::get(p, FLAGS).fix_val()
}
fn set_flags(p: Value, f: i64) {
    o::set(p, FLAGS, Value::fix(f));
}
/// Guile's port type name and direction (0 input, 1 output, 2 both),
/// for GOOPS port classes.
pub fn class_key(p: Value) -> (String, u8) {
    let f = flags(p);
    let name = match f & K_MASK {
        K_STRING => "string".to_string(),
        K_VOID => "void".to_string(),
        K_BV => if f & F_IN != 0 { "r6rs-bytevector-input-port" } else { "r6rs-bytevector-output-port" }.to_string(),
        K_CUSTOM => "r6rs-custom-binary".to_string(),
        K_SOFT => "soft".to_string(),
        _ => "file".to_string(),
    };
    let dir = match (f & F_IN != 0, f & F_OUT != 0) {
        (true, true) => 2,
        (true, false) => 0,
        _ => 1,
    };
    (name, dir)
}

fn kind(p: Value) -> i64 {
    flags(p) & K_MASK
}
fn fx(p: Value, i: usize) -> usize {
    o::get(p, i).fix_val() as usize
}
// Fixnum fields need no write barrier.
#[inline(always)]
fn set_fx(p: Value, i: usize, x: usize) {
    o::set_raw(p, i, Value::fix(x as i64).0);
}

fn enc(p: Value) -> Enc {
    match (flags(p) & E_MASK) >> E_SHIFT {
        1 => Enc::Latin1,
        2 => Enc::Ascii,
        3 => Enc::U16le,
        4 => Enc::U16be,
        5 => Enc::U32le,
        6 => Enc::U32be,
        _ => Enc::Utf8,
    }
}

/// Our code for an encoding name (Guile accepts any iconv name; we
/// support these).
fn parse_encoding(name: &str) -> Option<Enc> {
    let n = name.to_ascii_uppercase().replace('_', "-");
    Some(match n.as_str() {
        "UTF-8" | "UTF8" => Enc::Utf8,
        "ISO-8859-1" | "ISO8859-1" | "LATIN1" | "LATIN-1" | "ISO-LATIN-1" | "L1" => Enc::Latin1,
        "ASCII" | "US-ASCII" | "ANSI-X3.4-1968" | "646" => Enc::Ascii,
        "UTF-16LE" => Enc::U16le,
        "UTF-16BE" | "UTF-16" => Enc::U16be,
        "UTF-32LE" => Enc::U32le,
        "UTF-32BE" | "UTF-32" => Enc::U32be,
        _ => return None,
    })
}

fn enc_name(e: Enc) -> &'static str {
    match e {
        Enc::Utf8 => "UTF-8",
        Enc::Latin1 => "ISO-8859-1",
        Enc::Ascii => "ANSI_X3.4-1968",
        Enc::U16le => "UTF-16LE",
        Enc::U16be => "UTF-16BE",
        Enc::U32le => "UTF-32LE",
        Enc::U32be => "UTF-32BE",
    }
}

fn set_encoding(p: Value, name: &str, who: &str) -> R<()> {
    let e = parse_encoding(name).ok_or_else(|| {
        Error::throw("misc-error", Some(who), "unknown encoding: ~S", vec![o::string(name)], None)
    })?;
    set_flags(p, (flags(p) & !E_MASK) | ((e as i64) << E_SHIFT));
    Ok(())
}

/// The encoding new file ports get: the locale's (Guile's
/// %default-port-encoding).
fn locale_encoding() -> Enc {
    if printer::locale_utf8() { Enc::Utf8 } else { Enc::Ascii }
}

fn new_port(flags: i64, fd: i64, name: Value) -> Value {
    let p = o::alloc_object(ty(), NFIELDS, FALSE);
    o::init(p, FLAGS, Value::fix(flags));
    o::init(p, FD, Value::fix(fd));
    o::init(p, RPOS, Value::fix(0));
    o::init(p, REND, Value::fix(0));
    o::init(p, WEND, Value::fix(0));
    o::init(p, NAME, name);
    o::init(p, LINE, Value::fix(0));
    o::init(p, COL, Value::fix(0));
    o::init(p, PROPS, NIL);
    o::init(p, REVEALED, Value::fix(0));
    o::init(p, UNREAD, NIL);
    o::init(p, BASE, Value::fix(0));
    p
}

/// `%default-port-encoding' (kernel.scm), once registered.
static ENC_FLUID: std::sync::OnceLock<&'static o::Root> = std::sync::OnceLock::new();

/// The encoding a new file port gets: `%default-port-encoding', where #f
/// means ISO-8859-1 (Guile's binary ports).
fn default_encoding() -> Enc {
    let Some(fl) = ENC_FLUID.get() else { return locale_encoding() };
    let v = o::fluid_ref(fl.get());
    if v == FALSE {
        Enc::Latin1
    } else if o::is_string(v) {
        parse_encoding(&o::string_to_rust(v)).unwrap_or_else(locale_encoding)
    } else {
        locale_encoding()
    }
}

/// setlocale: `%default-port-encoding' becomes the locale's charset.
pub fn set_default_encoding(name: Value) {
    if let Some(fl) = ENC_FLUID.get() {
        o::fluid_set(fl.get(), name);
    }
}

fn new_fd_port(fl: i64, fd: i64, name: Value) -> Value {
    let e = if fd > 2 { default_encoding() } else { locale_encoding() };
    let p = new_port(fl | K_FD | ((e as i64) << E_SHIFT), fd, name);
    if fl & F_OUT != 0 && fd > 2 {
        if let Some(r) = FD_PORTS.get() {
            ht::insert(r.get(), p, TRUE);
        }
    }
    p
}

fn fluid_val(r: &o::Root) -> Value {
    o::fluid_ref(r.get())
}

pub fn current_output() -> Value {
    fluid_val(FLUIDS.get().unwrap().output)
}
pub fn current_error() -> Value {
    fluid_val(FLUIDS.get().unwrap().error)
}
pub fn current_input() -> Value {
    fluid_val(FLUIDS.get().unwrap().input)
}

/// `close-port`, with the Scheme slow path for custom and soft ports.
fn close_any(c: &mut Ctx, p: Value) -> R<Value> {
    if matches!(kind(p), K_CUSTOM | K_SOFT) && flags(p) & F_CLOSED == 0 {
        c.slow_port = p;
        if let Some(f) = kernel_proc("%rvm-port-close-slow") {
            return Err(Error::Redirect(f));
        }
    }
    Ok(Value::bool(close(c, p)?))
}

/// The file descriptor of an open fd port that can read (`out` false) or
/// write (`out` true).
pub fn port_fd(p: Value, out: bool) -> Option<i32> {
    if !is_port(p) || kind(p) != K_FD || flags(p) & F_CLOSED != 0 {
        return None;
    }
    if flags(p) & (if out { F_OUT } else { F_IN }) == 0 {
        return None;
    }
    Some(o::get(p, FD).fix_val() as i32)
}

fn port_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "port", v)) }
}

fn opt(a: &[Value], i: usize) -> Option<Value> {
    a.get(i).copied().filter(|v| *v != UNDEFINED)
}

/// Port argument, or the current output port.
fn out_port(a: &[Value], i: usize, who: &str) -> R<Value> {
    match opt(a, i) {
        Some(p) => {
            let p = port_arg(p, who, i + 1)?;
            if flags(p) & F_OUT == 0 {
                return Err(Error::wrong_type(who, i + 1, "output port", p));
            }
            Ok(p)
        }
        None => Ok(current_output()),
    }
}

fn in_port(a: &[Value], i: usize, who: &str) -> R<Value> {
    match opt(a, i) {
        Some(p) => {
            let p = port_arg(p, who, i + 1)?;
            if flags(p) & F_IN == 0 {
                return Err(Error::wrong_type(who, i + 1, "input port", p));
            }
            Ok(p)
        }
        None => Ok(current_input()),
    }
}

fn check_open(p: Value, who: &str) -> R<()> {
    if flags(p) & F_CLOSED != 0 {
        return Err(Error::wrong_type(who, 1, "open port", p));
    }
    Ok(())
}

#[inline]
fn advance(line: &mut i64, col: &mut i64, c: char) {
    match c {
        '\n' => {
            *line += 1;
            *col = 0;
        }
        '\t' => *col = (*col | 7) + 1,
        '\x08' => *col = (*col - 1).max(0),
        '\r' => *col = 0,
        _ => *col += 1,
    }
}

fn track_char(p: Value, c: char) {
    let mut line = o::get(p, LINE).fix_val();
    let mut col = o::get(p, COL).fix_val();
    advance(&mut line, &mut col, c);
    o::set_raw(p, LINE, Value::fix(line).0);
    o::set_raw(p, COL, Value::fix(col).0);
}

fn track(p: Value, s: &str) {
    let mut line = o::get(p, LINE).fix_val();
    let mut col = o::get(p, COL).fix_val();
    for c in s.chars() {
        advance(&mut line, &mut col, c);
    }
    o::set_raw(p, LINE, Value::fix(line).0);
    o::set_raw(p, COL, Value::fix(col).0);
}

fn sys_err(who: &str, p: Value) -> Error {
    super::system::sys_error(who, std::io::Error::last_os_error(), vec![p])
}

fn write_all_fd(fd: i32, mut b: &[u8]) -> std::io::Result<()> {
    while !b.is_empty() {
        let n = unsafe { libc::write(fd, b.as_ptr() as *const _, b.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(e);
        }
        b = &b[n as usize..];
    }
    Ok(())
}

// ---------------------------------------------------------------- slow paths

/// A Scheme procedure bound in the kernel, by name.
fn kernel_proc(name: &str) -> Option<Value> {
    crate::interp::globals::globals().lookup(name)
}

/// `(%rvm-port-drain port result)`: hands a custom or soft port's pending
/// output to Scheme, then returns `result`.
pub fn drain_proc() -> Option<Value> {
    kernel_proc("%rvm-port-drain")
}

/// Ask Scheme to fill `p`'s read buffer, then retry the primitive.
fn fill_redirect(c: &mut Ctx, p: Value) -> Error {
    c.slow_port = p;
    match kernel_proc("%rvm-port-fill-retry") {
        Some(f) => Error::Redirect(f),
        None => Error::unsupported("custom ports before the kernel is loaded"),
    }
}

// ---------------------------------------------------------------- input

enum Avail {
    Ok,
    Eof,
}

/// Move unread bytes to the front of the read buffer, growing it to at
/// least `min_cap`; returns the buffer.
fn compact(p: Value, min_cap: usize) -> Value {
    let mut b = o::get(p, RBUF);
    let (rpos, rend) = (fx(p, RPOS), fx(p, REND));
    if !bv::is_bv(b) || bv::len(b) < min_cap {
        let nb = bv::make(min_cap.max(FD_BUF), 0);
        if bv::is_bv(b) {
            bv::bytes(nb)[..rend - rpos].copy_from_slice(&bv::bytes(b)[rpos..rend]);
        }
        o::set(p, RBUF, nb);
        b = nb;
    } else if rpos > 0 {
        bv::bytes(b).copy_within(rpos..rend, 0);
    }
    set_fx(p, BASE, fx(p, BASE) + rpos);
    set_fx(p, RPOS, 0);
    set_fx(p, REND, rend - rpos);
    b
}

/// Read more bytes from a file port; 0 at end of file.
fn refill_fd(c: &mut Ctx, p: Value) -> R<usize> {
    let fd = o::get(p, FD).fix_val() as i32;
    c.flush(); // prompts appear before a blocking read
    flush_out(c, p)?;
    let have = fx(p, REND) - fx(p, RPOS);
    let b = compact(p, (have + 1).max(FD_BUF));
    let rend = fx(p, REND);
    let room = bv::len(b) - rend;
    loop {
        // Reads straight into the buffer, so only as a native region when
        // the collector does not move it.
        let dst = unsafe { bv::data(b).add(rend) } as usize;
        let n = crate::interp::thread::blocking(false, || unsafe { libc::read(fd, dst as *mut _, room) });
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(sys_err("fill-input", p));
        }
        set_fx(p, REND, rend + n as usize);
        return Ok(n as usize);
    }
}

/// Make at least `n` bytes available at RPOS, or report end of file.
fn ensure(c: &mut Ctx, p: Value, n: usize) -> R<Avail> {
    loop {
        if fx(p, REND) - fx(p, RPOS) >= n {
            return Ok(Avail::Ok);
        }
        match kind(p) {
            K_FD => {
                if refill_fd(c, p)? == 0 {
                    return Ok(Avail::Eof);
                }
            }
            K_CUSTOM | K_SOFT => {
                // A soft port's characters wait decoded in UNREAD; a byte
                // read takes them in the port's encoding.
                let u = o::get(p, UNREAD);
                if u != NIL {
                    let s: String = o::list_to_vec(u)
                        .unwrap_or_default()
                        .iter()
                        .filter(|v| v.is_char())
                        .map(|v| v.char_val())
                        .collect();
                    o::set(p, UNREAD, NIL);
                    let b = encode(p, &s)?.into_owned();
                    unget(p, &b);
                    continue;
                }
                if flags(p) & F_EOF != 0 {
                    return Ok(Avail::Eof);
                }
                return Err(fill_redirect(c, p));
            }
            _ => return Ok(Avail::Eof),
        }
    }
}

/// End of file consumed: a custom port's source may produce more later.
fn take_eof(p: Value) {
    let f = flags(p);
    if f & F_EOF != 0 {
        set_flags(p, f & !F_EOF);
    }
}

fn rbytes<'a>(p: Value) -> &'a [u8] {
    let b = o::get(p, RBUF);
    if bv::is_bv(b) { &bv::bytes(b)[fx(p, RPOS)..fx(p, REND)] } else { &[] }
}

fn decoding_error(p: Value) -> Error {
    Error::throw("decoding-error", Some("scm_getc"), "input decoding error", vec![], Some(vec![p]))
}

/// Decode one character at RPOS: (char, bytes) or None at end of file.
fn decode(c: &mut Ctx, p: Value) -> R<Option<(char, usize)>> {
    let e = enc(p);
    let unit = match e {
        Enc::U16le | Enc::U16be => 2,
        Enc::U32le | Enc::U32be => 4,
        _ => 1,
    };
    if let Avail::Eof = ensure(c, p, unit)? {
        let left = rbytes(p).len();
        if left == 0 {
            return Ok(None);
        }
        // A partial unit at end of file.
        return if flags(p) & F_CONV_ERROR != 0 { Err(decoding_error(p)) } else { Ok(Some(('\u{FFFD}', left))) };
    }
    let b0 = rbytes(p)[0];
    let r = match e {
        Enc::Latin1 => (b0 as char, 1),
        Enc::Ascii => {
            if b0 >= 0x80 && flags(p) & F_CONV_ERROR != 0 {
                return Err(decoding_error(p));
            }
            (if b0 < 0x80 { b0 as char } else { '\u{FFFD}' }, 1)
        }
        Enc::Utf8 => {
            if b0 < 0x80 {
                (b0 as char, 1)
            } else {
                let need = match b0 {
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF4 => 4,
                    _ => 1,
                };
                if need > 1 {
                    let _ = ensure(c, p, need)?;
                }
                let bs = rbytes(p);
                let avail = bs.len().min(need);
                match std::str::from_utf8(&bs[..avail]) {
                    Ok(s) if avail == need => (s.chars().next().unwrap(), need),
                    _ => {
                        if flags(p) & F_CONV_ERROR != 0 {
                            return Err(decoding_error(p));
                        }
                        ('\u{FFFD}', 1)
                    }
                }
            }
        }
        Enc::U16le | Enc::U16be => {
            let rd = |bs: &[u8], i: usize| -> u16 {
                if e == Enc::U16le { u16::from_le_bytes([bs[i], bs[i + 1]]) } else { u16::from_be_bytes([bs[i], bs[i + 1]]) }
            };
            let w = rd(rbytes(p), 0);
            if (0xD800..0xDC00).contains(&w) {
                let _ = ensure(c, p, 4)?;
                let bs = rbytes(p);
                if bs.len() >= 4 {
                    let w2 = rd(bs, 2);
                    let cp = 0x10000 + (((w as u32) - 0xD800) << 10) + ((w2 as u32).wrapping_sub(0xDC00) & 0x3FF);
                    (char::from_u32(cp).unwrap_or('\u{FFFD}'), 4)
                } else {
                    ('\u{FFFD}', bs.len())
                }
            } else {
                (char::from_u32(w as u32).unwrap_or('\u{FFFD}'), 2)
            }
        }
        Enc::U32le | Enc::U32be => {
            let bs = rbytes(p);
            let a = [bs[0], bs[1], bs[2], bs[3]];
            let cp = if e == Enc::U32le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) };
            (char::from_u32(cp).unwrap_or('\u{FFFD}'), 4)
        }
    };
    Ok(Some(r))
}

#[inline]
fn read_char(c: &mut Ctx, p: Value, peek: bool) -> R<Value> {
    // Fast path: a buffered ASCII byte other than newline/tab/return on an
    // 8-bit-or-UTF-8 port with nothing unread.
    let f = flags(p);
    if f & F_CLOSED == 0 && (f & E_MASK) >> E_SHIFT <= Enc::Ascii as i64 && o::get(p, UNREAD) == NIL {
        let (pos, end) = (fx(p, RPOS), fx(p, REND));
        let buf = o::get(p, RBUF);
        if pos < end && bv::is_bv(buf) {
            let b = bv::bytes(buf)[pos];
            if (0x20..0x80).contains(&b) {
                if !peek {
                    set_fx(p, RPOS, pos + 1);
                    set_fx(p, COL, fx(p, COL) + 1);
                }
                return Ok(Value::chr(b as char));
            }
        }
    }
    read_char_slow(c, p, peek)
}

fn read_char_slow(c: &mut Ctx, p: Value, peek: bool) -> R<Value> {
    if flags(p) & F_CLOSED != 0 {
        return Err(Error::wrong_type(if peek { "peek-char" } else { "read-char" }, 1, "open input port", p));
    }
    let u = o::get(p, UNREAD);
    if o::is_pair(u) {
        let ch = o::get(u, 0);
        if !peek {
            o::set(p, UNREAD, o::get(u, 1));
            track_char(p, ch.char_val());
        }
        return Ok(ch);
    }
    match decode(c, p)? {
        None => {
            if !peek {
                take_eof(p);
            }
            Ok(EOF)
        }
        Some((ch, n)) => {
            if !peek {
                set_fx(p, RPOS, fx(p, RPOS) + n);
                track_char(p, ch);
            }
            Ok(Value::chr(ch))
        }
    }
}

/// Characters available without blocking, decoded (`drain-input`).
fn drain_chars(c: &mut Ctx, p: Value) -> R<String> {
    let mut s = String::new();
    let u = o::get(p, UNREAD);
    if o::is_pair(u) {
        for ch in o::list_to_vec(u).unwrap_or_default() {
            s.push(ch.char_val());
        }
        o::set(p, UNREAD, NIL);
    }
    while !rbytes(p).is_empty() {
        match decode(c, p)? {
            Some((ch, n)) => {
                set_fx(p, RPOS, fx(p, RPOS) + n);
                s.push(ch);
            }
            None => break,
        }
    }
    Ok(s)
}

// ---------------------------------------------------------------- output

/// String and bytevector output ports can seek back and overwrite: their
/// contents run to a high-water mark, kept in `REND` (unused on them).
fn mem_out(p: Value) -> bool {
    let f = flags(p);
    f & F_IN == 0 && matches!(f & K_MASK, K_STRING | K_BV)
}

/// Bytes of output a string or bytevector output port holds.
fn out_len(p: Value) -> usize {
    if mem_out(p) { fx(p, WEND).max(fx(p, REND)) } else { fx(p, WEND) }
}

fn wbuf_reserve(p: Value, extra: usize) -> Value {
    let b = o::get(p, WBUF);
    let wend = fx(p, WEND);
    let keep = out_len(p);
    if bv::is_bv(b) && bv::len(b) >= wend + extra {
        return b;
    }
    let cap = if bv::is_bv(b) { bv::len(b) } else { 0 };
    let ncap = (cap * 2).max(wend + extra).max(keep).max(256);
    let nb = bv::make(ncap, 0);
    if bv::is_bv(b) {
        bv::bytes(nb)[..keep].copy_from_slice(&bv::bytes(b)[..keep]);
    }
    o::set(p, WBUF, nb);
    nb
}

fn wbuf_append(p: Value, bytes: &[u8]) {
    let b = wbuf_reserve(p, bytes.len());
    let wend = fx(p, WEND);
    bv::bytes(b)[wend..wend + bytes.len()].copy_from_slice(bytes);
    set_fx(p, WEND, wend + bytes.len());
    if mem_out(p) && fx(p, REND) < wend + bytes.len() {
        set_fx(p, REND, wend + bytes.len());
    }
}

/// Write a file port's buffered output to its descriptor.
fn flush_out(c: &mut Ctx, p: Value) -> R<()> {
    if kind(p) != K_FD {
        return Ok(());
    }
    let fd = o::get(p, FD).fix_val();
    if fd == 1 {
        c.flush();
        return Ok(());
    }
    let wend = fx(p, WEND);
    if wend == 0 {
        return Ok(());
    }
    let b = o::get(p, WBUF);
    set_fx(p, WEND, 0);
    set_fx(p, BASE, fx(p, BASE) + wend);
    write_all_fd(fd as i32, &bv::bytes(b)[..wend]).map_err(|e| super::system::sys_error("force-output", e, vec![p]))
}

/// Flush every buffered file output port (exit, `flush-all-ports`).
pub fn flush_fd_ports(c: &mut Ctx) {
    if let Some(r) = FD_PORTS.get() {
        for h in ht::handles(r.get()) {
            let p = o::get(h, 0);
            if is_port(p) && flags(p) & F_CLOSED == 0 {
                let _ = flush_out(c, p);
            }
        }
    }
}

/// Encode text for `p`; characters the encoding cannot hold become `?`
/// (Guile's `substitute` strategy) or an escape (`escape`).
fn encode<'a>(p: Value, s: &'a str) -> R<std::borrow::Cow<'a, [u8]>> {
    use std::borrow::Cow;
    let e = enc(p);
    let limit = match e {
        Enc::Utf8 => return Ok(Cow::Borrowed(s.as_bytes())),
        Enc::Latin1 => 0xFF,
        Enc::Ascii => 0x7F,
        _ => {
            let mut out = Vec::with_capacity(s.len() * 2);
            for ch in s.chars() {
                match e {
                    Enc::U16le | Enc::U16be => {
                        let mut buf = [0u16; 2];
                        for u in ch.encode_utf16(&mut buf) {
                            out.extend_from_slice(&if e == Enc::U16le { u.to_le_bytes() } else { u.to_be_bytes() });
                        }
                    }
                    _ => {
                        let u = ch as u32;
                        out.extend_from_slice(&if e == Enc::U32le { u.to_le_bytes() } else { u.to_be_bytes() });
                    }
                }
            }
            return Ok(Cow::Owned(out));
        }
    };
    if s.is_ascii() {
        return Ok(Cow::Borrowed(s.as_bytes()));
    }
    let f = flags(p);
    if f & F_CONV_ERROR != 0 {
        if let Some(bad) = s.chars().find(|ch| (*ch as u32) > limit) {
            return Err(Error::throw(
                "encoding-error",
                Some("scm_putc"),
                "conversion to port encoding failed",
                vec![],
                Some(vec![p, Value::chr(bad)]),
            ));
        }
    }
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        if (ch as u32) <= limit {
            out.push(ch as u32 as u8);
        } else if f & F_CONV_ESCAPE != 0 {
            let esc = if (ch as u32) <= 0xFFFF { format!("\\u{:04X}", ch as u32) } else { format!("\\U{:06X}", ch as u32) };
            out.extend_from_slice(esc.as_bytes());
        } else {
            out.push(b'?');
        }
    }
    Ok(Cow::Owned(out))
}

/// Write bytes to output port `p`.
fn put_bytes(c: &mut Ctx, p: Value, bytes: &[u8], newline: bool) -> R<()> {
    let f = flags(p);
    match f & K_MASK {
        K_FD => {
            let fd = o::get(p, FD).fix_val();
            if fd == 1 {
                let mut out = super::STDOUT.lock().unwrap();
                out.extend_from_slice(bytes);
                if out.len() > 1 << 16 || f & F_UNBUF != 0 || (newline && f & F_LINEBUF != 0) {
                    super::flush_stdout(&mut out);
                }
            } else if fd == 2 || f & F_UNBUF != 0 {
                c.flush();
                flush_out(c, p)?;
                write_all_fd(fd as i32, bytes).map_err(|e| super::system::sys_error("write", e, vec![p]))?;
                set_fx(p, BASE, fx(p, BASE) + bytes.len());
            } else {
                wbuf_append(p, bytes);
                if fx(p, WEND) >= FD_BUF || (newline && f & F_LINEBUF != 0) {
                    flush_out(c, p)?;
                }
            }
        }
        K_STRING | K_BV => wbuf_append(p, bytes),
        K_CUSTOM | K_SOFT => {
            wbuf_append(p, bytes);
            c.drain = p;
        }
        _ => {}
    }
    Ok(())
}

/// Write `s` to output port `p`.
pub fn put_str(c: &mut Ctx, p: Value, s: &str) -> R<()> {
    if flags(p) & F_CLOSED != 0 {
        return Err(Error::wrong_type("put-string", 1, "open output port", p));
    }
    if kind(p) == K_STRING {
        // String ports hold UTF-8.
        put_bytes(c, p, s.as_bytes(), false)?;
    } else {
        let b = encode(p, s)?;
        put_bytes(c, p, &b, s.contains('\n'))?;
    }
    track(p, s);
    Ok(())
}

/// Text of a string output port.
fn output_string(p: Value) -> String {
    let b = o::get(p, WBUF);
    if !bv::is_bv(b) {
        return String::new();
    }
    String::from_utf8_lossy(&bv::bytes(b)[..out_len(p)]).into_owned()
}

fn close(c: &mut Ctx, p: Value) -> R<bool> {
    let f = flags(p);
    if f & F_CLOSED != 0 {
        return Ok(false);
    }
    flush_out(c, p)?;
    if f & K_MASK == K_FD {
        let fd = o::get(p, FD).fix_val();
        if fd > 2 {
            unsafe { libc::close(fd as i32) };
        }
        if let Some(r) = FD_PORTS.get() {
            ht::remove(r.get(), p);
        }
    }
    set_flags(p, f | F_CLOSED);
    o::set(p, RBUF, FALSE);
    Ok(true)
}

/// Does printing `v` need Scheme (a struct whose vtable has a printer)?
fn needs_scheme(v: Value, depth: u32) -> bool {
    if depth > 100_000 || !v.is_heap() {
        return false;
    }
    match o::type_of(v) {
        o::T_PAIR => needs_scheme(o::get(v, 0), depth + 1) || needs_scheme(o::get(v, 1), depth + 1),
        o::T_VECTOR => (0..o::len_of(v)).any(|i| needs_scheme(o::get(v, i), depth + 1)),
        o::T_STRUCT => true,
        _ => false,
    }
}

fn mode_flags(mode: &str) -> i64 {
    let mut fl = 0;
    if mode.contains('r') || mode.contains('+') {
        fl |= F_IN;
    }
    if mode.contains('w') || mode.contains('a') || mode.contains('+') {
        fl |= F_OUT;
    }
    if mode.contains('0') {
        fl |= F_UNBUF;
    }
    if mode.contains('l') {
        fl |= F_LINEBUF;
    }
    fl
}

fn string_input_port(s: Value) -> Value {
    let p = new_port(F_IN | K_STRING, -1, FALSE);
    let text = o::string_to_rust(s);
    let b = bv::from_bytes(text.as_bytes(), 0);
    o::set(p, RBUF, b);
    set_fx(p, REND, text.len());
    p
}

fn bv_range(a: &[Value], i: usize, len: usize, who: &str) -> R<(usize, usize)> {
    let start = match opt(a, i) {
        Some(v) => super::index_arg(v, len + 1, who, i + 1)?,
        None => 0,
    };
    let count = match opt(a, i + 1) {
        Some(v) => {
            let n = int_arg(v, who, i + 2)?;
            if n < 0 || start + n as usize > len {
                return Err(Error::out_of_range(who, i + 2, v));
            }
            n as usize
        }
        None => len - start,
    };
    Ok((start, count))
}

/// Take up to `n` bytes (all `n` unless at end of file). None at end of
/// file with nothing read.
fn take_bytes(c: &mut Ctx, p: Value, n: usize) -> R<Option<Vec<u8>>> {
    let mut out = Vec::new();
    while out.len() < n {
        if rbytes(p).is_empty() {
            match ensure(c, p, 1) {
                Ok(Avail::Ok) => {}
                Ok(Avail::Eof) => {
                    if out.is_empty() {
                        take_eof(p);
                        return Ok(None);
                    }
                    break;
                }
                Err(Error::Redirect(f)) => {
                    // Put back what we took, let Scheme fill, retry.
                    unget(p, &out);
                    return Err(Error::Redirect(f));
                }
                Err(e) => return Err(e),
            }
        }
        let bs = rbytes(p);
        let k = bs.len().min(n - out.len());
        out.extend_from_slice(&bs[..k]);
        set_fx(p, RPOS, fx(p, RPOS) + k);
    }
    Ok(Some(out))
}

/// Push bytes back in front of the read buffer.
fn unget(p: Value, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let rpos = fx(p, RPOS);
    let b = o::get(p, RBUF);
    if bv::is_bv(b) && rpos >= bytes.len() {
        bv::bytes(b)[rpos - bytes.len()..rpos].copy_from_slice(bytes);
        set_fx(p, RPOS, rpos - bytes.len());
        return;
    }
    let mut all = bytes.to_vec();
    all.extend_from_slice(rbytes(p));
    let base = (fx(p, BASE) + rpos).saturating_sub(bytes.len());
    let nb = bv::from_bytes(&all, 0);
    o::set(p, RBUF, nb);
    set_fx(p, RPOS, 0);
    set_fx(p, REND, all.len());
    set_fx(p, BASE, base);
}

fn is_input_side(p: Value) -> bool {
    let f = flags(p);
    f & F_IN != 0 && (f & K_MASK == K_BV || f & F_OUT == 0)
}

pub fn register(b: &mut Builder) {
    T_PORT.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "port",
            scan: o::Scan::From(0),
            print: Some(|v, _w, out| {
                let f = flags(v);
                out.push_str("#<");
                if f & F_CLOSED != 0 {
                    out.push_str("closed: ");
                }
                out.push_str(match (f & F_IN != 0, f & F_OUT != 0) {
                    (true, true) => "input-output: ",
                    (true, false) => "input: ",
                    _ => "output: ",
                });
                match f & K_MASK {
                    K_STRING => out.push_str("string"),
                    K_VOID => out.push_str("void"),
                    K_BV => out.push_str(if f & F_IN != 0 { "r6rs-bytevector-input-port" } else { "r6rs-bytevector-output-port" }),
                    K_CUSTOM => out.push_str(match (f & F_IN != 0, f & F_OUT != 0) {
                        (true, true) => "r6rs-custom-binary-input/output-port",
                        (true, false) => "r6rs-custom-binary-input-port",
                        _ => "r6rs-custom-binary-output-port",
                    }),
                    K_SOFT => out.push_str("soft"),
                    _ => {
                        let n = o::get(v, NAME);
                        if o::is_string(n) {
                            out.push_str(&o::string_to_rust(n));
                        } else {
                            out.push_str("file");
                        }
                    }
                }
                // fports.c prints the descriptor of an open file port.
                if f & K_MASK == K_FD && f & F_CLOSED == 0 {
                    out.push_str(&format!(" {}>", o::get(v, FD).fix_val()));
                } else {
                    out.push_str(&format!(" {:x}>", v.0));
                }
            }),
            equal: None,
            finalize: None,
        })
    });
    let _ = FD_PORTS.set(o::root(ht::make(ht::Kind::Eq, ht::WEAK_KEY, 31)));
    // Guile's standard ports have no file name.
    let stdin = new_fd_port(F_IN, 0, FALSE);
    let stdout = new_fd_port(F_OUT, 1, FALSE);
    let stderr = new_fd_port(F_OUT, 2, FALSE);
    let fl = |v| o::root(o::make_fluid(v));
    let fluids = Fluids {
        input: fl(stdin),
        output: fl(stdout),
        error: fl(stderr),
        warning: fl(stderr),
        load: fl(FALSE),
    };
    super::define_value("%rvm-stdout", stdout);
    let _ = FLUIDS.set(fluids);

    // --- root module: print.c, strports.c, and ports.c's early bindings
    prim!(b, "%rvm-current-output-port", 0, 0, PURE, |_c, a| Ok(current_output()));
    prim!(b, "%rvm-current-error-port", 0, 0, PURE, |_c, a| Ok(current_error()));
    prim!(b, "%port-or-current", 1, 1, PURE, |_c, a| {
        if a[0] == TRUE {
            return Ok(current_output());
        }
        out_port(a, 0, "display")
    });
    prim!(b, "%put-string", 2, 2, BLOCKS, |c, a| {
        let p = out_port(a, 1, "put-string")?;
        put_str(c, p, &o::string_to_rust(a[0]))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "%write-error", 1, 1, BLOCKS, |c, a| {
        c.flush();
        eprint!("{}", o::string_or_symbol(a[0]).unwrap_or_default());
        Ok(UNSPECIFIED)
    });
    prim!(b, "%object->string", 1, 1, ALLOCATES, |_c, a| Ok(o::string(&printer::to_string(a[0], true))));
    // (%print-simple x port write?): print unless x needs a Scheme printer.
    prim!(b, "%print-simple", 3, 3, BLOCKS, |c, a| {
        if needs_scheme(a[0], 0) {
            return Ok(FALSE);
        }
        let p = out_port(a, 1, "write")?;
        let ascii = matches!(enc(p), Enc::Ascii | Enc::Latin1) && kind(p) != K_STRING;
        let s = printer::to_string_for(a[0], a[2] != FALSE, ascii);
        put_str(c, p, &s)?;
        Ok(TRUE)
    });
    prim!(b, "%print-simple-force", 3, 3, BLOCKS, |c, a| {
        let p = out_port(a, 1, "write")?;
        let s = printer::to_string(a[0], a[2] != FALSE);
        put_str(c, p, &s)?;
        Ok(TRUE)
    });
    prim!(b, "newline", 0, 1, BLOCKS, |c, a| {
        let p = out_port(a, 0, "newline")?;
        put_str(c, p, "\n")?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "write-char", 1, 2, BLOCKS, |c, a| {
        if !a[0].is_char() {
            return Err(Error::wrong_type("write-char", 1, "character", a[0]));
        }
        let p = out_port(a, 1, "write-char")?;
        let mut buf = [0u8; 4];
        put_str(c, p, a[0].char_val().encode_utf8(&mut buf))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "open-input-string", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("open-input-string", 1, "string", a[0]));
        }
        Ok(string_input_port(a[0]))
    });
    prim!(b, "open-output-string", 0, 0, ALLOCATES, |_c, a| Ok(new_port(F_OUT | K_STRING, -1, FALSE)));
    prim!(b, "get-output-string", 1, 1, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "get-output-string", 1)?;
        if kind(p) != K_STRING || flags(p) & F_OUT == 0 {
            return Err(Error::wrong_type("get-output-string", 1, "string output port", p));
        }
        Ok(o::string(&output_string(p)))
    });
    prim!(b, "%make-void-port", 1, 1, ALLOCATES, |_c, a| {
        let m = o::string_or_symbol(a[0]).unwrap_or_default();
        Ok(new_port(K_VOID | mode_flags(&m), -1, FALSE))
    });
    prim!(b, "%rvm-read-line", 1, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "%read-line")?;
        // Fast path: a UTF-8 line already in the buffer.
        if !o::is_pair(o::get(p, UNREAD)) && enc(p) == Enc::Utf8 {
            let bs = rbytes(p);
            if let Some(i) = bs.iter().position(|&b| b == b'\n') {
                if let Ok(s) = std::str::from_utf8(&bs[..i]) {
                    let line = o::string(s);
                    set_fx(p, RPOS, fx(p, RPOS) + i + 1);
                    track(p, s);
                    track_char(p, '\n');
                    return Ok(o::cons(line, Value::chr('\n')));
                }
            }
        }
        let mut line = String::new();
        loop {
            let ch = match read_char(c, p, false) {
                Ok(ch) => ch,
                Err(Error::Redirect(f)) => {
                    // Put back what this call consumed, then fill.
                    let mut l = o::get(p, UNREAD);
                    for ch in line.chars().rev() {
                        l = o::cons(Value::chr(ch), l);
                    }
                    o::set(p, UNREAD, l);
                    return Err(Error::Redirect(f));
                }
                Err(e) => return Err(e),
            };
            if ch == EOF {
                if line.is_empty() {
                    return Ok(o::cons(EOF, EOF));
                }
                return Ok(o::cons(o::string(&line), EOF));
            }
            let chv = ch.char_val();
            if chv == '\n' {
                return Ok(o::cons(o::string(&line), ch));
            }
            line.push(chv);
        }
    });
    // (%rvm-read-delimited! delims str gobble port start end)
    prim!(b, "%rvm-read-delimited!", 6, 6, BLOCKS, |c, a| {
        let delims = o::string_chars(a[0]);
        let p = in_port(a, 3, "%read-delimited!")?;
        let (start, end) = (int_arg(a[4], "%read-delimited!", 5)?, int_arg(a[5], "%read-delimited!", 6)?);
        let mut j = start;
        while j < end {
            let ch = read_char(c, p, false)?;
            if ch == EOF {
                return Ok(o::cons(EOF, Value::fix(j - start)));
            }
            if delims.contains(&ch.char_val()) {
                if a[2] == FALSE {
                    o::set(p, UNREAD, o::cons(ch, o::get(p, UNREAD)));
                }
                return Ok(o::cons(ch, Value::fix(j - start)));
            }
            o::string_set(a[1], j as usize, ch.char_val());
            j += 1;
        }
        Ok(o::cons(FALSE, Value::fix(j - start)))
    });
    // (%rvm-read-string!/partial str port start end): what is available,
    // at least one character, #f at end of file.
    prim!(b, "%rvm-read-string!/partial", 4, 4, BLOCKS, |c, a| {
        let p = in_port(a, 1, "read-string!/partial")?;
        let (start, end) = (int_arg(a[2], "read-string!/partial", 3)?, int_arg(a[3], "read-string!/partial", 4)?);
        let mut j = start;
        while j < end {
            if j > start && rbytes(p).is_empty() && !o::is_pair(o::get(p, UNREAD)) {
                break;
            }
            let ch = read_char(c, p, false)?;
            if ch == EOF {
                return Ok(if j == start { FALSE } else { Value::fix(j - start) });
            }
            o::string_set(a[0], j as usize, ch.char_val());
            j += 1;
        }
        Ok(Value::fix(j - start))
    });
    prim!(b, "%rvm-put-substring", 4, 4, BLOCKS, |c, a| {
        let p = out_port(a, 0, "write-string/partial")?;
        let s = o::string_chars(a[1]);
        let (start, end) = (a[2].fix_val() as usize, a[3].fix_val() as usize);
        let t: String = s[start.min(s.len())..end.min(s.len())].iter().collect();
        put_str(c, p, &t)?;
        Ok(UNSPECIFIED)
    });
    // (%rvm-fdopen fd mode name): fdopen for the kernel (fdopen itself is
    // in (ice-9 ioext)).
    prim!(b, "%rvm-fdopen", 3, 3, ALLOCATES, |_c, a| {
        let fd = int_arg(a[0], "fdopen", 1)?;
        let mode = o::string_or_symbol(a[1]).unwrap_or_default();
        Ok(new_fd_port(mode_flags(&mode), fd, a[2]))
    });
    prim!(b, "%rvm-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]))));
    prim!(b, "%rvm-flush-stdout", 0, 0, BLOCKS, |c, a| {
        c.flush_all();
        Ok(UNSPECIFIED)
    });

    // --- slow paths for custom and soft ports (runtime/kernel.scm)
    prim!(b, "%rvm-slow-port", 0, 0, PURE, |c, a| Ok(std::mem::replace(&mut c.slow_port, FALSE)));
    // (%rvm-port-kind port): custom, soft or other.
    prim!(b, "%rvm-port-kind", 1, 1, PURE, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-kind", 1)?;
        Ok(o::intern(match kind(p) {
            K_CUSTOM => "custom",
            K_SOFT => "soft",
            _ => "other",
        }))
    });
    prim!(b, "%rvm-port-procs", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "%rvm-port-procs", 1)?, PROCS)));
    // (%rvm-port-fill-target port) => (bv . start): room after compaction.
    prim!(b, "%rvm-port-fill-target", 1, 1, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-fill-target", 1)?;
        let have = fx(p, REND) - fx(p, RPOS);
        let b = compact(p, (have + 1).max(4096));
        Ok(o::cons(b, Value::fix(fx(p, REND) as i64)))
    });
    // (%rvm-port-filled! port n): n bytes were stored after REND (0: EOF).
    prim!(b, "%rvm-port-filled!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-filled!", 1)?;
        let n = int_arg(a[1], "%rvm-port-filled!", 2)?.max(0) as usize;
        if fx(p, REND) + n > bv::len(o::get(p, RBUF)) {
            // r6rs-ports.c: read! returned more than it was asked for.
            return Err(Error::out_of_range("custom_binary_port_read", 1, a[1]));
        }
        if n == 0 {
            set_flags(p, flags(p) | F_EOF);
        } else {
            set_fx(p, REND, (fx(p, REND) + n).min(bv::len(o::get(p, RBUF))));
        }
        Ok(UNSPECIFIED)
    });
    // (%rvm-port-push-char! port c): a soft port's get-char result.
    prim!(b, "%rvm-port-push-char!", 2, 2, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-push-char!", 1)?;
        if a[1].is_char() {
            // Kept decoded at the end of the unread list, so peeking and
            // unreading work alike.
            let mut v = o::list_to_vec(o::get(p, UNREAD)).unwrap_or_default();
            v.push(a[1]);
            o::set(p, UNREAD, o::list(&v));
        } else {
            set_flags(p, flags(p) | F_EOF);
        }
        Ok(UNSPECIFIED)
    });
    // (%rvm-port-pending port) => bytevector of pending output (emptied).
    prim!(b, "%rvm-port-pending", 1, 1, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-pending", 1)?;
        let w = o::get(p, WBUF);
        let n = fx(p, WEND);
        let bytes: &[u8] = if bv::is_bv(w) { &bv::bytes(w)[..n] } else { &[] };
        // A soft port takes text: decode in the port's encoding.
        let out = if kind(p) == K_SOFT {
            match enc(p) {
                Enc::Latin1 => o::string(&bytes.iter().map(|&b| b as char).collect::<String>()),
                _ => o::string(&String::from_utf8_lossy(bytes)),
            }
        } else {
            bv::from_bytes(bytes, 0)
        };
        set_fx(p, WEND, 0);
        set_fx(p, BASE, fx(p, BASE) + n);
        Ok(out)
    });
    prim!(b, "%rvm-port-mark-closed!", 1, 1, 0, |_c, a| {
        let p = port_arg(a[0], "close-port", 1)?;
        set_flags(p, flags(p) | F_CLOSED);
        Ok(UNSPECIFIED)
    });
    // (%rvm-make-soft-port procs mode)
    prim!(b, "%rvm-make-soft-port", 2, 2, ALLOCATES, |_c, a| {
        let m = o::string_or_symbol(a[1]).unwrap_or_default();
        let p = new_port(K_SOFT | mode_flags(&m), -1, FALSE);
        o::set(p, PROCS, a[0]);
        Ok(p)
    });
    // (%rvm-make-custom-port procs in? out?)
    prim!(b, "%rvm-make-custom-port", 3, 3, ALLOCATES, |_c, a| {
        let mut fl = K_CUSTOM | ((Enc::Latin1 as i64) << E_SHIFT);
        if a[1] != FALSE {
            fl |= F_IN;
        }
        if a[2] != FALSE {
            fl |= F_OUT;
        }
        let p = new_port(fl, -1, FALSE);
        o::set(p, PROCS, a[0]);
        Ok(p)
    });
    // (%rvm-port-reset-buffers! port pos): after a custom port's seek.
    prim!(b, "%rvm-port-reset-buffers!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "seek", 1)?;
        set_fx(p, RPOS, 0);
        set_fx(p, REND, 0);
        o::set(p, UNREAD, NIL);
        set_fx(p, BASE, int_arg(a[1], "seek", 2)?.max(0) as usize);
        set_flags(p, flags(p) & !F_EOF);
        Ok(UNSPECIFIED)
    });
    // Bytes buffered for reading (a custom port's position is its
    // source's minus these).
    prim!(b, "%rvm-port-buffered", 1, 1, PURE, |_c, a| {
        let p = port_arg(a[0], "port-position", 1)?;
        Ok(Value::fix((fx(p, REND) - fx(p, RPOS)) as i64))
    });

    // Guile's scm_i_scan_for_encoding: "coding: NAME" in a comment in
    // the next 500 bytes of a file port, read without moving it.
    prim!(b, "file-encoding", 1, 1, BLOCKS, |_c, a| {
        let p = port_arg(a[0], "file-encoding", 1)?;
        if kind(p) != K_FD || o::get(p, UNREAD) != NIL {
            return Ok(FALSE);
        }
        let fd = o::get(p, FD).fix_val() as i32;
        let buffered = (fx(p, REND) - fx(p, RPOS)) as i64;
        let cur = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
        if cur < 0 {
            return Ok(FALSE);
        }
        let mut buf = [0u8; 500];
        // SAFETY: reads into a local buffer of the given length.
        let n = unsafe { libc::pread(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), cur - buffered) };
        if n <= 0 {
            return Ok(FALSE);
        }
        Ok(match scan_for_encoding(&buf[..n as usize]) {
            Some(name) => o::string(&name),
            None => FALSE,
        })
    });
    // Both in the root module and in (ice-9 ports).
    for ext in [None, Some("scm_init_ice_9_ports")] {
        match ext {
            Some(e) => b.begin_extension(e),
            None => b.end_extension(),
        }
        prim!(b, "set-port-encoding!", 2, 2, 0, |_c, a| {
            let p = port_arg(a[0], "set-port-encoding!", 1)?;
            set_encoding(p, &o::string_or_symbol(a[1]).unwrap_or_default(), "set-port-encoding!")?;
            Ok(UNSPECIFIED)
        });
        prim!(b, "eof-object?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == EOF)));
        prim!(b, "force-output", 0, 1, BLOCKS, |c, a| {
            let p = out_port(a, 0, "force-output")?;
            flush_out(c, p)?;
            if matches!(kind(p), K_CUSTOM | K_SOFT) && fx(p, WEND) > 0 {
                c.drain = p;
            }
            Ok(UNSPECIFIED)
        });
        prim!(b, "close-port", 1, 1, BLOCKS, |c, a| {
            let p = port_arg(a[0], "close-port", 1)?;
            close_any(c, p)
        });
        prim!(b, "current-error-port", 0, 0, PURE, |_c, a| Ok(current_error()));
        prim!(b, "current-warning-port", 0, 0, PURE, |_c, a| Ok(fluid_val(FLUIDS.get().unwrap().warning)));
    }

    // --- (ice-9 ports): the rest of ports.c
    b.begin_extension("scm_init_ice_9_ports");
    prim!(b, "current-input-port", 0, 0, PURE, |_c, a| Ok(current_input()));
    prim!(b, "current-output-port", 0, 0, PURE, |_c, a| Ok(current_output()));
    prim!(b, "current-load-port", 0, 0, PURE, |_c, a| Ok(fluid_val(FLUIDS.get().unwrap().load)));
    prim!(b, "port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]))));
    prim!(b, "input-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && flags(a[0]) & F_IN != 0)));
    prim!(b, "output-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && flags(a[0]) & F_OUT != 0)));
    prim!(b, "port-closed?", 1, 1, PURE, |_c, a| Ok(Value::bool(flags(port_arg(a[0], "port-closed?", 1)?) & F_CLOSED != 0)));
    prim!(b, "port-mode", 1, 1, PURE, |_c, a| {
        let f = flags(port_arg(a[0], "port-mode", 1)?);
        Ok(o::string(match (f & F_IN != 0, f & F_OUT != 0) {
            (true, true) => "r+",
            (true, false) => "r",
            _ => "w",
        }))
    });
    // Guile closes the whole port, even an input/output one (ports.c).
    prim!(b, "close-input-port", 1, 1, BLOCKS, |c, a| {
        let p = a[0];
        if !is_port(p) || flags(p) & F_IN == 0 {
            return Err(Error::wrong_type("close-input-port", 1, "input port", p));
        }
        close_any(c, p).map(|_| UNSPECIFIED)
    });
    prim!(b, "close-output-port", 1, 1, BLOCKS, |c, a| {
        let p = a[0];
        if !is_port(p) || flags(p) & F_OUT == 0 {
            return Err(Error::wrong_type("close-output-port", 1, "output port", p));
        }
        close_any(c, p).map(|_| UNSPECIFIED)
    });
    prim!(b, "%port-encoding", 1, 1, PURE, |_c, a| Ok(o::intern(enc_name(enc(port_arg(a[0], "port-encoding", 1)?)))));
    prim!(b, "%set-port-encoding!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "set-port-encoding!", 1)?;
        set_encoding(p, &o::string_or_symbol(a[1]).unwrap_or_default(), "set-port-encoding!")?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-conversion-strategy", 1, 1, PURE, |_c, a| {
        if a[0] == FALSE {
            return Ok(o::intern("substitute"));
        }
        let f = flags(port_arg(a[0], "port-conversion-strategy", 1)?);
        Ok(o::intern(if f & F_CONV_ERROR != 0 {
            "error"
        } else if f & F_CONV_ESCAPE != 0 {
            "escape"
        } else {
            "substitute"
        }))
    });
    prim!(b, "set-port-conversion-strategy!", 2, 2, 0, |_c, a| {
        if a[0] == FALSE {
            return Ok(UNSPECIFIED);
        }
        let p = port_arg(a[0], "set-port-conversion-strategy!", 1)?;
        let f = flags(p) & !(F_CONV_ERROR | F_CONV_ESCAPE);
        let f = match o::symbol_name(a[1]) {
            Some("error") => f | F_CONV_ERROR,
            Some("escape") => f | F_CONV_ESCAPE,
            Some("substitute") => f,
            _ => return Err(Error::wrong_type("set-port-conversion-strategy!", 2, "conversion strategy", a[1])),
        };
        set_flags(p, f);
        Ok(UNSPECIFIED)
    });
    prim!(b, "read-char", 0, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "read-char")?;
        read_char(c, p, false)
    });
    prim!(b, "peek-char", 0, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "peek-char")?;
        read_char(c, p, true)
    });
    prim!(b, "unread-char", 1, 2, 0, |_c, a| {
        let p = in_port(a, 1, "unread-char")?;
        o::set(p, UNREAD, o::cons(a[0], o::get(p, UNREAD)));
        let col = o::get(p, COL).fix_val();
        if a[0].is_char() && a[0].char_val() == '\n' {
            o::set(p, LINE, Value::fix((o::get(p, LINE).fix_val() - 1).max(0)));
        } else if col > 0 {
            o::set(p, COL, Value::fix(col - 1));
        }
        Ok(a[0])
    });
    prim!(b, "unread-string", 1, 2, 0, |_c, a| {
        let p = in_port(a, 1, "unread-string")?;
        let mut u = o::get(p, UNREAD);
        for ch in o::string_chars(a[0]).into_iter().rev() {
            u = o::cons(Value::chr(ch), u);
        }
        o::set(p, UNREAD, u);
        Ok(UNSPECIFIED)
    });
    prim!(b, "char-ready?", 0, 1, 0, |_c, a| {
        let p = in_port(a, 0, "char-ready?")?;
        if o::is_pair(o::get(p, UNREAD)) || !rbytes(p).is_empty() {
            return Ok(TRUE);
        }
        if kind(p) == K_FD {
            let mut pfd = libc::pollfd { fd: o::get(p, FD).fix_val() as i32, events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut pfd, 1, 0) };
            return Ok(Value::bool(r != 0));
        }
        Ok(TRUE)
    });
    prim!(b, "setvbuf", 2, 3, 0, |c, a| {
        let p = port_arg(a[0], "setvbuf", 1)?;
        flush_out(c, p)?;
        let f = flags(p) & !(F_UNBUF | F_LINEBUF);
        set_flags(p, match o::symbol_name(a[1]) {
            Some("none") => f | F_UNBUF,
            Some("line") => f | F_LINEBUF,
            _ => f,
        });
        Ok(UNSPECIFIED)
    });
    prim!(b, "drain-input", 1, 1, ALLOCATES, |c, a| {
        let p = port_arg(a[0], "drain-input", 1)?;
        Ok(o::string(&drain_chars(c, p)?))
    });
    prim!(b, "flush-all-ports", 0, 0, BLOCKS, |c, a| {
        c.flush_all();
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-line", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-line", 1)?, LINE)));
    prim!(b, "set-port-line!", 2, 2, 0, |_c, a| {
        o::set(port_arg(a[0], "set-port-line!", 1)?, LINE, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-column", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-column", 1)?, COL)));
    prim!(b, "set-port-column!", 2, 2, 0, |_c, a| {
        o::set(port_arg(a[0], "set-port-column!", 1)?, COL, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-filename", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-filename", 1)?, NAME)));
    prim!(b, "set-port-filename!", 2, 2, 0, |_c, a| {
        o::set(port_arg(a[0], "set-port-filename!", 1)?, NAME, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%port-property", 2, 2, PURE, |_c, a| {
        let p = port_arg(a[0], "%port-property", 1)?;
        let mut l = o::get(p, PROPS);
        while o::is_pair(l) {
            let e = o::get(l, 0);
            if o::get(e, 0) == a[1] {
                return Ok(o::get(e, 1));
            }
            l = o::get(l, 1);
        }
        Ok(FALSE)
    });
    prim!(b, "%set-port-property!", 3, 3, 0, |_c, a| {
        let p = port_arg(a[0], "%set-port-property!", 1)?;
        o::set(p, PROPS, o::cons(o::cons(a[1], a[2]), o::get(p, PROPS)));
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-char", 2, 2, BLOCKS, |c, a| {
        let p = out_port(a, 0, "put-char")?;
        if !a[1].is_char() {
            return Err(Error::wrong_type("put-char", 2, "character", a[1]));
        }
        let mut buf = [0u8; 4];
        put_str(c, p, a[1].char_val().encode_utf8(&mut buf))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-string", 2, 4, BLOCKS, |c, a| {
        let p = out_port(a, 0, "put-string")?;
        if !o::is_string(a[1]) {
            return Err(Error::wrong_type("put-string", 2, "string", a[1]));
        }
        let s = o::string_chars(a[1]);
        let start = opt(a, 2).map(|v| v.fix_val() as usize).unwrap_or(0);
        let end = opt(a, 3).map(|v| start + v.fix_val() as usize).unwrap_or(s.len());
        let t: String = s[start.min(s.len())..end.min(s.len())].iter().collect();
        put_str(c, p, &t)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "seek", 3, 3, BLOCKS, |c, a| {
        let p = port_arg(a[0], "seek", 1)?;
        check_open(p, "seek")?;
        let off = super::numbers::to_i128(a[1]).ok_or_else(|| Error::wrong_type("seek", 2, "integer", a[1]))? as i64;
        let whence = int_arg(a[2], "seek", 3)?;
        match kind(p) {
            K_FD => {
                flush_out(c, p)?;
                let fd = o::get(p, FD).fix_val() as i32;
                let buffered = (fx(p, REND) - fx(p, RPOS)) as i64;
                let unread = o::list_to_vec(o::get(p, UNREAD)).map(|v| v.len()).unwrap_or(0) as i64;
                if whence == 1 && off == 0 {
                    let cur = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
                    if cur < 0 {
                        return Err(sys_err("seek", p));
                    }
                    return super::numbers::from_i128((cur - buffered - unread) as i128);
                }
                let off = if whence == 1 { off - buffered - unread } else { off };
                let r = unsafe { libc::lseek(fd, off, whence as i32) };
                if r < 0 {
                    return Err(sys_err("seek", p));
                }
                set_fx(p, RPOS, 0);
                set_fx(p, REND, 0);
                set_fx(p, BASE, r as usize);
                o::set(p, UNREAD, NIL);
                super::numbers::from_i128(r as i128)
            }
            K_STRING | K_BV => {
                let input = is_input_side(p);
                let (len, cur) = if input { (fx(p, REND), fx(p, RPOS)) } else { (out_len(p), fx(p, WEND)) };
                let target = match whence {
                    0 => off,
                    1 => cur as i64 + off,
                    _ => len as i64 + off,
                };
                if target < 0 || target as usize > len {
                    return Err(Error::out_of_range("seek", 2, a[1]));
                }
                if input {
                    set_fx(p, RPOS, target as usize);
                    o::set(p, UNREAD, NIL);
                } else {
                    // Keep the high-water mark before moving back.
                    set_fx(p, REND, out_len(p));
                    set_fx(p, WEND, target as usize);
                }
                Ok(Value::fix(target))
            }
            K_CUSTOM => {
                c.slow_port = p;
                match kernel_proc("%rvm-port-seek-slow") {
                    Some(f) => Err(Error::Redirect(f)),
                    None => Err(Error::unsupported("seek on a custom port")),
                }
            }
            _ => Err(Error::wrong_type("seek", 1, "seekable port", p)),
        }
    });
    prim!(b, "truncate-file", 1, 2, BLOCKS, |c, a| {
        let len = opt(a, 1).map(|v| int_arg(v, "truncate-file", 2)).transpose()?;
        if is_port(a[0]) {
            let p = a[0];
            flush_out(c, p)?;
            if kind(p) == K_FD {
                let fd = o::get(p, FD).fix_val() as i32;
                let l = match len {
                    Some(l) => l,
                    None => unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) },
                };
                if unsafe { libc::ftruncate(fd, l) } < 0 {
                    return Err(sys_err("truncate-file", p));
                }
            } else if kind(p) == K_STRING || kind(p) == K_BV {
                let l = len.unwrap_or(fx(p, WEND) as i64).max(0) as usize;
                let l = l.min(out_len(p));
                set_fx(p, WEND, l.min(fx(p, WEND)));
                if mem_out(p) {
                    set_fx(p, REND, l);
                }
            }
            return Ok(UNSPECIFIED);
        }
        let path = super::system::str_arg(a[0], "truncate-file", 1)?;
        let l = len.ok_or_else(|| Error::wrong_num_args(o::intern("truncate-file")))?;
        let cs = std::ffi::CString::new(path).map_err(|_| Error::wrong_type("truncate-file", 1, "string", a[0]))?;
        if unsafe { libc::truncate(cs.as_ptr(), l) } < 0 {
            return Err(sys_err("truncate-file", a[0]));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-for-each", 1, 1, 0, |_c, a| Err(Error::unsupported("port-for-each")));
    prim!(b, "port-read", 1, 1, 0, |_c, a| Err(Error::unsupported("port-read")));
    prim!(b, "port-write", 1, 1, 0, |_c, a| Err(Error::unsupported("port-write")));
    // Guile's port internals (buffer records, encoders), used by the Scheme
    // port implementations (suspendable ports). Ours differ: these raise.
    fn internal(_c: &mut Ctx, _a: &[Value]) -> R<Value> {
        Err(Error::unsupported("Guile port internals (port buffers)"))
    }
    for name in [
        "port-read-buffer", "port-write-buffer", "port-auxiliary-write-buffer",
        "expand-port-read-buffer!",
        "port-clear-stream-start-for-bom-read", "port-clear-stream-start-for-bom-write",
        "specialize-port-encoding!", "port-decode-char", "port-encode-char",
        "port-encode-chars", "port-read-buffering", "port-poll",
        "port-read-wait-fd", "port-write-wait-fd",
    ] {
        b.add(name, 0, VARIADIC, 0, internal);
    }
    prim!(b, "port-line-buffered?", 1, 1, PURE, |_c, a| Ok(Value::bool(flags(port_arg(a[0], "port-line-buffered?", 1)?) & F_LINEBUF != 0)));
    prim!(b, "port-random-access?", 1, 1, PURE, |_c, a| {
        let p = port_arg(a[0], "port-random-access?", 1)?;
        Ok(Value::bool(match kind(p) {
            K_FD => (unsafe { libc::lseek(o::get(p, FD).fix_val() as i32, 0, libc::SEEK_CUR) }) >= 0,
            K_STRING | K_BV => true,
            _ => false,
        }))
    });
    b.end_extension();
    super::define_extension_value("scm_init_ice_9_ports", "the-eof-object", EOF);
    super::define_extension_value("scm_init_ice_9_ports", "SEEK_SET", Value::fix(0));
    super::define_extension_value("scm_init_ice_9_ports", "SEEK_CUR", Value::fix(1));
    super::define_extension_value("scm_init_ice_9_ports", "SEEK_END", Value::fix(2));
    let f = FLUIDS.get().unwrap();
    super::define_extension_value("scm_init_ice_9_ports", "%current-input-port-fluid", f.input.get());
    super::define_extension_value("scm_init_ice_9_ports", "%current-output-port-fluid", f.output.get());
    super::define_extension_value("scm_init_ice_9_ports", "%current-error-port-fluid", f.error.get());
    super::define_extension_value("scm_init_ice_9_ports", "%current-warning-port-fluid", f.warning.get());

    // --- fports.c
    prim!(b, "%set-default-port-encoding-fluid!", 1, 1, 0, |_c, a| {
        let _ = ENC_FLUID.set(o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%rvm-locale-encoding", 0, 0, ALLOCATES, |_c, _a| {
        Ok(o::string(enc_name(locale_encoding())))
    });
    prim!(b, "%set-port-name-canonicalization-fluid!", 1, 1, 0, |_c, a| {
        let _ = CANON_FLUID.set(o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    for ext in [None, Some("scm_init_ice_9_fports")] {
        match ext {
            Some(e) => b.begin_extension(e),
            None => b.end_extension(),
        }
        // (open-file name mode #:encoding enc #:guess-encoding g)
        prim!(b, "open-file", 2, VARIADIC, BLOCKS, |_c, a| {
            let path = o::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type("open-file", 1, "string", a[0]))?;
            let mode = o::string_or_symbol(a[1]).unwrap_or_default();
            let mut encoding = None;
            let mut i = 2;
            while i + 1 < a.len() {
                if o::is_keyword(a[i]) && o::symbol_name(o::get(a[i], 0)) == Some("encoding") && o::is_string(a[i + 1]) {
                    encoding = Some(o::string_to_rust(a[i + 1]));
                }
                i += 2;
            }
            let (r, w) = (mode.contains('r') || mode.contains('+'), mode.contains('w') || mode.contains('a') || mode.contains('+'));
            let mut fl = libc::O_CLOEXEC;
            fl |= match (r, w) {
                (true, true) => libc::O_RDWR,
                (false, true) => libc::O_WRONLY,
                _ => libc::O_RDONLY,
            };
            if mode.contains('w') {
                fl |= libc::O_CREAT | libc::O_TRUNC;
            }
            if mode.contains('a') {
                fl |= libc::O_CREAT | libc::O_APPEND;
            }
            let cs = std::ffi::CString::new(path).map_err(|_| Error::wrong_type("open-file", 1, "string", a[0]))?;
            let fd = unsafe { libc::open(cs.as_ptr(), fl, 0o666 as libc::c_uint) };
            if fd < 0 {
                let e = std::io::Error::last_os_error();
                let msg = e.to_string();
                let msg = match msg.find(" (os error") {
                    Some(i) => msg[..i].to_string(),
                    None => msg,
                };
                return Err(Error::throw(
                    "system-error",
                    Some("open-file"),
                    "~A: ~S",
                    vec![o::string(&msg), a[0]],
                    Some(vec![Value::fix(e.raw_os_error().unwrap_or(0) as i64)]),
                ));
            }
            let p = new_fd_port(mode_flags(&mode), fd as i64, canonical_port_name(a[0]));
            if mode.contains('b') {
                set_encoding(p, "ISO-8859-1", "open-file")?;
            }
            if let Some(e) = encoding {
                set_encoding(p, &e, "open-file")?;
            }
            Ok(p)
        });
    }
    prim!(b, "file-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && kind(a[0]) == K_FD)));
    prim!(b, "port-revealed", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-revealed", 1)?, REVEALED)));
    prim!(b, "set-port-revealed!", 2, 2, 0, |_c, a| {
        o::set(port_arg(a[0], "set-port-revealed!", 1)?, REVEALED, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "adjust-port-revealed!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "adjust-port-revealed!", 1)?;
        let n = o::get(p, REVEALED).fix_val() + int_arg(a[1], "adjust-port-revealed!", 2)?;
        o::set(p, REVEALED, Value::fix(n));
        Ok(UNSPECIFIED)
    });
    b.end_extension();

    // --- ioext.c
    b.begin_extension("scm_init_ice_9_ioext");
    prim!(b, "ftell", 1, 1, PURE, |_c, a| {
        let p = port_arg(a[0], "ftell", 1)?;
        if kind(p) == K_FD {
            let fd = o::get(p, FD).fix_val() as i32;
            let cur = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
            if cur >= 0 {
                let off = cur + fx(p, WEND) as i64 - (fx(p, REND) - fx(p, RPOS)) as i64;
                return Ok(Value::fix(off));
            }
        }
        let pos = if is_input_side(p) { fx(p, BASE) + fx(p, RPOS) } else { fx(p, BASE) + fx(p, WEND) };
        Ok(Value::fix(pos as i64))
    });
    prim!(b, "fileno", 1, 1, PURE, |_c, a| {
        let p = port_arg(a[0], "fileno", 1)?;
        if kind(p) != K_FD {
            return Err(Error::wrong_type("fileno", 1, "file port", p));
        }
        Ok(o::get(p, FD))
    });
    prim!(b, "isatty?", 1, 1, PURE, |_c, a| {
        Ok(Value::bool(is_port(a[0]) && kind(a[0]) == K_FD && unsafe { libc::isatty(o::get(a[0], FD).fix_val() as i32) } == 1))
    });
    prim!(b, "redirect-port", 2, 2, BLOCKS, |c, a| {
        let (p, q) = (port_arg(a[0], "redirect-port", 1)?, port_arg(a[1], "redirect-port", 2)?);
        if kind(p) != K_FD || kind(q) != K_FD {
            return Err(Error::wrong_type("redirect-port", 1, "file port", p));
        }
        flush_out(c, q)?;
        c.flush();
        let (fp, fq) = (o::get(p, FD).fix_val() as i32, o::get(q, FD).fix_val() as i32);
        if fp != fq && unsafe { libc::dup2(fp, fq) } < 0 {
            return Err(sys_err("redirect-port", p));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "dup->fdes", 1, 2, 0, |c, a| {
        let fd = if is_port(a[0]) {
            flush_out(c, a[0])?;
            o::get(a[0], FD).fix_val() as i32
        } else {
            int_arg(a[0], "dup->fdes", 1)? as i32
        };
        let r = match opt(a, 1) {
            Some(n) => unsafe { libc::dup2(fd, int_arg(n, "dup->fdes", 2)? as i32) },
            None => unsafe { libc::dup(fd) },
        };
        if r < 0 {
            return Err(sys_err("dup->fdes", a[0]));
        }
        Ok(Value::fix(r as i64))
    });
    prim!(b, "dup2", 2, 2, 0, |_c, a| {
        let r = unsafe { libc::dup2(int_arg(a[0], "dup2", 1)? as i32, int_arg(a[1], "dup2", 2)? as i32) };
        if r < 0 {
            return Err(sys_err("dup2", a[0]));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "fdopen", 2, 2, ALLOCATES, |_c, a| {
        let fd = int_arg(a[0], "fdopen", 1)?;
        let mode = o::string_or_symbol(a[1]).unwrap_or_default();
        Ok(new_fd_port(mode_flags(&mode), fd, FALSE))
    });
    prim!(b, "primitive-move->fdes", 2, 2, BLOCKS, |c, a| {
        let p = port_arg(a[0], "primitive-move->fdes", 1)?;
        let to = int_arg(a[1], "primitive-move->fdes", 2)? as i32;
        flush_out(c, p)?;
        let from = o::get(p, FD).fix_val() as i32;
        if from == to {
            return Ok(FALSE);
        }
        if unsafe { libc::dup2(from, to) } < 0 {
            return Err(sys_err("primitive-move->fdes", p));
        }
        unsafe { libc::close(from) };
        o::set(p, FD, Value::fix(to as i64));
        Ok(TRUE)
    });
    prim!(b, "fdes->ports", 1, 1, 0, |_c, a| Ok(NIL));
    b.end_extension();

    // --- r6rs-ports.c: the scm_init_r6rs_ports extension
    b.begin_extension("scm_init_r6rs_ports");
    prim!(b, "eof-object", 0, 0, PURE, |_c, a| Ok(EOF));
    prim!(b, "open-bytevector-input-port", 1, 2, ALLOCATES, |_c, a| {
        if !bv::is_bv(a[0]) {
            return Err(Error::wrong_type("open-bytevector-input-port", 1, "bytevector", a[0]));
        }
        let p = new_port(F_IN | K_BV | ((Enc::Latin1 as i64) << E_SHIFT), -1, FALSE);
        o::set(p, RBUF, bv::from_bytes(bv::bytes(a[0]), 0));
        set_fx(p, REND, bv::len(a[0]));
        Ok(p)
    });
    prim!(b, "%open-bytevector-output-port", 0, 0, ALLOCATES, |_c, a| {
        Ok(new_port(F_OUT | K_BV | ((Enc::Latin1 as i64) << E_SHIFT), -1, FALSE))
    });
    // The bytes written so far; the port is reset (R6RS extraction).
    prim!(b, "%bytevector-output-port-extract!", 1, 1, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "get-bytevector", 1)?;
        let w = o::get(p, WBUF);
        let n = out_len(p);
        let bytes: &[u8] = if bv::is_bv(w) { &bv::bytes(w)[..n] } else { &[] };
        // A soft port takes text: decode in the port's encoding.
        let out = if kind(p) == K_SOFT {
            match enc(p) {
                Enc::Latin1 => o::string(&bytes.iter().map(|&b| b as char).collect::<String>()),
                _ => o::string(&String::from_utf8_lossy(bytes)),
            }
        } else {
            bv::from_bytes(bytes, 0)
        };
        set_fx(p, WEND, 0);
        set_fx(p, REND, 0);
        o::set(p, WBUF, FALSE);
        Ok(out)
    });
    prim!(b, "%make-transcoded-port", 1, 1, ALLOCATES, |_c, a| port_arg(a[0], "transcoded-port", 1));
    prim!(b, "get-u8", 1, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-u8")?;
        check_open(p, "get-u8")?;
        match ensure(c, p, 1)? {
            Avail::Eof => {
                take_eof(p);
                Ok(EOF)
            }
            Avail::Ok => {
                let b = rbytes(p)[0];
                set_fx(p, RPOS, fx(p, RPOS) + 1);
                Ok(Value::fix(b as i64))
            }
        }
    });
    prim!(b, "lookahead-u8", 1, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "lookahead-u8")?;
        check_open(p, "lookahead-u8")?;
        match ensure(c, p, 1)? {
            Avail::Eof => Ok(EOF),
            Avail::Ok => Ok(Value::fix(rbytes(p)[0] as i64)),
        }
    });
    prim!(b, "get-bytevector-n", 2, 2, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-bytevector-n")?;
        let n = int_arg(a[1], "get-bytevector-n", 2)?;
        if n < 0 {
            return Err(Error::out_of_range("get-bytevector-n", 2, a[1]));
        }
        Ok(match take_bytes(c, p, n as usize)? {
            None if n > 0 => EOF,
            None => bv::make(0, 0),
            Some(v) => bv::from_bytes(&v, 0),
        })
    });
    prim!(b, "get-bytevector-n!", 4, 4, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-bytevector-n!")?;
        if !bv::is_bv(a[1]) {
            return Err(Error::wrong_type("get-bytevector-n!", 2, "bytevector", a[1]));
        }
        let start = int_arg(a[2], "get-bytevector-n!", 3)?.max(0) as usize;
        let n = int_arg(a[3], "get-bytevector-n!", 4)?.max(0) as usize;
        if start + n > bv::len(a[1]) {
            return Err(Error::out_of_range("get-bytevector-n!", 4, a[3]));
        }
        Ok(match take_bytes(c, p, n)? {
            None if n > 0 => EOF,
            None => Value::fix(0),
            Some(v) => {
                bv::bytes(a[1])[start..start + v.len()].copy_from_slice(&v);
                Value::fix(v.len() as i64)
            }
        })
    });
    prim!(b, "get-bytevector-some", 1, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-bytevector-some")?;
        match ensure(c, p, 1)? {
            Avail::Eof => {
                take_eof(p);
                Ok(EOF)
            }
            Avail::Ok => {
                let v = rbytes(p).to_vec();
                set_fx(p, RPOS, fx(p, REND));
                Ok(bv::from_bytes(&v, 0))
            }
        }
    });
    prim!(b, "get-bytevector-some!", 4, 4, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-bytevector-some!")?;
        let start = int_arg(a[2], "get-bytevector-some!", 3)?.max(0) as usize;
        let n = int_arg(a[3], "get-bytevector-some!", 4)?.max(0) as usize;
        if n == 0 {
            return Ok(Value::fix(0));
        }
        match ensure(c, p, 1)? {
            Avail::Eof => {
                take_eof(p);
                Ok(EOF)
            }
            Avail::Ok => {
                let bs = rbytes(p);
                let k = bs.len().min(n);
                bv::bytes(a[1])[start..start + k].copy_from_slice(&bs[..k]);
                set_fx(p, RPOS, fx(p, RPOS) + k);
                Ok(Value::fix(k as i64))
            }
        }
    });
    prim!(b, "get-bytevector-all", 1, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-bytevector-all")?;
        Ok(match take_bytes(c, p, usize::MAX)? {
            None => EOF,
            Some(v) => bv::from_bytes(&v, 0),
        })
    });
    prim!(b, "get-string-n!", 4, 4, BLOCKS, |c, a| {
        let p = in_port(a, 0, "get-string-n!")?;
        let start = int_arg(a[2], "get-string-n!", 3)?;
        let n = int_arg(a[3], "get-string-n!", 4)?;
        let mut j = 0;
        while j < n {
            let ch = read_char(c, p, false)?;
            if ch == EOF {
                return Ok(if j == 0 { EOF } else { Value::fix(j) });
            }
            o::string_set(a[1], (start + j) as usize, ch.char_val());
            j += 1;
        }
        Ok(Value::fix(j))
    });
    prim!(b, "put-u8", 2, 2, BLOCKS, |c, a| {
        let p = out_port(a, 0, "put-u8")?;
        let x = int_arg(a[1], "put-u8", 2)?;
        if !(0..=255).contains(&x) {
            return Err(Error::out_of_range("put-u8", 2, a[1]));
        }
        check_open(p, "put-u8")?;
        put_bytes(c, p, &[x as u8], false)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-bytevector", 2, 4, BLOCKS, |c, a| {
        let p = out_port(a, 0, "put-bytevector")?;
        if !bv::is_bv(a[1]) {
            return Err(Error::wrong_type("put-bytevector", 2, "bytevector", a[1]));
        }
        check_open(p, "put-bytevector")?;
        let (start, count) = bv_range(a, 2, bv::len(a[1]), "put-bytevector")?;
        let bytes = bv::bytes(a[1])[start..start + count].to_vec();
        put_bytes(c, p, &bytes, false)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "unget-bytevector", 2, 4, 0, |_c, a| {
        let p = in_port(a, 0, "unget-bytevector")?;
        if !bv::is_bv(a[1]) {
            return Err(Error::wrong_type("unget-bytevector", 2, "bytevector", a[1]));
        }
        let (start, count) = bv_range(a, 2, bv::len(a[1]), "unget-bytevector")?;
        let bytes = bv::bytes(a[1])[start..start + count].to_vec();
        unget(p, &bytes);
        Ok(UNSPECIFIED)
    });
    b.end_extension();
}

/// `%file-port-name-canonicalization' (kernel.scm), once registered.
static CANON_FLUID: std::sync::OnceLock<&'static o::Root> = std::sync::OnceLock::new();

/// fports.c's fport_canonicalize_filename: under 'relative, the name
/// relative to the first `%load-path' directory that contains the file;
/// under 'absolute, the canonical path; otherwise as given.
fn canonical_port_name(name: Value) -> Value {
    let Some(fl) = CANON_FLUID.get() else { return name };
    if !o::is_string(name) {
        return name;
    }
    let mode = o::fluid_ref(fl.get());
    let canon = |p: &str| std::fs::canonicalize(p).ok().map(|c| c.to_string_lossy().into_owned());
    match o::symbol_name(mode) {
        Some("absolute") => canon(&o::string_to_rust(name)).map(|c| o::string(&c)).unwrap_or(name),
        Some("relative") => {
            let Some(path) = canon(&o::string_to_rust(name)) else { return name };
            let mut dirs = crate::interp::globals::globals().lookup("%load-path").unwrap_or(NIL);
            while o::is_pair(dirs) {
                let d = o::get(dirs, 0);
                dirs = o::get(dirs, 1);
                if !o::is_string(d) {
                    continue;
                }
                let raw = o::string_to_rust(d);
                let dir = canon(&raw).unwrap_or(raw);
                if dir.is_empty() || !path.starts_with(&dir) {
                    continue;
                }
                let len = if dir.ends_with('/') {
                    dir.len()
                } else if path.as_bytes().get(dir.len()) == Some(&b'/') {
                    dir.len() + 1
                } else {
                    continue;
                };
                return if path.len() > len { o::string(&path[len..]) } else { name };
            }
            name
        }
        _ => name,
    }
}

/// The encoding a source file declares ("coding: NAME" or "coding=NAME"
/// on a comment line), upper-cased, as Guile's scm_i_scan_for_encoding.
fn scan_for_encoding(text: &[u8]) -> Option<String> {
    let mut from = 0;
    while let Some(at) = text[from..].windows(6).position(|w| w == b"coding").map(|i| i + from) {
        from = at + 6;
        let mut i = at + 6;
        if i >= text.len() || !matches!(text[i], b':' | b'=') {
            continue;
        }
        i += 1;
        while i < text.len() && matches!(text[i], b' ' | b'\t') {
            i += 1;
        }
        let start = i;
        while i < text.len() && (text[i].is_ascii_alphanumeric() || matches!(text[i], b'-' | b'_' | b'.')) {
            i += 1;
        }
        let line_start = text[..at].iter().rposition(|&c| c == b'\n').map(|x| x + 1).unwrap_or(0);
        if i > start && text[line_start..at].contains(&b';') {
            return Some(String::from_utf8_lossy(&text[start..i]).to_ascii_uppercase());
        }
    }
    None
}
