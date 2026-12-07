//! Character sets (SRFI-14, libguile/srfi-14.c). Procedures that take
//! Scheme procedures are in runtime/kernel.scm.
//!
//! A char-set is a plugin object: payload [ranges, kind]. `ranges` is a
//! vector of fixnums, flattened inclusive (lo, hi) code-point pairs,
//! sorted and disjoint. The standard sets (char-set:letter, ...) start
//! with `ranges` #f and a nonzero `kind`; they are computed from the
//! character properties on first use.

use super::{Builder, Error, R, ALLOCATES, PURE, VARIADIC};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::sync::{Mutex, OnceLock};

static T_CHARSET: OnceLock<u16> = OnceLock::new();
const MAX: u32 = 0x10ffff;

type Ranges = Vec<(u32, u32)>;

fn ty() -> u16 {
    *T_CHARSET.get().unwrap()
}

pub fn is_charset(v: Value) -> bool {
    o::is(v, ty())
}

fn print_charset(v: Value, _w: bool, out: &mut String) {
    let r = ranges(v);
    out.push_str("#<charset {");
    let mut first = true;
    for (lo, hi) in r.iter().take(8) {
        if !first {
            out.push(' ');
        }
        first = false;
        if lo == hi {
            out.push_str(&format!("{:#x}", lo));
        } else {
            out.push_str(&format!("{:#x}..{:#x}", lo, hi));
        }
    }
    if r.len() > 8 {
        out.push_str(" ...");
    }
    out.push_str("}>");
}

fn equal_charset(a: Value, b: Value) -> bool {
    ranges(a) == ranges(b)
}

// ------------------------------------------------------------ range algebra

fn normalize(mut r: Ranges) -> Ranges {
    r.sort_unstable();
    let mut out: Ranges = Vec::with_capacity(r.len());
    for (lo, hi) in r {
        if let Some(last) = out.last_mut() {
            if lo <= last.1.saturating_add(1) {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        out.push((lo, hi));
    }
    out
}

fn union(a: &Ranges, b: &Ranges) -> Ranges {
    let mut v = a.clone();
    v.extend_from_slice(b);
    normalize(v)
}

fn complement(a: &Ranges) -> Ranges {
    let mut out = Vec::new();
    let mut next = 0u32;
    for &(lo, hi) in a {
        if lo > next {
            out.push((next, lo - 1));
        }
        next = hi + 1;
    }
    if next <= MAX {
        out.push((next, MAX));
    }
    // Surrogates are not characters.
    difference(&out, &vec![(0xd800, 0xdfff)])
}

fn intersection(a: &Ranges, b: &Ranges) -> Ranges {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if lo <= hi {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn difference(a: &Ranges, b: &Ranges) -> Ranges {
    let mut out = Vec::new();
    for &(lo, hi) in a {
        let mut cur = lo;
        let mut done = false;
        for &(blo, bhi) in b {
            if bhi < cur {
                continue;
            }
            if blo > hi {
                break;
            }
            if blo > cur {
                out.push((cur, blo - 1));
            }
            if bhi >= hi {
                done = true;
                break;
            }
            cur = bhi + 1;
        }
        if !done && cur <= hi {
            out.push((cur, hi));
        }
    }
    out
}

fn contains(r: &Ranges, c: u32) -> bool {
    match r.binary_search_by(|&(lo, hi)| {
        if hi < c {
            std::cmp::Ordering::Less
        } else if lo > c {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(_) => true,
        Err(_) => false,
    }
}

fn size(r: &Ranges) -> u64 {
    r.iter().map(|&(lo, hi)| (hi - lo + 1) as u64).sum()
}

// ------------------------------------------------------------ objects

fn to_vector(r: &Ranges) -> Value {
    let mut items = Vec::with_capacity(r.len() * 2);
    for &(lo, hi) in r {
        items.push(Value::fix(lo as i64));
        items.push(Value::fix(hi as i64));
    }
    o::vector(&items)
}

pub fn make(r: Ranges) -> Value {
    let v = o::alloc_object(ty(), 2, FALSE);
    o::init(v, 0, to_vector(&r));
    o::init(v, 1, Value::fix(0));
    v
}

fn set_ranges(v: Value, r: &Ranges) {
    o::set(v, 0, to_vector(r));
}

/// Computed standard sets, by kind.
static STANDARD: Mutex<Vec<Option<std::sync::Arc<Ranges>>>> = Mutex::new(Vec::new());

pub fn ranges(v: Value) -> Ranges {
    let rv = o::get(v, 0);
    if rv != FALSE {
        let n = o::len_of(rv) / 2;
        return (0..n)
            .map(|i| (o::get(rv, 2 * i).fix_val() as u32, o::get(rv, 2 * i + 1).fix_val() as u32))
            .collect();
    }
    let kind = o::get(v, 1).fix_val() as usize;
    let r = standard(kind);
    set_ranges(v, &r);
    r
}

fn scan(pred: impl Fn(char) -> bool) -> Ranges {
    let mut out: Ranges = Vec::new();
    for cp in 0..=MAX {
        if let Some(c) = char::from_u32(cp) {
            if pred(c) {
                match out.last_mut() {
                    Some(last) if last.1 + 1 == cp => last.1 = cp,
                    _ => out.push((cp, cp)),
                }
            }
        }
    }
    out
}

fn cat(c: char) -> &'static str {
    super::chars::general_category(c)
}

const STD_NAMES: [&str; 18] = [
    "",
    "char-set:lower-case",
    "char-set:upper-case",
    "char-set:title-case",
    "char-set:letter",
    "char-set:digit",
    "char-set:letter+digit",
    "char-set:graphic",
    "char-set:printing",
    "char-set:whitespace",
    "char-set:iso-control",
    "char-set:punctuation",
    "char-set:symbol",
    "char-set:hex-digit",
    "char-set:blank",
    "char-set:ascii",
    "char-set:empty",
    "char-set:full",
];

fn standard(kind: usize) -> Ranges {
    {
        let t = STANDARD.lock().unwrap();
        if let Some(Some(r)) = t.get(kind) {
            return (**r).clone();
        }
    }
    let r = match kind {
        1 => scan(|c| c.is_lowercase()),
        2 => scan(|c| c.is_uppercase()),
        3 => vec![
            (0x1c5, 0x1c5),
            (0x1c8, 0x1c8),
            (0x1cb, 0x1cb),
            (0x1f2, 0x1f2),
            (0x1f88, 0x1f8f),
            (0x1f98, 0x1f9f),
            (0x1fa8, 0x1faf),
            (0x1fbc, 0x1fbc),
            (0x1fcc, 0x1fcc),
            (0x1ffc, 0x1ffc),
        ],
        4 => scan(|c| c.is_alphabetic() && cat(c).starts_with('L')),
        5 => scan(|c| cat(c) == "Nd"),
        6 => scan(|c| cat(c).starts_with('L') || cat(c) == "Nd"),
        7 => scan(|c| {
            let k = cat(c);
            k.starts_with('L') || k.starts_with('N') || k.starts_with('P') || k.starts_with('S') || k.starts_with('M')
        }),
        8 => scan(|c| {
            let k = cat(c);
            k.starts_with('L') || k.starts_with('N') || k.starts_with('P') || k.starts_with('S') || k.starts_with('M') || c.is_whitespace()
        }),
        9 => scan(|c| c.is_whitespace()),
        10 => vec![(0, 0x1f), (0x7f, 0x9f)],
        11 => scan(|c| cat(c).starts_with('P')),
        12 => scan(|c| cat(c).starts_with('S')),
        13 => vec![(0x30, 0x39), (0x41, 0x46), (0x61, 0x66)],
        14 => scan(|c| c == '\t' || cat(c) == "Zs"),
        15 => vec![(0, 0x7f)],
        16 => vec![],
        17 => vec![(0, 0xd7ff), (0xe000, MAX)],
        _ => vec![],
    };
    let mut t = STANDARD.lock().unwrap();
    while t.len() <= kind {
        t.push(None);
    }
    t[kind] = Some(std::sync::Arc::new(r.clone()));
    r
}

fn cs_arg(v: Value, who: &str, pos: usize) -> R<Ranges> {
    if is_charset(v) { Ok(ranges(v)) } else { Err(Error::wrong_type(who, pos, "char-set", v)) }
}

fn char_arg(v: Value, who: &str, pos: usize) -> R<u32> {
    if v.is_char() { Ok(v.char_val() as u32) } else { Err(Error::wrong_type(who, pos, "character", v)) }
}

fn chars_of(v: Value, who: &str, pos: usize) -> R<Ranges> {
    let items = super::proper_list(v, who, pos)?;
    let mut r = Vec::new();
    for x in items {
        let c = char_arg(x, who, pos)?;
        r.push((c, c));
    }
    Ok(normalize(r))
}

fn string_ranges(v: Value, who: &str, pos: usize) -> R<Ranges> {
    if !o::is_string(v) {
        return Err(Error::wrong_type(who, pos, "string", v));
    }
    Ok(normalize(o::string_chars(v).into_iter().map(|c| (c as u32, c as u32)).collect()))
}

fn base(a: &[Value], i: usize, who: &str) -> R<Ranges> {
    match a.get(i) {
        Some(&b) => cs_arg(b, who, i + 1),
        None => Ok(Vec::new()),
    }
}

fn fold_sets(a: &[Value], who: &str, f: fn(&Ranges, &Ranges) -> Ranges, empty: Ranges) -> R<Ranges> {
    let mut acc: Option<Ranges> = None;
    for (i, &v) in a.iter().enumerate() {
        let r = cs_arg(v, who, i + 1)?;
        acc = Some(match acc {
            None => r,
            Some(x) => f(&x, &r),
        });
    }
    Ok(acc.unwrap_or(empty))
}

fn xor(a: &Ranges, b: &Ranges) -> Ranges {
    union(&difference(a, b), &difference(b, a))
}

pub fn contains_char(cs: Value, c: char) -> bool {
    contains(&ranges(cs), c as u32)
}

pub fn register(b: &mut Builder) {
    T_CHARSET.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "char-set",
            scan: o::Scan::From(0),
            print: Some(print_charset),
            equal: Some(equal_charset),
            finalize: None,
        })
    });
    for (kind, name) in STD_NAMES.iter().enumerate().skip(1) {
        let v = o::alloc_object(ty(), 2, FALSE);
        o::init(v, 1, Value::fix(kind as i64));
        super::define_value(name, v);
    }
    // char-set:designated: every assigned character (approximated as every
    // scalar value).
    super::define_value("char-set:designated", make(vec![(0, 0xd7ff), (0xe000, MAX)]));

    prim!(b, "char-set?", 1, 1, PURE, |c, a| Ok(Value::bool(is_charset(a[0]))));
    prim!(b, "char-set", 0, VARIADIC, ALLOCATES, |c, a| {
        let mut r = Vec::new();
        for (i, &x) in a.iter().enumerate() {
            let ch = char_arg(x, "char-set", i + 1)?;
            r.push((ch, ch));
        }
        Ok(make(normalize(r)))
    });
    prim!(b, "list->char-set", 1, 2, ALLOCATES, |c, a| {
        let r = chars_of(a[0], "list->char-set", 1)?;
        Ok(make(union(&r, &base(a, 1, "list->char-set")?)))
    });
    prim!(b, "list->char-set!", 2, 2, 0, |c, a| {
        let r = chars_of(a[0], "list->char-set!", 1)?;
        let bs = cs_arg(a[1], "list->char-set!", 2)?;
        set_ranges(a[1], &union(&r, &bs));
        Ok(a[1])
    });
    prim!(b, "string->char-set", 1, 2, ALLOCATES, |c, a| {
        let r = string_ranges(a[0], "string->char-set", 1)?;
        Ok(make(union(&r, &base(a, 1, "string->char-set")?)))
    });
    prim!(b, "string->char-set!", 2, 2, 0, |c, a| {
        let r = string_ranges(a[0], "string->char-set!", 1)?;
        let bs = cs_arg(a[1], "string->char-set!", 2)?;
        set_ranges(a[1], &union(&r, &bs));
        Ok(a[1])
    });
    fn ucs(a: &[Value], who: &str) -> R<Ranges> {
        let lo = super::int_arg(a[0], who, 1)?;
        let hi = super::int_arg(a[1], who, 2)?;
        if lo < 0 || lo as u32 > MAX + 1 {
            return Err(Error::out_of_range(who, 1, a[0]));
        }
        if hi < lo || hi as u32 > MAX + 1 {
            return Err(Error::out_of_range(who, 2, a[1]));
        }
        if hi == lo {
            return Ok(vec![]);
        }
        Ok(difference(&vec![(lo as u32, hi as u32 - 1)], &vec![(0xd800, 0xdfff)]))
    }
    prim!(b, "ucs-range->char-set", 2, 4, ALLOCATES, |c, a| {
        let r = ucs(a, "ucs-range->char-set")?;
        Ok(make(union(&r, &base(a, 3, "ucs-range->char-set")?)))
    });
    prim!(b, "ucs-range->char-set!", 4, 4, 0, |c, a| {
        let r = ucs(a, "ucs-range->char-set!")?;
        let bs = cs_arg(a[3], "ucs-range->char-set!", 4)?;
        set_ranges(a[3], &union(&r, &bs));
        Ok(a[3])
    });
    prim!(b, "char-set->list", 1, 1, ALLOCATES, |c, a| {
        let r = cs_arg(a[0], "char-set->list", 1)?;
        let mut items = Vec::new();
        for (lo, hi) in r {
            for cp in lo..=hi {
                if let Some(ch) = char::from_u32(cp) {
                    items.push(Value::chr(ch));
                }
            }
        }
        Ok(o::list(&items))
    });
    prim!(b, "char-set->string", 1, 1, ALLOCATES, |c, a| {
        let r = cs_arg(a[0], "char-set->string", 1)?;
        let mut cs = Vec::new();
        for (lo, hi) in r {
            cs.extend((lo..=hi).filter_map(char::from_u32));
        }
        Ok(o::string_from_chars(&cs))
    });
    prim!(b, "char-set-contains?", 2, 2, PURE, |c, a| {
        let r = cs_arg(a[0], "char-set-contains?", 1)?;
        Ok(Value::bool(contains(&r, char_arg(a[1], "char-set-contains?", 2)?)))
    });
    prim!(b, "char-set-size", 1, 1, PURE, |c, a| Ok(Value::fix(size(&cs_arg(a[0], "char-set-size", 1)?) as i64)));
    prim!(b, "char-set-copy", 1, 1, ALLOCATES, |c, a| Ok(make(cs_arg(a[0], "char-set-copy", 1)?)));
    fn adjoin(a: &[Value], who: &str) -> R<Ranges> {
        let mut r = cs_arg(a[0], who, 1)?;
        for (i, &x) in a[1..].iter().enumerate() {
            let ch = char_arg(x, who, i + 2)?;
            r.push((ch, ch));
        }
        Ok(normalize(r))
    }
    fn delete(a: &[Value], who: &str) -> R<Ranges> {
        let r = cs_arg(a[0], who, 1)?;
        let mut d = Vec::new();
        for (i, &x) in a[1..].iter().enumerate() {
            let ch = char_arg(x, who, i + 2)?;
            d.push((ch, ch));
        }
        Ok(difference(&r, &normalize(d)))
    }
    prim!(b, "char-set-adjoin", 1, VARIADIC, ALLOCATES, |c, a| Ok(make(adjoin(a, "char-set-adjoin")?)));
    prim!(b, "char-set-adjoin!", 1, VARIADIC, 0, |c, a| {
        let r = adjoin(a, "char-set-adjoin!")?;
        set_ranges(a[0], &r);
        Ok(a[0])
    });
    prim!(b, "char-set-delete", 1, VARIADIC, ALLOCATES, |c, a| Ok(make(delete(a, "char-set-delete")?)));
    prim!(b, "char-set-delete!", 1, VARIADIC, 0, |c, a| {
        let r = delete(a, "char-set-delete!")?;
        set_ranges(a[0], &r);
        Ok(a[0])
    });
    prim!(b, "char-set-complement", 1, 1, ALLOCATES, |c, a| Ok(make(complement(&cs_arg(
        a[0],
        "char-set-complement",
        1
    )?))));
    prim!(b, "char-set-complement!", 1, 1, 0, |c, a| {
        let r = complement(&cs_arg(a[0], "char-set-complement!", 1)?);
        set_ranges(a[0], &r);
        Ok(a[0])
    });
    macro_rules! setop {
        ($name:expr, $bang:expr, $f:expr, $empty:expr) => {{
            prim!(b, $name, 0, VARIADIC, ALLOCATES, |c, a| Ok(make(fold_sets(a, $name, $f, $empty)?)));
            prim!(b, $bang, 1, VARIADIC, 0, |c, a| {
                let r = fold_sets(a, $bang, $f, $empty)?;
                set_ranges(a[0], &r);
                Ok(a[0])
            });
        }};
    }
    setop!("char-set-union", "char-set-union!", union, vec![]);
    setop!("char-set-intersection", "char-set-intersection!", intersection, vec![(0, 0xd7ff), (0xe000, MAX)]);
    setop!("char-set-difference", "char-set-difference!", difference, vec![]);
    setop!("char-set-xor", "char-set-xor!", xor, vec![]);
    prim!(b, "char-set=", 0, VARIADIC, PURE, |c, a| {
        let mut prev: Option<Ranges> = None;
        for (i, &v) in a.iter().enumerate() {
            let r = cs_arg(v, "char-set=", i + 1)?;
            if let Some(p) = &prev {
                if *p != r {
                    return Ok(FALSE);
                }
            }
            prev = Some(r);
        }
        Ok(TRUE)
    });
    prim!(b, "char-set<=", 0, VARIADIC, PURE, |c, a| {
        let mut prev: Option<Ranges> = None;
        for (i, &v) in a.iter().enumerate() {
            let r = cs_arg(v, "char-set<=", i + 1)?;
            if let Some(p) = &prev {
                if !difference(p, &r).is_empty() {
                    return Ok(FALSE);
                }
            }
            prev = Some(r);
        }
        Ok(TRUE)
    });
    prim!(b, "char-set-hash", 1, 2, PURE, |c, a| {
        let r = cs_arg(a[0], "char-set-hash", 1)?;
        let mut h: u64 = 0xcbf29ce484222325;
        for (lo, hi) in r {
            h = (h ^ lo as u64).wrapping_mul(0x100000001b3);
            h = (h ^ hi as u64).wrapping_mul(0x100000001b3);
        }
        let bound = match a.get(1) {
            Some(&v) => super::int_arg(v, "char-set-hash", 2)?.max(1) as u64,
            None => 1 << 40,
        };
        Ok(Value::fix((h % bound) as i64))
    });
    // Cursors are code points; -1 is the end.
    fn next_cp(r: &Ranges, from: i64) -> i64 {
        for &(lo, hi) in r {
            if (hi as i64) < from {
                continue;
            }
            return (lo as i64).max(from);
        }
        -1
    }
    prim!(b, "char-set-cursor", 1, 1, PURE, |c, a| Ok(Value::fix(next_cp(&cs_arg(a[0], "char-set-cursor", 1)?, 0))));
    prim!(b, "char-set-ref", 2, 2, PURE, |c, a| {
        let i = super::int_arg(a[1], "char-set-ref", 2)?;
        char::from_u32(i as u32)
            .filter(|_| i >= 0)
            .map(Value::chr)
            .ok_or_else(|| Error::out_of_range("char-set-ref", 2, a[1]))
    });
    prim!(b, "char-set-cursor-next", 2, 2, PURE, |c, a| {
        let r = cs_arg(a[0], "char-set-cursor-next", 1)?;
        let i = super::int_arg(a[1], "char-set-cursor-next", 2)?;
        Ok(Value::fix(if i < 0 { -1 } else { next_cp(&r, i + 1) }))
    });
    prim!(b, "end-of-char-set?", 1, 1, PURE, |c, a| Ok(Value::bool(a[0] == Value::fix(-1))));
    prim!(b, "%char-set-dump", 1, 1, ALLOCATES, |c, a| {
        let r = cs_arg(a[0], "%char-set-dump", 1)?;
        let pairs: Vec<Value> = r.iter().map(|&(lo, hi)| o::cons(Value::chr(char::from_u32(lo).unwrap_or('\0')), Value::chr(char::from_u32(hi).unwrap_or('\0')))).collect();
        Ok(o::list(&[o::cons(o::intern("ranges"), o::list(&pairs))]))
    });
    let _ = (NIL, UNSPECIFIED);
}
