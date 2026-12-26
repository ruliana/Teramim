//! Hash table primitives (libguile/hashtab.c, hash.c). The table itself
//! is the kernel's `object::hashtab`; iteration with Scheme procedures is
//! in runtime/kernel.scm.

use super::{ALLOCATES, Builder, COMPARES, Error, FRESH, PURE, R, READS_STATE, writes};
use crate::object::{self as o, hashtab as ht, hashtab::Kind, FALSE, NIL, UNSPECIFIED, Value};
use crate::prim;

fn table(v: Value, who: &str) -> R<Value> {
    if ht::is_table(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "hash-table", v)) }
}

/// Guile refuses handle access on weak tables.
fn strong_table(v: Value, who: &str) -> R<Value> {
    if ht::is_table(v) && !ht::is_weak_table(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "hash-table", v)) }
}

fn size_arg(a: &[Value]) -> R<usize> {
    a.first().map_or(Ok(0), |&v| super::to_ulong(v).map(|n| n as usize))
}

/// libguile's scm_to_unsigned_integer (size, 1, ULONG_MAX).
pub fn bound_arg(v: Value) -> R<u64> {
    match super::to_ulong(v)? {
        0 => Err(Error::throw(
            "out-of-range",
            None,
            "Value out of range ~S to< ~S: ~S",
            vec![Value::fix(1), super::numbers::from_u64(u64::MAX), v],
            Some(vec![v]),
        )),
        n => Ok(n),
    }
}

// ------------------------------------------------------------ hash, hashv, hashq
//
// Guile's values (hash.c), which Guile keeps stable in a stable series
// (`module-gensym' names carry them): Guile's bits for immediates, Jenkins
// string hashes, its mix for pairs and vectors. Tables hash with the same
// function, as Guile's do (scm_ihash), so a program may fill a table with
// `hashx-set!' and `hash' and read it with `hash-ref'. What has no stable
// value in Guile (an address) takes rvm's.

/// The hash of `v` for `kind`'s equality, before the bound.
pub fn guile_hash(kind: Kind, v: Value) -> u64 {
    match kind {
        Kind::Equal => guile_ihash(v, 10),
        Kind::Eqv if o::is_flonum(v) || v.is_heap() && super::numbers::get(v).is_some() => guile_ihash(v, 10),
        _ => guile_bits(v).map_or_else(|| ihashq(ht::hash_eq(v)), ihashq),
    }
}

/// libguile's scm_raw_ihashq (Thomas Wang's 64-bit integer hash).
fn ihashq(key: u64) -> u64 {
    let mut key = (!key).wrapping_add(key << 21);
    key ^= key >> 24;
    key = key.wrapping_add(key << 3).wrapping_add(key << 8);
    key ^= key >> 14;
    key = key.wrapping_add(key << 2).wrapping_add(key << 4);
    key ^= key >> 28;
    key = key.wrapping_add(key << 31);
    key >> 2
}

/// The SCM bits of an immediate in Guile, or None for a heap object.
fn guile_bits(v: Value) -> Option<u64> {
    let flag = |n: u64| (n << 8) | 4;
    Some(match v {
        _ if v.is_fix() => ((v.fix_val() as u64) << 2) | 2,
        _ if v.is_char() => ((v.char_val() as u64) << 8) | 0x0c,
        FALSE => flag(0),
        o::ELISP_NIL => flag(1),
        NIL => flag(3),
        o::TRUE => flag(4),
        UNSPECIFIED => flag(8),
        o::UNDEFINED => flag(9),
        o::EOF => flag(10),
        _ => return None,
    })
}

/// libguile's scm_raw_ihash.
fn guile_ihash(v: Value, depth: usize) -> u64 {
    use super::numbers::{self as n, Num};
    if let Some(bits) = guile_bits(v) {
        return ihashq(bits);
    }
    if let Some(num) = n::get(v) {
        let int = match &num {
            Num::I(i) => Some(dashu_int::IBig::from(*i)),
            Num::B(b) => Some(b.clone()),
            Num::F(f) if f.is_finite() && f.fract() == 0.0 => Some(dashu_int::IBig::try_from(*f).unwrap_or_default()),
            _ => None,
        };
        return match int {
            Some(i) => {
                let m = dashu_int::IBig::from(o::FIX_MAX);
                ihashq(u64::try_from(((i % &m) + &m) % &m).unwrap_or(0))
            }
            None => o::guile_string_hash(&n::num_to_string(&num, 10)),
        };
    }
    if !v.is_heap() {
        return ihashq(ht::hash_eq(v));
    }
    match o::type_of(v) {
        o::T_STRING => o::guile_string_value_hash(v),
        o::T_SYMBOL => o::symbol_hash(v),
        o::T_KEYWORD => o::symbol_hash(o::get(v, 0)),
        o::T_PAIR if depth > 0 => guile_ihash(o::get(v, 0), depth / 2) ^ guile_ihash(o::get(v, 1), depth / 2),
        o::T_PAIR => ihashq(0),
        o::T_VECTOR => {
            let len = o::len_of(v);
            let mut h = ihashq(((len as u64) << 8) | 0x0d);
            if len > 0 {
                for i in (0..depth / 2).rev() {
                    h ^= guile_ihash(o::get(v, (h % len as u64) as usize), i);
                }
            }
            h
        }
        _ => ihashq(ht::hash_equal(v)),
    }
}

fn bounded(kind: Kind, a: &[Value]) -> R<Value> {
    Ok(super::numbers::from_u64(guile_hash(kind, a[0]) % bound_arg(a[1])?))
}

macro_rules! family {
    ($b:expr, $kind:expr, $eq:expr, $ref:expr, $set:expr, $rem:expr, $get:expr, $create:expr) => {{
        prim!($b, $ref, 2, 3, ALLOCATES | $eq, |c, a| {
            let t = table(a[0], $ref)?;
            check_kind(t, $kind, $ref)?;
            Ok(ht::lookup(t, a[1])?.unwrap_or(a.get(2).copied().unwrap_or(FALSE)))
        });
        prim!($b, $set, 3, 3, writes(0) | $eq, |c, a| {
            let t = table(a[0], $set)?;
            check_kind(t, $kind, $set)?;
            ht::insert(t, a[1], a[2])?;
            Ok(a[2])
        });
        prim!($b, $rem, 2, 2, writes(0) | $eq, |c, a| {
            let t = table(a[0], $rem)?;
            check_kind(t, $kind, $rem)?;
            Ok(ht::remove(t, a[1])?.unwrap_or(FALSE))
        });
        prim!($b, $get, 2, 2, ALLOCATES | $eq, |c, a| {
            let t = strong_table(a[0], "scm_hash_fn_get_handle")?;
            check_kind(t, $kind, $get)?;
            Ok(ht::get_handle(t, a[1])?.unwrap_or(FALSE))
        });
        prim!($b, $create, 3, 3, $eq, |c, a| {
            let t = strong_table(a[0], "scm_hash_fn_create_handle_x")?;
            check_kind(t, $kind, $create)?;
            Ok(ht::create_handle(t, a[1], a[2])?)
        });
    }};
}

/// Guile does not record a table's kind: the accessor decides. Our table
/// hashes by its kind, so a mismatched accessor would miss entries; adopt
/// the accessor's kind while the table is empty, else rehash once.
fn check_kind(t: Value, k: Kind, _who: &str) -> R<()> {
    if ht::kind(t) != k {
        ht::set_kind(t, k);
    }
    Ok(())
}

pub fn register(b: &mut Builder) {
    prim!(b, "make-hash-table", 0, 1, ALLOCATES | FRESH, |c, a| Ok(ht::make(
        Kind::Equal,
        0,
        size_arg(a)?
    )));
    prim!(b, "make-weak-key-hash-table", 0, 1, ALLOCATES | READS_STATE, |c, a| Ok(ht::make(
        Kind::Equal,
        ht::WEAK_KEY,
        size_arg(a)?
    )));
    prim!(b, "make-weak-value-hash-table", 0, 1, ALLOCATES | READS_STATE, |c, a| Ok(ht::make(
        Kind::Equal,
        ht::WEAK_VALUE,
        size_arg(a)?
    )));
    prim!(b, "make-doubly-weak-hash-table", 0, 1, ALLOCATES | READS_STATE, |c, a| Ok(ht::make(
        Kind::Equal,
        ht::WEAK_KEY | ht::WEAK_VALUE,
        size_arg(a)?
    )));
    prim!(b, "hash-table?", 1, 1, PURE, |c, a| Ok(Value::bool(ht::is_table(a[0]))));
    prim!(b, "weak-key-hash-table?", 1, 1, PURE, |c, a| Ok(Value::bool(
        ht::is_table(a[0]) && ht::weakness(a[0]) == ht::WEAK_KEY
    )));
    prim!(b, "weak-value-hash-table?", 1, 1, PURE, |c, a| Ok(Value::bool(
        ht::is_table(a[0]) && ht::weakness(a[0]) == ht::WEAK_VALUE
    )));
    prim!(b, "doubly-weak-hash-table?", 1, 1, PURE, |c, a| Ok(Value::bool(
        ht::is_table(a[0]) && ht::weakness(a[0]) == ht::WEAK_KEY | ht::WEAK_VALUE
    )));
    family!(b, Kind::Eq, 0, "hashq-ref", "hashq-set!", "hashq-remove!", "hashq-get-handle", "hashq-create-handle!");
    family!(b, Kind::Eqv, 0, "hashv-ref", "hashv-set!", "hashv-remove!", "hashv-get-handle", "hashv-create-handle!");
    family!(b, Kind::Equal, COMPARES, "hash-ref", "hash-set!", "hash-remove!", "hash-get-handle", "hash-create-handle!");
    prim!(b, "hash-clear!", 1, 1, writes(0), |c, a| {
        ht::clear(table(a[0], "hash-clear!")?);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%hash-handles", 1, 1, ALLOCATES | READS_STATE, |c, a| Ok(o::list(&ht::handles(table(a[0], "hash-fold")?))));
    prim!(b, "%hash-reverse-lookup", 2, 2, 0, |c, a| {
        let t = table(a[0], "module-reverse-lookup")?;
        for h in ht::handles(t) {
            if o::get(h, 1) == a[1] {
                return Ok(o::get(h, 0));
            }
        }
        Ok(FALSE)
    });
    // The bucket vector of a table with handles; the caller names the
    // libguile function that refuses a weak table.
    prim!(b, "%hashx-buckets", 1, 2, 0, |c, a| {
        let who = match a.get(1) { Some(&w) => super::system::str_arg(w, "%hashx-buckets", 2)?, None => "hashx-ref".into() };
        Ok(ht::buckets(strong_table(a[0], &who)?))
    });
    prim!(b, "%hashx-count!", 2, 2, 0, |c, a| {
        // The size to rehash to, or #f.
        let size = ht::add_count(table(a[0], "hashx-set!")?, super::int_arg(a[1], "hashx-set!", 2)?);
        Ok(size.map_or(FALSE, |n| Value::fix(n as i64)))
    });
    prim!(b, "%hashx-set-buckets!", 2, 2, 0, |c, a| {
        ht::set_buckets(strong_table(a[0], "hashx-set!")?, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%weak-table?", 1, 1, PURE, |c, a| Ok(Value::bool(ht::is_weak_table(a[0]))));
    prim!(b, "hashq", 2, 2, PURE | READS_STATE, |c, a| bounded(Kind::Eq, a));
    prim!(b, "hashv", 2, 2, PURE | READS_STATE, |c, a| bounded(Kind::Eqv, a));
    prim!(b, "hash", 2, 2, PURE, |c, a| bounded(Kind::Equal, a));
    let _ = NIL;
}
