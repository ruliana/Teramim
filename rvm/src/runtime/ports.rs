//! Ports plugin (libguile ports.c, fports.c, strports.c, ioext.c, the
//! output half of print.c).
//!
//! A port is a heap object with only `Value` fields (so the collector
//! needs nothing special and no finalizer): string ports keep their text
//! in Scheme strings, file ports a file descriptor. Standard output is
//! buffered in the thread's `Ctx` and flushed at exit, `force-output`, and
//! before anything is written to standard error.
//!
//! As in Guile 3.0.9, most port procedures belong to the `(ice-9 ports)`
//! module (`load-extension ... "scm_init_ice_9_ports"`); a few that
//! boot-9.scm needs early are also bound in the root module.

use super::{ALLOCATES, BLOCKS, Builder, Ctx, Error, PURE, R, VARIADIC, int_arg};
use crate::object::{self as o, EOF, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::{prim, printer};
use std::io::Write;
use std::sync::OnceLock;

static T_PORT: OnceLock<u16> = OnceLock::new();

const F_IN: i64 = 1;
const F_OUT: i64 = 2;
const F_CLOSED: i64 = 4;
const K_STRING: i64 = 0;
const K_FD: i64 = 1 << 4;
const K_VOID: i64 = 2 << 4;
const K_MASK: i64 = 3 << 4;

// Field indices.
const FLAGS: usize = 0;
const FD: usize = 1;
const BUF: usize = 2;
const POS: usize = 3;
const NAME: usize = 4;
const LINE: usize = 5;
const COL: usize = 6;
const ENC: usize = 7;
const PROPS: usize = 8;
const REVEALED: usize = 9;
const UNREAD: usize = 10;
const NFIELDS: usize = 11;

struct Fluids {
    input: &'static o::Root,
    output: &'static o::Root,
    error: &'static o::Root,
    warning: &'static o::Root,
    load: &'static o::Root,
}
static FLUIDS: OnceLock<Fluids> = OnceLock::new();

fn ty() -> u16 {
    *T_PORT.get().unwrap()
}

pub fn is_port(v: Value) -> bool {
    o::is(v, ty())
}

fn flags(p: Value) -> i64 {
    o::get(p, FLAGS).fix_val()
}

fn new_port(flags: i64, fd: i64, buf: Value, name: Value) -> Value {
    let p = o::alloc_object(ty(), NFIELDS, FALSE);
    o::init(p, FLAGS, Value::fix(flags));
    o::init(p, FD, Value::fix(fd));
    o::init(p, BUF, buf);
    o::init(p, POS, Value::fix(0));
    o::init(p, NAME, name);
    o::init(p, LINE, Value::fix(0));
    o::init(p, COL, Value::fix(0));
    o::init(p, ENC, o::intern("UTF-8"));
    o::init(p, PROPS, NIL);
    o::init(p, REVEALED, Value::fix(0));
    o::init(p, UNREAD, NIL);
    p
}

fn fluid_val(r: &o::Root) -> Value {
    o::get(r.get(), 0)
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

fn port_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_port(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "port", v)) }
}

/// Port argument, or the current output port.
fn out_port(a: &[Value], i: usize, who: &str) -> R<Value> {
    match a.get(i) {
        Some(&p) => {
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
    match a.get(i) {
        Some(&p) => {
            let p = port_arg(p, who, i + 1)?;
            if flags(p) & F_IN == 0 {
                return Err(Error::wrong_type(who, i + 1, "input port", p));
            }
            Ok(p)
        }
        None => Ok(current_input()),
    }
}

fn track(p: Value, s: &str) {
    let mut line = o::get(p, LINE).fix_val();
    let mut col = o::get(p, COL).fix_val();
    for c in s.chars() {
        match c {
            '\n' => {
                line += 1;
                col = 0;
            }
            '\t' => col = (col | 7) + 1,
            _ => col += 1,
        }
    }
    o::set(p, LINE, Value::fix(line));
    o::set(p, COL, Value::fix(col));
}

fn write_fd(fd: i64, s: &str) {
    use std::os::fd::FromRawFd;
    let mut f = unsafe { std::fs::File::from_raw_fd(fd as i32) };
    let _ = f.write_all(s.as_bytes());
    std::mem::forget(f);
}

/// Write `s` to output port `p`.
pub fn put_str(c: &mut Ctx, p: Value, s: &str) -> R<()> {
    let f = flags(p);
    if f & F_CLOSED != 0 {
        return Err(Error::misc(Some("put-string"), "port is closed: ~S", vec![p]));
    }
    match f & K_MASK {
        K_STRING => {
            let chunks = o::get(p, BUF);
            o::set(p, BUF, o::cons(o::string(s), chunks));
        }
        K_FD => {
            let fd = o::get(p, FD).fix_val();
            // A non-UTF-8 locale: Guile's port conversion strategy
            // substitutes `?` for what the encoding cannot hold.
            let sub;
            let s = if !printer::locale_utf8() && !s.is_ascii() {
                sub = s.chars().map(|c| if c.is_ascii() { c } else { '?' }).collect::<String>();
                sub.as_str()
            } else {
                s
            };
            if fd == 1 {
                c.out.push_str(s);
                if c.out.len() > 1 << 16 {
                    c.flush();
                }
            } else {
                c.flush();
                write_fd(fd, s);
            }
        }
        _ => {}
    }
    track(p, s);
    Ok(())
}

fn flush_port(c: &mut Ctx, p: Value) {
    if flags(p) & K_MASK == K_FD && o::get(p, FD).fix_val() == 1 {
        c.flush();
    }
}

/// Text of a string output port.
fn output_string(p: Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut l = o::get(p, BUF);
    while o::is_pair(l) {
        parts.push(o::string_to_rust(o::get(l, 0)));
        l = o::get(l, 1);
    }
    parts.reverse();
    parts.concat()
}

/// Input text of a port, as a Scheme string (file input is read whole on
/// first use).
fn input_text(p: Value) -> R<Value> {
    let f = flags(p);
    if f & K_MASK == K_FD && !o::is_string(o::get(p, BUF)) {
        use std::io::Read;
        use std::os::fd::FromRawFd;
        let fd = o::get(p, FD).fix_val();
        let mut fh = unsafe { std::fs::File::from_raw_fd(fd as i32) };
        let mut s = String::new();
        let _ = fh.read_to_string(&mut s);
        std::mem::forget(fh);
        o::set(p, BUF, o::string(&s));
    }
    let b = o::get(p, BUF);
    if o::is_string(b) { Ok(b) } else { Ok(o::string("")) }
}

fn read_char(p: Value, peek: bool) -> R<Value> {
    if flags(p) & F_CLOSED != 0 {
        return Err(Error::misc(Some("read-char"), "port is closed: ~S", vec![p]));
    }
    let u = o::get(p, UNREAD);
    if o::is_pair(u) {
        let c = o::get(u, 0);
        if !peek {
            o::set(p, UNREAD, o::get(u, 1));
            track(p, &c.char_val().to_string());
        }
        return Ok(c);
    }
    if flags(p) & K_MASK == K_VOID {
        return Ok(EOF);
    }
    let s = input_text(p)?;
    let i = o::get(p, POS).fix_val() as usize;
    if i >= o::string_len(s) {
        return Ok(EOF);
    }
    let c = o::string_ref(s, i);
    if !peek {
        o::set(p, POS, Value::fix(i as i64 + 1));
        track(p, &c.to_string());
    }
    Ok(Value::chr(c))
}

/// Does printing `v` need Scheme (a struct whose vtable has a printer)?
fn needs_scheme(v: Value, depth: u32) -> bool {
    if depth > 100_000 || !v.is_heap() {
        return false;
    }
    match o::type_of(v) {
        o::T_PAIR => {
            let mut v = v;
            let mut n = 0;
            while o::is_pair(v) {
                if needs_scheme(o::get(v, 0), depth + 1) {
                    return true;
                }
                v = o::get(v, 1);
                n += 1;
                if n > 1_000_000 {
                    return false;
                }
            }
            needs_scheme(v, depth + 1)
        }
        o::T_VECTOR => (0..o::len_of(v)).any(|i| needs_scheme(o::get(v, i), depth + 1)),
        o::T_STRUCT => {
            let vt = o::get(v, 0);
            o::is_struct(vt) && o::len_of(vt) > 4 && o::is_procedure(o::get(vt, 4))
        }
        _ => false,
    }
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
                    _ => {
                        let n = o::get(v, NAME);
                        if o::is_string(n) {
                            out.push_str(&o::string_to_rust(n));
                        } else {
                            out.push_str("file");
                        }
                    }
                }
                out.push('>');
            }),
            equal: None,
            finalize: None,
        })
    });
    let stdin = new_port(F_IN | K_FD, 0, FALSE, o::string("standard input"));
    let stdout = new_port(F_OUT | K_FD, 1, FALSE, o::string("standard output"));
    let stderr = new_port(F_OUT | K_FD, 2, FALSE, o::string("standard error"));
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
        let ascii = flags(p) & K_MASK == K_FD && !printer::locale_utf8();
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
        put_str(c, p, &a[0].char_val().to_string())?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "write-string", 1, 2, BLOCKS, |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("write-string", 1, "string", a[0]));
        }
        let p = out_port(a, 1, "write-string")?;
        put_str(c, p, &o::string_to_rust(a[0]))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "open-input-string", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("open-input-string", 1, "string", a[0]));
        }
        Ok(new_port(F_IN | K_STRING, -1, a[0], FALSE))
    });
    prim!(b, "open-output-string", 0, 0, ALLOCATES, |_c, a| Ok(new_port(F_OUT | K_STRING, -1, NIL, FALSE)));
    prim!(b, "get-output-string", 1, 1, ALLOCATES, |_c, a| {
        let p = port_arg(a[0], "get-output-string", 1)?;
        if flags(p) & K_MASK != K_STRING || flags(p) & F_OUT == 0 {
            return Err(Error::wrong_type("get-output-string", 1, "string output port", p));
        }
        Ok(o::string(&output_string(p)))
    });
    prim!(b, "%make-void-port", 1, 1, ALLOCATES, |_c, a| {
        let m = o::string_or_symbol(a[0]).unwrap_or_default();
        let mut f = K_VOID;
        if m.contains('r') {
            f |= F_IN;
        }
        if m.contains('w') || m.contains('a') {
            f |= F_OUT;
        }
        Ok(new_port(f, -1, FALSE, FALSE))
    });
    prim!(b, "%rvm-read-line", 1, 1, BLOCKS, |_c, a| {
        let p = in_port(a, 0, "%read-line")?;
        let mut line = String::new();
        loop {
            let c = read_char(p, false)?;
            if c == EOF {
                if line.is_empty() {
                    return Ok(o::cons(EOF, EOF));
                }
                return Ok(o::cons(o::string(&line), EOF));
            }
            let ch = c.char_val();
            if ch == '\n' {
                return Ok(o::cons(o::string(&line), c));
            }
            line.push(ch);
        }
    });
    // (%rvm-read-delimited! delims str gobble port start end)
    prim!(b, "%rvm-read-delimited!", 6, 6, BLOCKS, |_c, a| {
        let delims = o::string_chars(a[0]);
        let p = in_port(a, 3, "%read-delimited!")?;
        let (start, end) = (int_arg(a[4], "%read-delimited!", 5)?, int_arg(a[5], "%read-delimited!", 6)?);
        let mut j = start;
        while j < end {
            let c = read_char(p, false)?;
            if c == EOF {
                return Ok(o::cons(EOF, Value::fix(j - start)));
            }
            if delims.contains(&c.char_val()) {
                if a[2] == FALSE {
                    o::set(p, UNREAD, o::cons(c, o::get(p, UNREAD)));
                }
                return Ok(o::cons(c, Value::fix(j - start)));
            }
            o::string_set(a[1], j as usize, c.char_val());
            j += 1;
        }
        Ok(o::cons(FALSE, Value::fix(j - start)))
    });
    // (%rvm-read-string!/partial str port start end): what is available,
    // at least one character, #f at end of file.
    prim!(b, "%rvm-read-string!/partial", 4, 4, BLOCKS, |_c, a| {
        let p = in_port(a, 1, "read-string!/partial")?;
        let (start, end) = (int_arg(a[2], "read-string!/partial", 3)?, int_arg(a[3], "read-string!/partial", 4)?);
        let mut j = start;
        while j < end {
            let c = read_char(p, false)?;
            if c == EOF {
                return Ok(if j == start { FALSE } else { Value::fix(j - start) });
            }
            o::string_set(a[0], j as usize, c.char_val());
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
        let mut fl = K_FD;
        if mode.contains('r') || mode.contains('+') {
            fl |= F_IN;
        }
        if mode.contains('w') || mode.contains('a') || mode.contains('+') {
            fl |= F_OUT;
        }
        Ok(new_port(fl, fd, FALSE, a[2]))
    });
    prim!(b, "%rvm-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]))));
    prim!(b, "%rvm-flush-stdout", 0, 0, BLOCKS, |c, a| {
        c.flush();
        Ok(UNSPECIFIED)
    });

    // Both in the root module and in (ice-9 ports).
    for ext in [None, Some("scm_init_ice_9_ports")] {
        match ext {
            Some(e) => b.begin_extension(e),
            None => b.end_extension(),
        }
        prim!(b, "set-port-encoding!", 2, 2, 0, |_c, a| {
            let p = port_arg(a[0], "set-port-encoding!", 1)?;
            o::set(p, ENC, o::intern(&o::string_or_symbol(a[1]).unwrap_or_default()));
            Ok(UNSPECIFIED)
        });
        prim!(b, "eof-object?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == EOF)));
        prim!(b, "force-output", 0, 1, BLOCKS, |c, a| {
            let p = out_port(a, 0, "force-output")?;
            flush_port(c, p);
            Ok(UNSPECIFIED)
        });
        prim!(b, "close-port", 1, 1, 0, |c, a| {
            let p = port_arg(a[0], "close-port", 1)?;
            flush_port(c, p);
            let f = flags(p);
            if f & F_CLOSED != 0 {
                return Ok(FALSE);
            }
            if f & K_MASK == K_FD {
                let fd = o::get(p, FD).fix_val();
                if fd > 2 {
                    use std::os::fd::FromRawFd;
                    drop(unsafe { std::fs::File::from_raw_fd(fd as i32) });
                }
            }
            o::set(p, FLAGS, Value::fix(f | F_CLOSED));
            Ok(TRUE)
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
    prim!(b, "close-input-port", 1, 1, 0, |_c, a| {
        let p = port_arg(a[0], "close-input-port", 1)?;
        o::set(p, FLAGS, Value::fix(flags(p) | F_CLOSED));
        Ok(UNSPECIFIED)
    });
    prim!(b, "close-output-port", 1, 1, 0, |c, a| {
        let p = port_arg(a[0], "close-output-port", 1)?;
        flush_port(c, p);
        o::set(p, FLAGS, Value::fix(flags(p) | F_CLOSED));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%port-encoding", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-encoding", 1)?, ENC)));
    prim!(b, "%set-port-encoding!", 2, 2, 0, |_c, a| {
        let p = port_arg(a[0], "set-port-encoding!", 1)?;
        o::set(p, ENC, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "port-conversion-strategy", 1, 1, PURE, |_c, a| Ok(o::intern("substitute")));
    prim!(b, "set-port-conversion-strategy!", 2, 2, 0, |_c, a| Ok(UNSPECIFIED));
    prim!(b, "read-char", 0, 1, BLOCKS, |_c, a| read_char(in_port(a, 0, "read-char")?, false));
    prim!(b, "peek-char", 0, 1, BLOCKS, |_c, a| read_char(in_port(a, 0, "peek-char")?, true));
    prim!(b, "unread-char", 1, 2, 0, |_c, a| {
        let p = in_port(a, 1, "unread-char")?;
        o::set(p, UNREAD, o::cons(a[0], o::get(p, UNREAD)));
        let col = o::get(p, COL).fix_val();
        if col > 0 {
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
    prim!(b, "char-ready?", 0, 1, 0, |_c, a| Ok(TRUE));
    prim!(b, "setvbuf", 2, 3, 0, |_c, a| Ok(UNSPECIFIED));
    prim!(b, "drain-input", 1, 1, 0, |_c, a| Ok(o::string("")));
    prim!(b, "flush-all-ports", 0, 0, BLOCKS, |c, a| {
        c.flush();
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
        put_str(c, p, &a[1].char_val().to_string())?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "put-string", 2, 4, BLOCKS, |c, a| {
        let p = out_port(a, 0, "put-string")?;
        let s = o::string_chars(a[1]);
        let start = a.get(2).map(|v| v.fix_val() as usize).unwrap_or(0);
        let end = a.get(3).map(|v| v.fix_val() as usize).unwrap_or(s.len());
        let t: String = s[start.min(s.len())..end.min(s.len())].iter().collect();
        put_str(c, p, &t)?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "seek", 3, 3, 0, |_c, a| {
        let p = port_arg(a[0], "seek", 1)?;
        if flags(p) & K_MASK == K_STRING && flags(p) & F_IN != 0 {
            let off = int_arg(a[1], "seek", 2)?;
            o::set(p, POS, Value::fix(off));
            return Ok(Value::fix(off));
        }
        Ok(o::get(p, POS))
    });
    prim!(b, "port-read", 1, 1, 0, |_c, a| Err(Error::unsupported("port-read")));
    prim!(b, "port-write", 1, 1, 0, |_c, a| Err(Error::unsupported("port-write")));
    // Guile's port internals (buffers, encoders), used by the Scheme port
    // implementations (suspendable ports, R6RS ports). Our ports have no
    // byte buffers yet: these raise when called.
    fn internal(_c: &mut Ctx, _a: &[Value]) -> R<Value> {
        Err(Error::unsupported("Guile port internals (port buffers)"))
    }
    for name in [
        "port-read-buffer", "port-write-buffer", "port-auxiliary-write-buffer",
        "port-line-buffered?", "expand-port-read-buffer!",
        "port-clear-stream-start-for-bom-read", "port-clear-stream-start-for-bom-write",
        "specialize-port-encoding!", "port-decode-char", "port-encode-char",
        "port-encode-chars", "port-random-access?", "port-read-buffering", "port-poll",
        "port-read-wait-fd", "port-write-wait-fd",
    ] {
        b.add(name, 0, VARIADIC, 0, internal);
    }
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
    for ext in [None, Some("scm_init_ice_9_fports")] {
        match ext {
            Some(e) => b.begin_extension(e),
            None => b.end_extension(),
        }
        prim!(b, "open-file", 2, VARIADIC, BLOCKS, |_c, a| {
            let path = o::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type("open-file", 1, "string", a[0]))?;
            let mode = o::string_or_symbol(a[1]).unwrap_or_default();
            use std::os::fd::IntoRawFd;
            let mut opts = std::fs::OpenOptions::new();
            let (r, w) = (mode.contains('r') || mode.contains('+'), mode.contains('w') || mode.contains('a') || mode.contains('+'));
            opts.read(r).write(w);
            if mode.contains('w') {
                opts.create(true).truncate(true);
            }
            if mode.contains('a') {
                opts.create(true).append(true);
            }
            match opts.open(&path) {
                Ok(f) => {
                    let fd = f.into_raw_fd() as i64;
                    let mut fl = K_FD;
                    if r {
                        fl |= F_IN;
                    }
                    if w {
                        fl |= F_OUT;
                    }
                    Ok(new_port(fl, fd, FALSE, a[0]))
                }
                Err(e) => Err(Error::throw(
                    "system-error",
                    Some("open-file"),
                    "~A: ~S",
                    vec![o::string(&e.to_string()), a[0]],
                    Some(vec![Value::fix(e.raw_os_error().unwrap_or(0) as i64)]),
                )),
            }
        });
    }
    prim!(b, "file-port?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_port(a[0]) && flags(a[0]) & K_MASK == K_FD)));
    prim!(b, "port-revealed", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "port-revealed", 1)?, REVEALED)));
    prim!(b, "set-port-revealed!", 2, 2, 0, |_c, a| {
        o::set(port_arg(a[0], "set-port-revealed!", 1)?, REVEALED, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "adjust-port-revealed!", 2, 2, 0, |_c, a| Ok(UNSPECIFIED));
    b.end_extension();

    // --- ioext.c
    b.begin_extension("scm_init_ice_9_ioext");
    prim!(b, "ftell", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "ftell", 1)?, POS)));
    prim!(b, "fileno", 1, 1, PURE, |_c, a| Ok(o::get(port_arg(a[0], "fileno", 1)?, FD)));
    prim!(b, "isatty?", 1, 1, PURE, |_c, a| Ok(FALSE));
    prim!(b, "redirect-port", 2, 2, 0, |_c, a| Err(Error::unsupported("redirect-port")));
    prim!(b, "dup->fdes", 1, 2, 0, |_c, a| Err(Error::unsupported("dup->fdes")));
    prim!(b, "dup2", 2, 2, 0, |_c, a| Err(Error::unsupported("dup2")));
    prim!(b, "fdopen", 2, 2, 0, |_c, a| {
        let fd = int_arg(a[0], "fdopen", 1)?;
        let mode = o::string_or_symbol(a[1]).unwrap_or_default();
        let mut fl = K_FD;
        if mode.contains('r') || mode.contains('+') {
            fl |= F_IN;
        }
        if mode.contains('w') || mode.contains('a') || mode.contains('+') {
            fl |= F_OUT;
        }
        Ok(new_port(fl, fd, FALSE, FALSE))
    });
    prim!(b, "primitive-move->fdes", 2, 2, 0, |_c, a| Err(Error::unsupported("primitive-move->fdes")));
    prim!(b, "fdes->ports", 1, 1, 0, |_c, a| Ok(NIL));
    b.end_extension();
}
