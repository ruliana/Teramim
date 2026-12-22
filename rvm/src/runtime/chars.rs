//! Characters plugin.

use super::{Builder, Error, PURE, R, VARIADIC, unicode};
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
    let get = |i: usize| -> R<char> {
        let c = ch(a[i], who, i + 1)?;
        Ok(if ci { unicode::fold(c) } else { c })
    };
    // libguile checks the arguments pair by pair, also after the answer
    // is known: one argument alone is not looked at.
    if a.len() == 1 {
        return Ok(Value::bool(true));
    }
    let mut all = true;
    let mut prev = get(0)?;
    for i in 1..a.len() {
        let c = get(i)?;
        all &= ok(prev, c);
        prev = c;
    }
    Ok(Value::bool(all))
}

pub fn register(b: &mut Builder) {
    prim!(b, "char?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0].is_char())));
    prim!(b, "char->integer", 1, 1, PURE, |_c, a| Ok(Value::fix(ch(a[0], "char->integer", 1)? as i64)));
    prim!(b, "integer->char", 1, 1, PURE, |_c, a| {
        let i = super::in_range(a[0], -1i64, 0x10ffff)?;
        u32::try_from(i).ok().and_then(char::from_u32)
            .map(Value::chr)
            .ok_or_else(|| Error::value_out_of_range("integer->char", a[0]))
    });
    prim!(b, "char-upcase", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-upcase", 1)?;
        Ok(Value::chr(unicode::upcase(c)))
    });
    prim!(b, "char-downcase", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-downcase", 1)?;
        Ok(Value::chr(unicode::downcase(c)))
    });
    prim!(b, "char-alphabetic?", 1, 1, PURE, |_c, a| Ok(Value::bool(super::charsets::is_alphabetic(ch(a[0], "char-alphabetic?", 1)?))));
    prim!(b, "char-numeric?", 1, 1, PURE, |_c, a| Ok(Value::bool(super::charsets::is_numeric(ch(a[0], "char-numeric?", 1)?))));
    prim!(b, "char-whitespace?", 1, 1, PURE, |_c, a| Ok(Value::bool(super::charsets::is_whitespace(ch(a[0], "char-whitespace?", 1)?))));
    prim!(b, "char-upper-case?", 1, 1, PURE, |_c, a| Ok(Value::bool(super::charsets::is_upper(ch(a[0], "char-upper-case?", 1)?))));
    prim!(b, "char-lower-case?", 1, 1, PURE, |_c, a| Ok(Value::bool(super::charsets::is_lower(ch(a[0], "char-lower-case?", 1)?))));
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
        Ok(Value::chr(unicode::titlecase(c)))
    });
    prim!(b, "char-is-both?", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-is-both?", 1)?;
        // "Both" cases exist for it: it is a cased letter.
        Ok(Value::bool(super::charsets::is_upper(c) || super::charsets::is_lower(c)))
    });
    prim!(b, "char-general-category", 1, 1, PURE, |_c, a| {
        let c = ch(a[0], "char-general-category", 1)?;
        Ok(crate::object::intern(unicode::general_category(c)))
    });
    // libguile unicode.c, the C half of (ice-9 unicode).
    b.begin_extension("scm_init_unicode");
    prim!(b, "char->formal-name", 1, 1, crate::runtime::ALLOCATES, |_c, a| {
        let c = ch(a[0], "char->formal-name", 1)?;
        Ok(unicode::char_name(c).map_or(crate::object::FALSE, |n| crate::object::string(&n)))
    });
    prim!(b, "formal-name->char", 1, 1, PURE, |_c, a| {
        let n = super::system::str_arg(a[0], "formal-name->char", 1)?;
        Ok(unicode::name_char(&n).map_or(crate::object::FALSE, Value::chr))
    });
    b.end_extension();
}
