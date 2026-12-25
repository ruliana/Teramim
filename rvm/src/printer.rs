//! `display` / `write` output matching stock Guile for the supported types.

use crate::object::{self as o, *};

pub fn format_flonum(f: f64) -> String {
    if f.is_nan() {
        return "+nan.0".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "+inf.0".into()
        } else {
            "-inf.0".into()
        };
    }
    // Shortest round-trip digits and decimal exponent.
    let mut sci = format!("{:e}", f); // e.g. "-1.2345e11"
    // Among equally short digit strings, Guile (like David Gay's dtoa)
    // takes the correctly rounded one (ties to even); Rust's shortest
    // form may take the other. Prefer correct rounding when it round-trips.
    {
        let n = sci.split_once('e').unwrap().0.chars().filter(|c| c.is_ascii_digit()).count();
        let exact = format!("{:.*e}", n.saturating_sub(1), f);
        if exact != sci && exact.parse::<f64>() == Ok(f) {
            sci = exact;
        }
    }
    let (m, e) = sci.split_once('e').unwrap();
    let exp: i32 = e.parse().unwrap();
    let ndigits = m.chars().filter(|c| c.is_ascii_digit()).count() as i32;
    // Guile's choice of notation, matched empirically against Guile 3.0.9.
    let use_sci = f != 0.0 && (exp <= -4 || (exp >= 7 && exp + 1 - ndigits >= 4));
    if use_sci {
        let m = if m.contains('.') {
            m.to_string()
        } else {
            format!("{}.0", m)
        };
        format!("{}e{}", m, exp)
    } else {
        // Positional from the chosen digits.
        let neg = m.starts_with('-');
        let digits: String = m.chars().filter(|c| c.is_ascii_digit()).collect();
        let point = exp + 1; // digits before the decimal point
        let mut out = String::new();
        if neg {
            out.push('-');
        }
        if point <= 0 {
            out.push_str("0.");
            for _ in 0..(-point) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if point as usize >= digits.len() {
            out.push_str(&digits);
            for _ in 0..(point as usize - digits.len()) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            out.push_str(&digits[..point as usize]);
            out.push('.');
            out.push_str(&digits[point as usize..]);
        }
        out
    }
}

fn char_name(c: char) -> Option<&'static str> {
    Some(match c {
        ' ' => "space",
        '\n' => "newline",
        '\t' => "tab",
        '\r' => "return",
        '\0' => "nul",
        '\x07' => "alarm",
        '\x08' => "backspace",
        '\x7f' => "delete",
        '\x1b' => "esc",
        '\x0c' => "page",
        '\x0b' => "vtab",
        c if (c as u32) < 0x20 => [
            "nul", "soh", "stx", "etx", "eot", "enq", "ack", "alarm", "backspace", "tab", "newline", "vtab", "page",
            "return", "so", "si", "dle", "dc1", "dc2", "dc3", "dc4", "nak", "syn", "etb", "can", "em", "sub", "esc",
            "fs", "gs", "rs", "us",
        ][c as usize],
        _ => return None,
    })
}

thread_local! {
    /// The port being printed to (raw bits, 0 for none): a character its
    /// encoding lacks is written as an escape (print.c).
    static PORT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The text of `v` for `port`.
pub fn to_string_for(v: Value, write: bool, port: Value) -> String {
    let old = PORT.with(|a| a.replace(port.0));
    let s = to_string(v, write);
    PORT.with(|a| a.set(old));
    s
}

/// The port being printed to cannot hold `c`.
fn cannot_put(c: char) -> bool {
    let p = PORT.with(|a| a.get());
    p != 0 && !crate::runtime::ports::can_put_char(Value(p), c)
}

/// print.c: a character is written as itself when it is a letter, mark,
/// number, punctuation or symbol that the port's encoding has.
fn graphic(c: char) -> bool {
    matches!(crate::runtime::unicode::general_category(c).as_bytes()[0], b'L' | b'M' | b'N' | b'P' | b'S')
        && ((c as u32) <= 0x7f || !cannot_put(c))
}

/// print.c, write_character_escaped: `c` in the syntax of a string.
pub fn string_escape(c: char, out: &mut String) {
    use std::fmt::Write;
    let n = c as u32;
    let _ = match n {
        7..=13 if n != 10 => write!(out, "\\{}", b"abtnvfr"[(n - 7) as usize] as char),
        _ if R6RS_ESCAPES.load(std::sync::atomic::Ordering::Relaxed) => write!(out, "\\x{:x};", n),
        _ if n <= 0xff => write!(out, "\\x{:02x}", n),
        _ if n <= 0xffff => write!(out, "\\u{:04x}", n),
        _ => write!(out, "\\U{:06x}", n),
    };
}

fn write_string_char(c: char, out: &mut String) {
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        _ if c == ' ' || graphic(c) => out.push(c),
        _ => string_escape(c, out),
    }
}

/// The rest of a pair or vector whose beginning is printed.
enum Rest {
    /// `cell`'s car is printed. The list's first pair is at `at` in `Refs`.
    List { cell: Value, at: usize, cyclic: bool },
    Vector { v: Value, next: usize, at: usize },
    /// The object after a dot is printed.
    Dotted { at: usize },
}

/// Print `v`, with a stack of our own: data may be nested deeper than any
/// native stack. A pair or vector inside itself prints as `#N#` (print.c,
/// ENTER_NESTED_DATA and scm_iprlist).
pub fn print(v: Value, write: bool, out: &mut String) {
    let mut open: Vec<Rest> = Vec::new();
    let mut v = v;
    loop {
        if !is_nested(v) {
            print_leaf(v, write, out);
        } else if let Err(at) = refs(|r| r.enter(v)) {
            print_circref(at, out);
        } else {
            let at = refs(|r| r.stack.len()) - 1;
            if o::is_pair(v) {
                out.push('(');
                open.push(Rest::List { cell: v, at, cyclic: cyclic(v) });
                v = o::get(v, 0);
                continue;
            }
            out.push_str("#(");
            open.push(Rest::Vector { v, next: 0, at });
        }
        // The next object to print, of the innermost pair or vector that has one.
        loop {
            let Some(rest) = open.last_mut() else { return };
            let at = match rest {
                Rest::List { cell, at, cyclic } => {
                    let tail = o::get(*cell, 1);
                    if o::is_pair(tail) {
                        // Without a cycle through the cdrs only an enclosing
                        // object can come again.
                        match refs(|r| r.place(tail)).filter(|p| *cyclic || p < at) {
                            None => {
                                refs(|r| r.push(tail));
                                out.push(' ');
                                *cell = tail;
                                v = o::get(tail, 0);
                                break;
                            }
                            Some(p) => {
                                out.push_str(" . ");
                                print_circref(p, out);
                                *at
                            }
                        }
                    } else if tail != NIL && tail != ELISP_NIL {
                        out.push_str(" . ");
                        v = tail;
                        *rest = Rest::Dotted { at: *at };
                        break;
                    } else {
                        *at
                    }
                }
                Rest::Vector { v: vector, next, .. } if *next < o::len_of(*vector) => {
                    if *next > 0 {
                        out.push(' ');
                    }
                    v = o::get(*vector, *next);
                    *next += 1;
                    break;
                }
                Rest::Vector { at, .. } | Rest::Dotted { at } => *at,
            };
            out.push(')');
            refs(|r| r.leave(at));
            open.pop();
        }
    }
}

fn is_nested(v: Value) -> bool {
    v.is_heap() && matches!(o::type_of(v), T_PAIR | T_VECTOR)
}

/// Does the list `v` come back to itself through the cdrs?
fn cyclic(v: Value) -> bool {
    let (mut hare, mut tortoise) = (o::get(v, 1), v);
    while o::is_pair(hare) {
        if hare == tortoise {
            return true;
        }
        hare = o::get(hare, 1);
        if !o::is_pair(hare) {
            break;
        }
        hare = o::get(hare, 1);
        tortoise = o::get(tortoise, 1);
    }
    false
}

fn print_leaf(v: Value, write: bool, out: &mut String) {
    if v.is_fix() {
        out.push_str(&v.fix_val().to_string());
        return;
    }
    if v.is_char() {
        let c = v.char_val();
        if write {
            out.push_str("#\\");
            match char_name(c) {
                Some(n) => out.push_str(n),
                None if graphic(c) => {
                    // print.c: a combining character is shown on a dotted circle.
                    if crate::runtime::unicode::is_combining(c) && !cannot_put('\u{25cc}') {
                        out.push('\u{25cc}');
                    }
                    out.push(c)
                }
                None if R6RS_ESCAPES.load(std::sync::atomic::Ordering::Relaxed) => out.push_str(&format!("x{:x}", c as u32)),
                None => out.push_str(&format!("{:o}", c as u32)),
            }
        } else {
            out.push(c);
        }
        return;
    }
    if v.is_imm_flonum() {
        out.push_str(&format_flonum(v.imm_flonum_val()));
        return;
    }
    if !v.is_heap() {
        out.push_str(match v {
            FALSE => "#f",
            TRUE => "#t",
            NIL => "()",
            UNSPECIFIED => "#<unspecified>",
            EOF => "#<eof>",
            UNDEFINED => "#<undefined>",
            ELISP_NIL => "#nil",
            _ => "#<unknown-immediate>",
        });
        return;
    }
    let t = o::type_of(v);
    match t {
        T_FLONUM => out.push_str(&format_flonum(o::flonum_val(v))),
        T_SYMBOL => {
            let n = o::symbol_name(v).unwrap_or("");
            let r7 = R7RS_SYMBOLS.load(std::sync::atomic::Ordering::Relaxed);
            if r7 && symbol_needs_braces(n, true) {
                out.push('|');
                for c in n.chars() {
                    match c {
                        '\u{7}' => out.push_str("\\a"),
                        '\u{8}' => out.push_str("\\b"),
                        '\t' => out.push_str("\\t"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '|' => out.push_str("\\|"),
                        '\\' => out.push_str("\\x5c;"),
                        _ if c == ' '
                            || matches!(
                                crate::runtime::unicode::general_category(c).as_bytes()[0],
                                b'L' | b'M' | b'N' | b'P' | b'S'
                            ) =>
                        {
                            out.push(c)
                        }
                        _ => out.push_str(&format!("\\x{:x};", c as u32)),
                    }
                }
                out.push('|');
            } else if symbol_needs_braces(n, r7) {
                out.push_str("#{");
                for c in n.chars() {
                    // Space separators (Zs) print as themselves.
                    if subsequent_ok(c) || crate::runtime::unicode::general_category(c) == "Zs" {
                        out.push(c);
                    } else {
                        out.push_str(&format!("\\x{:x};", c as u32));
                    }
                }
                out.push_str("}#");
            } else {
                out.push_str(n)
            }
        }
        T_KEYWORD => {
            out.push_str("#:");
            print(o::get(v, 0), write, out)
        }
        T_STRING => {
            if write {
                out.push('"');
                o::string_for_each(v, |c| write_string_char(c, out));
                out.push('"');
            } else {
                o::with_utf8(v, |b| out.push_str(&String::from_utf8_lossy(b)));
            }
        }
        T_VARIABLE => {
            out.push_str(&format!("#<variable {:x} value: ", v.0));
            print(o::get(v, 0), true, out);
            out.push('>');
        }
        T_CLOSURE | T_PRIM => print_procedure(v, out),
        T_CONT => out.push_str(&format!("#<continuation {} @ {:x}>", o::get_raw(v, 1), v.0)),
        T_FLUID => out.push_str("#<fluid>"),
        T_STRUCT if later(v, out) => {}
        t if t != T_STRUCT && crate::runtime::ports::port_printer(v) != FALSE && later(v, out) => {}
        T_STRUCT => {
            let vt = o::get(v, 0);
            if o::is_symbol(vt) {
                out.push_str("#<");
                out.push_str(o::symbol_name(vt).unwrap_or("struct"));
                out.push('>');
            } else {
                out.push_str("#<struct>");
            }
        }
        t => match o::desc(t) {
            Some(d) => match d.print {
                Some(p) => p(v, write, out),
                None => {
                    out.push_str("#<");
                    out.push_str(d.name);
                    out.push('>');
                }
            },
            None => out.push_str("#<unknown>"),
        },
    }
}

/// Pairs and vectors being printed (Guile's print state ref stack), each
/// with its place there: looking for one takes the same time in a list of
/// a million pairs.
#[derive(Default)]
struct Refs {
    stack: Vec<Value>,
    places: rustc_hash::FxHashMap<u64, usize>,
}

impl Refs {
    fn place(&self, v: Value) -> Option<usize> {
        self.places.get(&v.0).copied()
    }
    fn push(&mut self, v: Value) {
        self.places.insert(v.0, self.stack.len());
        self.stack.push(v);
    }
    /// The place of `v` if it is being printed already.
    fn enter(&mut self, v: Value) -> Result<(), usize> {
        match self.place(v) {
            Some(at) => Err(at),
            None => {
                self.push(v);
                Ok(())
            }
        }
    }
    fn leave(&mut self, at: usize) {
        if at == 0 && self.stack.len() > 1000 {
            *self = Refs::default(); // give the memory back
        }
        for v in self.stack.drain(at.min(self.stack.len())..) {
            self.places.remove(&v.0);
        }
    }
}

thread_local! {
    static REFS: std::cell::RefCell<Refs> = std::cell::RefCell::new(Refs::default());
    /// Where in the text the objects go that Scheme prints, for `print_parts`.
    static LATER: std::cell::RefCell<Option<Vec<(usize, Value)>>> = const { std::cell::RefCell::new(None) };
}

fn refs<T>(f: impl FnOnce(&mut Refs) -> T) -> T {
    REFS.with(|r| f(&mut r.borrow_mut()))
}

/// Leave `v` to Scheme, if the caller can.
fn later(v: Value, out: &str) -> bool {
    LATER.with(|l| l.borrow_mut().as_mut().map(|l| l.push((out.len(), v))).is_some())
}

/// The text of `v`, and what is to be printed by Scheme (a struct, a
/// Scheme port), each with its place in the text.
pub fn print_parts(v: Value, write: bool, port: Value) -> (String, Vec<(usize, Value)>) {
    let old = PORT.with(|a| a.replace(port.0));
    LATER.with(|l| *l.borrow_mut() = Some(Vec::new()));
    let mut out = String::new();
    print(v, write, &mut out);
    PORT.with(|a| a.set(old));
    (out, LATER.with(|l| l.take()).unwrap_or_default())
}

/// `#N#` for a reference to the object at `at` (print.c).
fn print_circref(at: usize, out: &mut String) {
    refs(|r| {
        let mut me = r.stack.len() - 1;
        if o::is_pair(r.stack[me]) {
            while me > 0 && o::is_pair(r.stack[me - 1]) && o::get(r.stack[me - 1], 1) == o::get(r.stack[me], 1) {
                me -= 1;
            }
        }
        out.push_str(&format!("#{}#", at as isize - me as isize));
    })
}

pub fn to_string(v: Value, write: bool) -> String {
    let later = LATER.with(|l| l.take());
    let mut s = String::new();
    print(v, write, &mut s);
    LATER.with(|l| *l.borrow_mut() = later);
    s
}

fn initial_ok(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_graphic() && !c.is_ascii_digit() && !"()[]{}".contains(c);
    }
    matches!(
        crate::runtime::unicode::general_category(c),
        "Lu" | "Ll" | "Lt" | "Lm" | "Lo" | "Mn" | "Nl" | "No" | "Pd" | "Pc" | "Po" | "Sc" | "Sm" | "Sk" | "So" | "Co"
    )
}

fn subsequent_ok(c: char) -> bool {
    initial_ok(c) || c.is_ascii_digit() || matches!(crate::runtime::unicode::general_category(c), "Nd" | "Mc" | "Me")
}

/// Guile's `symbol_has_extended_read_syntax` (print.c), with the default
/// keyword style (keyword-looking symbols print bare).
fn symbol_needs_braces(n: &str, r7: bool) -> bool {
    let Some(c) = n.chars().next() else { return true };
    match c {
        '\'' | '`' | ',' | '"' | ';' | '#' => return true,
        '|' | '\\' if r7 => return true,
        ':' => return false,
        '.' if n.len() == 1 => return true,
        '.' | '+' | '-' | '0'..='9' => {
            if crate::runtime::numbers::parse(n, 10).is_some() {
                return true;
            }
        }
        _ => {}
    }
    if !initial_ok(c) {
        return true;
    }
    if n.ends_with(':') {
        return false;
    }
    n.chars().skip(1).any(|c| !subsequent_ok(c) || c == '"' || c == ';' || c == '#' || (r7 && (c == '|' || c == '\\')))
}

/// The read option `r6rs-hex-escapes`, which the printer follows too.
pub static R6RS_ESCAPES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The `bytestrings` print option (SRFI 207).
pub static BYTESTRINGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The `r7rs-symbols` print option.
pub static R7RS_SYMBOLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A procedure as Guile's `print-program` writes it: its name, or its
/// address and where it was written, then the lambda list of each
/// clause. A primitive's parameters have no names: `_`.
fn print_procedure(v: Value, out: &mut String) {
    use crate::code::debug::Dbg;
    out.push_str("#<procedure ");
    let name = crate::runtime::system::procedure_name(v);
    let dbg = match o::is(v, T_CLOSURE) {
        true => Dbg::decode(&crate::code::full(o::closure_code(v)).dbg),
        false => Dbg::default(),
    };
    if name != o::FALSE {
        print(name, false, out);
    } else {
        out.push_str(&format!("{:x}", v.0));
        if let Some(&(_, file, line, col)) = dbg.srcs.first() {
            let file = dbg.strs.get(file as usize).filter(|f| !f.is_empty()).map_or("<unknown port>", |f| f);
            out.push_str(&format!(" at {}:{}:{}", file, line + 1, col));
        }
    }
    let mut lists: Vec<String> = Vec::new();
    let sym = |i: u32, out: &mut String| print(o::intern(dbg.strs.get(i as usize).map_or("_", |s| s)), true, out);
    for a in &dbg.arities {
        let mut items: Vec<String> = Vec::new();
        let mut item = |f: &dyn Fn(&mut String)| {
            let mut s = String::new();
            f(&mut s);
            items.push(s);
        };
        for &n in &a.req {
            item(&|s| sym(n, s));
        }
        if !a.opt.is_empty() {
            item(&|s| s.push_str("#:optional"));
        }
        for &n in &a.opt {
            item(&|s| sym(n, s));
        }
        if !a.kws.is_empty() {
            item(&|s| s.push_str("#:key"));
        }
        for &(k, _) in &a.kws {
            item(&|s| sym(k, s));
        }
        let mut l = String::new();
        match (items.is_empty(), a.rest) {
            (true, Some(r)) => sym(r, &mut l),
            (_, rest) => {
                l.push('(');
                l.push_str(&items.join(" "));
                if let Some(r) = rest {
                    l.push_str(" . ");
                    sym(r, &mut l);
                }
                l.push(')');
            }
        }
        lists.push(l);
    }
    if o::is(v, T_PRIM) {
        if let Some((req, opt, rest)) = crate::runtime::system::minimum_arity(v) {
            let mut items = vec!["_"; req];
            if opt > 0 {
                items.push("#:optional");
                items.extend(vec!["_"; opt]);
            }
            lists.push(match (items.is_empty(), rest) {
                (true, true) => "_".into(),
                (_, true) => format!("({} . _)", items.join(" ")),
                (_, false) => format!("({})", items.join(" ")),
            });
        }
    }
    if !lists.is_empty() {
        out.push(' ');
        out.push_str(&lists.join(" | "));
    }
    out.push('>');
}
