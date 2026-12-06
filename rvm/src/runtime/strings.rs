//! Strings plugin. The string layout is in `object` because literals and
//! error messages need it; every string operation is here.

use super::{ALLOCATES, Builder, Error, PURE, R, VARIADIC, index_arg, int_arg, proper_list};
use crate::object::{self as o, FALSE, TRUE, Value};
use crate::prim;

pub fn str_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if o::is_string(v) {
        Ok(v)
    } else {
        Err(Error::wrong_type(who, pos, "string", v))
    }
}

pub fn chars(v: Value, who: &str, pos: usize) -> R<Vec<char>> {
    Ok(o::string_chars(str_arg(v, who, pos)?))
}

fn char_arg(v: Value, who: &str, pos: usize) -> R<char> {
    if v.is_char() {
        Ok(v.char_val())
    } else {
        Err(Error::wrong_type(who, pos, "character", v))
    }
}

fn compare_strings(a: &[Value], who: &str, ci: bool, ok: fn(std::cmp::Ordering) -> bool) -> R<Value> {
    let mut prev: Option<Vec<char>> = None;
    for (i, &s) in a.iter().enumerate() {
        let mut cs = chars(s, who, i + 1)?;
        if ci {
            cs = cs.iter().flat_map(|c| c.to_lowercase()).collect();
        }
        if let Some(p) = &prev {
            if !ok(p.cmp(&cs)) {
                return Ok(FALSE);
            }
        }
        prev = Some(cs);
    }
    Ok(TRUE)
}

pub fn register(b: &mut Builder) {
    prim!(b, "string?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_string(a[0]))));
    prim!(b, "make-string", 1, 2, ALLOCATES, |_c, a| {
        let n = int_arg(a[0], "make-string", 1)?;
        let c = match a.get(1) {
            Some(&c) => char_arg(c, "make-string", 2)?,
            None => ' ',
        };
        Ok(o::make_string(n.max(0) as usize, c))
    });
    prim!(b, "string-length", 1, 1, PURE, |_c, a| Ok(Value::fix(
        o::string_len(str_arg(a[0], "string-length", 1)?) as i64
    )));
    prim!(b, "string-ref", 2, 2, PURE, |_c, a| {
        let s = str_arg(a[0], "string-ref", 1)?;
        let i = index_arg(a[1], o::string_len(s), "string-ref", 2)?;
        Ok(Value::chr(o::string_ref(s, i)))
    });
    prim!(b, "string-set!", 3, 3, 0, |_c, a| {
        if !o::is_mut(a[0], o::T_STRING) {
            return Err(Error::wrong_type("string-set!", 1, "mutable string", a[0]));
        }
        let i = index_arg(a[1], o::string_len(a[0]), "string-set!", 2)?;
        o::string_set(a[0], i, char_arg(a[2], "string-set!", 3)?);
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "string-append", 0, VARIADIC, ALLOCATES, |_c, a| {
        let mut out = Vec::new();
        for (i, &s) in a.iter().enumerate() {
            out.extend(chars(s, "string-append", i + 1)?);
        }
        Ok(o::string_from_chars(&out))
    });
    prim!(b, "substring", 2, 3, ALLOCATES, |_c, a| {
        let s = chars(a[0], "substring", 1)?;
        let start = int_arg(a[1], "substring", 2)?;
        let end = match a.get(2) {
            Some(&e) => int_arg(e, "substring", 3)?,
            None => s.len() as i64,
        };
        if end < 0 || end as usize > s.len() {
            return Err(Error::out_of_range("substring", 3, a.get(2).copied().unwrap_or(Value::fix(end))));
        }
        if start < 0 || start > end {
            return Err(Error::out_of_range("substring", 2, a[1]));
        }
        Ok(o::string_from_chars(&s[start as usize..end as usize]))
    });
    prim!(b, "string-copy", 1, 3, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string-copy", 1)?;
        let start = match a.get(1) {
            Some(&x) => int_arg(x, "string-copy", 2)? as usize,
            None => 0,
        };
        let end = match a.get(2) {
            Some(&x) => int_arg(x, "string-copy", 3)? as usize,
            None => s.len(),
        };
        if start > end || end > s.len() {
            return Err(Error::out_of_range("string-copy", 2, a[1]));
        }
        Ok(o::string_from_chars(&s[start..end]))
    });
    prim!(b, "string=?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string=?", false, |o| o.is_eq()));
    prim!(b, "string<?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string<?", false, |o| o.is_lt()));
    prim!(b, "string>?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string>?", false, |o| o.is_gt()));
    prim!(b, "string<=?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string<=?", false, |o| o.is_le()));
    prim!(b, "string>=?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string>=?", false, |o| o.is_ge()));
    prim!(b, "string-ci=?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string-ci=?", true, |o| o.is_eq()));
    prim!(b, "string", 0, VARIADIC, ALLOCATES, |_c, a| {
        let mut out = Vec::new();
        for (i, &c) in a.iter().enumerate() {
            out.push(char_arg(c, "string", i + 1)?);
        }
        Ok(o::string_from_chars(&out))
    });
    prim!(b, "string->list", 1, 1, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string->list", 1)?;
        Ok(o::list(&s.iter().map(|&c| Value::chr(c)).collect::<Vec<_>>()))
    });
    prim!(b, "list->string", 1, 1, ALLOCATES, |_c, a| {
        let mut out = Vec::new();
        for c in proper_list(a[0], "list->string", 1)? {
            out.push(char_arg(c, "list->string", 1)?);
        }
        Ok(o::string_from_chars(&out))
    });
    prim!(b, "string-upcase", 1, 1, ALLOCATES, |_c, a| {
        let s: String = chars(a[0], "string-upcase", 1)?.iter().collect();
        Ok(o::string(&s.to_uppercase()))
    });
    prim!(b, "string-downcase", 1, 1, ALLOCATES, |_c, a| {
        let s: String = chars(a[0], "string-downcase", 1)?.iter().collect();
        Ok(o::string(&s.to_lowercase()))
    });
    prim!(b, "string-null?", 1, 1, PURE, |_c, a| Ok(Value::bool(
        o::string_len(str_arg(a[0], "string-null?", 1)?) == 0
    )));
    prim!(b, "string-fill!", 2, 2, 0, |_c, a| {
        if !o::is_mut(a[0], o::T_STRING) {
            return Err(Error::wrong_type("string-fill!", 1, "mutable string", a[0]));
        }
        let c = char_arg(a[1], "string-fill!", 2)?;
        for i in 0..o::string_len(a[0]) {
            o::string_set(a[0], i, c);
        }
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "string-index", 2, 2, PURE, |_c, a| {
        let s = chars(a[0], "string-index", 1)?;
        let c = char_arg(a[1], "string-index", 2)?;
        Ok(match s.iter().position(|&x| x == c) {
            Some(i) => Value::fix(i as i64),
            None => FALSE,
        })
    });
    prim!(b, "string-join", 1, 2, ALLOCATES, |_c, a| {
        let items = proper_list(a[0], "string-join", 1)?;
        let sep: String = match a.get(1) {
            Some(&s) => chars(s, "string-join", 2)?.iter().collect(),
            None => " ".into(),
        };
        let mut parts = Vec::new();
        for s in items {
            parts.push(chars(s, "string-join", 1)?.iter().collect::<String>());
        }
        Ok(o::string(&parts.join(&sep)))
    });
}
