//! Characters plugin.

use super::{Builder, Error, PURE, R, VARIADIC, int_arg};
use crate::object::Value;
use crate::prim;

fn ch(v: Value, who: &str, pos: usize) -> R<char> {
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
}
