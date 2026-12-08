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

/// Is the locale's character encoding UTF-8 (LC_ALL, LC_CTYPE, LANG)?
/// Guile's file ports use it: under another locale (C, POSIX) `write`
/// escapes non-ASCII characters and `display` substitutes `?`.
pub fn locale_utf8() -> bool {
    static U: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *U.get_or_init(|| {
        for k in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(v) = std::env::var(k) {
                if !v.is_empty() {
                    let v = v.to_ascii_lowercase();
                    return v.contains("utf-8") || v.contains("utf8");
                }
            }
        }
        false
    })
}

thread_local! {
    /// The port being printed to holds only ASCII (an fd port in a
    /// non-UTF-8 locale).
    static ASCII: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Print for a port that can or cannot hold non-ASCII characters.
pub fn to_string_for(v: Value, write: bool, ascii: bool) -> String {
    let old = ASCII.with(|a| a.replace(ascii));
    let s = to_string(v, write);
    ASCII.with(|a| a.set(old));
    s
}

fn ascii() -> bool {
    ASCII.with(|a| a.get())
}

fn write_string_char(c: char, out: &mut String) {
    let n = c as u32;
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\x07' => out.push_str("\\a"),
        '\x08' => out.push_str("\\b"),
        '\t' => out.push_str("\\t"),
        '\n' => out.push_str("\\n"),
        '\x0b' => out.push_str("\\v"),
        '\x0c' => out.push_str("\\f"),
        '\r' => out.push_str("\\r"),
        _ if n < 0x20 || (0x7f..0xa0).contains(&n) => out.push_str(&format!("\\x{:02x}", n)),
        _ if n > 0x7f && ascii() => {
            if n <= 0xff {
                out.push_str(&format!("\\x{:02x}", n))
            } else if n <= 0xffff {
                out.push_str(&format!("\\u{:04x}", n))
            } else {
                out.push_str(&format!("\\U{:06x}", n))
            }
        }
        c => out.push(c),
    }
}

pub fn print(v: Value, write: bool, out: &mut String) {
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
                None if (c as u32) < 0x20 => out.push_str(&format!("x{:x}", c as u32)),
                None if (0x7f..0xa0).contains(&(c as u32)) || ((c as u32) > 0x7f && ascii()) => {
                    out.push_str(&format!("{:o}", c as u32))
                }
                None => out.push(c),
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
    if t == T_PAIR || t == T_VECTOR {
        // Guile's ENTER_NESTED_DATA: an object already being printed is
        // a cycle, printed as #N# (print.c, print_circref).
        if REFS.with(|r| r.borrow().contains(&v)) {
            print_circref(v, out);
            return;
        }
        let top = REFS.with(|r| {
            let mut r = r.borrow_mut();
            r.push(v);
            r.len() - 1
        });
        if t == T_PAIR {
            print_list(v, write, out);
        } else {
            out.push_str("#(");
            for i in 0..o::len_of(v) {
                if i > 0 {
                    out.push(' ');
                }
                print(o::get(v, i), write, out);
            }
            out.push(')');
        }
        REFS.with(|r| r.borrow_mut().truncate(top));
        return;
    }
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
                                crate::runtime::chars::general_category(c).as_bytes()[0],
                                b'L' | b'M' | b'N' | b'P' | b'S'
                            ) =>
                        {
                            out.push(if ascii() && !c.is_ascii() { '?' } else { c })
                        }
                        _ => out.push_str(&format!("\\x{:x};", c as u32)),
                    }
                }
                out.push('|');
            } else if symbol_needs_braces(n, r7) {
                out.push_str("#{");
                for c in n.chars() {
                    if c == ' ' || subsequent_ok(c) {
                        out.push(if ascii() && !c.is_ascii() { '?' } else { c });
                    } else {
                        out.push_str(&format!("\\x{:x};", c as u32));
                    }
                }
                out.push_str("}#");
            } else if ascii() && !n.is_ascii() {
                out.extend(n.chars().map(|c| if c.is_ascii() { c } else { '?' }));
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
                for c in o::string_chars(v) {
                    write_string_char(c, out);
                }
                out.push('"');
            } else {
                out.extend(o::string_chars(v));
            }
        }
        T_VECTOR => {
            out.push_str("#(");
            for i in 0..o::len_of(v) {
                if i > 0 {
                    out.push(' ');
                }
                print(o::get(v, i), write, out);
            }
            out.push(')');
        }
        T_VARIABLE => out.push_str("#<variable>"),
        T_CLOSURE | T_PRIM => out.push_str("#<procedure>"),
        T_CONT => out.push_str("#<continuation>"),
        T_FLUID => out.push_str("#<fluid>"),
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

thread_local! {
    /// Pairs and vectors being printed (Guile's print state ref stack).
    static REFS: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `#N#` for a reference to `r`, an object on the ref stack (print.c).
fn print_circref(r: Value, out: &mut String) {
    REFS.with(|refs| {
        let refs = refs.borrow();
        let top = refs.len() as isize;
        let at = |i: isize| refs[i as usize];
        let mut i = top - 1;
        let mut me = top - 1;
        if o::is_pair(at(i)) {
            while i > 0 {
                if !o::is_pair(at(i - 1)) || o::get(at(i - 1), 1) != o::get(at(i), 1) {
                    break;
                }
                i -= 1;
            }
            me = i;
        }
        let mut i = top - 1;
        while i > 0 && at(i) != r {
            i -= 1;
        }
        out.push('#');
        out.push_str(&(i - me).to_string());
        out.push('#');
    })
}

/// Guile's scm_iprlist: the list `v` is on the ref stack already.
fn print_list(v: Value, write: bool, out: &mut String) {
    out.push('(');
    let floor = REFS.with(|r| r.borrow().len()) as isize - 2;
    // A cycle through the cdrs: then every tail is checked against the
    // whole stack, else only against the enclosing objects.
    let cyclic = {
        let mut hare = o::get(v, 1);
        let mut tortoise = v;
        let mut c = false;
        while o::is_pair(hare) {
            if hare == tortoise {
                c = true;
                break;
            }
            hare = o::get(hare, 1);
            if !o::is_pair(hare) {
                break;
            }
            hare = o::get(hare, 1);
            tortoise = o::get(tortoise, 1);
        }
        c
    };
    print(o::get(v, 0), write, out);
    let mut v = o::get(v, 1);
    let mut circ = false;
    while o::is_pair(v) {
        let seen = REFS.with(|r| {
            let r = r.borrow();
            let upto = if cyclic { r.len() as isize } else { floor + 1 };
            r[..upto.max(0) as usize].contains(&v)
        });
        if seen {
            circ = true;
            break;
        }
        REFS.with(|r| r.borrow_mut().push(v));
        out.push(' ');
        print(o::get(v, 0), write, out);
        v = o::get(v, 1);
    }
    if circ {
        out.push_str(" . ");
        print_circref(v, out);
    } else if v != NIL && v != ELISP_NIL {
        out.push_str(" . ");
        print(v, write, out);
    }
    out.push(')');
    REFS.with(|r| r.borrow_mut().truncate((floor + 2).max(0) as usize));
}

pub fn to_string(v: Value, write: bool) -> String {
    let mut s = String::new();
    print(v, write, &mut s);
    s
}

fn initial_ok(c: char) -> bool {
    matches!(
        crate::runtime::chars::general_category(c),
        "Lu" | "Ll" | "Lt" | "Lm" | "Lo" | "Mn" | "Nl" | "No" | "Pd" | "Pc" | "Po" | "Sc" | "Sm" | "Sk" | "So" | "Co"
    )
}

fn subsequent_ok(c: char) -> bool {
    initial_ok(c) || matches!(crate::runtime::chars::general_category(c), "Nd" | "Mc" | "Me")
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

/// The `r7rs-symbols` print option.
pub static R7RS_SYMBOLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
