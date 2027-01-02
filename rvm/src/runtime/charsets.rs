//! Character sets (SRFI-14, libguile/srfi-14.c). Procedures that take
//! Scheme procedures are in runtime/kernel.scm.
//!
//! A char-set is a plugin object: payload [ascii, ascii, ranges, kind].
//! `ascii` is a raw bitmap of the members below 128. `ranges` is a
//! vector of fixnums, flattened inclusive (lo, hi) code-point pairs,
//! sorted and disjoint. The standard sets (char-set:letter, ...) start
//! with `ranges` #f and a nonzero `kind`; the vector is made from the
//! character properties on first use.

use super::{ALLOCATES, Builder, Error, PURE, R, VARIADIC, writes};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use crate::sync::OnceLock;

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
        let name = |c| char::from_u32(c).map_or(String::new(), |c| crate::printer::to_string(Value::chr(c), true));
        out.push_str(&name(*lo));
        if lo != hi {
            out.push_str("..");
            out.push_str(&name(*hi));
        }
    }
    if r.len() > 8 {
        out.push_str(" ...");
    }
    out.push_str("}>");
}

fn equal_charset(a: Value, b: Value, _: &mut dyn FnMut(Value, Value) -> o::Eq) -> o::Eq {
    Ok(ranges(a) == ranges(b))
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

pub fn contains(r: &[(u32, u32)], c: u32) -> bool {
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

/// Payload words after the two of the bitmap.
const W_RANGES: usize = 2;
const W_KIND: usize = 3;

fn alloc(r: &[(u32, u32)], kind: usize) -> Value {
    let v = o::alloc_object(ty(), 4, FALSE);
    set_ascii(v, r);
    o::init(v, W_KIND, Value::fix(kind as i64));
    v
}

pub fn make(r: Ranges) -> Value {
    let v = alloc(&r, 0);
    o::init(v, W_RANGES, to_vector(&r));
    v
}

fn set_ranges(v: Value, r: &Ranges) {
    o::set(v, W_RANGES, to_vector(r));
    set_ascii(v, r);
}

fn set_ascii(v: Value, r: &[(u32, u32)]) {
    let mut m = 0u128;
    for &(lo, hi) in r.iter().take_while(|&&(lo, _)| lo < 128) {
        m |= (lo..=hi.min(127)).fold(0, |m, c| m | 1 << c);
    }
    o::set_raw(v, 0, m as usize);
    o::set_raw(v, 1, (m >> 64) as usize);
}

/// `c` is in the char-set `v`.
#[inline(always)]
pub fn has(v: Value, c: char) -> bool {
    let c = c as u32;
    if c < 128 { o::get_raw(v, (c >> 6) as usize) >> (c & 63) & 1 != 0 } else { has_wide(v, c) }
}

fn has_wide(v: Value, c: u32) -> bool {
    let rv = o::get(v, W_RANGES);
    if rv == FALSE {
        return contains(standard(o::get(v, W_KIND).fix_val() as usize), c);
    }
    let end = |i: usize| o::get(rv, 2 * i + 1).fix_val() as u32;
    let n = o::len_of(rv) / 2;
    // The first range that ends at or after `c`.
    let (mut a, mut b) = (0, n);
    while a < b {
        let m = (a + b) / 2;
        if end(m) < c { a = m + 1 } else { b = m }
    }
    a < n && o::get(rv, 2 * a).fix_val() as u32 <= c
}

pub fn ranges(v: Value) -> Ranges {
    let rv = o::get(v, W_RANGES);
    if rv != FALSE {
        let n = o::len_of(rv) / 2;
        return (0..n)
            .map(|i| (o::get(rv, 2 * i).fix_val() as u32, o::get(rv, 2 * i + 1).fix_val() as u32))
            .collect();
    }
    let kind = o::get(v, W_KIND).fix_val() as usize;
    let r = standard(kind).to_vec();
    set_ranges(v, &r);
    r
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

/// The standard sets are Guile's own tables (see charset_data.rs).
fn standard(kind: usize) -> &'static [(u32, u32)] {
    use super::charset_data as d;
    match kind {
        1 => &d::LOWER_CASE,
        2 => &d::UPPER_CASE,
        3 => &d::TITLE_CASE,
        4 => &d::LETTER,
        5 => &d::DIGIT,
        6 => &d::LETTER_DIGIT,
        7 => &d::GRAPHIC,
        8 => &d::PRINTING,
        9 => &d::WHITESPACE,
        10 => &d::ISO_CONTROL,
        11 => &d::PUNCTUATION,
        12 => &d::SYMBOL,
        13 => &d::HEX_DIGIT,
        14 => &d::BLANK,
        15 => &d::ASCII,
        16 => &[],
        _ => &[(0, 0xd7ff), (0xe000, MAX)],
    }
}

/// Guile's character predicates are membership of these sets (chars.c).
pub fn is_lower(c: char) -> bool {
    contains(standard(1), c as u32)
}
pub fn is_upper(c: char) -> bool {
    contains(standard(2), c as u32)
}
pub fn is_alphabetic(c: char) -> bool {
    contains(standard(4), c as u32)
}
pub fn is_numeric(c: char) -> bool {
    contains(standard(5), c as u32)
}
pub fn is_whitespace(c: char) -> bool {
    contains(standard(9), c as u32)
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

pub fn register(b: &mut Builder) {
    T_CHARSET.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "char-set",
            scan: o::Scan::From(W_RANGES),
            print: Some(print_charset),
            equal: Some(equal_charset),
        })
    });
    for (kind, name) in STD_NAMES.iter().enumerate().skip(1) {
        super::define_value(name, alloc(standard(kind), kind));
    }
    super::define_value("char-set:designated", make(super::charset_data::DESIGNATED.to_vec()));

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
    prim!(b, "list->char-set!", 2, 2, writes(0), |c, a| {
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
        let (lo, hi) = (super::size_arg(a[0])?, super::size_arg(a[1])?);
        let last = MAX as usize;
        let surrogate = |c: usize| (0xd800..=0xdfff).contains(&c);
        if hi <= lo {
            return Err(Error::out_of_range(who, 2, a[1]));
        }
        // With `error?` every code point must be a character; without it
        // the ones that are not are left out.
        if a.get(2).is_some_and(|e| e.is_true() && *e != o::UNDEFINED) {
            if lo > last || surrogate(lo) {
                return Err(Error::out_of_range(who, 1, a[0]));
            }
            if hi > last + 1 || surrogate(hi) {
                return Err(Error::out_of_range(who, 2, a[1]));
            }
            if lo < 0xd800 && hi > 0xdfff {
                let args = vec![a[0], a[1]];
                return Err(Error::throw("out-of-range", Some(who), "invalid range - contains surrogate characters: ~S to ~S", args, Some(vec![a[1]])));
            }
        }
        let hi = hi.min(last + 1);
        if lo >= hi {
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
        if !is_charset(a[0]) {
            return Err(Error::wrong_type("char-set-contains?", 1, "char-set", a[0]));
        }
        char_arg(a[1], "char-set-contains?", 2)?;
        Ok(Value::bool(has(a[0], a[1].char_val())))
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
        let set = cs_arg(a[0], "char-set-ref", 1)?;
        let i = super::int_arg(a[1], "char-set-ref", 2)?;
        // A cursor is the code point of a member (srfi-14.c).
        char::from_u32(i as u32)
            .filter(|&ch| i >= 0 && contains(&set, ch as u32))
            .map(Value::chr)
            .ok_or_else(|| Error::wrong_type_pos("char-set-ref", 2, a[1]))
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
