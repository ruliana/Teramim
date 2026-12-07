//! Characters plugin.

use super::{Builder, Error, PURE, R, VARIADIC, int_arg};
use crate::object::Value;
use crate::prim;

pub(crate) fn ch(v: Value, who: &str, pos: usize) -> R<char> {
    if v.is_char() {
        Ok(v.char_val())
    } else {
        Err(Error::wrong_type(who, pos, "character", v))
    }
}

fn chain(a: &[Value], who: &str, ci: bool, ok: fn(char, char) -> bool) -> R<Value> {
    let mut cs = Vec::new();
    for (i, &c) in a.iter().enumerate() {
        let c = ch(c, who, i + 1)?;
        cs.push(if ci { c.to_lowercase().next().unwrap_or(c) } else { c });
    }
    Ok(Value::bool(cs.windows(2).all(|w| ok(w[0], w[1]))))
}

pub fn register(b: &mut Builder) {
    prim!(b, "char?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0].is_char())));
    prim!(b, "char->integer", 1, 1, PURE, |_c, a| Ok(Value::fix(ch(a[0], "char->integer", 1)? as i64)));
    prim!(b, "integer->char", 1, 1, PURE, |_c, a| {
        let i = int_arg(a[0], "integer->char", 1)?;
        char::from_u32(i as u32)
            .map(Value::chr)
            .ok_or_else(|| Error::out_of_range("integer->char", 1, a[0]))
    });
    prim!(b, "char-upcase", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-upcase", 1)?;
        Ok(Value::chr(c.to_uppercase().next().unwrap_or(c)))
    });
    prim!(b, "char-downcase", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-downcase", 1)?;
        Ok(Value::chr(c.to_lowercase().next().unwrap_or(c)))
    });
    prim!(b, "char-alphabetic?", 1, 1, PURE, |_c, a| Ok(Value::bool(ch(a[0], "char-alphabetic?", 1)?.is_alphabetic())));
    prim!(b, "char-numeric?", 1, 1, PURE, |_c, a| Ok(Value::bool(ch(a[0], "char-numeric?", 1)?.is_numeric())));
    prim!(b, "char-whitespace?", 1, 1, PURE, |_c, a| Ok(Value::bool(ch(a[0], "char-whitespace?", 1)?.is_whitespace())));
    prim!(b, "char-upper-case?", 1, 1, PURE, |_c, a| Ok(Value::bool(ch(a[0], "char-upper-case?", 1)?.is_uppercase())));
    prim!(b, "char-lower-case?", 1, 1, PURE, |_c, a| Ok(Value::bool(ch(a[0], "char-lower-case?", 1)?.is_lowercase())));
    prim!(b, "char=?", 1, VARIADIC, PURE, |_c, a| chain(a, "char=?", false, |x, y| x == y));
    prim!(b, "char<?", 1, VARIADIC, PURE, |_c, a| chain(a, "char<?", false, |x, y| x < y));
    prim!(b, "char>?", 1, VARIADIC, PURE, |_c, a| chain(a, "char>?", false, |x, y| x > y));
    prim!(b, "char<=?", 1, VARIADIC, PURE, |_c, a| chain(a, "char<=?", false, |x, y| x <= y));
    prim!(b, "char>=?", 1, VARIADIC, PURE, |_c, a| chain(a, "char>=?", false, |x, y| x >= y));
    prim!(b, "char-ci=?", 1, VARIADIC, PURE, |_c, a| chain(a, "char-ci=?", true, |x, y| x == y));
    prim!(b, "char-ci<?", 1, VARIADIC, PURE, |_c, a| chain(a, "char-ci<?", true, |x, y| x < y));
    prim!(b, "char-ci>?", 1, VARIADIC, PURE, |_c, a| chain(a, "char-ci>?", true, |x, y| x > y));
    prim!(b, "char-ci<=?", 1, VARIADIC, PURE, |_c, a| chain(a, "char-ci<=?", true, |x, y| x <= y));
    prim!(b, "char-ci>=?", 1, VARIADIC, PURE, |_c, a| chain(a, "char-ci>=?", true, |x, y| x >= y));
    prim!(b, "char-titlecase", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-titlecase", 1)?;
        let mut u = c.to_uppercase();
        Ok(Value::chr(if u.len() == 1 { u.next().unwrap() } else { c }))
    });
    prim!(b, "char-is-both?", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-is-both?", 1)?;
        Ok(Value::bool(c.is_uppercase() && c.is_lowercase()))
    });
    prim!(b, "char-general-category", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-general-category", 1)?;
        Ok(crate::object::intern(general_category(c)))
    });
}

/// Approximate Unicode general category from the properties the Rust
/// standard library exposes (exact for ASCII and Latin-1).
pub fn general_category(c: char) -> &'static str {
    if c.is_uppercase() {
        "Lu"
    } else if c.is_lowercase() {
        "Ll"
    } else if c.is_alphabetic() {
        "Lo"
    } else if c.is_ascii_digit() || (c.is_numeric() && c.to_digit(10).is_some()) {
        "Nd"
    } else if c.is_numeric() {
        "No"
    } else if c == '\u{2028}' {
        "Zl"
    } else if c == '\u{2029}' {
        "Zp"
    } else if c.is_whitespace() && !c.is_control() {
        "Zs"
    } else if c.is_control() {
        "Cc"
    } else {
        match c {
            '(' | '[' | '{' => "Ps",
            ')' | ']' | '}' => "Pe",
            '-' => "Pd",
            '_' => "Pc",
            '+' | '<' | '=' | '>' | '|' | '~' | '\u{ac}' | '\u{b1}' | '\u{d7}' | '\u{f7}' => "Sm",
            '$' | '\u{a2}'..='\u{a5}' => "Sc",
            '^' | '`' | '\u{a8}' | '\u{af}' | '\u{b4}' | '\u{b8}' => "Sk",
            '\u{a6}' | '\u{a9}' | '\u{ae}' | '\u{b0}' => "So",
            '\u{ab}' => "Pi",
            '\u{bb}' => "Pf",
            '\u{ad}' => "Cf",
            c if (c as u32) < 0x80 || ('\u{a1}'..='\u{bf}').contains(&c) => "Po",
            c if ('\u{e000}'..='\u{f8ff}').contains(&c) => "Co",
            _ => "So",
        }
    }
}
