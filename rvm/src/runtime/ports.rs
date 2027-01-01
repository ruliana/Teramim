//! Ports plugin (libguile ports.c, fports.c, strports.c, vports.c,
//! ioext.c, r6rs-ports.c, the output half of print.c).
//!
//! The model is libguile's, because programs see it through `(ice-9
//! ports internal)` and Guile's suspendable ports are written against it:
//!
//! - every port has a read buffer and a write buffer, each a vector
//!   `#(bytevector cur end has-eof? position)`; `position` is the port's
//!   `(line . column)` pair;
//! - a port type supplies read, write, seek, close and truncate on the
//!   stream below the buffers. Files, strings, bytevectors and the void
//!   port are native; every other type (R6RS custom binary ports, soft
//!   ports, transcoded ports) is `K_SCHEME`, with its operations in a
//!   vector of Scheme procedures;
//! - text is bytes in the port's encoding: UTF-8 and ISO-8859-1 are
//!   decoded here, any other encoding through iconv (`enc`), with Guile's
//!   byte-order-mark and conversion-strategy rules.
//!
//! Primitives cannot call Scheme. When one needs a Scheme port's bytes
//! it answers `Error::Redirect` to a kernel procedure that fills the read
//! buffer and calls the primitive again, so a primitive consumes nothing
//! before it has all the input it needs. Output to a Scheme port stays in
//! its write buffer and the kernel writes it out after the primitive
//! returns (`Ctx::drain`). A native port goes the same way when an async
//! ends a wait: what the primitive took is put back, what it could not
//! write stays in the buffer, and the kernel goes on after the async.
//!
//! As in Guile 3.0.9, most port procedures belong to the `(ice-9 ports)`
//! module (`load-extension ... "scm_init_ice_9_ports"`); a few that
//! boot-9.scm needs early are also bound in the root module.

pub mod enc;

use super::bytevectors as bv;
use super::{asyncs, ALLOCATES, BLOCKS, Builder, Ctx, Error, FRESH, PURE, R, READS_STATE, VARIADIC, int_arg, writes};
use crate::interp::thread::{blocking_fd, blocking_fds, blocking_open};
use crate::object::{self as o, EOF, FALSE, NIL, TRUE, UNDEFINED, UNSPECIFIED, Value, hashtab as ht};
use crate::{prim, printer};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static T_PORT: OnceLock<u16> = OnceLock::new();

// Flags.
const F_IN: i64 = 1;
const F_OUT: i64 = 2;
const F_CLOSED: i64 = 4;
/// Guile's SCM_BUFLINE: flush after a newline.
const F_LINEBUF: i64 = 8;
/// Guile's SCM_BUF0.
const F_UNBUF: i64 = 16;
/// Guile's rw_random: reads and writes share one stream position, so
/// switching between them drops read-ahead or flushes.
const F_RANDOM: i64 = 32;
/// Nothing was read yet: a byte-order mark may follow.
const F_BOM_READ: i64 = 64;
/// Nothing was written yet: a byte-order mark may be due.
const F_BOM_WRITE: i64 = 128;
const K_FILE: i64 = 0;
const K_STRING: i64 = 1 << 8;
const K_BVIN: i64 = 2 << 8;
const K_BVOUT: i64 = 3 << 8;
const K_VOID: i64 = 4 << 8;
const K_SCHEME: i64 = 5 << 8;
const K_MASK: i64 = 7 << 8;
/// How the encoding is decoded: here (UTF-8, ISO-8859-1, and the ASCII
/// of the C locale) or by iconv.
const E_UTF8: i64 = 0;
const E_LATIN1: i64 = 1 << 12;
const E_ICONV: i64 = 2 << 12;
const E_ASCII: i64 = 3 << 12;
const E_MASK: i64 = 3 << 12;
/// Conversion strategy.
const C_SUBSTITUTE: i64 = 0;
const C_ERROR: i64 = 1 << 14;
const C_ESCAPE: i64 = 2 << 14;
const C_MASK: i64 = 3 << 14;

// Field indices.
const FLAGS: usize = 0;
/// File: the descriptor. String and bytevector ports: the bytevector
/// that holds the contents. Scheme ports: `#(type-name read write seek
/// close truncate input-waiting? random-access?)`.
const STREAM: usize = 1;
/// String and bytevector ports: position in and length of the contents.
const SPOS: usize = 2;
const SLEN: usize = 3;
const READ_BUF: usize = 4;
const WRITE_BUF: usize = 5;
/// `(line . column)`.
const POSITION: usize = 6;
/// Encoding as the program named it (a symbol), and the one iconv is
/// given: UTF-16 and UTF-32 become LE or BE once the byte order is known.
const ENCODING: usize = 7;
const PRECISE: usize = 8;
const NAME: usize = 9;
const ALIST: usize = 10;
const REVEALED: usize = 11;
/// Sizes `setvbuf` or the port type asked for.
const READ_BUFFERING: usize = 12;
const WRITE_BUFFERING: usize = 13;
/// `port-auxiliary-write-buffer`, made on demand.
const AUX_BUF: usize = 14;
const NFIELDS: usize = 15;

// Port buffer slots.
const B_BV: usize = 0;
const B_CUR: usize = 1;
const B_END: usize = 2;
const B_EOF: usize = 3;
// Slot 4 holds the port's position pair; Scheme reads it, Rust uses the port field.
/// A Scheme port's write buffer: the offsets at which Guile would have
/// called the write procedure (newest first), for the kernel to call it
/// there after the primitive returns.
const B_MARKS: usize = 5;

/// libguile's default_buffer_size.
const DEFAULT_BUF: usize = 1024;
/// libguile's AUXILIARY_WRITE_BUFFER_SIZE.
const AUX_BUF_SIZE: usize = 256;
const MEMORY_BUF: usize = 64;
const EILSEQ: i64 = libc::EILSEQ as i64;

struct Fluids {
    input: &'static o::Root,
    output: &'static o::Root,
    error: &'static o::Root,
    warning: &'static o::Root,
    load: &'static o::Root,
}
static FLUIDS: OnceLock<Fluids> = OnceLock::new();
/// Every open port (weak keys): `port-for-each`, `flush-all-ports`,
/// `fdes->ports` and the flush at exit.
static PORTS: OnceLock<&'static o::Root> = OnceLock::new();
/// The same ports, guarded: one that is collected open comes back
/// through this guardian and the kernel closes it (`%close-dead-ports`),
/// as libguile's port finalizer does.
static DEAD_PORTS: OnceLock<&'static o::Root> = OnceLock::new();

/// Whether collected ports wait to be closed.
pub fn dead_ports_pending() -> bool {
    DEAD_PORTS.get().is_some_and(|g| o::weak::guardian_counts(g.get()).1 > 0)
}

fn ty() -> u16 {
    *T_PORT.get().unwrap()
}

pub fn is_port(v: Value) -> bool {
    o::is(v, ty())
}

fn flags(p: Value) -> i64 {
    o::get(p, FLAGS).fix_val()
}
/// A closed port stays closed, whatever another thread is doing to it.
fn set_flags(p: Value, f: i64) {
    replace_flags(p, |old| f | old & F_CLOSED);
}
/// Change the flags at once, and return what they were.
fn replace_flags(p: Value, f: impl Fn(i64) -> i64) -> i64 {
    let word = o::slot(p, FLAGS);
    let mut old = word.load(Relaxed);
    while let Err(now) = word.compare_exchange_weak(old, Value::fix(f(Value(old).fix_val())).0, Relaxed, Relaxed) {
        old = now;
    }
    Value(old).fix_val()
}
fn kind(p: Value) -> i64 {
    flags(p) & K_MASK
}
fn fx(v: Value, i: usize) -> usize {
    o::get(v, i).fix_val() as usize
}
// Fixnum fields need no write barrier.
#[inline(always)]
fn set_fx(v: Value, i: usize, x: usize) {
    o::set_raw(v, i, Value::fix(x as i64).0);
}
pub fn fd_of(p: Value) -> i32 {
    o::get(p, STREAM).fix_val() as i32
}
fn procs(p: Value) -> Value {
    o::get(p, STREAM)
}

/// The type name libguile prints and GOOPS names port classes after.
fn type_name(p: Value) -> String {
    match kind(p) {
        K_STRING => "string".into(),
        K_VOID => "void".into(),
        K_BVIN => "r6rs-bytevector-input-port".into(),
        K_BVOUT => "r6rs-bytevector-output-port".into(),
        K_SCHEME => o::string_to_rust(o::get(procs(p), 0)),
        _ => "file".into(),
    }
}

/// Guile's port type name and direction (0 input, 1 output, 2 both),
/// for GOOPS port classes.
pub fn class_key(p: Value) -> (String, u8) {
    let f = flags(p);
    let dir = match (f & F_IN != 0, f & F_OUT != 0) {
        (true, true) => 2,
        (true, false) => 0,
        _ => 1,
    };
    (type_name(p), dir)
}

// ---------------------------------------------------------------- buffers

fn make_buffer(size: usize, position: Value) -> Value {
    o::vector(&[bv::make(size, 0), Value::fix(0), Value::fix(0), FALSE, position, NIL])
}
fn rbuf(p: Value) -> Value {
    o::get(p, READ_BUF)
}
fn wbuf(p: Value) -> Value {
    o::get(p, WRITE_BUF)
}
fn bbv(b: Value) -> Value {
    o::get(b, B_BV)
}

/// A port buffer at one moment: `cur <= end <= bytes.len()`, whatever
/// other threads that use the port, or Scheme code that has the buffer's
/// vector, store there meanwhile. Each step on a buffer looks at it once,
/// through one of these. Threads that share a port can mix up its text,
/// as in Guile, and no more. (There is no lock: a thread that waits for
/// a socket's input would hold up the one that writes to it.)
struct Span {
    b: Value,
    bytes: &'static mut [u8],
    cur: usize,
    end: usize,
}

#[inline(always)]
fn span(b: Value) -> Span {
    let bytes = bv::bytes(bbv(b));
    let end = fx(b, B_END).min(bytes.len());
    Span { b, cur: fx(b, B_CUR).min(end), end, bytes }
}

impl Span {
    /// The bytes between `cur` and `end`.
    #[inline(always)]
    fn held(&self) -> &[u8] {
        &self.bytes[self.cur..self.end]
    }
    #[inline(always)]
    fn len(&self) -> usize {
        self.end - self.cur
    }
    /// The first `n` held bytes were used.
    #[inline(always)]
    fn take(&self, n: usize) {
        set_fx(self.b, B_CUR, (self.cur + n).min(self.end));
    }
    /// Append `src`; false when it does not fit.
    #[inline(always)]
    fn put(&mut self, src: &[u8]) -> bool {
        let Some(to) = self.bytes[self.end..].get_mut(..src.len()) else { return false };
        to.copy_from_slice(src);
        self.end += src.len();
        set_fx(self.b, B_END, self.end);
        true
    }
}
fn beof(b: Value) -> bool {
    o::get(b, B_EOF) != FALSE
}
fn set_beof(b: Value, eof: bool) {
    o::set_raw(b, B_EOF, Value::bool(eof).0);
}
fn breset(b: Value) {
    set_fx(b, B_CUR, 0);
    set_fx(b, B_END, 0);
    o::set(b, B_MARKS, NIL);
}
/// Where the bytes after the newest flush mark start.
fn segment_start(s: &Span) -> usize {
    o::car(o::get(s.b, B_MARKS)).map_or(s.cur, |m| (m.fix_val() as usize).min(s.end))
}
/// A Scheme port's buffered bytes up to here are to be written now.
fn mark_flush(c: &mut Ctx, p: Value, s: &Span) {
    if s.end > segment_start(s) {
        o::set(s.b, B_MARKS, o::cons(Value::fix(s.end as i64), o::get(s.b, B_MARKS)));
        c.drain = p;
    }
}
/// What a string or bytevector port holds.
fn contents<'a>(p: Value) -> &'a [u8] {
    let s = o::get(p, STREAM);
    let bytes: &[u8] = if bv::is_bv(s) { bv::bytes(s) } else { &[] };
    &bytes[..fx(p, SLEN).min(bytes.len())]
}

// ---------------------------------------------------------------- encodings

fn sym(name: &str) -> Value {
    o::intern(name)
}

/// libguile's canonicalize_encoding: ISO-8859-1 for none, the two
/// encodings decoded here under one spelling, any other name upper-cased.
fn canonical_encoding(name: Option<&str>) -> R<&'static str> {
    let Some(n) = name else { return Ok("ISO-8859-1") };
    if n.eq_ignore_ascii_case("ISO-8859-1") {
        return Ok("ISO-8859-1");
    }
    if n.eq_ignore_ascii_case("UTF-8") {
        return Ok("UTF-8");
    }
    if !n.is_ascii() {
        return Err(Error::misc(None, "invalid character encoding ~s", vec![o::string(n)]));
    }
    Ok(o::symbol_name(sym(&n.to_ascii_uppercase())).unwrap())
}

fn set_encoding(p: Value, name: Option<&str>) -> R<()> {
    let n = canonical_encoding(name)?;
    let class = match n {
        "UTF-8" => E_UTF8,
        "ISO-8859-1" => E_LATIN1,
        "ANSI_X3.4-1968" | "US-ASCII" | "ASCII" => E_ASCII,
        _ => E_ICONV,
    };
    set_flags(p, (flags(p) & !E_MASK) | class);
    let s = sym(n);
    o::set(p, ENCODING, s);
    o::set(p, PRECISE, s);
    Ok(())
}

fn encoding_name(p: Value) -> &'static str {
    o::symbol_name(o::get(p, ENCODING)).unwrap_or("ISO-8859-1")
}

/// The name iconv gets, checked: an unknown encoding is an error at the
/// first conversion, as in libguile.
fn precise(p: Value) -> R<&'static str> {
    // Without a byte-order mark read, UTF-16 and UTF-32 are big-endian
    // (libguile's prepare_iconv_descriptors).
    let n = match o::symbol_name(o::get(p, PRECISE)).unwrap_or("ISO-8859-1") {
        "UTF-16" => "UTF-16BE",
        "UTF-32" => "UTF-32BE",
        n => n,
    };
    if !enc::known(n) {
        return Err(Error::misc(Some("open_iconv_descriptors"), "invalid or unknown character encoding ~s", vec![o::string(n)]));
    }
    Ok(n)
}

fn specialize(p: Value, name: &str) {
    o::set(p, PRECISE, sym(name));
}

fn conv_flag(v: Value) -> Option<i64> {
    match o::symbol_name(v) {
        Some("error") => Some(C_ERROR),
        Some("escape") => Some(C_ESCAPE),
        Some("substitute") => Some(C_SUBSTITUTE),
        _ => None,
    }
}
fn conv_symbol(f: i64) -> Value {
    sym(match f & C_MASK {
        C_ERROR => "error",
        C_ESCAPE => "escape",
        _ => "substitute",
    })
}

/// `%default-port-encoding' and `%default-port-conversion-strategy'
/// (kernel.scm), once registered.
static ENC_FLUID: OnceLock<&'static o::Root> = OnceLock::new();
static CONV_FLUID: OnceLock<&'static o::Root> = OnceLock::new();

/// The locale's character encoding, as nl_langinfo (CODESET) names it.
fn locale_encoding() -> String {
    // SAFETY: nl_langinfo returns a NUL-terminated string.
    let cs = unsafe { std::ffi::CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    super::sys::codeset(&cs.to_string_lossy())
}

/// The encoding a new port gets: `%default-port-encoding', where #f
/// means ISO-8859-1 (Guile's binary ports).
fn default_encoding() -> Option<String> {
    let Some(fl) = ENC_FLUID.get() else { return Some(locale_encoding()) };
    let v = o::fluid_ref(fl.get());
    if o::is_string(v) { Some(o::string_to_rust(v)) } else { None }
}

fn default_conv() -> i64 {
    CONV_FLUID.get().and_then(|fl| conv_flag(o::fluid_ref(fl.get()))).unwrap_or(C_SUBSTITUTE)
}

pub fn conversion_errors() -> bool {
    default_conv() == C_ERROR
}

/// setlocale: `%default-port-encoding' becomes the locale's charset, and
/// so do the encodings of the current ports (libguile's scm_setlocale).
pub fn locale_changed() {
    let name = locale_encoding();
    if let Some(fl) = ENC_FLUID.get() {
        o::fluid_set(fl.get(), o::string(&name));
    }
    for p in [current_input(), current_output(), current_error()] {
        if is_port(p) {
            let _ = set_encoding(p, Some(&name));
        }
    }
}

// ---------------------------------------------------------------- creation

/// libguile's scm_c_make_port_with_encoding. `sizes` are the port type's
/// natural buffer sizes.
fn new_port(fl: i64, stream: Value, name: Value, encoding: Option<&str>, conv: i64, sizes: (usize, usize)) -> Value {
    let p = o::alloc_object(ty(), NFIELDS, FALSE);
    o::init(p, FLAGS, Value::fix(fl | conv | F_BOM_READ | F_BOM_WRITE));
    o::init(p, STREAM, stream);
    o::init(p, SPOS, Value::fix(0));
    o::init(p, SLEN, Value::fix(0));
    o::init(p, POSITION, o::cons(Value::fix(0), Value::fix(0)));
    o::init(p, NAME, name);
    o::init(p, ALIST, NIL);
    o::init(p, REVEALED, Value::fix(0));
    // An encoding the caller got from the program was checked by it.
    let _ = set_encoding(p, encoding);
    init_buffers(p, sizes);
    // The ports libguile closes when they are collected are the ones
    // `port-for-each' and `flush-all-ports' see (ports.c).
    let listed = match fl & K_MASK {
        K_FILE => true,
        K_SCHEME => o::get(stream, 9) != FALSE,
        _ => false,
    };
    if let (true, Some(r), Some(g)) = (listed, PORTS.get(), DEAD_PORTS.get()) {
        ht::insert(r.get(), p, TRUE).expect(ht::OWN_KEYS);
        o::weak::guard(g.get(), p);
    }
    p
}

/// libguile's initialize_port_buffers.
fn init_buffers(p: Value, (mut r, mut w): (usize, usize)) {
    let f = flags(p);
    if f & F_UNBUF != 0 {
        (r, w) = (1, 1);
    }
    if f & F_IN == 0 {
        r = 1;
    }
    if f & F_OUT == 0 {
        w = 1;
    }
    let (r, w) = (r.max(1), w.max(1));
    let pos = o::get(p, POSITION);
    set_fx(p, READ_BUFFERING, r);
    set_fx(p, WRITE_BUFFERING, w);
    o::set(p, READ_BUF, make_buffer(r, pos));
    o::set(p, WRITE_BUF, make_buffer(w, pos));
}

/// fports.c's fport_get_natural_buffer_sizes.
fn file_sizes(fd: i32) -> (usize, usize) {
    // SAFETY: fstat fills the zeroed struct.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } == 0 && st.st_blksize > 0 {
        (st.st_blksize as usize, st.st_blksize as usize)
    } else {
        (DEFAULT_BUF, DEFAULT_BUF)
    }
}

/// libguile's scm_i_mode_bits: the flags of a mode string.
fn checked_mode_flags(mode: &str, who: &str) -> R<i64> {
    let ok = mode.chars().all(|c| "rwa+b0l".contains(c)) && mode.chars().next().is_some_and(|c| "rwa".contains(c));
    if !ok {
        let m = o::string(mode);
        return Err(Error::throw("out-of-range", Some(who), "Value out of range: ~S", vec![m], Some(vec![m])));
    }
    Ok(mode_flags(mode))
}

/// ports.c's scm_i_mode_bits: a letter it does not know says nothing.
fn mode_flags(mode: &str) -> i64 {
    let mut f = 0;
    if mode.contains('r') || mode.contains('+') {
        f |= F_IN;
    }
    if mode.contains('w') || mode.contains('a') || mode.contains('+') {
        f |= F_OUT;
    }
    if mode.contains('0') {
        f |= F_UNBUF;
    }
    if mode.contains('l') {
        f |= F_LINEBUF;
    }
    f
}

/// fports.c's scm_i_fdes_to_port.
fn new_file_port(fl: i64, fd: i32, name: Value) -> Value {
    let enc = default_encoding();
    // SAFETY: lseek on a descriptor; failure means not seekable.
    let random = if unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) } >= 0 { F_RANDOM } else { 0 };
    new_port(fl | K_FILE | random, Value::fix(fd as i64), name, enc.as_deref(), default_conv(), file_sizes(fd))
}

fn new_memory_port(fl: i64, contents: Value, len: usize, encoding: Option<&str>, conv: i64) -> Value {
    let p = new_port(fl | F_RANDOM, contents, FALSE, encoding, conv, (MEMORY_BUF, MEMORY_BUF));
    set_fx(p, SLEN, len);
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
pub fn current_warning() -> Value {
    fluid_val(FLUIDS.get().unwrap().warning)
}
pub fn current_input() -> Value {
    fluid_val(FLUIDS.get().unwrap().input)
}

/// The file descriptor of an open file port that can read (`out` false)
/// or write (`out` true).
pub fn port_fd(p: Value, out: bool) -> Option<i32> {
    if !is_port(p) || kind(p) != K_FILE || flags(p) & F_CLOSED != 0 {
        return None;
    }
    if flags(p) & (if out { F_OUT } else { F_IN }) == 0 {
        return None;
    }
    Some(fd_of(p))
}

/// The descriptor of an open file port, whichever way it goes.
pub fn open_file_fd(p: Value) -> Option<i32> {
    (is_port(p) && kind(p) == K_FILE && flags(p) & F_CLOSED == 0).then(|| fd_of(p))
}

/// socket.c's scm_socket_fd_to_port: unbuffered, both ways, named `socket`.
pub fn socket_port(fd: i32) -> Value {
    new_file_port(F_IN | F_OUT | F_UNBUF, fd, sym("socket"))
}

/// What a port can do without its stream (poll.c): whether it is
/// closed, the bytes it has read ahead, the room in its write buffer.
pub fn poll_state(p: Value) -> (bool, usize, usize) {
    let w = span(wbuf(p));
    let room = if flags(p) & F_OUT != 0 { w.bytes.len() - w.end } else { 0 };
    (flags(p) & F_CLOSED != 0, span(rbuf(p)).len(), room)
}

// ---------------------------------------------------------------- arguments

fn port_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "port", v)) }
}

fn open_port_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) && flags(v) & F_CLOSED == 0 { Ok(v) } else { Err(Error::wrong_type(who, pos, "open port", v)) }
}

fn opt(a: &[Value], i: usize) -> Option<Value> {
    a.get(i).copied().filter(|v| *v != UNDEFINED)
}

/// An open output port (libguile's SCM_VALIDATE_OPOUTPORT).
fn out_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) && flags(v) & (F_OUT | F_CLOSED) == F_OUT {
        Ok(v)
    } else {
        Err(Error::wrong_type(who, pos, "open output port", v))
    }
}
fn in_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) && flags(v) & (F_IN | F_CLOSED) == F_IN {
        Ok(v)
    } else {
        Err(Error::wrong_type(who, pos, "open input port", v))
    }
}

/// Port argument, or the current output port.
fn out_port(a: &[Value], i: usize, who: &str) -> R<Value> {
    out_arg(opt(a, i).unwrap_or_else(current_output), who, i + 1)
}
fn in_port(a: &[Value], i: usize, who: &str) -> R<Value> {
    in_arg(opt(a, i).unwrap_or_else(current_input), who, i + 1)
}

// ---------------------------------------------------------------- position

/// libguile's update_port_position.
#[inline]
fn advance(line: &mut i64, col: &mut i64, c: char) {
    match c {
        '\x07' => {}
        '\x08' => *col = (*col - 1).max(0),
        '\n' => {
            *line += 1;
            *col = 0;
        }
        '\r' => *col = 0,
        '\t' => *col += 8 - *col % 8,
        _ => *col += 1,
    }
}

/// `track` of the characters of some UTF-8 text.
fn track_text(p: Value, s: &[u8]) {
    // No early exit: this form compiles to vector instructions.
    if s.iter().fold(false, |any, &b| any | (b < 0x20)) {
        return track(p, String::from_utf8_lossy(s).chars());
    }
    let pos = o::get(p, POSITION);
    if let (true, c) = (o::get(pos, 0).is_fix(), o::get(pos, 1)) && c.is_fix() {
        let n = s.iter().filter(|&&b| b & 0xc0 != 0x80).count();
        o::set_raw(pos, 1, Value::fix(c.fix_val() + n as i64).0);
    }
}

fn track(p: Value, cs: impl Iterator<Item = char>) {
    let pos = o::get(p, POSITION);
    let (l, c) = (o::get(pos, 0), o::get(pos, 1));
    // A program can store anything with set-port-line!.
    if !l.is_fix() || !c.is_fix() {
        return;
    }
    let (mut line, mut col) = (l.fix_val(), c.fix_val());
    for ch in cs {
        advance(&mut line, &mut col, ch);
    }
    o::set_raw(pos, 0, Value::fix(line).0);
    o::set_raw(pos, 1, Value::fix(col).0);
}

fn sys_err(who: &str, p: Value) -> Error {
    super::system::sys_error(who, std::io::Error::last_os_error(), vec![p])
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

// ---------------------------------------------------------------- streams
//
// The native port types: what libguile's scm_t_port_type holds.

fn wait_fd(fd: i32, events: libc::c_short) -> R<()> {
    let mut pfd = libc::pollfd { fd, events, revents: 0 };
    // SAFETY: poll on one local pollfd.
    asyncs::wait(|| blocking_fds(&[pfd], -1, |millis| unsafe { libc::poll(&mut pfd, 1, millis) }))?;
    Ok(())
}

/// Read into `dst`: the count (0 at end of file), or None when a
/// non-blocking descriptor has nothing yet.
fn stream_read(p: Value, dst: &mut [u8]) -> R<Option<usize>> {
    match kind(p) {
        K_FILE => {
            let fd = fd_of(p);
            // The collector never moves an object, so the read can go
            // straight into a bytevector.
            let (at, count) = (dst.as_mut_ptr() as usize, dst.len());
            // SAFETY: `at` points at `count` writable bytes.
            let n = asyncs::wait(|| blocking_fd(fd, libc::POLLIN, || unsafe { libc::read(fd, at as *mut _, count) }))?;
            match n {
                0.. => Ok(Some(n as usize)),
                _ if last_errno() == libc::EAGAIN => Ok(None),
                _ => Err(sys_err("fport_read", p)),
            }
        }
        K_STRING | K_BVIN => {
            let pos = fx(p, SPOS);
            let left = contents(p).get(pos..).unwrap_or(&[]);
            let n = dst.len().min(left.len());
            dst[..n].copy_from_slice(&left[..n]);
            set_fx(p, SPOS, pos + n);
            Ok(Some(n))
        }
        _ => Ok(Some(0)),
    }
}

/// Make room for `need` bytes of contents in a string or bytevector port.
fn stream_reserve(p: Value, need: usize) -> Value {
    let s = o::get(p, STREAM);
    if bv::is_bv(s) && bv::len(s) >= need {
        return s;
    }
    let old: &[u8] = if bv::is_bv(s) { bv::bytes(s) } else { &[] };
    let ns = bv::make(need.max(old.len() * 2).max(32), 0);
    bv::bytes(ns)[..old.len()].copy_from_slice(old);
    o::set(p, STREAM, ns);
    ns
}

/// write(2), which may wait: for descriptor `fd` to take some of `src`.
pub fn write_fd(fd: i32, src: &[u8]) -> Result<isize, asyncs::Interrupted> {
    // In turns no write may wait.
    let most = if crate::interp::schedule::turns() { super::sys::WRITTEN_AT_ONCE } else { usize::MAX };
    // SAFETY: the bytes outlive the call.
    asyncs::wait(|| blocking_fd(fd, libc::POLLOUT, || unsafe { libc::write(fd, src.as_ptr() as *const _, src.len().min(most)) }))
}

/// Write bytes: the count taken, or None when a non-blocking descriptor
/// takes none now.
fn stream_write(p: Value, src: &[u8]) -> R<Option<usize>> {
    match kind(p) {
        K_FILE => {
            let fd = fd_of(p);
            loop {
                let n = write_fd(fd, src)?;
                if n >= 0 {
                    return Ok(Some(n as usize));
                }
                match last_errno() {
                    // macOS reports EPROTOTYPE for a write that races the peer's
                    // close; the retry gets EPIPE, as libuv does (G40).
                    libc::EPROTOTYPE if cfg!(target_os = "macos") => {}
                    libc::EAGAIN => return Ok(None),
                    _ => return Err(sys_err("fport_write", p)),
                }
            }
        }
        K_STRING | K_BVOUT => {
            let pos = fx(p, SPOS);
            let s = stream_reserve(p, pos + src.len());
            bv::bytes(s)[pos..pos + src.len()].copy_from_slice(src);
            set_fx(p, SPOS, pos + src.len());
            set_fx(p, SLEN, fx(p, SLEN).max(pos + src.len()));
            Ok(Some(src.len()))
        }
        _ => Ok(Some(src.len())),
    }
}

/// Write `src` to the stream (libguile's scm_i_write_bytes): what is left
/// of it when there is an async to run first.
fn stream_write_all(p: Value, mut src: &[u8]) -> R<&[u8]> {
    while !src.is_empty() {
        let step = match stream_write(p, src) {
            Ok(None) => wait_fd(fd_of(p), libc::POLLOUT).map(|()| 0),
            r => r.map(|n| n.unwrap_or(0)),
        };
        match step {
            Ok(n) => src = &src[n..],
            Err(Error::Redirect(..)) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(src)
}

fn stream_seek(p: Value, off: i64, whence: i64) -> R<i64> {
    match kind(p) {
        K_FILE => {
            // SAFETY: lseek on the port's descriptor.
            let r = unsafe { libc::lseek(fd_of(p), off, whence as i32) };
            if r < 0 { Err(sys_err("fport_seek", p)) } else { Ok(r) }
        }
        k => {
            let (pos, len) = (fx(p, SPOS) as i64, fx(p, SLEN) as i64);
            let target = match whence {
                0 => off,
                1 => pos + off,
                2 => len + off,
                _ => return Err(Error::throw("wrong-type-arg", Some("string_port_seek"), "Wrong type (expecting ~A): ~S", vec![o::string("invalid `seek' parameter"), p], Some(vec![p]))),
            };
            // A bytevector output port grows; the others end at their
            // contents.
            if target < 0 || (target > len && k != K_BVOUT) {
                return Err(Error::out_of_range("seek", 2, Value::fix(off)));
            }
            if target > len {
                stream_reserve(p, target as usize);
            }
            set_fx(p, SPOS, target as usize);
            Ok(target)
        }
    }
}

// ---------------------------------------------------------------- Scheme ports

/// A Scheme procedure bound in the kernel, by name.
fn kernel_proc(name: &str) -> Option<Value> {
    crate::interp::globals::globals().lookup(name)
}

/// What to call when a primitive ends with `result` and left output for the
/// kernel in port `p` (`Ctx::drain`): it writes that and returns `result`.
pub fn drain(p: Value, result: Value) -> Option<(Value, [Value; 3])> {
    kernel_proc("%rvm-port-drain").map(|f| (f, [p, take_pending(p, false), result]))
}

/// Call the kernel procedure `name` with the primitive and its arguments
/// (`Error::Redirect`'s convention) and the request `(p need . grow?)`:
/// the port, how many unread bytes the primitive needs in its read
/// buffer, and whether it accumulates (the buffer grows geometrically).
fn redirect(p: Value, need: usize, name: &str) -> Error {
    call_kernel(name, request(p, need, false))
}

fn call_kernel(name: &str, about: Value) -> Error {
    match kernel_proc(name) {
        Some(f) => Error::Redirect(f, about),
        None => Error::unsupported("Scheme ports before the kernel is loaded"),
    }
}

fn request(p: Value, need: usize, grow: bool) -> Value {
    o::cons(p, o::cons(Value::fix(need as i64), Value::bool(grow)))
}

/// `e`, asking for `need` bytes of `p` by a primitive that accumulates.
fn accumulating(e: Error, p: Value, need: usize) -> Error {
    match e {
        Error::Redirect(f, _) => Error::Redirect(f, request(p, need, true)),
        e => e,
    }
}

// ---------------------------------------------------------------- input

/// libguile's scm_expand_port_read_buffer_x: a read buffer of `size`
/// bytes with the unread bytes at its start, or at its end for putback.
fn expand_read_buffer(p: Value, size: usize, putback: bool) -> Value {
    let old = span(rbuf(p));
    let size = size.max(old.len());
    let nb = make_buffer(size, o::get(p, POSITION));
    set_beof(nb, beof(old.b));
    let at = if putback { size - old.len() } else { 0 };
    bv::bytes(bbv(nb))[at..at + old.len()].copy_from_slice(old.held());
    set_fx(nb, B_CUR, at);
    set_fx(nb, B_END, at + old.len());
    o::set(p, READ_BUF, nb);
    nb
}

/// The read buffer with its unread bytes at the start and room for
/// `min` bytes in all. `grow` (a reader that accumulates) doubles it
/// rather than making it exactly `min`.
fn prepare_fill(p: Value, min: usize, grow: bool) -> Span {
    let s = span(rbuf(p));
    // A primitive that takes more than the buffer holds keeps what it
    // has there while the kernel reads more; the stream is still asked
    // for a buffer's worth, as when libguile has emptied the buffer.
    let size = if grow { (s.len() + fx(p, READ_BUFFERING)).max(min) } else { min };
    if size > s.bytes.len() {
        return span(expand_read_buffer(p, size, false));
    }
    if s.cur > 0 {
        s.bytes.copy_within(s.cur..s.end, 0);
        set_fx(s.b, B_CUR, 0);
        set_fx(s.b, B_END, s.end - s.cur);
    }
    Span { cur: 0, end: s.end - s.cur, ..s }
}

/// How many bytes the next read of the stream asks for, after
/// `prepare_fill` (libguile's scm_fill_input).
fn fill_count(p: Value, s: &Span, min: usize, grow: bool) -> usize {
    let buffering = fx(p, READ_BUFFERING);
    if !grow {
        return buffering.max(min).min(s.bytes.len()) - s.end;
    }
    // scm_c_read_bytes: less than a buffer's worth is read through the
    // buffer, more goes straight to the caller.
    let left = min.saturating_sub(s.end);
    if left < buffering { buffering } else { left }
}

/// Read or write the stream with buffer `b` a root of this thread, for
/// that long only: a thread that ran a stolen fork gives the fork's heap
/// away with everything in it, and the new owner frees what it does not
/// reach.
fn with_buffer<T>(c: &mut Ctx, b: Value, f: impl FnOnce() -> T) -> T {
    c.busy_buffer = b;
    let r = f();
    c.busy_buffer = FALSE;
    r
}

/// libguile's scm_fill_input after its byte-order-mark step: at least
/// `min` unread bytes in the read buffer, or fewer and `has-eof?`.
fn fill_raw(c: &mut Ctx, p: Value, min: usize) -> R<Span> {
    let min = min.max(1);
    let s = span(rbuf(p));
    if s.len() >= min || beof(s.b) {
        return Ok(s);
    }
    if kind(p) == K_SCHEME {
        return Err(redirect(p, min, "%rvm-port-fill-retry"));
    }
    if flags(p) & F_RANDOM != 0 {
        flush(c, p)?;
    }
    loop {
        if let Some(t) = &mut c.taken {
            let s = span(rbuf(p));
            t.bytes.extend_from_slice(&s.bytes[t.from.min(s.cur)..s.cur]);
            t.from = 0;
        }
        let s = prepare_fill(p, min, false);
        if s.len() >= min || beof(s.b) {
            return Ok(s);
        }
        let to = s.end..s.end + fill_count(p, &s, min, false);
        // Another thread may give the port a new buffer during the read.
        match with_buffer(c, s.b, || stream_read(p, &mut s.bytes[to]))? {
            Some(n) => {
                set_fx(s.b, B_END, s.end + n);
                set_beof(s.b, n == 0);
            }
            None => wait_fd(fd_of(p), libc::POLLIN)?,
        }
    }
}

fn clear_bom_read(p: Value) {
    let f = flags(p);
    set_flags(p, f & !(F_BOM_READ | if f & F_RANDOM != 0 { F_BOM_WRITE } else { 0 }));
}
fn clear_bom_write(p: Value) {
    let f = flags(p);
    set_flags(p, f & !(F_BOM_WRITE | if f & F_RANDOM != 0 { F_BOM_READ } else { 0 }));
}

/// libguile's maybe_consume_bom.
fn consume_bom(c: &mut Ctx, p: Value, bom: &[u8]) -> R<bool> {
    if fill_raw(c, p, 1)?.held().first() != Some(&bom[0]) {
        return Ok(false);
    }
    let s = fill_raw(c, p, bom.len())?;
    if !s.held().starts_with(bom) {
        return Ok(false);
    }
    s.take(bom.len());
    Ok(true)
}

/// libguile's port_clear_stream_start_for_bom_read in text mode: the
/// first read of a stream skips a UTF-8 byte-order mark and takes the
/// byte order of UTF-16 and UTF-32 from theirs. The flag goes last: a
/// Scheme port's fill restarts the primitive.
fn bom_read(c: &mut Ctx, p: Value) -> R<()> {
    if flags(p) & F_BOM_READ == 0 {
        return Ok(());
    }
    match encoding_name(p) {
        "UTF-8" => {
            consume_bom(c, p, &[0xEF, 0xBB, 0xBF])?;
        }
        "UTF-16" => {
            if consume_bom(c, p, &[0xFF, 0xFE])? {
                specialize(p, "UTF-16LE");
            } else {
                consume_bom(c, p, &[0xFE, 0xFF])?;
                specialize(p, "UTF-16BE");
            }
        }
        "UTF-32" => {
            if consume_bom(c, p, &[0xFF, 0xFE, 0, 0])? {
                specialize(p, "UTF-32LE");
            } else {
                consume_bom(c, p, &[0, 0, 0xFE, 0xFF])?;
                specialize(p, "UTF-32BE");
            }
        }
        _ => {}
    }
    clear_bom_read(p);
    Ok(())
}

/// libguile's scm_fill_input.
fn fill_input(c: &mut Ctx, p: Value, min: usize) -> R<Span> {
    bom_read(c, p)?;
    fill_raw(c, p, min)
}

enum Peek {
    Eof,
    Char(char, usize),
    /// So many bytes are no character.
    Bad(usize),
}

/// libguile's peek_utf8_codepoint.
fn peek_utf8(c: &mut Ctx, p: Value) -> R<Peek> {
    let Some(&b0) = fill_input(c, p, 1)?.held().first() else { return Ok(Peek::Eof) };
    if b0 < 0x80 {
        return Ok(Peek::Char(b0 as char, 1));
    }
    let n = match b0 {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Ok(Peek::Bad(1)),
    };
    let s = fill_input(c, p, n)?;
    let s = s.held();
    let cont = |i: usize| s.get(i).is_some_and(|x| x & 0xc0 == 0x80);
    if !cont(1)
        || (b0 == 0xe0 && s[1] < 0xa0)
        || (b0 == 0xed && s[1] > 0x9f)
        || (b0 == 0xf0 && s[1] < 0x90)
        || (b0 == 0xf4 && s[1] > 0x8f)
    {
        return Ok(Peek::Bad(1));
    }
    for i in 2..n {
        if !cont(i) {
            return Ok(Peek::Bad(i));
        }
    }
    let lead = (b0 as u32) & (0xff >> (n + 1));
    let cp = s[1..n].iter().fold(lead, |cp, &x| (cp << 6) | (x as u32 & 0x3f));
    Ok(Peek::Char(char::from_u32(cp).unwrap_or('\u{FFFD}'), n))
}

/// libguile's peek_iconv_codepoint.
fn peek_iconv(c: &mut Ctx, p: Value) -> R<Peek> {
    bom_read(c, p)?;
    let name = precise(p)?;
    let mut n = 0;
    loop {
        let s = fill_raw(c, p, n + 1)?;
        let s = s.held();
        if s.len() <= n {
            return Ok(if n == 0 { Peek::Eof } else { Peek::Bad(n) });
        }
        n += 1;
        match enc::decode(name, &s[..n]) {
            enc::Decoded::Char(ch) => return Ok(Peek::Char(ch, n)),
            enc::Decoded::Incomplete | enc::Decoded::Nothing => {}
            enc::Decoded::Invalid => return Ok(Peek::Bad(n)),
        }
    }
}

fn decoding_error(p: Value, subr: &str) -> Error {
    Error::KeyArgs(sym("decoding-error"), o::list(&[o::string(subr), o::string("input decoding error"), Value::fix(EILSEQ), p]))
}

/// libguile's peek_codepoint: the next character and its length in
/// bytes, None at end of file. Bytes that are no character are U+FFFD
/// under the `substitute` strategy and a `decoding-error` otherwise;
/// the error consumes nothing.
fn peek_codepoint(c: &mut Ctx, p: Value) -> R<(Option<char>, usize)> {
    let r = match flags(p) & E_MASK {
        E_UTF8 => peek_utf8(c, p)?,
        E_LATIN1 => match fill_input(c, p, 1)?.held().first() {
            Some(&x) => Peek::Char(x as char, 1),
            None => Peek::Eof,
        },
        E_ASCII => match fill_input(c, p, 1)?.held().first() {
            Some(&x) if x < 0x80 => Peek::Char(x as char, 1),
            Some(_) => Peek::Bad(1),
            None => Peek::Eof,
        },
        _ => peek_iconv(c, p)?,
    };
    match r {
        Peek::Eof => Ok((None, 0)),
        Peek::Char(ch, n) => Ok((Some(ch), n)),
        Peek::Bad(n) if flags(p) & C_MASK == C_SUBSTITUTE => Ok((Some('\u{FFFD}'), n)),
        Peek::Bad(_) => Err(decoding_error(p, "peek-char")),
    }
}

/// The next character of `p` when `p` is an open input port and the
/// character is an ASCII one of a stream decoded here, already
/// read: no fill, no decoding, no error. Native code calls this directly.
pub fn buffered_char(p: Value, peek: bool) -> Option<Value> {
    if !is_port(p) || flags(p) & (F_IN | F_CLOSED | F_BOM_READ) != F_IN || flags(p) & E_MASK == E_ICONV {
        return None;
    }
    let s = span(rbuf(p));
    let x = *s.held().first()?;
    if x >= 0x80 && flags(p) & E_MASK != E_LATIN1 {
        return None;
    }
    if !peek {
        s.take(1);
        track(p, std::iter::once(x as char));
    }
    Some(Value::chr(x as char))
}

/// The write buffer of `p`, from its start when it is empty.
#[inline(always)]
fn unwritten(p: Value) -> Span {
    let s = span(wbuf(p));
    if s.len() > 0 {
        return s;
    }
    breset(s.b);
    Span { cur: 0, end: 0, ..s }
}

/// `write-char` of `ch` to `p` when that is one byte stored in the
/// buffer: an ASCII character, an open output port of a native kind in
/// an encoding done here, room for it with a byte to spare (a full buffer
/// is flushed), no pending input, byte order mark or line flush. Native
/// code calls this directly; false means `put_str` has to run.
pub fn buffered_put(p: Value, ch: Value) -> bool {
    if !ch.is_char() || ch.0 >> 3 >= 0x80 || !is_port(p) {
        return false;
    }
    let f = flags(p);
    let x = (ch.0 >> 3) as u8;
    if f & (F_OUT | F_CLOSED | F_BOM_WRITE) != F_OUT
        || f & E_MASK == E_ICONV
        || f & K_MASK == K_SCHEME
        || (f & F_LINEBUF != 0 && x == b'\n')
    {
        return false;
    }
    // Buffered input of a random-access port is given back first.
    if f & F_RANDOM != 0 && span(rbuf(p)).len() != 0 {
        return false;
    }
    let mut s = unwritten(p);
    if s.end + 1 >= s.bytes.len() || !s.put(&[x]) {
        return false;
    }
    track(p, std::iter::once(x as char));
    true
}

/// libguile's scm_getc (or scm_peek_char).
fn read_char(c: &mut Ctx, p: Value, peek: bool) -> R<Value> {
    if let Some(v) = buffered_char(p, peek) {
        return Ok(v);
    }
    let (ch, n) = peek_codepoint(c, p)?;
    if peek {
        return Ok(ch.map(Value::chr).unwrap_or(EOF));
    }
    let s = span(rbuf(p));
    s.take(n);
    match ch {
        Some(ch) => {
            track(p, std::iter::once(ch));
            Ok(Value::chr(ch))
        }
        None => {
            // The next read asks the stream again.
            set_beof(s.b, false);
            Ok(EOF)
        }
    }
}

/// Move the buffered ASCII characters before the next newline to `line`
/// in one step: what `read_char` would do one character at a time.
fn take_ascii_run(p: Value, line: &mut Vec<u8>) {
    if flags(p) & F_BOM_READ != 0 || flags(p) & E_MASK == E_ICONV {
        return;
    }
    let s = span(rbuf(p));
    let bytes = s.held();
    let n = bytes.iter().position(|&x| x == b'\n' || x >= 0x80).unwrap_or(bytes.len());
    let at = line.len();
    line.extend_from_slice(&bytes[..n]);
    // Not `bytes`, which other threads can write to.
    track_text(p, &line[at..]);
    s.take(n);
}

/// What `restartable` has to put back: `bytes`, and what the reader took
/// since the last fill, from `from` on in the buffer.
pub struct Taken {
    bytes: Vec<u8>,
    from: usize,
}

/// Run a reader that takes several characters. If the kernel must do
/// something in the middle (fill a Scheme port, run an async), what the
/// reader took is put back, so that the primitive, called again, sees it
/// again.
fn restartable<T>(c: &mut Ctx, p: Value, f: impl FnOnce(&mut Ctx) -> R<T>) -> R<T> {
    bom_read(c, p)?;
    let before = span(rbuf(p));
    c.taken = Some(Taken { bytes: Vec::new(), from: before.cur });
    let pos = o::get(p, POSITION);
    let (line, col) = (o::get(pos, 0), o::get(pos, 1));
    let r = f(c);
    let taken = c.taken.take();
    if let (Err(Error::Redirect(..)), Some(t)) = (&r, taken) {
        // What was taken since the last fill is still there, before `cur`.
        let s = span(rbuf(p));
        set_fx(s.b, B_CUR, t.from.min(s.cur));
        put_back(p, &t.bytes);
        o::set(pos, 0, line);
        o::set(pos, 1, col);
    }
    r.map_err(|e| if kind(p) == K_SCHEME { accumulating(e, p, before.len() + 1) } else { e })
}

/// libguile's scm_unget_bytes.
fn unget(c: &mut Ctx, p: Value, bytes: &[u8]) -> R<()> {
    if flags(p) & F_RANDOM != 0 {
        flush(c, p)?;
    }
    put_back(p, bytes);
    Ok(())
}

/// `bytes` are the next ones to read from the port.
fn put_back(p: Value, bytes: &[u8]) {
    let s = span(rbuf(p));
    let held = s.len();
    let mut size = s.bytes.len();
    let s = if bytes.len() <= s.cur {
        s
    } else if bytes.len() <= size - held {
        // They fit once the unread bytes move to the end.
        s.bytes.copy_within(s.cur..s.end, size - held);
        set_fx(s.b, B_END, size);
        Span { cur: size - held, end: size, ..s }
    } else {
        while size < bytes.len() + held {
            size *= 2;
        }
        span(expand_read_buffer(p, size, true))
    };
    let at = s.cur.saturating_sub(bytes.len());
    s.bytes[at..s.cur].copy_from_slice(&bytes[..s.cur - at]);
    set_fx(s.b, B_CUR, at);
}

/// libguile's scm_ungetc.
fn unget_char(c: &mut Ctx, p: Value, ch: char) -> R<()> {
    let mut bytes = Vec::with_capacity(4);
    if !encode_char(p, ch, &mut bytes)? {
        return Err(encoding_error(p, "scm_ungetc", ch));
    }
    unget(c, p, &bytes)?;
    let pos = o::get(p, POSITION);
    let (l, col) = (o::get(pos, 0), o::get(pos, 1));
    if ch == '\n' && l.is_fix() {
        o::set(pos, 0, Value::fix(l.fix_val() - 1));
    }
    if col.is_fix() && col.fix_val() > 0 {
        o::set(pos, 1, Value::fix(col.fix_val() - 1));
    }
    Ok(())
}

/// The most one read past the buffer asks for: memory is taken as the
/// data comes, not as the program asks.
const LARGE_READ: usize = 1 << 20;

/// Take up to `n` bytes (libguile's scm_c_read_bytes): fewer only at end
/// of file, which is then consumed. If it fails they are still in the port.
fn read_bytes(c: &mut Ctx, p: Value, n: usize) -> R<Vec<u8>> {
    let mut out = Vec::with_capacity(n.min(1 << 16));
    let r = read_bytes_to(c, p, n, &mut out);
    if r.is_err() {
        put_back(p, &out);
    }
    r.map(|()| out)
}

fn read_bytes_to(c: &mut Ctx, p: Value, n: usize, out: &mut Vec<u8>) -> R<()> {
    let take = |s: &Span, n: usize, out: &mut Vec<u8>| {
        let k = s.len().min(n);
        out.extend_from_slice(&s.held()[..k]);
        s.take(k);
        k
    };
    let s = span(rbuf(p));
    if s.len() < n {
        // A binary read: a byte-order mark is data.
        if flags(p) & F_BOM_READ != 0 {
            clear_bom_read(p);
        }
        if kind(p) == K_SCHEME {
            // Nothing is taken before all of it is there.
            let s = fill_raw(c, p, n).map_err(|e| accumulating(e, p, n))?;
            if take(&s, n, out) < n {
                set_beof(s.b, false);
            }
            return Ok(());
        }
    }
    take(&s, n, out);
    if out.len() < n && flags(p) & F_RANDOM != 0 {
        flush(c, p)?;
    }
    while out.len() < n {
        let left = n - out.len();
        if left < fx(p, READ_BUFFERING) {
            let s = fill_raw(c, p, 1)?;
            if take(&s, left, out) == 0 {
                set_beof(s.b, false);
                break;
            }
        } else {
            // A read at least as large as the buffer skips it.
            let old = out.len();
            out.resize(old + left.min(LARGE_READ), 0);
            let got = stream_read(p, &mut out[old..]);
            out.truncate(old + got.as_ref().map_or(0, |k| k.unwrap_or(0)));
            match got? {
                Some(0) => break,
                Some(_) => {}
                None => wait_fd(fd_of(p), libc::POLLIN)?,
            }
        }
    }
    Ok(())
}

/// Bytes of the port's encoding as text (libguile's
/// scm_from_port_stringn); bytes that are no character become `?`.
fn decode_bytes(p: Value, bytes: &[u8]) -> R<String> {
    // strings.c, scm_from_stringn: bytes that are not text raise
    // `decoding-error' or become question marks.
    let bad = |subr: &str| -> R<()> {
        if flags(p) & C_MASK != C_ERROR {
            return Ok(());
        }
        Err(Error::KeyArgs(
            sym("decoding-error"),
            o::list(&[o::string(subr), o::string("input locale conversion error"), Value::fix(EILSEQ), bv::from_bytes(bytes, 0)]),
        ))
    };
    Ok(match flags(p) & E_MASK {
        // The copy is checked: other threads can write to `bytes`.
        E_UTF8 => match String::from_utf8(bytes.to_vec()) {
            Ok(s) => s,
            Err(e) => {
                bad("scm_from_utf8_stringn")?;
                String::from_utf8_lossy(e.as_bytes()).replace('\u{FFFD}', "?")
            }
        },
        E_LATIN1 => bytes.iter().map(|&b| b as char).collect(),
        _ => {
            let name = precise(p)?;
            let mut s = String::new();
            let (mut i, mut n) = (0, 1);
            while i + n <= bytes.len() {
                match enc::decode(name, &bytes[i..i + n]) {
                    enc::Decoded::Char(ch) => {
                        s.push(ch);
                        (i, n) = (i + n, 1);
                    }
                    enc::Decoded::Incomplete | enc::Decoded::Nothing => n += 1,
                    enc::Decoded::Invalid => {
                        bad("scm_from_stringn")?;
                        s.push('?');
                        (i, n) = (i + n, 1);
                    }
                }
            }
            if i < bytes.len() {
                bad("scm_from_stringn")?;
                s.push('?');
            }
            s
        }
    })
}

// ---------------------------------------------------------------- output

/// Write what the buffer holds to the stream, as far as a primitive can:
/// true if nothing is left. The rest is for the kernel, which can call a
/// Scheme port's procedure, and can run the async that ended a wait.
fn write_out(c: &mut Ctx, p: Value) -> R<bool> {
    let s = span(wbuf(p));
    if s.len() == 0 {
        return Ok(true);
    }
    if kind(p) == K_SCHEME || c.drain == p {
        return Ok(false);
    }
    clear_bom_write(p);
    // The cursors move first: a write that fails is not tried again by
    // close-port or force-output (ports.c).
    breset(s.b);
    let rest = with_buffer(c, s.b, || stream_write_all(p, s.held()))?;
    if rest.is_empty() {
        return Ok(true);
    }
    // Before what another thread wrote meanwhile.
    let rest = [rest, span(wbuf(p)).held()].concat();
    let b = wbuf(p);
    breset(b);
    append(&mut span(b), &rest);
    Ok(false)
}

/// Add `src` to the write buffer `s`, which grows if it has to.
#[inline(always)]
fn append(s: &mut Span, src: &[u8]) {
    if !s.put(src) {
        grow(s, src.len());
        s.put(src);
    }
}

#[cold]
fn grow(s: &mut Span, by: usize) {
    let nb = bv::make((s.end + by).max(2 * s.bytes.len()), 0);
    bv::bytes(nb)[..s.end].copy_from_slice(&s.bytes[..s.end]);
    o::set(s.b, B_BV, nb);
    s.bytes = bv::bytes(nb);
}

/// Buffered output taken from the buffer, for the kernel to write:
/// (bytevector (start . count) ...), one pair for each call of the write
/// procedure; up to the last flush mark, or `all` of it. #f if there is none.
/// (Taken before the kernel is called: an async that throws there loses it,
/// as in Guile, and it is not written again at exit.)
fn take_pending(p: Value, all: bool) -> Value {
    let Span { b, cur, end, .. } = span(wbuf(p));
    let marks = o::list_to_vec(o::get(b, B_MARKS)).unwrap_or_default();
    let stop = if all { end } else { marks.first().map_or(cur, |m| (m.fix_val() as usize).clamp(cur, end)) };
    if stop == cur {
        return FALSE;
    }
    clear_bom_write(p);
    let data = bbv(b);
    let mut at = stop;
    let mut segments = NIL;
    for m in marks.iter().map(|m| (m.fix_val() as usize).max(cur)).filter(|&m| m < stop).chain([cur]) {
        segments = o::cons(o::cons(Value::fix(m as i64), Value::fix(at.saturating_sub(m) as i64)), segments);
        at = m;
    }
    // The bytes after the mark go to a new buffer; it is of the port's size,
    // which a primitive may have made this one exceed.
    let kept = &bv::bytes(data)[stop..end];
    let nb = bv::make(fx(p, WRITE_BUFFERING).max(kept.len()), 0);
    o::set(b, B_BV, nb);
    breset(b);
    append(&mut span(b), kept);
    o::cons(data, segments)
}

/// libguile's scm_flush: the write buffer goes to the stream. When the
/// kernel has to do it, the primitive runs again after that.
fn flush(c: &mut Ctx, p: Value) -> R<()> {
    if write_out(c, p)? { Ok(()) } else { Err(call_kernel("%rvm-port-flush-retry", o::cons(p, take_pending(p, true)))) }
}

/// `flush` for a primitive that writes to the descriptor itself, `v`'s.
pub fn flush_file_port(c: &mut Ctx, v: Value) -> R<()> {
    if open_file_fd(v).is_some() && flags(v) & F_OUT != 0 { flush(c, v) } else { Ok(()) }
}

/// `flush` in the middle of a primitive that must not run again: what the
/// kernel has to write, it writes after the primitive.
fn flush_soon(c: &mut Ctx, p: Value) -> R<()> {
    if !write_out(c, p)? {
        mark_flush(c, p, &span(wbuf(p)));
    }
    Ok(())
}

/// Flush every open port, whatever happens to one of them; the first error.
pub fn flush_all(c: &mut Ctx) -> R<()> {
    let Some(r) = PORTS.get() else { return Ok(()) };
    let mut all = Ok(());
    for h in ht::handles(r.get()) {
        let p = o::get(h, 0);
        if is_port(p) && flags(p) & (F_OUT | F_CLOSED) == F_OUT && kind(p) != K_SCHEME {
            all = all.and(flush(c, p));
        }
    }
    all
}

/// Flush the standard output port, before the process writes to the
/// descriptor directly.
pub fn flush_stdout(c: &mut Ctx) {
    let p = current_output();
    if is_port(p) && flags(p) & (F_OUT | F_CLOSED) == F_OUT && kind(p) != K_SCHEME {
        let _ = flush(c, p);
    }
}

/// libguile's scm_end_input: read-ahead is dropped and the stream moved
/// back over it, before a write to a port with one position.
fn end_input(p: Value) -> R<()> {
    let s = span(rbuf(p));
    if s.len() == 0 {
        return Ok(());
    }
    if kind(p) == K_SCHEME {
        return Err(redirect(p, 0, "%rvm-port-end-input-retry"));
    }
    s.take(s.len());
    stream_seek(p, -(s.len() as i64), 1)?;
    Ok(())
}

/// libguile's scm_c_write_bytes.
fn put_bytes(c: &mut Ctx, p: Value, src: &[u8]) -> R<()> {
    if flags(p) & F_RANDOM != 0 {
        end_input(p)?;
    }
    let size = fx(p, WRITE_BUFFERING);
    let mut s = unwritten(p);
    let used = s.end - segment_start(&s);
    if used + src.len() < size {
        append(&mut s, src);
        return Ok(());
    }
    let large = src.len() >= size;
    if large || used + src.len() > size {
        flush_soon(c, p)?;
        s = unwritten(p);
    }
    let mut src = src;
    if large && s.len() == 0 && kind(p) != K_SCHEME {
        // A write of its own, not through the buffer.
        clear_bom_write(p);
        src = stream_write_all(p, src)?;
        if src.is_empty() {
            return Ok(());
        }
    }
    append(&mut s, src);
    if large || s.end - segment_start(&s) == size {
        flush_soon(c, p)?;
    }
    Ok(())
}

fn encoding_error(p: Value, subr: &str, ch: char) -> Error {
    Error::KeyArgs(
        sym("encoding-error"),
        o::list(&[o::string(subr), o::string("conversion to port encoding failed"), Value::fix(EILSEQ), p, Value::chr(ch)]),
    )
}

/// Append `ch` in the port's encoding; false when the encoding has no
/// such character.
fn encode_char(p: Value, ch: char, out: &mut Vec<u8>) -> R<bool> {
    Ok(match flags(p) & E_MASK {
        E_UTF8 => {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            true
        }
        E_LATIN1 => {
            if (ch as u32) < 256 {
                out.push(ch as u8);
            }
            (ch as u32) < 256
        }
        E_ASCII => {
            if ch.is_ascii() {
                out.push(ch as u8);
            }
            ch.is_ascii()
        }
        _ => enc::encode(precise(p)?, ch, out),
    })
}

/// libguile's scm_c_can_put_char: the port's encoding has the character
/// (the printer writes an escape otherwise).
pub fn can_put_char(p: Value, ch: char) -> bool {
    match flags(p) & E_MASK {
        E_UTF8 => true,
        E_LATIN1 => (ch as u32) < 256,
        E_ASCII => ch.is_ascii(),
        _ => {
            if encoding_name(p).starts_with("UTF-") {
                return true;
            }
            precise(p).is_ok_and(|n| enc::encode(n, ch, &mut Vec::new()))
        }
    }
}

/// libguile's encode_escape_sequence.
fn escape_sequence(ch: char) -> String {
    let mut s = String::new();
    printer::string_escape(ch, &mut s);
    s
}

/// libguile's port_clear_stream_start_for_bom_write in text mode: the
/// first text written to a UTF-16 or UTF-32 port is a byte-order mark.
fn bom_write(c: &mut Ctx, p: Value) -> R<()> {
    clear_bom_write(p);
    let bom: &[u8] = match (encoding_name(p), precise(p)?) {
        ("UTF-16", "UTF-16LE") => &[0xFF, 0xFE],
        ("UTF-16", _) => &[0xFE, 0xFF],
        ("UTF-32", "UTF-32LE") => &[0xFF, 0xFE, 0, 0],
        ("UTF-32", _) => &[0, 0, 0xFE, 0xFF],
        _ => return Ok(()),
    };
    put_bytes(c, p, bom)
}

/// Write text (libguile's scm_c_put_string): encoded as the port's
/// conversion strategy says, the position advanced, a line-buffered
/// port flushed after a newline.
pub fn put_str(c: &mut Ctx, p: Value, s: &str) -> R<()> {
    if s.is_empty() {
        return Ok(());
    }
    let f = flags(p);
    if f & F_BOM_WRITE != 0 {
        bom_write(c, p)?;
    }
    // libguile encodes text into its 256-byte auxiliary buffer and
    // writes each fill of it (scm_c_put_latin1_chars): the port's write
    // buffer sees the same writes here, so it flushes where Guile's does.
    if f & E_MASK == E_UTF8 {
        // A character goes in while fewer than 252 bytes are in.
        let mut rest = s;
        while !rest.is_empty() {
            let mut cut = (AUX_BUF_SIZE - 4).min(rest.len());
            while !rest.is_char_boundary(cut) {
                cut += 1;
            }
            put_bytes(c, p, &rest.as_bytes()[..cut])?;
            rest = &rest[cut..];
        }
        track_text(p, s.as_bytes());
    } else if s.is_ascii() && f & E_MASK != E_ICONV {
        for part in s.as_bytes().chunks(AUX_BUF_SIZE) {
            put_bytes(c, p, part)?;
        }
        track_text(p, s.as_bytes());
    } else {
        let mut out = Vec::with_capacity(s.len().min(AUX_BUF_SIZE));
        let mut one = Vec::new();
        let mut failed = None;
        for (i, ch) in s.chars().enumerate() {
            one.clear();
            if !encode_char(p, ch, &mut one)? {
                match f & C_MASK {
                    C_ESCAPE => {
                        for e in escape_sequence(ch).chars() {
                            encode_char(p, e, &mut one)?;
                        }
                    }
                    C_SUBSTITUTE => {
                        encode_char(p, '?', &mut one)?;
                    }
                    _ => {
                        failed = Some((i, ch));
                        break;
                    }
                }
            }
            if out.len() + one.len() > AUX_BUF_SIZE {
                put_bytes(c, p, &out)?;
                out.clear();
            }
            out.extend_from_slice(&one);
        }
        put_bytes(c, p, &out)?;
        if let Some((i, ch)) = failed {
            track(p, s.chars().take(i));
            return Err(encoding_error(p, "put-char", ch));
        }
        track_text(p, s.as_bytes());
    }
    if f & F_LINEBUF != 0 && s.contains('\n') {
        flush_soon(c, p)?;
    }
    Ok(())
}

/// The text of the object for port `p` (print.c writes an escape for a
/// character the port's encoding lacks).
fn print_for(p: Value, x: Value, write: bool) -> String {
    printer::to_string_for(x, write, p)
}

// ---------------------------------------------------------------- closing, seeking

/// False if another thread closed it first: the descriptor may be another
/// file's by now.
fn mark_closed(p: Value) -> bool {
    if replace_flags(p, |f| f | F_CLOSED) & F_CLOSED != 0 {
        return false;
    }
    if let Some(r) = PORTS.get() {
        ht::remove(r.get(), p).expect(ht::OWN_KEYS);
    }
    true
}

/// libguile's close_port: #f if the port was closed already.
fn close_port(c: &mut Ctx, p: Value) -> R<Value> {
    if flags(p) & F_CLOSED != 0 {
        return Ok(FALSE);
    }
    if kind(p) == K_SCHEME {
        return Err(redirect(p, 0, "%rvm-port-close-slow"));
    }
    if flags(p) & F_OUT != 0 {
        flush(c, p)?;
    }
    if kind(p) == K_FILE {
        if let Some(e) = super::posix::fdes_finalizers_first(fd_of(p)) {
            return Err(e);
        }
    }
    if !mark_closed(p) {
        return Ok(FALSE);
    }
    // SAFETY: closes the port's own descriptor, once.
    if kind(p) == K_FILE && unsafe { libc::close(fd_of(p)) } != 0 {
        return Err(sys_err("fport_close", p));
    }
    Ok(TRUE)
}

/// libguile's scm_seek on a port.
fn seek_port(c: &mut Ctx, p: Value, off: i64, whence: i64) -> R<i64> {
    if kind(p) == K_SCHEME {
        return Err(redirect(p, 0, "%rvm-port-seek-slow"));
    }
    let seekable = kind(p) != K_VOID;
    if seekable && whence == 1 && off == 0 {
        // Only asking where the port is: the buffers stay.
        return Ok(stream_seek(p, 0, 1)? - span(rbuf(p)).len() as i64 + span(wbuf(p)).len() as i64);
    }
    if !seekable || flags(p) & F_RANDOM == 0 {
        return Err(Error::misc(Some("seek"), "port is not seekable", vec![p]));
    }
    end_input(p)?;
    flush(c, p)?;
    let rv = stream_seek(p, off, whence)?;
    reset_after_seek(p, rv);
    Ok(rv)
}

fn reset_after_seek(p: Value, rv: i64) {
    let f = flags(p) & !(F_BOM_READ | F_BOM_WRITE);
    set_flags(p, if rv == 0 { f | F_BOM_READ | F_BOM_WRITE } else { f });
    set_beof(rbuf(p), false);
}

/// libguile's scm_setvbuf.
fn setvbuf(c: &mut Ctx, p: Value, mode: Value, size: Option<Value>) -> R<()> {
    let csize = match size {
        Some(v) => Some(super::c_int(v)?),
        None => None,
    };
    let bit = match o::symbol_name(mode) {
        Some("none") => {
            if csize.is_some_and(|n| n != 0) {
                return Err(Error::out_of_range("setvbuf", 3, size.unwrap()));
            }
            F_UNBUF
        }
        Some("line") => F_LINEBUF,
        Some("block") => 0,
        _ => return Err(Error::out_of_range("setvbuf", 2, mode)),
    };
    if csize.is_some_and(|n| n < 0) {
        return Err(Error::value_out_of_range("setvbuf", size.unwrap()));
    }
    let sizes = match (bit, csize) {
        (F_UNBUF, _) => (1, 1),
        (_, Some(n)) => (n as usize, n as usize),
        _ => natural_sizes(p),
    };
    if flags(p) & F_OUT != 0 {
        flush(c, p)?;
    }
    let saved = rbuf(p);
    set_flags(p, (flags(p) & !(F_UNBUF | F_LINEBUF)) | bit);
    let (r, w) = (sizes.0.max(1), sizes.1.max(1));
    let pos = o::get(p, POSITION);
    set_fx(p, READ_BUFFERING, r);
    set_fx(p, WRITE_BUFFERING, w);
    o::set(p, READ_BUF, make_buffer(r, pos));
    o::set(p, WRITE_BUF, make_buffer(w, pos));
    // Read-ahead stays, in a buffer grown to hold it if need be.
    let pending = span(saved).held().to_vec();
    if !pending.is_empty() {
        unget(c, p, &pending)?;
    }
    set_beof(rbuf(p), beof(saved));
    Ok(())
}

/// The buffer sizes the port's type asks for.
fn natural_sizes(p: Value) -> (usize, usize) {
    match kind(p) {
        K_FILE => file_sizes(fd_of(p)),
        K_SCHEME => {
            let s = o::get(procs(p), 8);
            if o::is_pair(s) { (fx(s, 0), fx(s, 1)) } else { (DEFAULT_BUF, DEFAULT_BUF) }
        }
        _ => (DEFAULT_BUF, DEFAULT_BUF),
    }
}

// ---------------------------------------------------------------- primitives

/// Whether there ever was a port with a print procedure of its own.
static CUSTOM_PRINTERS: AtomicBool = AtomicBool::new(false);

pub fn custom_printers() -> bool {
    CUSTOM_PRINTERS.load(Relaxed)
}

/// The print procedure of a Scheme port, or #f.
pub fn port_printer(v: Value) -> Value {
    if is_port(v) && kind(v) == K_SCHEME { o::get(procs(v), 10) } else { FALSE }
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

fn bv_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if bv::is_bv(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "bytevector", v)) }
}

/// The characters of `s` from `start`, `count` of them (all when None),
/// checked as libguile's put-string does.
fn substring_arg(a: &[Value], si: usize, who: &str) -> R<String> {
    if !o::is_string(a[si]) {
        return Err(Error::wrong_type(who, si + 1, "string", a[si]));
    }
    let (start, count) = bv_range(a, si + 1, o::string_len(a[si]), who)?;
    Ok(o::substring_to_rust(a[si], start, start + count))
}

fn print_port(v: Value, out: &mut String) {
    let f = flags(v);
    out.push_str("#<");
    if f & F_CLOSED != 0 {
        out.push_str("closed: ");
    } else {
        out.push_str(match (f & F_IN != 0, f & F_OUT != 0) {
            (true, true) => "input-output: ",
            (true, false) => "input: ",
            _ => "output: ",
        });
    }
    let n = o::get(v, NAME);
    if f & K_MASK == K_FILE && o::is_string(n) {
        out.push_str(&o::string_to_rust(n));
    } else {
        out.push_str(&type_name(v));
    }
    // fports.c prints the descriptor of an open file port.
    if f & K_MASK == K_FILE && f & F_CLOSED == 0 {
        out.push_str(&format!(" {}>", fd_of(v)));
    } else {
        out.push_str(&format!(" {:x}>", v.0));
    }
}

/// `open-file`. When the process has no descriptor left and `collect`, a
/// collection first closes the ports nothing refers to
/// (`%rvm-open-collecting`, kernel.scm), as fports.c does.
fn open_file(a: &[Value], collect: bool) -> R<Value> {
    let path = super::system::system_text(a[0], "open-file", 1)?;
    let mode = o::string_or_symbol(a[1]).ok_or_else(|| Error::wrong_type("open-file", 2, "string", a[1]))?;
    let (mut encoding, mut guess) = (None, false);
    let mut i = 2;
    while i + 1 < a.len() {
        match o::is_keyword(a[i]).then(|| o::symbol_name(o::get(a[i], 0))).flatten() {
            Some("encoding") if o::is_string(a[i + 1]) => encoding = Some(o::string_to_rust(a[i + 1])),
            Some("guess-encoding") => guess = a[i + 1].is_true(),
            _ => {}
        }
        i += 2;
    }
    let fl = checked_mode_flags(&mode, "open-file")?;
    let mut of = libc::O_CLOEXEC;
    of |= match (fl & F_IN != 0, fl & F_OUT != 0) {
        (true, true) => libc::O_RDWR,
        (false, true) => libc::O_WRONLY,
        _ => libc::O_RDONLY,
    };
    if mode.starts_with('w') {
        of |= libc::O_CREAT | libc::O_TRUNC;
    }
    if mode.starts_with('a') {
        of |= libc::O_CREAT | libc::O_APPEND;
    }
    let cs = std::ffi::CString::new(path).map_err(|_| Error::wrong_type("open-file", 1, "string", a[0]))?;
    // SAFETY: the path is a NUL-terminated string.
    let open = || unsafe { libc::open(cs.as_ptr(), of, 0o666 as libc::c_uint) };
    let fd = asyncs::wait(|| blocking_open(&cs, open))?;
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        if let (true, Some(libc::EMFILE), Some(f)) =
            (collect, e.raw_os_error(), crate::interp::globals::globals().lookup("%rvm-open-collecting"))
        {
            return Err(Error::Redirect(f, FALSE));
        }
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
    let p = new_file_port(fl, fd, canonical_port_name(a[0]));
    if mode.contains('b') {
        set_encoding(p, None)?;
        return Ok(p);
    }
    if guess {
        if fl & F_IN == 0 {
            return Err(Error::misc(Some("open-file"), "Unable to guess encoding for output port ~s", vec![p]));
        }
        encoding = file_coding(p).or(encoding);
    }
    if let Some(e) = encoding {
        set_encoding(p, Some(&e))?;
    }
    Ok(p)
}

pub fn register(b: &mut Builder) {
    T_PORT.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "port",
            scan: o::Scan::From(0),
            print: Some(|v, _w, out| print_port(v, out)),
            equal: None,
        })
    });
    let _ = PORTS.set(o::root(ht::make(ht::Kind::Eq, ht::WEAK_KEY, 31)));
    let _ = DEAD_PORTS.set(o::root(o::weak::make_guardian()));
    // libguile's scm_init_standard_ports: no file names; unbuffered on a
    // terminal. Standard error is never buffered here: the runtime also
    // writes to the descriptor itself (warnings, backtraces).
    let std_port = |fd: i32, fl: i64| {
        // SAFETY: isatty on a descriptor number.
        let tty = unsafe { libc::isatty(fd) } == 1;
        new_file_port(fl | if tty || fd == 2 { F_UNBUF } else { 0 }, fd, FALSE)
    };
    let stdin = std_port(0, F_IN);
    let stdout = std_port(1, F_OUT);
    let stderr = std_port(2, F_OUT);
    let fl = |v| o::root(o::make_fluid(v));
    let fluids = Fluids {
        input: fl(stdin),
        output: fl(stdout),
        error: fl(stderr),
        warning: fl(stderr),
        load: fl(FALSE),
    };
    let _ = FLUIDS.set(fluids);

    // --- root module: print.c, strports.c, and ports.c's early bindings
    prim!(b, "%rvm-current-output-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_output()));
    prim!(b, "%rvm-current-input-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_input()));
    prim!(b, "%rvm-current-error-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_error()));
    prim!(b, "%port-or-current", 1, 1, PURE | READS_STATE, |_c, a| {
        if a[0] == TRUE {
            return Ok(current_output());
        }
        out_port(a, 0, "display")
    });
    prim!(b, "%put-string", 2, 2, BLOCKS | writes(1), |c, a| {
        let p = out_port(a, 1, "put-string")?;
        o::with_str(a[0], |s| put_str(c, p, s))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "%write-error", 1, 1, BLOCKS, |c, a| {
        c.flush();
        eprint!("{}", o::string_or_symbol(a[0]).unwrap_or_default());
        Ok(UNSPECIFIED)
    });
    prim!(b, "%object->string", 1, 1, ALLOCATES, |_c, a| Ok(o::string(&printer::to_string(a[0], true))));
    // (%print-simple x port write?): print `x`, or if there is something in
    // it that Scheme prints, return a list: a text, an object, a text ...
    prim!(b, "%print-simple", 3, 3, BLOCKS | writes(1), |c, a| {
        let p = if a[1] == TRUE { current_output() } else { out_arg(a[1], "display", 1)? };
        if !a[2].is_true() && o::is_string(a[0]) {
            o::with_str(a[0], |s| put_str(c, p, s))?;
            return Ok(TRUE);
        }
        let (text, later) = printer::print_parts(a[0], a[2].is_true(), p);
        if later.is_empty() {
            put_str(c, p, &text)?;
            return Ok(TRUE);
        }
        let mut end = text.len();
        let mut parts = NIL;
        for (at, x) in later.into_iter().rev() {
            parts = o::cons(x, o::cons(o::string(&text[at..end]), parts));
            end = at;
        }
        Ok(o::cons(o::string(&text[..end]), parts))
    });
    prim!(b, "%print-simple-force", 3, 3, BLOCKS | writes(1), |c, a| {
        let p = out_port(a, 1, "write")?;
        put_str(c, p, &print_for(p, a[0], a[2].is_true()))?;
        Ok(TRUE)
    });
    prim!(b, "newline", 0, 1, BLOCKS | writes(0), |c, a| {
        let p = out_port(a, 0, "newline")?;
        put_str(c, p, "\n")?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "write-char", 1, 2, BLOCKS | writes(1), |c, a| {
        if !a[0].is_char() {
            return Err(Error::wrong_type("write-char", 1, "character", a[0]));
        }
        let p = out_port(a, 1, "write-char")?;
        let mut buf = [0u8; 4];
        put_str(c, p, a[0].char_val().encode_utf8(&mut buf))?;
        Ok(UNSPECIFIED)
    });
    // strports.c: string ports hold UTF-8.
    prim!(b, "open-input-string", 1, 1, ALLOCATES | FRESH, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("open-input-string", 1, "string", a[0]));
        }
        let text = o::string_to_rust(a[0]);
        Ok(new_memory_port(F_IN | K_STRING, bv::from_bytes(text.as_bytes(), 0), text.len(), Some("UTF-8"), default_conv()))
    });
    prim!(b, "open-output-string", 0, 0, ALLOCATES | FRESH, |_c, a| {
        Ok(new_memory_port(F_OUT | K_STRING, FALSE, 0, Some("UTF-8"), default_conv()))
    });
    prim!(b, "get-output-string", 1, 1, ALLOCATES, |c, a| {
        let p = port_arg(a[0], "get-output-string", 1)?;
        if kind(p) != K_STRING || flags(p) & (F_OUT | F_CLOSED) != F_OUT {
            return Err(Error::wrong_type("get-output-string", 1, "string output port", p));
        }
        flush(c, p)?;
        Ok(o::string(&decode_bytes(p, contents(p))?))
    });
    // (%rvm-read-line port) => (line . delimiter), as rdelim.c's %read-line.
    prim!(b, "%rvm-read-line", 1, 1, BLOCKS | writes(0), |c, a| {
        let p = in_port(a, 0, "%read-line")?;
        restartable(c, p, |c| {
            let mut line = Vec::new();
            loop {
                take_ascii_run(p, &mut line);
                let ch = read_char(c, p, false)?;
                if ch == EOF && line.is_empty() {
                    return Ok(o::cons(EOF, EOF));
                }
                if ch == EOF || ch.char_val() == '\n' {
                    return Ok(o::cons(o::string(&String::from_utf8_lossy(&line)), ch));
                }
                line.extend_from_slice(ch.char_val().encode_utf8(&mut [0; 4]).as_bytes());
            }
        })
    });
    // (%rvm-read-delimited! delims str gobble port start end)
    prim!(b, "%rvm-read-delimited!", 6, 6, BLOCKS, |c, a| {
        let delims = super::strings::chars(a[0], "%read-delimited!", 1)?;
        let len = o::string_len(super::strings::mut_str_arg(a[1], "%read-delimited!", 2)?);
        let p = in_port(a, 3, "%read-delimited!")?;
        let (start, end) = super::range_arg(a, 4, len)?;
        restartable(c, p, |c| {
            let mut j = start;
            while j < end {
                let (ch, n) = peek_codepoint(c, p)?;
                let Some(ch) = ch else {
                    set_beof(rbuf(p), false);
                    return Ok(o::cons(EOF, Value::fix((j - start) as i64)));
                };
                let delim = delims.contains(&ch);
                if !delim || a[2].is_true() {
                    span(rbuf(p)).take(n);
                    track(p, std::iter::once(ch));
                }
                if delim {
                    return Ok(o::cons(Value::chr(ch), Value::fix((j - start) as i64)));
                }
                super::strings::store_char(a[1], j, ch)?;
                j += 1;
            }
            Ok(o::cons(FALSE, Value::fix((j - start) as i64)))
        })
    });
    // (%rvm-read-string!/partial str port start end): what is available,
    // at least one character, #f at end of file.
    prim!(b, "%rvm-read-string!/partial", 4, 4, BLOCKS, |c, a| {
        let p = in_port(a, 1, "read-string!/partial")?;
        let len = o::string_len(super::strings::mut_str_arg(a[0], "read-string!/partial", 1)?);
        let (start, end) = super::range_arg(a, 2, len)?;
        restartable(c, p, |c| {
            let mut j = start;
            while j < end {
                if j > start && span(rbuf(p)).len() == 0 {
                    break;
                }
                let ch = read_char(c, p, false)?;
                if ch == EOF {
                    return Ok(if j == start { FALSE } else { Value::fix((j - start) as i64) });
                }
                super::strings::store_char(a[0], j, ch.char_val())?;
                j += 1;
            }
            Ok(Value::fix((j - start) as i64))
        })
    });
    prim!(b, "%rvm-put-substring", 4, 4, BLOCKS, |c, a| {
        let p = out_port(a, 0, "write-string/partial")?;
        let s = super::strings::str_arg(a[1], "write-string/partial", 1)?;
        let (start, end) = super::range_arg(a, 2, o::string_len(s))?;
        put_str(c, p, &o::substring_to_rust(s, start, end))?;
        Ok(UNSPECIFIED)
    });
    // (%rvm-fdopen fd mode name): fdopen for the kernel (fdopen itself is
    // in (ice-9 ioext)).
    prim!(b, "%rvm-fdopen", 3, 3, 0, |_c, a| {
        let fd = int_arg(a[0], "fdopen", 1)?;
        let mode = o::string_or_symbol(a[1]).unwrap_or_default();
        Ok(new_file_port(checked_mode_flags(&mode, "fdopen")?, fd as i32, a[2]))
    });
    prim!(b, "%rvm-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]))));

    // The stream procedures `port-read` and `port-write` answer for a
    // native port: (port bytevector start count) => count, or #f when a
    // non-blocking descriptor is not ready.
    prim!(b, "%rvm-stream-read", 4, 4, BLOCKS, |_c, a| {
        let p = in_arg(a[0], "port-read", 1)?;
        let dst = bv::mut_bv_arg(a[1], "port-read", 2)?;
        let (start, count) = bv_range(a, 2, bv::len(dst), "port-read")?;
        Ok(match stream_read(p, &mut bv::bytes(dst)[start..start + count])? {
            Some(n) => Value::fix(n as i64),
            None => FALSE,
        })
    });
    prim!(b, "%rvm-stream-write", 4, 4, BLOCKS, |_c, a| {
        let p = out_arg(a[0], "port-write", 1)?;
        let src = bv_arg(a[1], "port-write", 2)?;
        let (start, count) = bv_range(a, 2, bv::len(src), "port-write")?;
        Ok(match stream_write(p, &bv::bytes(src)[start..start + count])? {
            Some(n) => Value::fix(n as i64),
            None => FALSE,
        })
    });
    prim!(b, "%rvm-open-ports", 0, 0, 0, |_c, a| {
        let ports: Vec<Value> = ht::handles(PORTS.get().unwrap().get()).iter().map(|&h| o::get(h, 0)).filter(|&p| is_port(p)).collect();
        Ok(o::list(&ports))
    });

    // The Scheme ports with output to write (`flush-all-ports`).
    prim!(b, "%rvm-scheme-ports-pending", 0, 0, 0, |_c, a| Ok(o::list(&scheme_ports_pending())));
    // --- Scheme ports (runtime/kernel.scm)
    // (%rvm-make-scheme-port mode procs encoding conversion): `procs` is
    // #(type-name read write seek close truncate input-waiting?
    // random-access? (read-size . write-size) close-on-gc? print
    // read-wait-fd write-wait-fd); `encoding` is a string, #f for
    // ISO-8859-1 or #t for the default.
    prim!(b, "%rvm-make-scheme-port", 4, 4, 0, |_c, a| {
        let m = o::string_or_symbol(a[0]).unwrap_or_default();
        let mut fl = K_SCHEME | mode_flags(&m);
        if o::get(a[1], 7) != FALSE {
            fl |= F_RANDOM;
        }
        if o::get(a[1], 10) != FALSE {
            CUSTOM_PRINTERS.store(true, Relaxed);
        }
        let enc = if a[2] == TRUE { default_encoding() } else { o::string_or_symbol(a[2]) };
        let conv = conv_flag(a[3]).unwrap_or_else(default_conv);
        let s = o::get(a[1], 8);
        let sizes = if o::is_pair(s) { (fx(s, 0), fx(s, 1)) } else { (DEFAULT_BUF, DEFAULT_BUF) };
        Ok(new_port(fl, a[1], FALSE, enc.as_deref(), conv, sizes))
    });
    // (%rvm-port-init! port random-access? read-size write-size): what
    // a custom port's procedures answer for the new port (ports.c asks
    // the port type once the port exists).
    prim!(b, "%rvm-port-init!", 4, 4, 0, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-init!", 1)?;
        let size = |v: Value, i| match v.fix_val() {
            n if v.is_fix() && n > 0 => Ok(n as usize),
            _ => Err(Error::wrong_type("get-natural-buffer-sizes", i, "positive integer", v)),
        };
        let sizes = (size(a[2], 1)?, size(a[3], 2)?);
        if a[1].is_true() {
            set_flags(p, flags(p) | F_RANDOM);
        }
        o::set(procs(p), 7, Value::bool(a[1].is_true()));
        o::set(procs(p), 8, o::cons(a[2], a[3]));
        init_buffers(p, sizes);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%rvm-port-procs", 1, 1, PURE, |_c, a| Ok(procs(port_arg(a[0], "%rvm-port-procs", 1)?)));
    // (%rvm-port-fill-target port need grow?): where the next read of
    // the stream goes, (bytevector start . count), or #f when the read
    // buffer holds `need` bytes or the stream ended.
    prim!(b, "%rvm-port-fill-target", 3, 3, 0, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-fill-target", 1)?;
        let (min, grow) = (int_arg(a[1], "%rvm-port-fill-target", 2)?.max(1) as usize, a[2].is_true());
        let s = span(rbuf(p));
        if s.len() >= min || beof(s.b) {
            return Ok(FALSE);
        }
        let s = prepare_fill(p, min, grow);
        Ok(o::cons(bbv(s.b), o::cons(Value::fix(s.end as i64), Value::fix(fill_count(p, &s, min, grow) as i64))))
    });
    // (%rvm-port-filled! port n): the read procedure stored n bytes.
    prim!(b, "%rvm-port-filled!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-filled!", 1)?;
        let s = span(rbuf(p));
        let n = int_arg(a[1], "%rvm-port-filled!", 2)?;
        if n < 0 || n as usize > s.bytes.len() - s.end {
            // The read procedure returned more than it was asked for.
            return Err(Error::out_of_range("port-read", 1, a[1]));
        }
        set_fx(s.b, B_END, s.end + n as usize);
        set_beof(s.b, n == 0);
        Ok(UNSPECIFIED)
    });
    // (%rvm-port-pending port): `take_pending` of all of it.
    prim!(b, "%rvm-port-pending", 1, 1, 0, |_c, a| Ok(take_pending(port_arg(a[0], "%rvm-port-pending", 1)?, true)));
    // (%rvm-port-buffered port) => (unread . unwritten) byte counts.
    prim!(b, "%rvm-port-buffered", 1, 1, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-buffered", 1)?;
        Ok(o::cons(Value::fix(span(rbuf(p)).len() as i64), Value::fix(span(wbuf(p)).len() as i64)))
    });
    // (%rvm-port-drop-input! port): forget read-ahead (scm_end_input).
    prim!(b, "%rvm-port-drop-input!", 1, 1, 0, |_c, a| {
        let s = span(rbuf(port_arg(a[0], "%rvm-port-drop-input!", 1)?));
        s.take(s.len());
        Ok(UNSPECIFIED)
    });
    // (%rvm-port-sought! port position): after the seek procedure ran.
    prim!(b, "%rvm-port-sought!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "seek", 1)?;
        reset_after_seek(p, if a[1] == Value::fix(0) { 0 } else { 1 });
        Ok(UNSPECIFIED)
    });
    prim!(b, "%rvm-port-mark-closed!", 1, 1, 0, |_c, a| {
        mark_closed(port_arg(a[0], "close-port", 1)?);
        Ok(UNSPECIFIED)
    });
    // Text and bytes of the port's encoding, for soft ports.
    prim!(b, "%rvm-port-decode", 4, 4, 0, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-decode", 1)?;
        let (start, count) = bv_range(a, 2, bv::len(a[1]), "%rvm-port-decode")?;
        Ok(o::string(&decode_bytes(p, &bv::bytes(a[1])[start..start + count])?))
    });
    prim!(b, "%rvm-port-encode", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "%rvm-port-encode", 1)?;
        let mut out = Vec::new();
        for ch in o::string_chars(a[1]) {
            if !encode_char(p, ch, &mut out)? {
                encode_char(p, '?', &mut out)?;
            }
        }
        Ok(bv::from_bytes(&out, 0))
    });

    // Guile's scm_i_scan_for_encoding: "coding: NAME" in a comment in
    // the next 500 bytes of a file port, read without moving it.
    prim!(b, "file-encoding", 1, 1, BLOCKS, |_c, a| {
        Ok(match file_coding(port_arg(a[0], "file-encoding", 1)?) {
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
        prim!(b, "eof-object?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == EOF)));
        prim!(b, "%make-void-port", 1, 1, 0, |_c, a| {
            let m = o::string_or_symbol(a[0]).unwrap_or_default();
            let enc = default_encoding();
            Ok(new_port(K_VOID | mode_flags(&m), FALSE, FALSE, enc.as_deref(), default_conv(), (DEFAULT_BUF, DEFAULT_BUF)))
        });
        for name in ["set-port-encoding!", "%set-port-encoding!"] {
            b.add(name, 2, 2, writes(0), |_c, a| {
                let p = open_port_arg(a[0], "set-port-encoding!", 1)?;
                let name = o::string_or_symbol(a[1]).ok_or_else(|| Error::wrong_type("set-port-encoding!", 2, "string", a[1]))?;
                set_encoding(p, Some(&name))?;
                // A byte-order mark is read and written anew (ports.c).
                set_flags(p, flags(p) | F_BOM_READ | F_BOM_WRITE);
                Ok(UNSPECIFIED)
            });
        }
        prim!(b, "force-output", 0, 1, BLOCKS, |c, a| {
            let p = out_port(a, 0, "force-output")?;
            flush(c, p)?;
            Ok(UNSPECIFIED)
        });
        prim!(b, "close-port", 1, 1, BLOCKS | writes(0), |c, a| {
            let p = port_arg(a[0], "close-port", 1)?;
            close_port(c, p)
        });
        prim!(b, "current-error-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_error()));
        prim!(b, "current-warning-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_warning()));
    }

    b.end_extension();
    // What `current-load-port` answers while the evaluator runs a file.
    prim!(b, "%load-port-fluid", 0, 0, PURE, |_c, a| Ok(FLUIDS.get().unwrap().load.get()));

    // --- (ice-9 ports): the rest of ports.c
    b.begin_extension("scm_init_ice_9_ports");
    // (ice-9 ports) makes these two parameters; the root module must
    // not have them, or it would hide the parameters.
    prim!(b, "current-input-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_input()));
    prim!(b, "current-output-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(current_output()));
    prim!(b, "current-load-port", 0, 0, PURE | READS_STATE, |_c, a| Ok(fluid_val(FLUIDS.get().unwrap().load)));
    prim!(b, "port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]))));
    prim!(b, "input-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && flags(a[0]) & F_IN != 0)));
    prim!(b, "output-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && flags(a[0]) & F_OUT != 0)));
    prim!(b, "port-closed?", 1, 1, PURE, |_c, a| Ok(Value::bool(flags(port_arg(a[0], "port-closed?", 1)?) & F_CLOSED != 0)));
    prim!(b, "port-mode", 1, 1, PURE, |_c, a| {
        let f = flags(open_port_arg(a[0], "port-mode", 1)?);
        Ok(o::string(match (f & F_IN != 0, f & F_OUT != 0) {
            (true, true) => "r+",
            (true, false) => "r",
            _ => "w",
        }))
    });
    // Guile closes the whole port, even an input/output one (ports.c).
    prim!(b, "close-input-port", 1, 1, BLOCKS | writes(0), |c, a| {
        let p = a[0];
        if !is_port(p) || flags(p) & F_IN == 0 {
            return Err(Error::wrong_type("close-input-port", 1, "input port", p));
        }
        close_port(c, p).map(|_| UNSPECIFIED)
    });
    prim!(b, "close-output-port", 1, 1, BLOCKS | writes(0), |c, a| {
        let p = a[0];
        if !is_port(p) || flags(p) & F_OUT == 0 {
            return Err(Error::wrong_type("close-output-port", 1, "output port", p));
        }
        close_port(c, p).map(|_| UNSPECIFIED)
    });
    prim!(b, "%port-encoding", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "%port-encoding", 1)?, ENCODING)));
    prim!(b, "port-conversion-strategy", 1, 1, PURE, |_c, a| {
        if !a[0].is_true() {
            return Ok(conv_symbol(default_conv()));
        }
        Ok(conv_symbol(flags(port_arg(a[0], "port-conversion-strategy", 1)?)))
    });
    prim!(b, "set-port-conversion-strategy!", 2, 2, writes(0), |_c, a| {
        let conv = conv_flag(a[1]).ok_or_else(|| Error::wrong_type("set-port-conversion-strategy!", 2, "conversion strategy", a[1]))?;
        if !a[0].is_true() {
            if let Some(fl) = CONV_FLUID.get() {
                o::fluid_set(fl.get(), a[1]);
            }
            return Ok(UNSPECIFIED);
        }
        let p = port_arg(a[0], "set-port-conversion-strategy!", 1)?;
        set_flags(p, (flags(p) & !C_MASK) | conv);
        Ok(UNSPECIFIED)
    });
    prim!(b, "read-char", 0, 1, BLOCKS | writes(0), |c, a| {
        let p = in_port(a, 0, "read-char")?;
        read_char(c, p, false)
    });
    prim!(b, "peek-char", 0, 1, BLOCKS | writes(0), |c, a| {
        let p = in_port(a, 0, "peek-char")?;
        read_char(c, p, true)
    });
    prim!(b, "unread-char", 1, 2, BLOCKS | writes(1), |c, a| {
        if !a[0].is_char() {
            return Err(Error::wrong_type("unread-char", 1, "character", a[0]));
        }
        let p = in_port(a, 1, "unread-char")?;
        unget_char(c, p, a[0].char_val())?;
        Ok(a[0])
    });
    prim!(b, "unread-string", 1, 2, BLOCKS | writes(1), |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("unread-string", 1, "string", a[0]));
        }
        let p = in_port(a, 1, "unread-string")?;
        for ch in o::string_chars(a[0]).into_iter().rev() {
            unget_char(c, p, ch)?;
        }
        Ok(a[0])
    });
    prim!(b, "char-ready?", 0, 1, BLOCKS, |c, a| {
        let p = in_port(a, 0, "char-ready?")?;
        let r = span(rbuf(p));
        if r.len() > 0 || beof(r.b) {
            return Ok(TRUE);
        }
        match kind(p) {
            K_FILE => {
                let mut pfd = libc::pollfd { fd: fd_of(p), events: libc::POLLIN, revents: 0 };
                // SAFETY: poll on one local pollfd, without waiting.
                let r = unsafe { libc::poll(&mut pfd, 1, 0) };
                if r < 0 {
                    return Err(sys_err("fport_input_waiting", p));
                }
                Ok(Value::bool(r > 0))
            }
            K_SCHEME => Err(redirect(p, 0, "%rvm-port-input-waiting")),
            _ => Ok(TRUE),
        }
    });
    prim!(b, "setvbuf", 2, 3, BLOCKS, |c, a| {
        let p = open_port_arg(a[0], "setvbuf", 1)?;
        setvbuf(c, p, a[1], opt(a, 2))?;
        Ok(UNSPECIFIED)
    });
    // libguile's scm_drain_input: the read-ahead, as a string.
    prim!(b, "drain-input", 1, 1, 0, |_c, a| {
        let p = in_arg(a[0], "drain-input", 1)?;
        let s = span(rbuf(p));
        let text = decode_bytes(p, s.held())?;
        s.take(s.len());
        Ok(o::string(&text))
    });
    prim!(b, "flush-all-ports", 0, 0, BLOCKS, |c, a| {
        flush_all(c)?;
        if !scheme_ports_pending().is_empty() {
            return Err(redirect(FALSE, 0, "%rvm-flush-scheme-ports"));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-for-each", 1, 1, 0, |c, a| Err(redirect(FALSE, 0, "%rvm-port-for-each")));
    prim!(b, "port-line", 1, 1, PURE, |_c, a| Ok(o::get(o::get(port_arg(a[0], "port-line", 1)?, POSITION), 0)));
    prim!(b, "set-port-line!", 2, 2, 0, |_c, a| {
        o::set(o::get(port_arg(a[0], "set-port-line!", 1)?, POSITION), 0, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-column", 1, 1, PURE, |_c, a| Ok(o::get(o::get(port_arg(a[0], "port-column", 1)?, POSITION), 1)));
    prim!(b, "set-port-column!", 2, 2, 0, |_c, a| {
        o::set(o::get(port_arg(a[0], "set-port-column!", 1)?, POSITION), 1, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-filename", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-filename", 1)?, NAME)));
    prim!(b, "set-port-filename!", 2, 2, 0, |_c, a| {
        o::set(port_arg(a[0], "set-port-filename!", 1)?, NAME, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%port-property", 2, 2, PURE, |_c, a| {
        let p = port_arg(a[0], "%port-property", 1)?;
        let mut l = o::get(p, ALIST);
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
        o::set(p, ALIST, o::cons(o::cons(a[1], a[2]), o::get(p, ALIST)));
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-char", 2, 2, BLOCKS | writes(0), |c, a| {
        let p = out_arg(a[0], "put-char", 1)?;
        if !a[1].is_char() {
            return Err(Error::wrong_type("put-char", 2, "character", a[1]));
        }
        let mut buf = [0u8; 4];
        put_str(c, p, a[1].char_val().encode_utf8(&mut buf))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-string", 2, 4, BLOCKS | writes(0), |c, a| {
        let p = out_arg(a[0], "put-string", 1)?;
        put_str(c, p, &substring_arg(a, 1, "put-string")?)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "seek", 3, 3, BLOCKS, |c, a| {
        let whence = int_arg(a[2], "seek", 3)?;
        // SEEK_SET, SEEK_CUR, SEEK_END, and SEEK_DATA and SEEK_HOLE where
        // the system has them.
        if !(0..=2).contains(&whence) && ![super::posix::cvar("SEEK_DATA"), super::posix::cvar("SEEK_HOLE")].contains(&Some(whence)) {
            return Err(Error::out_of_range("seek", 3, a[2]));
        }
        let off = super::numbers::to_i128(a[1]).ok_or_else(|| Error::wrong_type("seek", 2, "integer", a[1]))? as i64;
        if !is_port(a[0]) {
            // A file descriptor.
            let fd = super::c_int(a[0])?;
            // SAFETY: lseek on a descriptor number.
            let r = unsafe { libc::lseek(fd, off, whence as i32) };
            if r < 0 {
                return Err(sys_err("seek", a[0]));
            }
            return super::numbers::from_i128(r as i128);
        }
        let p = open_port_arg(a[0], "seek", 1)?;
        super::numbers::from_i128(seek_port(c, p, off, whence)? as i128)
    });
    prim!(b, "truncate-file", 1, 2, BLOCKS, |c, a| {
        let len = match opt(a, 1) {
            Some(v) => Some(int_arg(v, "truncate-file", 2)?),
            None => None,
        };
        if o::is_string(a[0]) {
            let l = len.ok_or_else(|| Error::misc(Some("truncate-file"), "must supply length if OBJECT is a filename", vec![]))?;
            let path = super::system::system_text(a[0], "truncate-file", 1)?;
            let cs = std::ffi::CString::new(path).map_err(|_| Error::wrong_type("truncate-file", 1, "string", a[0]))?;
            // SAFETY: the path is a NUL-terminated string.
            if unsafe { libc::truncate(cs.as_ptr(), l) } < 0 {
                return Err(sys_err("truncate-file", a[0]));
            }
            return Ok(UNSPECIFIED);
        }
        if !is_port(a[0]) {
            let fd = super::c_int(a[0])?;
            // SAFETY: lseek and ftruncate on a descriptor number.
            let l = len.unwrap_or_else(|| unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) });
            if unsafe { libc::ftruncate(fd, l) } < 0 {
                return Err(sys_err("truncate-file", a[0]));
            }
            return Ok(UNSPECIFIED);
        }
        let p = out_arg(a[0], "truncate-file", 1)?;
        if kind(p) == K_SCHEME {
            return Err(redirect(p, 0, "%rvm-port-truncate-slow"));
        }
        let l = match len {
            Some(l) => l,
            None => seek_port(c, p, 0, 1)?,
        };
        if !matches!(kind(p), K_FILE | K_STRING) {
            return Err(Error::misc(Some("truncate-file"), "port is not truncatable", vec![]));
        }
        set_beof(rbuf(p), false);
        if flags(p) & (F_IN | F_RANDOM) == F_IN | F_RANDOM {
            end_input(p)?;
        }
        flush(c, p)?;
        if kind(p) == K_FILE {
            // SAFETY: ftruncate on the port's descriptor.
            if unsafe { libc::ftruncate(fd_of(p), l) } < 0 {
                return Err(sys_err("ftruncate", p));
            }
        } else {
            // strports.c's string_port_truncate.
            if l < 0 || (fx(p, SPOS) as i64) > l || l > fx(p, SLEN) as i64 {
                return Err(Error::out_of_range("string_port_truncate", 1, Value::fix(l)));
            }
            set_fx(p, SLEN, l as usize);
        }
        Ok(UNSPECIFIED)
    });

    // --- (ice-9 ports internal): what suspendable ports are written with
    prim!(b, "port-read-buffer", 1, 1, PURE, |_c, a| Ok(rbuf(open_port_arg(a[0], "port-read-buffer", 1)?)));
    prim!(b, "port-write-buffer", 1, 1, PURE, |_c, a| Ok(wbuf(open_port_arg(a[0], "port-write-buffer", 1)?)));
    prim!(b, "port-auxiliary-write-buffer", 1, 1, ALLOCATES, |_c, a| {
        let p = open_port_arg(a[0], "port-auxiliary-write-buffer", 1)?;
        if o::get(p, AUX_BUF) == FALSE {
            // libguile's AUXILIARY_WRITE_BUFFER_SIZE.
            o::set(p, AUX_BUF, make_buffer(AUX_BUF_SIZE, o::get(p, POSITION)));
        }
        Ok(o::get(p, AUX_BUF))
    });
    prim!(b, "expand-port-read-buffer!", 2, 3, 0, |_c, a| {
        let p = in_arg(a[0], "expand-port-read-buffer!", 1)?;
        let size = int_arg(a[1], "expand-port-read-buffer!", 2)?;
        if size < span(rbuf(p)).bytes.len() as i64 {
            return Err(Error::out_of_range("expand-port-read-buffer!", 2, a[1]));
        }
        Ok(expand_read_buffer(p, super::room(size as usize, 1)?, opt(a, 2).is_some_and(|v| v.is_true())))
    });
    // Unlike bom_read, the caller consumes the mark: #t if this was the
    // start of the stream.
    prim!(b, "port-clear-stream-start-for-bom-read", 1, 1, 0, |_c, a| {
        let p = port_arg(a[0], "port-clear-stream-start-for-bom-read", 1)?;
        if flags(p) & F_BOM_READ == 0 {
            return Ok(FALSE);
        }
        clear_bom_read(p);
        Ok(TRUE)
    });
    // (port-clear-stream-start-for-bom-write port [buf]): the mark goes
    // into `buf`; the count of bytes put.
    prim!(b, "port-clear-stream-start-for-bom-write", 1, 2, 0, |_c, a| {
        let p = port_arg(a[0], "port-clear-stream-start-for-bom-write", 1)?;
        if flags(p) & F_BOM_WRITE == 0 {
            return Ok(Value::fix(0));
        }
        clear_bom_write(p);
        let Some(buf) = opt(a, 1) else { return Ok(Value::fix(0)) };
        let bom: &[u8] = match (encoding_name(p), precise(p)?) {
            ("UTF-16", "UTF-16LE") => &[0xFF, 0xFE],
            ("UTF-16", _) => &[0xFE, 0xFF],
            ("UTF-32", "UTF-32LE") => &[0xFF, 0xFE, 0, 0],
            ("UTF-32", _) => &[0, 0, 0xFE, 0xFF],
            _ => return Ok(Value::fix(0)),
        };
        let mut s = span(buf);
        let n = bom.len().min(s.bytes.len() - s.end);
        s.put(&bom[..n]);
        Ok(Value::fix(n as i64))
    });
    prim!(b, "specialize-port-encoding!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "specialize-port-encoding!", 1)?;
        let name = o::symbol_name(a[1]).ok_or_else(|| Error::wrong_type("specialize-port-encoding!", 2, "symbol", a[1]))?;
        let ok = match encoding_name(p) {
            "UTF-16" => matches!(name, "UTF-16LE" | "UTF-16BE"),
            "UTF-32" => matches!(name, "UTF-32LE" | "UTF-32BE"),
            _ => false,
        };
        if !ok {
            return Err(Error::out_of_range("specialize-port-encoding!", 2, a[1]));
        }
        specialize(p, name);
        Ok(UNSPECIFIED)
    });
    // (port-decode-char port bv start count): the character the bytes
    // are, or #f when they only begin one.
    prim!(b, "port-decode-char", 4, 4, 0, |_c, a| {
        let p = in_arg(a[0], "port-decode-char", 1)?;
        let bytes = bv_arg(a[1], "port-decode-char", 2)?;
        let (start, count) = bv_range(a, 2, bv::len(bytes), "port-decode-char")?;
        Ok(match enc::decode(precise(p)?, &bv::bytes(bytes)[start..start + count]) {
            enc::Decoded::Char(ch) => Value::chr(ch),
            enc::Decoded::Incomplete | enc::Decoded::Nothing => FALSE,
            enc::Decoded::Invalid if flags(p) & C_MASK == C_SUBSTITUTE => Value::chr('\u{FFFD}'),
            enc::Decoded::Invalid => return Err(decoding_error(p, "decode-char")),
        })
    });
    // (port-encode-chars port buf str start count): encode characters
    // into the buffer while they fit; how many were taken.
    prim!(b, "port-encode-chars", 5, 5, 0, |_c, a| {
        let p = out_arg(a[0], "port-encode-chars", 1)?;
        let buf = a[1];
        let s = super::strings::chars(a[2], "port-encode-chars", 3)?;
        let (start, count) = bv_range(a, 3, s.len(), "port-encode-chars")?;
        Ok(Value::fix(encode_into(p, buf, &s[start..start + count])? as i64))
    });
    prim!(b, "port-encode-char", 3, 3, 0, |_c, a| {
        let p = out_arg(a[0], "port-encode-char", 1)?;
        if !a[2].is_char() {
            return Err(Error::wrong_type("port-encode-char", 3, "character", a[2]));
        }
        encode_into(p, a[1], &[a[2].char_val()])?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-read-buffering", 1, 1, PURE, |_c, a| Ok(o::get(open_port_arg(a[0], "port-read-buffering", 1)?, READ_BUFFERING)));
    prim!(b, "port-read", 1, 1, 0, |_c, a| {
        let p = in_arg(a[0], "port-read", 1)?;
        if kind(p) == K_SCHEME {
            return Ok(o::get(procs(p), 1));
        }
        kernel_proc("%rvm-stream-read").ok_or_else(|| Error::unsupported("port-read before the kernel is loaded"))
    });
    prim!(b, "port-write", 1, 1, 0, |_c, a| {
        let p = out_arg(a[0], "port-write", 1)?;
        if kind(p) == K_SCHEME {
            return Ok(o::get(procs(p), 2));
        }
        kernel_proc("%rvm-stream-write").ok_or_else(|| Error::unsupported("port-write before the kernel is loaded"))
    });
    prim!(b, "port-read-wait-fd", 1, 1, 0, |_c, a| {
        let p = in_arg(a[0], "port-read-wait-fd", 1)?;
        match kind(p) {
            K_FILE => Ok(o::get(p, STREAM)),
            K_SCHEME => Err(redirect(p, 0, "%rvm-port-read-wait-fd")),
            _ => Ok(FALSE),
        }
    });
    prim!(b, "port-write-wait-fd", 1, 1, 0, |_c, a| {
        let p = out_arg(a[0], "port-write-wait-fd", 1)?;
        match kind(p) {
            K_FILE => Ok(o::get(p, STREAM)),
            K_SCHEME => Err(redirect(p, 0, "%rvm-port-write-wait-fd")),
            _ => Ok(FALSE),
        }
    });
    // (port-poll port events [timeout [fd]]): events is a string of r and
    // w. The kernel gives the descriptor that a Scheme port waits on.
    prim!(b, "port-poll", 2, 4, BLOCKS, |_c, a| {
        let p = open_port_arg(a[0], "port-poll", 1)?;
        let ev = o::string_or_symbol(a[1]).unwrap_or_default();
        let mut events = 0;
        if ev.contains('r') {
            events |= libc::POLLIN;
        }
        if ev.contains('w') {
            events |= libc::POLLOUT;
        }
        let limit = asyncs::Limit::arg(opt(a, 2).unwrap_or(Value::fix(-1)))?;
        let fd = match (opt(a, 3), kind(p)) {
            (Some(fd), _) => fd,
            (None, K_FILE) => o::get(p, STREAM),
            (None, K_SCHEME) => return Err(redirect(p, 0, "%rvm-port-poll")),
            _ => FALSE,
        };
        if fd == FALSE {
            // Nothing to wait for: the port is ready.
            return Ok(Value::fix(events as i64));
        }
        // An async for this thread ends the wait; the kernel runs it and
        // polls again, as Guile 3.0.12 does, for the time that is left.
        let mut pfd = libc::pollfd { fd: super::c_int(fd)?, events, revents: 0 };
        // SAFETY: poll on one local pollfd.
        let r = asyncs::wait(|| blocking_fds(&[pfd], limit.millis(), |millis| unsafe { libc::poll(&mut pfd, 1, millis) }));
        if r.map_err(|_| asyncs::resume("port-poll", &[p, a[1], limit.value(), fd]))? < 0 {
            return Err(sys_err("port-poll", p));
        }
        Ok(Value::fix(pfd.revents as i64))
    });
    prim!(b, "port-line-buffered?", 1, 1, PURE, |_c, a| Ok(Value::bool(flags(open_port_arg(a[0], "port-line-buffered?", 1)?) & F_LINEBUF != 0)));
    prim!(b, "port-random-access?", 1, 1, PURE, |_c, a| Ok(Value::bool(flags(open_port_arg(a[0], "port-random-access?", 1)?) & F_RANDOM != 0)));
    b.end_extension();
    // (%dead-port-pop!): the next port that was collected while open and
    // is to be closed, or #f. A revealed file port stays open and
    // guarded (finalize_port in ports.c).
    prim!(b, "%dead-port-pop!", 0, 0, 0, |_c, _a| {
        let g = DEAD_PORTS.get().unwrap().get();
        let mut revealed = Vec::new();
        let mut next = FALSE;
        while let Some(p) = o::weak::guardian_pop(g) {
            if flags(p) & F_CLOSED != 0 {
                continue;
            }
            if kind(p) == K_FILE && o::get(p, REVEALED).fix_val() > 0 {
                revealed.push(p);
                continue;
            }
            next = p;
            break;
        }
        for p in revealed {
            o::weak::guard(g, p);
        }
        Ok(next)
    });
    super::define_extension_value("scm_init_ice_9_ports", "the-eof-object", EOF);
    super::define_extension_value("scm_init_ice_9_ports", "SEEK_SET", Value::fix(0));
    super::define_extension_value("scm_init_ice_9_ports", "SEEK_CUR", Value::fix(1));
    super::define_extension_value("scm_init_ice_9_ports", "SEEK_END", Value::fix(2));
    // Not on every system, nor in (ice-9 ports) where it is missing.
    for name in ["SEEK_DATA", "SEEK_HOLE"] {
        if let Some(v) = super::posix::cvar(name) {
            super::define_extension_value("scm_init_ice_9_ports", name, Value::fix(v));
        }
    }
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
    prim!(b, "%set-default-port-conversion-strategy-fluid!", 1, 1, 0, |_c, a| {
        let _ = CONV_FLUID.set(o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%rvm-locale-encoding", 0, 0, ALLOCATES | READS_STATE, |_c, _a| Ok(o::string(&locale_encoding())));
    prim!(b, "%set-port-name-canonicalization-fluid!", 1, 1, 0, |_c, a| {
        let _ = CANON_FLUID.set(o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%open-file", 2, VARIADIC, BLOCKS, |_c, a| open_file(a, false));
    for ext in [None, Some("scm_init_ice_9_fports")] {
        match ext {
            Some(e) => b.begin_extension(e),
            None => b.end_extension(),
        }
        // (open-file name mode #:encoding enc #:guess-encoding g)
        prim!(b, "open-file", 2, VARIADIC, BLOCKS, |_c, a| open_file(a, true));
    }
    prim!(b, "file-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && kind(a[0]) == K_FILE)));
    prim!(b, "port-revealed", 1, 1, PURE, |_c, a| Ok(o::get(file_port_arg(a[0], "port-revealed", 1)?, REVEALED)));
    prim!(b, "set-port-revealed!", 2, 2, 0, |_c, a| {
        let p = file_port_arg(a[0], "set-port-revealed!", 1)?;
        int_arg(a[1], "set-port-revealed!", 2)?;
        o::set(p, REVEALED, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "adjust-port-revealed!", 2, 2, 0, |_c, a| {
        let p = file_port_arg(a[0], "adjust-port-revealed!", 1)?;
        let n = o::get(p, REVEALED).fix_val() + int_arg(a[1], "adjust-port-revealed!", 2)?;
        o::set(p, REVEALED, Value::fix(n));
        Ok(UNSPECIFIED)
    });
    b.end_extension();

    // --- ioext.c
    b.begin_extension("scm_init_ice_9_ioext");
    prim!(b, "ftell", 1, 1, BLOCKS, |c, a| {
        let p = open_port_arg(a[0], "ftell", 1)?;
        super::numbers::from_i128(seek_port(c, p, 0, 1)? as i128)
    });
    prim!(b, "fileno", 1, 1, 0, |_c, a| Ok(o::get(file_port_arg(a[0], "fileno", 1)?, STREAM)));
    prim!(b, "isatty?", 1, 1, 0, |_c, a| {
        // SAFETY: isatty on the port's descriptor.
        Ok(Value::bool(is_port(a[0]) && kind(a[0]) == K_FILE && unsafe { libc::isatty(fd_of(a[0])) } == 1))
    });
    prim!(b, "redirect-port", 2, 2, BLOCKS, |c, a| {
        let (p, q) = (file_port_arg(a[0], "redirect-port", 1)?, file_port_arg(a[1], "redirect-port", 2)?);
        // ioext.c: the new port's buffers are emptied first.
        if flags(q) & F_OUT != 0 {
            flush(c, q)?;
        }
        if flags(q) & F_IN != 0 {
            end_input(q)?;
        }
        let (fp, fq) = (fd_of(p), fd_of(q));
        // SAFETY: dup2 between the two ports' descriptors.
        if fp != fq && unsafe { libc::dup2(fp, fq) } < 0 {
            return Err(sys_err("redirect-port", p));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "dup->fdes", 1, 2, BLOCKS, |c, a| {
        let fd = if is_port(a[0]) {
            let p = file_port_arg(a[0], "dup->fdes", 1)?;
            if flags(p) & F_OUT != 0 {
                flush(c, p)?;
            }
            fd_of(p)
        } else {
            super::c_int(a[0])?
        };
        // SAFETY: dup and dup2 on descriptor numbers.
        let r = match opt(a, 1) {
            Some(n) => unsafe { libc::dup2(fd, super::c_int(n)?) },
            None => unsafe { libc::dup(fd) },
        };
        if r < 0 {
            return Err(sys_err("dup->fdes", a[0]));
        }
        Ok(Value::fix(r as i64))
    });
    prim!(b, "dup2", 2, 2, 0, |_c, a| {
        // SAFETY: dup2 on descriptor numbers.
        let r = unsafe { libc::dup2(super::c_int(a[0])?, super::c_int(a[1])?) };
        if r < 0 {
            return Err(sys_err("dup2", a[0]));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "fdopen", 2, 2, 0, |_c, a| {
        let fd = super::c_int(a[0])?;
        let mode = o::string_or_symbol(a[1]).ok_or_else(|| Error::wrong_type("fdopen", 2, "string", a[1]))?;
        let fl = checked_mode_flags(&mode, "fdopen")?;
        // fports.c checks that the descriptor is open, in a mode that
        // allows what the port will do.
        // SAFETY: fcntl on a descriptor number.
        let got = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if got < 0 {
            return Err(sys_err("fdopen", a[0]));
        }
        let acc = got & libc::O_ACCMODE;
        if (fl & F_IN != 0 && acc == libc::O_WRONLY) || (fl & F_OUT != 0 && acc == libc::O_RDONLY) {
            return Err(Error::misc(Some("fdopen"), "requested file mode not available on fdes", vec![]));
        }
        Ok(new_file_port(fl, fd, FALSE))
    });
    prim!(b, "primitive-move->fdes", 2, 2, BLOCKS, |c, a| {
        let p = file_port_arg(a[0], "primitive-move->fdes", 1)?;
        let to = super::c_int(a[1])?;
        if flags(p) & F_OUT != 0 {
            flush(c, p)?;
        }
        let from = fd_of(p);
        if from == to {
            return Ok(FALSE);
        }
        // SAFETY: dup2 and close on the port's descriptor.
        if unsafe { libc::dup2(from, to) } < 0 {
            return Err(sys_err("primitive-move->fdes", p));
        }
        unsafe { libc::close(from) };
        o::set(p, STREAM, Value::fix(to as i64));
        Ok(TRUE)
    });
    prim!(b, "fdes->ports", 1, 1, 0, |_c, a| {
        let fd = super::c_int(a[0])?;
        let ports: Vec<Value> = ht::handles(PORTS.get().unwrap().get())
            .iter()
            .map(|&h| o::get(h, 0))
            .filter(|&p| is_port(p) && kind(p) == K_FILE && fd_of(p) == fd)
            .collect();
        Ok(o::list(&ports))
    });
    b.end_extension();

    // --- r6rs-ports.c: the scm_init_r6rs_ports extension. Its ports are
    // ISO-8859-1 with the `error` strategy.
    b.begin_extension("scm_init_r6rs_ports");
    prim!(b, "eof-object", 0, 0, PURE, |_c, a| Ok(EOF));
    prim!(b, "open-bytevector-input-port", 1, 2, ALLOCATES | FRESH, |_c, a| {
        let src = bv_arg(a[0], "open-bytevector-input-port", 1)?;
        Ok(new_memory_port(F_IN | K_BVIN, bv::from_bytes(bv::bytes(src), 0), bv::len(src), None, C_ERROR))
    });
    prim!(b, "%open-bytevector-output-port", 0, 0, ALLOCATES | FRESH, |_c, a| Ok(new_memory_port(F_OUT | K_BVOUT, FALSE, 0, None, C_ERROR)));
    // The bytes written so far; the port starts over (R6RS).
    prim!(b, "%bytevector-output-port-extract!", 1, 1, writes(0), |c, a| {
        let p = port_arg(a[0], "get-bytevector", 1)?;
        flush(c, p)?;
        let out = bv::from_bytes(contents(p), 0);
        o::set(p, STREAM, FALSE);
        set_fx(p, SPOS, 0);
        set_fx(p, SLEN, 0);
        Ok(out)
    });
    prim!(b, "get-u8", 1, 1, BLOCKS | writes(0), |c, a| {
        let p = in_arg(a[0], "get-u8", 1)?;
        let s = fill_input(c, p, 1)?;
        match s.held().first() {
            Some(&x) => {
                s.take(1);
                Ok(Value::fix(x as i64))
            }
            None => {
                set_beof(s.b, false);
                Ok(EOF)
            }
        }
    });
    prim!(b, "lookahead-u8", 1, 1, BLOCKS | writes(0), |c, a| {
        let p = in_arg(a[0], "lookahead-u8", 1)?;
        Ok(match fill_input(c, p, 1)?.held().first() {
            Some(&x) => Value::fix(x as i64),
            None => EOF,
        })
    });
    prim!(b, "get-bytevector-n", 2, 2, BLOCKS | writes(0), |c, a| {
        let p = in_arg(a[0], "get-bytevector-n", 1)?;
        let n = super::room(super::size_arg(a[1])?, 1)?;
        let v = read_bytes(c, p, n)?;
        Ok(if v.is_empty() && n > 0 { EOF } else { bv::from_bytes(&v, 0) })
    });
    prim!(b, "get-bytevector-n!", 4, 4, BLOCKS, |c, a| {
        let p = in_arg(a[0], "get-bytevector-n!", 1)?;
        let dst = bv::mut_bv_arg(a[1], "get-bytevector-n!", 2)?;
        let (start, n) = bv_range(a, 2, bv::len(dst), "get-bytevector-n!")?;
        let v = read_bytes(c, p, n)?;
        if v.is_empty() && n > 0 {
            return Ok(EOF);
        }
        bv::bytes(dst)[start..start + v.len()].copy_from_slice(&v);
        Ok(Value::fix(v.len() as i64))
    });
    prim!(b, "get-bytevector-some", 1, 1, BLOCKS | writes(0), |c, a| {
        let p = in_arg(a[0], "get-bytevector-some", 1)?;
        let s = fill_input(c, p, 1)?;
        if s.len() == 0 {
            set_beof(s.b, false);
            return Ok(EOF);
        }
        let out = bv::from_bytes(s.held(), 0);
        s.take(s.len());
        Ok(out)
    });
    prim!(b, "get-bytevector-some!", 4, 4, BLOCKS, |c, a| {
        let p = in_arg(a[0], "get-bytevector-some!", 1)?;
        let dst = bv::mut_bv_arg(a[1], "get-bytevector-some!", 2)?;
        let (start, n) = bv_range(a, 2, bv::len(dst), "get-bytevector-some!")?;
        if n == 0 {
            return Ok(Value::fix(0));
        }
        let s = fill_input(c, p, 1)?;
        if s.len() == 0 {
            set_beof(s.b, false);
            return Ok(EOF);
        }
        let k = s.len().min(n);
        bv::bytes(dst)[start..start + k].copy_from_slice(&s.held()[..k]);
        s.take(k);
        Ok(Value::fix(k as i64))
    });
    prim!(b, "get-string-n!", 4, 4, BLOCKS, |c, a| {
        let p = in_arg(a[0], "get-string-n!", 1)?;
        if !o::is_string(a[1]) {
            return Err(Error::wrong_type("get-string-n!", 2, "string", a[1]));
        }
        let (start, n) = bv_range(a, 2, o::string_len(a[1]), "get-string-n!")?;
        if n > 0 {
            super::strings::mut_str_arg(a[1], "get-string-n!", 2)?;
        }
        restartable(c, p, |c| {
            let mut j = 0;
            while j < n {
                let ch = read_char(c, p, false)?;
                if ch == EOF {
                    return Ok(if j == 0 { EOF } else { Value::fix(j as i64) });
                }
                super::strings::store_char(a[1], start + j, ch.char_val())?;
                j += 1;
            }
            Ok(Value::fix(j as i64))
        })
    });
    prim!(b, "put-u8", 2, 2, BLOCKS | writes(0), |c, a| {
        let p = out_arg(a[0], "put-u8", 1)?;
        let x = int_arg(a[1], "put-u8", 2)?;
        if !(0..=255).contains(&x) {
            return Err(Error::out_of_range("put-u8", 2, a[1]));
        }
        put_bytes(c, p, &[x as u8])?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-bytevector", 2, 4, BLOCKS | writes(0), |c, a| {
        let p = out_arg(a[0], "put-bytevector", 1)?;
        let src = bv_arg(a[1], "put-bytevector", 2)?;
        let (start, count) = bv_range(a, 2, bv::len(src), "put-bytevector")?;
        // The source may be the port's own storage.
        let bytes = bv::bytes(src)[start..start + count].to_vec();
        put_bytes(c, p, &bytes)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "unget-bytevector", 2, 4, BLOCKS, |c, a| {
        let p = in_arg(a[0], "unget-bytevector", 1)?;
        let src = bv_arg(a[1], "unget-bytevector", 2)?;
        let (start, count) = bv_range(a, 2, bv::len(src), "unget-bytevector")?;
        let bytes = bv::bytes(src)[start..start + count].to_vec();
        unget(c, p, &bytes)?;
        Ok(UNSPECIFIED)
    });
    b.end_extension();
}

fn scheme_ports_pending() -> Vec<Value> {
    let Some(r) = PORTS.get() else { return Vec::new() };
    ht::handles(r.get())
        .iter()
        .map(|&h| o::get(h, 0))
        .filter(|&p| is_port(p) && kind(p) == K_SCHEME && flags(p) & F_CLOSED == 0 && span(wbuf(p)).len() > 0)
        .collect()
}

fn file_port_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) && kind(v) == K_FILE && flags(v) & F_CLOSED == 0 {
        Ok(v)
    } else {
        Err(Error::wrong_type(who, pos, "open file port", v))
    }
}

/// libguile's port_encode_chars: characters go into a port buffer in the
/// port's encoding while they fit; the count taken. A character the
/// encoding lacks follows the conversion strategy.
fn encode_into(p: Value, buf: Value, chars: &[char]) -> R<usize> {
    let mut taken = 0;
    let mut out = Vec::with_capacity(8);
    for &ch in chars {
        out.clear();
        if !encode_char(p, ch, &mut out)? {
            match flags(p) & C_MASK {
                C_ESCAPE => {
                    for e in escape_sequence(ch).chars() {
                        encode_char(p, e, &mut out)?;
                    }
                }
                C_SUBSTITUTE => {
                    encode_char(p, '?', &mut out)?;
                }
                _ => return Err(encoding_error(p, "put-char", ch)),
            }
        }
        if !span(buf).put(&out) {
            break;
        }
        track(p, std::iter::once(ch));
        taken += 1;
    }
    Ok(taken)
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
fn file_coding(p: Value) -> Option<String> {
    if kind(p) != K_FILE {
        return None;
    }
    let fd = fd_of(p);
    let buffered = span(rbuf(p)).len() as i64;
    // SAFETY: lseek and pread on the port's descriptor, into a local buffer.
    let cur = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
    if cur < 0 {
        return None;
    }
    let mut buf = [0u8; 520];
    let n = unsafe { libc::pread(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), cur - buffered) };
    if n <= 0 {
        return None;
    }
    scan_for_encoding(&buf[..n as usize])
}

/// libguile's scm_i_scan_for_encoding (read.c), on the bytes it would
/// have in `header`.
fn scan_for_encoding(text: &[u8]) -> Option<String> {
    const NAME_MAX: usize = 20;
    const SEARCH: usize = 500 + NAME_MAX;
    let find = |from: usize, pat: &[u8]| text[from..].windows(pat.len()).position(|w| w == pat).map(|i| i + from);
    let at = |i: usize| text.get(i).copied().unwrap_or(0);
    // Past "coding" followed by ':' or '='.
    let mut pos = 0;
    loop {
        pos = find(pos, b"coding")? + 6;
        if pos >= SEARCH || matches!(at(pos), b':' | b'=') {
            pos += 1;
            break;
        }
    }
    while pos <= SEARCH && matches!(at(pos), b' ' | b'\t') {
        pos += 1;
    }
    // No room left for a whole name: not a truncated one.
    if pos >= SEARCH - NAME_MAX {
        return None;
    }
    let start = pos;
    let mut end = start;
    while end <= SEARCH && end < text.len() && (at(end).is_ascii_alphanumeric() || b"_-.:/,+=()".contains(&at(end))) {
        end += 1;
    }
    if end == start {
        return None;
    }
    // Backwards: a semicolon on the line, else inside #! ... !#.
    let mut p = start.min(text.len() - 1);
    let in_comment = loop {
        if text[p] == b';' {
            break true;
        }
        if text[p] == b'\n' || p == 0 {
            break matches!((find(0, b"#!"), find(0, b"!#")), (Some(b), Some(e)) if b < start && end <= e);
        }
        p -= 1;
    };
    in_comment.then(|| String::from_utf8_lossy(&text[start..end]).to_ascii_uppercase())
}
