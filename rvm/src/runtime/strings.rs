//! Strings plugin. The string layout is in `object` because literals and
//! error messages need it; every string operation is here.

use super::{ALLOCATES, Builder, Error, PURE, R, VARIADIC, int_arg, proper_list, unicode};
use crate::object::{self as o, FALSE, TRUE, Value};
use crate::prim;

pub fn str_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if o::is_string(v) {
        Ok(v)
    } else {
        Err(Error::wrong_type(who, pos, "string", v))
    }
}

/// A string that may be written to (strings.c, scm_i_string_start_writing).
pub fn mut_str_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    let s = str_arg(v, who, pos)?;
    if !o::is_mut(s, o::T_STRING) {
        return Err(Error::misc(None, "string is read-only: ~s", vec![s]));
    }
    Ok(s)
}

/// An index into a string of `len` characters, with libguile's report.
pub fn str_index(v: Value, len: usize, who: &str, pos: usize) -> R<usize> {
    let i = int_arg(v, who, pos)?;
    if i < 0 || i as usize >= len {
        return Err(if len == 0 {
            Error::throw("out-of-range", None, "Value out of range: ~S", vec![v], Some(vec![v]))
        } else {
            Error::throw(
                "out-of-range",
                None,
                "Value out of range ~S to< ~S: ~S",
                vec![Value::fix(0), Value::fix(len as i64 - 1), v],
                Some(vec![v]),
            )
        });
    }
    Ok(i as usize)
}

/// Offset of the first `n` in `s`.
fn find_bytes(s: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() {
        return Some(0);
    }
    // SAFETY: the pointers and lengths are those of the two slices.
    let p = unsafe { libc::memmem(s.as_ptr().cast(), s.len(), n.as_ptr().cast(), n.len()) };
    (!p.is_null()).then(|| p as usize - s.as_ptr() as usize)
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
    // UTF-8 bytes order as code points do, so the plain comparison is
    // one of bytes.
    let folded = |s: Value| o::string_chars(s).into_iter().map(unicode::fold);
    for (i, &s) in a.iter().enumerate() {
        str_arg(s, who, i + 1)?;
        if i > 0 {
            let ord = if ci { folded(a[i - 1]).cmp(folded(s)) } else { o::with_utf8(a[i - 1], |x| o::with_utf8(s, |y| x.cmp(y))) };
            if !ok(ord) {
                return Ok(FALSE);
            }
        }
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
        let i = str_index(a[1], o::string_len(s), "string-ref", 2)?;
        Ok(Value::chr(o::string_ref(s, i)))
    });
    prim!(b, "string-set!", 3, 3, 0, |_c, a| {
        mut_str_arg(a[0], "string-set!", 1)?;
        let i = str_index(a[1], o::string_len(a[0]), "string-set!", 2)?;
        o::string_set(a[0], i, char_arg(a[2], "string-set!", 3)?);
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "string-append", 0, VARIADIC, ALLOCATES, |_c, a| {
        for (i, &s) in a.iter().enumerate() {
            str_arg(s, "string-append", i + 1)?;
        }
        Ok(o::string_concat_by(|f| {
            for &s in a {
                f(s, 0, o::string_len(s));
            }
        }))
    });
    prim!(b, "substring", 1, 3, ALLOCATES, |_c, a| {
        let sv = str_arg(a[0], "substring", 1)?;
        let len = o::string_len(sv);
        let start = match a.get(1) {
            Some(&x) => int_arg(x, "substring", 2)?,
            None => 0,
        };
        let end = match a.get(2) {
            Some(&e) => int_arg(e, "substring", 3)?,
            None => len as i64,
        };
        if end < 0 || end as usize > len {
            return Err(Error::out_of_range("substring", 3, a.get(2).copied().unwrap_or(Value::fix(end))));
        }
        if start < 0 || start > end {
            return Err(Error::out_of_range("substring", 2, a[1]));
        }
        Ok(o::string_concat(&[(sv, start as usize, end as usize)]))
    });
    prim!(b, "string-copy", 1, 3, ALLOCATES, |_c, a| {
        let sv = str_arg(a[0], "string-copy", 1)?;
        let len = o::string_len(sv);
        let start = match a.get(1) {
            Some(&x) => int_arg(x, "string-copy", 2)? as usize,
            None => 0,
        };
        let end = match a.get(2) {
            Some(&x) => int_arg(x, "string-copy", 3)? as usize,
            None => len,
        };
        if start > end || end > len {
            return Err(Error::out_of_range("string-copy", 2, a[1]));
        }
        Ok(o::string_concat(&[(sv, start, end)]))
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
    prim!(b, "string->list", 1, 3, ALLOCATES, |_c, a| {
        let s = sub(a, 0, "string->list")?;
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
        Ok(o::string_from_chars(&up(&chars(a[0], "string-upcase", 1)?)))
    });
    prim!(b, "string-downcase", 1, 1, ALLOCATES, |_c, a| {
        Ok(o::string_from_chars(&down(&chars(a[0], "string-downcase", 1)?)))
    });
    prim!(b, "string-null?", 1, 1, PURE, |_c, a| Ok(Value::bool(
        o::string_len(str_arg(a[0], "string-null?", 1)?) == 0
    )));
    prim!(b, "string-fill!", 2, 4, 0, |_c, a| {
        mut_str_arg(a[0], "string-fill!", 1)?;
        let c = char_arg(a[1], "string-fill!", 2)?;
        let (st, en) = range(a, 2, o::string_len(a[0]), "string-fill!")?;
        for i in st..en {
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
    // srfi-13.c, scm_string_join.
    prim!(b, "string-join", 1, 3, ALLOCATES, |_c, a| {
        let items = proper_list(a[0], "string-join", 1)?;
        let space = o::string(" ");
        let sep = match a.get(1) {
            Some(&s) => str_arg(s, "string-join", 2)?,
            None => space,
        };
        let grammar = match a.get(2) {
            None => "infix",
            Some(&g) => match o::symbol_name(g) {
                Some(n @ ("infix" | "strict-infix" | "suffix" | "prefix")) => n,
                _ => return Err(Error::wrong_type_pos("string-join", 3, g)),
            },
        };
        if grammar == "strict-infix" && items.is_empty() {
            return Err(Error::misc(Some("string-join"), "strict-infix grammar requires non-empty list", vec![]));
        }
        for &s in &items {
            str_arg(s, "string-append", 1)?;
        }
        let n = o::string_len(sep);
        Ok(o::string_concat_by(|f| {
            for (i, &s) in items.iter().enumerate() {
                if grammar == "prefix" || i > 0 && grammar != "suffix" {
                    f(sep, 0, n);
                }
                f(s, 0, o::string_len(s));
                if grammar == "suffix" {
                    f(sep, 0, n);
                }
            }
        }))
    });

    // --- srfi-13 subset implemented in C by Guile ---
    fn range(a: &[Value], i: usize, len: usize, who: &str) -> R<(usize, usize)> {
        let s = match a.get(i) {
            Some(v) => int_arg(*v, who, i + 1)? as usize,
            None => 0,
        };
        let e = match a.get(i + 1) {
            Some(v) => int_arg(*v, who, i + 2)? as usize,
            None => len,
        };
        if s > e || e > len {
            return Err(Error::out_of_range(who, i + 1, a[i]));
        }
        Ok((s, e))
    }
    /// `f` gets the UTF-8 bytes of the two ranges (s1 s2 [start1 end1
    /// start2 end2]).
    fn two_texts(a: &[Value], who: &str, f: impl FnOnce(&[u8], &[u8]) -> bool) -> R<Value> {
        let (x, y) = (str_arg(a[0], who, 1)?, str_arg(a[1], who, 2)?);
        let (s1, e1) = range(a, 2, o::string_len(x), who)?;
        let (s2, e2) = range(a, 4, o::string_len(y), who)?;
        Ok(Value::bool(o::with_text(x, |xs, at, _| {
            let xs = &xs[at(s1)..at(e1)];
            o::with_text(y, |ys, at, _| f(xs, &ys[at(s2)..at(e2)]))
        })))
    }
    prim!(b, "string-prefix?", 2, 6, PURE, |_c, a| {
        two_texts(a, "string-prefix?", |p, t| t.starts_with(p))
    });
    prim!(b, "string-suffix?", 2, 6, PURE, |_c, a| {
        two_texts(a, "string-suffix?", |p, t| t.ends_with(p))
    });
    // The searches and filters of kernel.scm for a char or a char-set:
    // (s pred start end member?) looks for a character that is in `pred`
    // (or is not, when `member?` is #f).
    fn char_pred(v: Value, who: &str) -> R<impl Fn(char) -> bool> {
        let set = super::charsets::is_charset(v);
        if !set && !v.is_char() {
            return Err(Error::wrong_type_pos(who, 2, v));
        }
        Ok(move |c| if set { super::charsets::has(v, c) } else { v == Value::chr(c) })
    }
    fn find(a: &[Value], who: &str, right: bool) -> R<Value> {
        let s = str_arg(a[0], who, 1)?;
        let (st, en) = range(a, 2, o::string_len(s), who)?;
        let (p, want) = (char_pred(a[1], who)?, a[4].is_true());
        Ok(o::string_find(s, st, en, right, |c| p(c) == want).map_or(FALSE, |i| Value::fix(i as i64)))
    }
    prim!(b, "%string-index", 5, 5, PURE, |_c, a| find(a, "string-index", false));
    prim!(b, "%string-index-right", 5, 5, PURE, |_c, a| find(a, "string-index-right", true));
    prim!(b, "%string-filter", 5, 5, ALLOCATES, |_c, a| {
        let s = str_arg(a[0], "string-filter", 1)?;
        let (st, en) = range(a, 2, o::string_len(s), "string-filter")?;
        let (p, want) = (char_pred(a[1], "string-filter")?, a[4].is_true());
        let mut out = Vec::new();
        o::string_find(s, st, en, false, |c| {
            if p(c) == want {
                out.push(c);
            }
            false
        });
        Ok(o::string_from_chars(&out))
    });
    prim!(b, "%string-tokenize", 4, 4, ALLOCATES, |_c, a| {
        let s = str_arg(a[0], "string-tokenize", 1)?;
        let (st, en) = range(a, 2, o::string_len(s), "string-tokenize")?;
        let p = char_pred(a[1], "string-tokenize")?;
        let (mut out, mut end) = (Vec::new(), en);
        while let Some(last) = o::string_find(s, st, end, true, &p) {
            let first = o::string_find(s, st, last, true, |c| !p(c)).map_or(st, |i| i + 1);
            out.push(o::string_concat(&[(s, first, last + 1)]));
            end = first;
        }
        out.reverse();
        Ok(o::list(&out))
    });
    prim!(b, "string-split", 2, 2, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string-split", 1)?;
        // A char or a char-set here; kernel.scm adds predicates.
        let parts: Vec<Value> = if a[1].is_char() {
            let c = a[1].char_val();
            s.split(|&x| x == c).map(o::string_from_chars).collect()
        } else if super::charsets::is_charset(a[1]) {
            s.split(|&x| super::charsets::has(a[1], x)).map(o::string_from_chars).collect()
        } else {
            return Err(Error::wrong_type_pos("string-split", 2, a[1]));
        };
        Ok(o::list(&parts))
    });
    prim!(b, "reverse-list->string", 1, 1, ALLOCATES, |_c, a| {
        let items = proper_list(a[0], "reverse-list->string", 1)?;
        let mut cs = Vec::with_capacity(items.len());
        for v in items.iter().rev() {
            cs.push(char_arg(*v, "reverse-list->string", 1)?);
        }
        Ok(o::string_from_chars(&cs))
    });
    prim!(b, "string-contains", 2, 6, PURE, |_c, a| {
        let (s, n) = (str_arg(a[0], "string-contains", 1)?, str_arg(a[1], "string-contains", 2)?);
        let (s1, e1) = range(a, 2, o::string_len(s), "string-contains")?;
        let (s2, e2) = range(a, 4, o::string_len(n), "string-contains")?;
        // In UTF-8 the bytes of a character match only that character.
        let at = o::with_text(n, |n, at, _| {
            let n = &n[at(s2)..at(e2)];
            o::with_text(s, |s, at, char_of| {
                let (from, to) = (at(s1), at(e1));
                find_bytes(&s[from..to], n).map(|i| char_of(from + i))
            })
        });
        Ok(at.map_or(FALSE, |i| Value::fix(i as i64)))
    });

    // --- more of srfi-13 (the parts that take no procedure) ---
    fn sub(a: &[Value], i: usize, who: &str) -> R<Vec<char>> {
        let s = chars(a[i], who, i + 1)?;
        let (st, en) = range(a, i + 1, s.len(), who)?;
        Ok(s[st..en].to_vec())
    }
    fn ord_cmp(a: &[Value], who: &str, ci: bool) -> R<(std::cmp::Ordering, usize, usize)> {
        let x = chars(a[0], who, 1)?;
        let y = chars(a[1], who, 2)?;
        let (s1, e1) = range(a, 2, x.len(), who)?;
        let (s2, e2) = range(a, 4, y.len(), who)?;
        let fold = |c: char| if ci { unicode::fold(c) } else { c };
        let (p, q) = (&x[s1..e1], &y[s2..e2]);
        let mut i = 0;
        while i < p.len() && i < q.len() && fold(p[i]) == fold(q[i]) {
            i += 1;
        }
        let ord = if i < p.len() && i < q.len() {
            fold(p[i]).cmp(&fold(q[i]))
        } else {
            p.len().cmp(&q.len())
        };
        Ok((ord, s1 + i, e1))
    }
    macro_rules! cmp13 {
        ($name:expr, $ci:expr, $pred:expr) => {{
            prim!(b, $name, 2, 6, PURE, |_c, a| {
                let (ord, mismatch, _) = ord_cmp(a, $name, $ci)?;
                let ok: fn(std::cmp::Ordering) -> bool = $pred;
                Ok(if ok(ord) { Value::fix(mismatch as i64) } else { FALSE })
            });
        }};
    }
    use std::cmp::Ordering as Ord_;
    cmp13!("string=", false, |o| o == Ord_::Equal);
    cmp13!("string<>", false, |o| o != Ord_::Equal);
    cmp13!("string<", false, |o| o == Ord_::Less);
    cmp13!("string>", false, |o| o == Ord_::Greater);
    cmp13!("string<=", false, |o| o != Ord_::Greater);
    cmp13!("string>=", false, |o| o != Ord_::Less);
    cmp13!("string-ci=", true, |o| o == Ord_::Equal);
    cmp13!("string-ci<>", true, |o| o != Ord_::Equal);
    cmp13!("string-ci<", true, |o| o == Ord_::Less);
    cmp13!("string-ci>", true, |o| o == Ord_::Greater);
    cmp13!("string-ci<=", true, |o| o != Ord_::Greater);
    cmp13!("string-ci>=", true, |o| o != Ord_::Less);
    prim!(b, "string-ci<?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string-ci<?", true, |o| o == Ord_::Less));
    prim!(b, "string-ci>?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string-ci>?", true, |o| o == Ord_::Greater));
    prim!(b, "string-ci<=?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string-ci<=?", true, |o| o != Ord_::Greater));
    prim!(b, "string-ci>=?", 1, VARIADIC, PURE, |_c, a| compare_strings(a, "string-ci>=?", true, |o| o != Ord_::Less));
    prim!(b, "string-prefix-length", 2, 6, PURE, |_c, a| {
        let x = chars(a[0], "string-prefix-length", 1)?;
        let y = chars(a[1], "string-prefix-length", 2)?;
        let (s1, e1) = range(a, 2, x.len(), "string-prefix-length")?;
        let (s2, e2) = range(a, 4, y.len(), "string-prefix-length")?;
        Ok(Value::fix(x[s1..e1].iter().zip(&y[s2..e2]).take_while(|(p, q)| p == q).count() as i64))
    });
    prim!(b, "string-prefix-length-ci", 2, 6, PURE, |_c, a| {
        let x = chars(a[0], "string-prefix-length-ci", 1)?;
        let y = chars(a[1], "string-prefix-length-ci", 2)?;
        let (s1, e1) = range(a, 2, x.len(), "string-prefix-length-ci")?;
        let (s2, e2) = range(a, 4, y.len(), "string-prefix-length-ci")?;
        let l = |c: &char| unicode::fold(*c);
        Ok(Value::fix(x[s1..e1].iter().zip(&y[s2..e2]).take_while(|(p, q)| l(p) == l(q)).count() as i64))
    });
    prim!(b, "string-suffix-length", 2, 6, PURE, |_c, a| {
        let x = chars(a[0], "string-suffix-length", 1)?;
        let y = chars(a[1], "string-suffix-length", 2)?;
        let (s1, e1) = range(a, 2, x.len(), "string-suffix-length")?;
        let (s2, e2) = range(a, 4, y.len(), "string-suffix-length")?;
        Ok(Value::fix(x[s1..e1].iter().rev().zip(y[s2..e2].iter().rev()).take_while(|(p, q)| p == q).count() as i64))
    });
    prim!(b, "string-suffix-length-ci", 2, 6, PURE, |_c, a| {
        let x = chars(a[0], "string-suffix-length-ci", 1)?;
        let y = chars(a[1], "string-suffix-length-ci", 2)?;
        let (s1, e1) = range(a, 2, x.len(), "string-suffix-length-ci")?;
        let (s2, e2) = range(a, 4, y.len(), "string-suffix-length-ci")?;
        let l = |c: &char| unicode::fold(*c);
        Ok(Value::fix(x[s1..e1].iter().rev().zip(y[s2..e2].iter().rev()).take_while(|(p, q)| l(p) == l(q)).count() as i64))
    });
    prim!(b, "string-prefix-ci?", 2, 6, PURE, |_c, a| {
        let x = chars(a[0], "string-prefix-ci?", 1)?;
        let y = chars(a[1], "string-prefix-ci?", 2)?;
        let (s1, e1) = range(a, 2, x.len(), "string-prefix-ci?")?;
        let (s2, e2) = range(a, 4, y.len(), "string-prefix-ci?")?;
        let l = |v: &[char]| -> Vec<char> { v.iter().map(|c| unicode::fold(*c)).collect() };
        Ok(Value::bool(l(&y[s2..e2]).starts_with(&l(&x[s1..e1]))))
    });
    prim!(b, "string-suffix-ci?", 2, 6, PURE, |_c, a| {
        let x = chars(a[0], "string-suffix-ci?", 1)?;
        let y = chars(a[1], "string-suffix-ci?", 2)?;
        let (s1, e1) = range(a, 2, x.len(), "string-suffix-ci?")?;
        let (s2, e2) = range(a, 4, y.len(), "string-suffix-ci?")?;
        let l = |v: &[char]| -> Vec<char> { v.iter().map(|c| unicode::fold(*c)).collect() };
        Ok(Value::bool(l(&y[s2..e2]).ends_with(&l(&x[s1..e1]))))
    });
    prim!(b, "string-contains-ci", 2, 6, PURE, |_c, a| {
        let l = |v: Vec<char>| -> Vec<char> { v.iter().map(|c| unicode::fold(*c)).collect() };
        let x = l(chars(a[0], "string-contains-ci", 1)?);
        let y = l(chars(a[1], "string-contains-ci", 2)?);
        let (s1, e1) = range(a, 2, x.len(), "string-contains-ci")?;
        let (s2, e2) = range(a, 4, y.len(), "string-contains-ci")?;
        let (h, n) = (&x[s1..e1], &y[s2..e2]);
        if n.is_empty() {
            return Ok(Value::fix(s1 as i64));
        }
        Ok(match h.windows(n.len()).position(|w| w == n) {
            Some(i) => Value::fix((s1 + i) as i64),
            None => FALSE,
        })
    });
    fn count_arg(a: &[Value], who: &str, len: usize) -> R<usize> {
        let n = int_arg(a[1], who, 2)?;
        if n < 0 || n as usize > len {
            return Err(Error::out_of_range(who, 2, a[1]));
        }
        Ok(n as usize)
    }
    prim!(b, "string-take", 2, 2, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string-take", 1)?;
        let n = count_arg(a, "string-take", s.len())?;
        Ok(o::string_from_chars(&s[..n]))
    });
    prim!(b, "string-drop", 2, 2, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string-drop", 1)?;
        let n = count_arg(a, "string-drop", s.len())?;
        Ok(o::string_from_chars(&s[n..]))
    });
    prim!(b, "string-take-right", 2, 2, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string-take-right", 1)?;
        let n = count_arg(a, "string-take-right", s.len())?;
        Ok(o::string_from_chars(&s[s.len() - n..]))
    });
    prim!(b, "string-drop-right", 2, 2, ALLOCATES, |_c, a| {
        let s = chars(a[0], "string-drop-right", 1)?;
        let n = count_arg(a, "string-drop-right", s.len())?;
        Ok(o::string_from_chars(&s[..s.len() - n]))
    });
    fn pad(a: &[Value], who: &str, right: bool) -> R<Value> {
        let s = chars(a[0], who, 1)?;
        let n = int_arg(a[1], who, 2)?.max(0) as usize;
        let c = match a.get(2) {
            Some(&c) => char_arg(c, who, 3)?,
            None => ' ',
        };
        let (st, en) = range(a, 3, s.len(), who)?;
        let s = &s[st..en];
        let out: Vec<char> = if right {
            if s.len() >= n { s[..n].to_vec() } else { s.iter().copied().chain(std::iter::repeat(c).take(n - s.len())).collect() }
        } else if s.len() >= n {
            s[s.len() - n..].to_vec()
        } else {
            std::iter::repeat(c).take(n - s.len()).chain(s.iter().copied()).collect()
        };
        Ok(o::string_from_chars(&out))
    }
    prim!(b, "string-pad", 2, 5, ALLOCATES, |_c, a| pad(a, "string-pad", false));
    prim!(b, "string-pad-right", 2, 5, ALLOCATES, |_c, a| pad(a, "string-pad-right", true));
    prim!(b, "string-reverse", 1, 3, ALLOCATES, |_c, a| {
        let mut s = chars(a[0], "string-reverse", 1)?;
        let (st, en) = range(a, 1, s.len(), "string-reverse")?;
        s[st..en].reverse();
        Ok(o::string_from_chars(&s))
    });
    prim!(b, "string-reverse!", 1, 3, 0, |_c, a| {
        let mut s = o::string_chars(mut_str_arg(a[0], "string-reverse!", 1)?);
        let (st, en) = range(a, 1, s.len(), "string-reverse!")?;
        s[st..en].reverse();
        for (i, c) in s.iter().enumerate() {
            o::string_set(a[0], i, *c);
        }
        Ok(o::UNSPECIFIED)
    });
    fn concat(l: Value, who: &str, rev: bool) -> R<Vec<char>> {
        let mut items = proper_list(l, who, 1)?;
        if rev {
            items.reverse();
        }
        let mut out = Vec::new();
        for s in items {
            out.extend(chars(s, who, 1)?);
        }
        Ok(out)
    }
    prim!(b, "string-concatenate", 1, 1, ALLOCATES, |_c, a| Ok(o::string_from_chars(&concat(a[0], "string-concatenate", false)?)));
    prim!(b, "string-concatenate/shared", 1, 1, ALLOCATES, |_c, a| Ok(o::string_from_chars(&concat(a[0], "string-concatenate/shared", false)?)));
    fn concat_rev(a: &[Value], who: &str) -> R<Value> {
        let mut out = concat(a[0], who, true)?;
        if let Some(&fin) = a.get(1) {
            let f = chars(fin, who, 2)?;
            let end = match a.get(2) {
                Some(&e) => int_arg(e, who, 3)? as usize,
                None => f.len(),
            };
            out.extend_from_slice(&f[..end.min(f.len())]);
        }
        Ok(o::string_from_chars(&out))
    }
    prim!(b, "string-concatenate-reverse", 1, 3, ALLOCATES, |_c, a| concat_rev(a, "string-concatenate-reverse"));
    prim!(b, "string-concatenate-reverse/shared", 1, 3, ALLOCATES, |_c, a| concat_rev(a, "string-concatenate-reverse/shared"));
    prim!(b, "string-append/shared", 0, VARIADIC, ALLOCATES, |_c, a| {
        let mut out = Vec::new();
        for (i, &s) in a.iter().enumerate() {
            out.extend(chars(s, "string-append/shared", i + 1)?);
        }
        Ok(o::string_from_chars(&out))
    });
    // strings.c, scm_substring_shared: the whole string is the string itself.
    prim!(b, "substring/shared", 1, 3, ALLOCATES, |_c, a| {
        let s = str_arg(a[0], "substring/shared", 1)?;
        let (st, en) = range(a, 1, o::string_len(s), "substring/shared")?;
        Ok(if en - st == o::string_len(s) { s } else { o::shared_substring(s, st, en) })
    });
    prim!(b, "substring/copy", 1, 3, ALLOCATES, |_c, a| Ok(o::string_from_chars(&sub(a, 0, "substring/copy")?)));
    prim!(b, "substring/read-only", 1, 3, ALLOCATES, |_c, a| Ok(o::read_only_string(&sub(a, 0, "substring/read-only")?)));
    prim!(b, "string-copy!", 3, 5, 0, |_c, a| {
        let t = mut_str_arg(a[0], "string-copy!", 1)?;
        let at = int_arg(a[1], "string-copy!", 2)? as usize;
        let src = sub(a, 2, "string-copy!")?;
        if at + src.len() > o::string_len(t) {
            return Err(Error::out_of_range("string-copy!", 2, a[1]));
        }
        for (i, c) in src.iter().enumerate() {
            o::string_set(t, at + i, *c);
        }
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "substring-move!", 5, 5, 0, |_c, a| {
        let src = chars(a[0], "substring-move!", 1)?;
        let (s, e) = range(a, 1, src.len(), "substring-move!")?;
        let t = mut_str_arg(a[3], "substring-move!", 4)?;
        let at = int_arg(a[4], "substring-move!", 5)? as usize;
        if at + (e - s) > o::string_len(t) {
            return Err(Error::out_of_range("substring-move!", 5, a[4]));
        }
        for i in 0..(e - s) {
            o::string_set(t, at + i, src[s + i]);
        }
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "string-replace", 2, 6, ALLOCATES, |_c, a| {
        let s1 = chars(a[0], "string-replace", 1)?;
        let s2 = chars(a[1], "string-replace", 2)?;
        let (st1, en1) = range(a, 2, s1.len(), "string-replace")?;
        let (st2, en2) = range(a, 4, s2.len(), "string-replace")?;
        let mut out = s1[..st1].to_vec();
        out.extend_from_slice(&s2[st2..en2]);
        out.extend_from_slice(&s1[en1..]);
        Ok(o::string_from_chars(&out))
    });
    fn case_map(a: &[Value], who: &str, f: fn(&[char]) -> Vec<char>, bang: bool) -> R<Value> {
        let s = o::string_chars(if bang { mut_str_arg(a[0], who, 1)? } else { str_arg(a[0], who, 1)? });
        let (st, en) = range(a, 1, s.len(), who)?;
        let mapped = f(&s[st..en]);
        if bang && mapped.len() == en - st {
            for (i, c) in mapped.iter().enumerate() {
                o::string_set(a[0], st + i, *c);
            }
            return Ok(o::UNSPECIFIED);
        }
        let mut out = s[..st].to_vec();
        out.extend(mapped);
        out.extend_from_slice(&s[en..]);
        Ok(o::string_from_chars(&out))
    }
    fn up(s: &[char]) -> Vec<char> {
        s.iter().map(|&c| unicode::upcase(c)).collect()
    }
    fn down(s: &[char]) -> Vec<char> {
        s.iter().map(|&c| unicode::downcase(c)).collect()
    }
    fn title(s: &[char]) -> Vec<char> {
        let mut out = Vec::with_capacity(s.len());
        let mut in_word = false;
        for &c in s {
            if super::charsets::is_alphabetic(c) {
                out.push(if in_word { unicode::downcase(c) } else { unicode::titlecase(c) });
                in_word = true;
            } else {
                out.push(c);
                in_word = false;
            }
        }
        out
    }
    prim!(b, "string-upcase!", 1, 3, 0, |_c, a| case_map(a, "string-upcase!", up, true));
    prim!(b, "string-downcase!", 1, 3, 0, |_c, a| case_map(a, "string-downcase!", down, true));
    prim!(b, "string-titlecase", 1, 3, ALLOCATES, |_c, a| case_map(a, "string-titlecase", title, false));
    prim!(b, "string-titlecase!", 1, 3, 0, |_c, a| case_map(a, "string-titlecase!", title, true));
    prim!(b, "string-capitalize", 1, 1, ALLOCATES, |_c, a| case_map(a, "string-capitalize", title, false));
    prim!(b, "string-capitalize!", 1, 1, 0, |_c, a| case_map(a, "string-capitalize!", title, true));
    // libguile: (hash (substring s start end) bound), bound defaulting to
    // the largest fixnum.
    fn hash_sub(a: &[Value], who: &str, f: fn(&[char]) -> Vec<char>) -> R<Value> {
        let s = chars(a[0], who, 1)?;
        let (st, en) = range(a, 2, s.len(), who)?;
        let bound = match a.get(1) {
            Some(&v) => super::hashtab::bound_arg(v)?,
            None => crate::object::value::FIX_MAX as u64,
        };
        let h = crate::object::hashtab::hash_equal(o::string_from_chars(&f(&s[st..en])));
        Ok(super::numbers::from_u64(h % bound))
    }
    prim!(b, "string-hash", 1, 4, PURE, |_c, a| hash_sub(a, "string-hash", |s| s.to_vec()));
    prim!(b, "string-hash-ci", 1, 4, PURE, |_c, a| hash_sub(a, "string-hash-ci", down));
    prim!(b, "string-rindex", 2, 4, PURE, |_c, a| {
        let s = chars(a[0], "string-rindex", 1)?;
        let c = char_arg(a[1], "string-rindex", 2)?;
        let (st, en) = range(a, 2, s.len(), "string-rindex")?;
        Ok(match s[st..en].iter().rposition(|&x| x == c) { Some(i) => Value::fix((st + i) as i64), None => FALSE })
    });
    prim!(b, "string-utf8-length", 1, 1, PURE, |_c, a| Ok(Value::fix(
        chars(a[0], "string-utf8-length", 1)?.iter().map(|c| c.len_utf8()).sum::<usize>() as i64
    )));
    prim!(b, "string-bytes-per-char", 1, 1, PURE, |_c, a| {
        let s = chars(a[0], "string-bytes-per-char", 1)?;
        Ok(Value::fix(if s.iter().all(|&c| (c as u32) < 256) { 1 } else { 4 }))
    });
    prim!(b, "string-normalize-nfc", 1, 1, ALLOCATES, |_c, a| {
        Ok(o::string_from_chars(&unicode::normalize(unicode::Form::Nfc, &chars(a[0], "string-normalize-nfc", 1)?)))
    });
    prim!(b, "string-normalize-nfd", 1, 1, ALLOCATES, |_c, a| {
        Ok(o::string_from_chars(&unicode::normalize(unicode::Form::Nfd, &chars(a[0], "string-normalize-nfd", 1)?)))
    });
    prim!(b, "string-normalize-nfkc", 1, 1, ALLOCATES, |_c, a| {
        Ok(o::string_from_chars(&unicode::normalize(unicode::Form::Nfkc, &chars(a[0], "string-normalize-nfkc", 1)?)))
    });
    prim!(b, "string-normalize-nfkd", 1, 1, ALLOCATES, |_c, a| {
        Ok(o::string_from_chars(&unicode::normalize(unicode::Form::Nfkd, &chars(a[0], "string-normalize-nfkd", 1)?)))
    });
    // srfi-13.c since Guile 3.0.12: the characters at `from` up to `to`
    // of the substring repeated in both directions, with Guile's errors.
    fn cyclic(a: &[Value], who: &str, src: &[char], at: usize) -> R<(usize, usize)> {
        let idx = |i: usize| super::numbers::to_i128(a[i]).ok_or_else(|| Error::wrong_type(who, i + 1, "exact integer", a[i]));
        let from = idx(at)?;
        let n = match a.get(at + 1) {
            None => src.len() as i128,
            Some(_) => {
                let to = idx(at + 1)?;
                if to < from {
                    return Err(Error::throw("out-of-range", Some(who), "to (~s) is less than from (~s)", vec![a[at + 1], a[at]], Some(vec![a[at + 1]])));
                }
                to - from
            }
        };
        if src.is_empty() && n > 0 {
            let given = |i: usize| a.get(i).copied().unwrap_or(o::UNSPECIFIED);
            let v = [a[at], given(at + 1), given(at + 2), given(at + 3)];
            return Err(Error::throw("out-of-range", Some(who), "start (~s) and end (~s) equal when from (~s) is not to (~s)", v.to_vec(), Some(vec![o::list(&v)])));
        }
        let n = usize::try_from(n).map_err(|_| Error::value_out_of_range(who, a[at + 1]))?;
        let first = if src.is_empty() { 0 } else { from.rem_euclid(src.len() as i128) as usize };
        Ok((first, n))
    }
    prim!(b, "xsubstring", 2, 5, ALLOCATES, |_c, a| {
        let s = chars(a[0], "xsubstring", 1)?;
        let (st, en) = range(a, 3, s.len(), "xsubstring")?;
        let src = &s[st..en];
        let (first, n) = cyclic(a, "xsubstring", src, 1)?;
        Ok(o::string_from_chars(&src.iter().cycle().skip(first).take(n).copied().collect::<Vec<_>>()))
    });
    prim!(b, "string-xcopy!", 4, 7, 0, |_c, a| {
        let s = chars(a[2], "string-xcopy!", 3)?;
        let (st, en) = range(a, 5, s.len(), "string-xcopy!")?;
        let src = &s[st..en];
        let t = mut_str_arg(a[0], "string-xcopy!", 1)?;
        let tlen = o::string_len(t);
        let at = int_arg(a[1], "string-xcopy!", 2)?;
        if at < 0 || at as usize > tlen {
            return Err(Error::throw("out-of-range", Some("string-xcopy!"), "tstart (~s) is outside target", vec![a[1]], Some(vec![a[1]])));
        }
        let (first, n) = cyclic(a, "string-xcopy!", src, 3)?;
        if n == 0 && src.is_empty() {
            return Ok(o::string(""));
        }
        if tlen - (at as usize) < n {
            // (Guile names the source start where the target's belongs.)
            let given = |i: usize| a.get(i).copied().unwrap_or(o::UNSPECIFIED);
            let v = [Value::fix(st as i64), Value::fix(tlen as i64), a[3], given(4)];
            return Err(Error::throw("out-of-range", Some("string-xcopy!"), "target range [~s, ~s) too small for from and to [~s, ~s)", v.to_vec(), Some(v.to_vec())));
        }
        for (i, c) in src.iter().cycle().skip(first).take(n).enumerate() {
            o::string_set(t, at as usize + i, *c);
        }
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "%string-dump", 1, 1, ALLOCATES, |_c, a| {
        let s = str_arg(a[0], "%string-dump", 1)?;
        let ro = Value::bool(!o::is_mut(s, o::T_STRING));
        Ok(o::list(&[o::cons(o::intern("string"), s), o::cons(o::intern("read-only"), ro)]))
    });
}
