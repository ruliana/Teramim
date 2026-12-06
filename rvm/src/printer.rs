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
    let sci = format!("{:e}", f); // e.g. "-1.2345e11"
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
        let s = format!("{}", f);
        if s.contains('.') {
            s
        } else {
            format!("{}.0", s)
        }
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
        _ => return None,
    })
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
    match o::type_of(v) {
        T_PAIR => print_list(v, write, out),
        T_FLONUM => out.push_str(&format_flonum(o::flonum_val(v))),
        T_SYMBOL => out.push_str(o::symbol_name(v).unwrap_or("")),
        T_KEYWORD => {
            out.push_str("#:");
            print(o::get(v, 0), write, out)
        }
        T_STRING => {
            if write {
                out.push('"');
                for c in o::string_chars(v) {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        '\r' => out.push_str("\\r"),
                        c => out.push(c),
                    }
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

fn print_list(v: Value, write: bool, out: &mut String) {
    out.push('(');
    let mut v = v;
    let mut first = true;
    loop {
        if o::is_pair(v) {
            if !first {
                out.push(' ');
            }
            first = false;
            print(o::get(v, 0), write, out);
            v = o::get(v, 1);
        } else {
            if v != NIL {
                out.push_str(" . ");
                print(v, write, out);
            }
            break;
        }
    }
    out.push(')');
}

pub fn to_string(v: Value, write: bool) -> String {
    let mut s = String::new();
    print(v, write, &mut s);
    s
}
