//! Bitvectors (Guile's bitvectors.c, plus the deprecated procedures from
//! deprecated.c). Layout: word 0 is the length in bits, the bits follow in
//! 64-bit words, least significant bit first. The collector scans nothing.

use super::{ALLOCATES, Builder, Error, FRESH, PURE, R, VARIADIC, writes};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use crate::sync::OnceLock;

static T_BITV: OnceLock<u16> = OnceLock::new();

pub fn ty() -> u16 {
    *T_BITV.get().unwrap()
}

pub fn is_bitvector(v: Value) -> bool {
    o::is(v, ty())
}

pub fn len(v: Value) -> usize {
    o::get_raw(v, 0) as usize
}

fn words<'a>(v: Value) -> &'a mut [u64] {
    let n = len(v).div_ceil(64);
    unsafe { std::slice::from_raw_parts_mut((o::ptr(v) as *mut u64).add(2), n) }
}

pub fn make(n: usize) -> Value {
    let v = o::alloc_object(ty(), 1 + n.div_ceil(64), Value(0));
    o::set_raw(v, 0, n as usize);
    v
}

/// `make` for a length the program chose.
pub fn make_checked(n: usize) -> R<Value> {
    super::room(n.div_ceil(64), 8)?;
    Ok(make(n))
}

#[inline]
pub fn get(v: Value, i: usize) -> bool {
    words(v)[i / 64] >> (i % 64) & 1 != 0
}

#[inline]
pub fn put(v: Value, i: usize, b: bool) {
    let w = &mut words(v)[i / 64];
    if b {
        *w |= 1 << (i % 64);
    } else {
        *w &= !(1 << (i % 64));
    }
}

/// Zero the unused bits of the last word, so whole-word operations
/// (count, equal?) stay exact.
fn trim(v: Value) {
    let n = len(v);
    if n % 64 != 0 {
        let w = words(v);
        w[n / 64] &= (1u64 << (n % 64)) - 1;
    }
}

fn fill(v: Value, b: bool) {
    for w in words(v).iter_mut() {
        *w = if b { !0 } else { 0 };
    }
    trim(v);
}

fn count(v: Value) -> usize {
    words(v).iter().map(|w| w.count_ones() as usize).sum()
}

fn print(v: Value, _w: bool, out: &mut String) {
    out.push_str("#*");
    for i in 0..len(v) {
        out.push(if get(v, i) { '1' } else { '0' });
    }
}

fn equal(a: Value, b: Value, _: &mut dyn FnMut(Value, Value) -> o::Eq) -> o::Eq {
    Ok(len(a) == len(b) && words(a) == words(b))
}

fn literal(a: &[Value]) -> Value {
    // (%%rvm:bitvector%% bit...)
    let n = a.len();
    let v = o::alloc_immortal_object(ty(), 1 + n.div_ceil(64), Value(0));
    o::set_raw(v, 0, n as usize);
    for (i, b) in a.iter().enumerate() {
        put(v, i, b.fix_val() != 0);
    }
    v
}

fn bv_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_bitvector(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "bitvector", v)) }
}

/// The bitvector a primitive writes to (libguile: "mutable bitvector").
pub fn mut_bitvector_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if o::is_mut(v, ty()) { Ok(v) } else { Err(Error::wrong_type(who, pos, "mutable bitvector", v)) }
}

fn idx(v: Value, i: Value, who: &str) -> R<usize> {
    super::index_arg(i, len(v), who, 2)
}

/// A bitvector, or a u32vector of indices (the deprecated `bit-set*!`
/// and `bit-count*` accept both).
fn selected(v: Value, kv: Value, who: &str) -> R<Vec<usize>> {
    if is_bitvector(kv) {
        if len(kv) > len(v) {
            return Err(Error::misc(Some(who), "bit vectors must have equal length", vec![]));
        }
        return Ok((0..len(kv)).filter(|&i| get(kv, i)).collect());
    }
    let bv = super::bytevectors::ty();
    if o::is(kv, bv) && super::bytevectors::ETYPES[super::bytevectors::etype(kv)].0 == "u32" {
        let b = super::bytevectors::bytes(kv);
        let mut out = Vec::new();
        for c in b.chunks_exact(4) {
            let i = u32::from_ne_bytes(c.try_into().unwrap()) as usize;
            if i >= len(v) {
                return Err(Error::out_of_range(who, 2, Value::fix(i as i64)));
            }
            out.push(i);
        }
        return Ok(out);
    }
    Err(Error::wrong_type(who, 2, "bitvector or u32vector", kv))
}

pub fn register(b: &mut Builder) {
    T_BITV.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "bitvector",
            scan: o::Scan::None,
            print: Some(print),
            equal: Some(equal),
        })
    });
    o::register_literal_ctor("bitvector", literal);

    prim!(b, "bitvector?", 1, 1, PURE, |c, a| Ok(Value::bool(is_bitvector(a[0]))));
    prim!(b, "make-bitvector", 1, 2, ALLOCATES | FRESH, |c, a| {
        let v = make_checked(super::size_arg(a[0])?)?;
        if a.len() > 1 && a[1].is_true() && a[1] != o::UNDEFINED {
            fill(v, true);
        }
        Ok(v)
    });
    prim!(b, "bitvector", 0, VARIADIC, ALLOCATES, |c, a| {
        let v = make(a.len());
        for (i, x) in a.iter().enumerate() {
            put(v, i, x.is_true());
        }
        Ok(v)
    });
    prim!(b, "list->bitvector", 1, 1, ALLOCATES, |c, a| {
        let l = super::proper_list(a[0], "list->bitvector", 1)?;
        let v = make(l.len());
        for (i, x) in l.iter().enumerate() {
            put(v, i, x.is_true());
        }
        Ok(v)
    });
    prim!(b, "bitvector-length", 1, 1, PURE, |c, a| Ok(Value::fix(len(bv_arg(a[0], "bitvector-length", 1)?) as i64)));
    prim!(b, "bitvector->list", 1, 1, ALLOCATES, |c, a| {
        let v = bv_arg(a[0], "bitvector->list", 1)?;
        let items: Vec<Value> = (0..len(v)).map(|i| Value::bool(get(v, i))).collect();
        Ok(o::list(&items))
    });
    prim!(b, "bitvector-bit-set?", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[0], "bitvector-bit-set?", 1)?;
        Ok(Value::bool(get(v, idx(v, a[1], "bitvector-bit-set?")?)))
    });
    prim!(b, "bitvector-bit-clear?", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[0], "bitvector-bit-clear?", 1)?;
        Ok(Value::bool(!get(v, idx(v, a[1], "bitvector-bit-clear?")?)))
    });
    prim!(b, "bitvector-set-bit!", 2, 2, writes(0), |c, a| {
        let v = mut_bitvector_arg(a[0], "bitvector-set-bit!", 1)?;
        put(v, idx(v, a[1], "bitvector-set-bit!")?, true);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-clear-bit!", 2, 2, writes(0), |c, a| {
        let v = mut_bitvector_arg(a[0], "bitvector-clear-bit!", 1)?;
        put(v, idx(v, a[1], "bitvector-clear-bit!")?, false);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-set-all-bits!", 1, 1, writes(0), |c, a| {
        fill(mut_bitvector_arg(a[0], "bitvector-set-all-bits!", 1)?, true);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-clear-all-bits!", 1, 1, writes(0), |c, a| {
        fill(mut_bitvector_arg(a[0], "bitvector-clear-all-bits!", 1)?, false);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-flip-all-bits!", 1, 1, 0, |c, a| {
        let v = mut_bitvector_arg(a[0], "bitvector-flip-all-bits!", 1)?;
        for w in words(v).iter_mut() {
            *w = !*w;
        }
        trim(v);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-count", 1, 1, PURE, |c, a| Ok(Value::fix(count(bv_arg(a[0], "bitvector-count", 1)?) as i64)));
    prim!(b, "bitvector-position", 2, 3, PURE, |c, a| {
        let v = bv_arg(a[0], "bitvector-position", 1)?;
        let bit = a[1].is_true();
        let start = match a.get(2) {
            Some(&s) if s != o::UNDEFINED => super::index_arg(s, len(v) + 1, "bitvector-position", 3)?,
            _ => 0,
        };
        Ok((start..len(v)).find(|&i| get(v, i) == bit).map(|i| Value::fix(i as i64)).unwrap_or(FALSE))
    });
    prim!(b, "bitvector-set-bits!", 2, 2, 0, |c, a| {
        let v = mut_bitvector_arg(a[0], "bitvector-set-bits!", 1)?;
        let k = bv_arg(a[1], "bitvector-set-bits!", 2)?;
        if len(k) > len(v) {
            return Err(Error::misc(None, "selection bitvector longer than target bitvector", vec![]));
        }
        for (w, x) in words(v).iter_mut().zip(words(k).iter()) {
            *w |= *x;
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-clear-bits!", 2, 2, 0, |c, a| {
        let v = mut_bitvector_arg(a[0], "bitvector-clear-bits!", 1)?;
        let k = bv_arg(a[1], "bitvector-clear-bits!", 2)?;
        if len(k) > len(v) {
            return Err(Error::misc(None, "selection bitvector longer than target bitvector", vec![]));
        }
        for (w, x) in words(v).iter_mut().zip(words(k).iter()) {
            *w &= !*x;
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-count-bits", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[0], "bitvector-count-bits", 1)?;
        let k = bv_arg(a[1], "bitvector-count-bits", 2)?;
        if len(k) > len(v) {
            return Err(Error::misc(None, "selection bitvector longer than target bitvector", vec![]));
        }
        let n: u32 = words(v).iter().zip(words(k).iter()).map(|(w, x)| (w & x).count_ones()).sum();
        Ok(Value::fix(n as i64))
    });
    prim!(b, "bitvector-copy", 1, 3, ALLOCATES, |c, a| {
        let v = bv_arg(a[0], "bitvector-copy", 1)?;
        let (start, end) = super::range_arg(a, 1, len(v))?;
        let r = make(end - start);
        for i in start..end {
            put(r, i - start, get(v, i));
        }
        Ok(r)
    });

    // Deprecated in 3.0 (deprecated.c) but still bound.
    prim!(b, "bitvector-ref", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[0], "bitvector-ref", 1)?;
        Ok(Value::bool(get(v, idx(v, a[1], "bitvector-ref")?)))
    });
    prim!(b, "bitvector-set!", 3, 3, 0, |c, a| {
        let v = mut_bitvector_arg(a[0], "bitvector-set!", 1)?;
        put(v, idx(v, a[1], "bitvector-set!")?, a[2].is_true());
        Ok(UNSPECIFIED)
    });
    prim!(b, "bitvector-fill!", 2, 2, 0, |c, a| {
        fill(mut_bitvector_arg(a[0], "bitvector-fill!", 1)?, a[1].is_true());
        Ok(UNSPECIFIED)
    });
    prim!(b, "bit-count", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[1], "bit-count", 2)?;
        let n = count(v);
        Ok(Value::fix(if a[0].is_true() { n } else { len(v) - n } as i64))
    });
    prim!(b, "bit-position", 3, 3, PURE, |c, a| {
        let v = bv_arg(a[1], "bit-position", 2)?;
        let bit = a[0].is_true();
        let start = super::index_arg(a[2], len(v) + 1, "bit-position", 3)?;
        Ok((start..len(v)).find(|&i| get(v, i) == bit).map(|i| Value::fix(i as i64)).unwrap_or(FALSE))
    });
    prim!(b, "bit-invert!", 1, 1, 0, |c, a| {
        let v = mut_bitvector_arg(a[0], "bit-invert!", 1)?;
        for w in words(v).iter_mut() {
            *w = !*w;
        }
        trim(v);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bit-set*!", 3, 3, 0, |c, a| {
        let v = mut_bitvector_arg(a[0], "bit-set*!", 1)?;
        let bit = a[2].is_true();
        for i in selected(v, a[1], "bit-set*!")? {
            put(v, i, bit);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "bit-count*", 3, 3, PURE, |c, a| {
        let v = bv_arg(a[0], "bit-count*", 1)?;
        let bit = a[2].is_true();
        let n = selected(v, a[1], "bit-count*")?.into_iter().filter(|&i| get(v, i) == bit).count();
        Ok(Value::fix(n as i64))
    });
    let _ = (TRUE, NIL);
}
