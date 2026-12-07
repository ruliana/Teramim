//! Hash table primitives (libguile/hashtab.c, hash.c). The table itself
//! is the kernel's `object::hashtab`; iteration with Scheme procedures is
//! in runtime/kernel.scm.

use super::{Builder, Error, R, ALLOCATES, PURE};
use crate::object::{self as o, hashtab as ht, hashtab::Kind, FALSE, NIL, UNSPECIFIED, Value};
use crate::prim;

fn table(v: Value, who: &str) -> R<Value> {
    if ht::is_table(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "hash-table", v)) }
}

/// Guile refuses handle access on weak tables.
fn strong_table(v: Value, who: &str) -> R<Value> {
    if ht::is_table(v) && !ht::is_weak_table(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "hash-table", v)) }
}

fn size_arg(a: &[Value], i: usize, who: &str) -> R<usize> {
    match a.get(i) {
        None => Ok(31),
        Some(v) => Ok(super::int_arg(*v, who, i + 1)?.max(0) as usize),
    }
}

fn bounded(kind: Kind, a: &[Value], who: &str) -> R<Value> {
    let n = super::int_arg(a[1], who, 2)?;
    if n <= 0 {
        return Err(Error::out_of_range(who, 2, a[1]));
    }
    Ok(Value::fix((ht::hash_for(kind, a[0]).0 % n as u64) as i64))
}

macro_rules! family {
    ($b:expr, $kind:expr, $ref:expr, $set:expr, $rem:expr, $get:expr, $create:expr) => {{
        prim!($b, $ref, 2, 3, 0, |c, a| {
            let t = table(a[0], $ref)?;
            check_kind(t, $kind, $ref)?;
            Ok(ht::lookup(t, a[1]).unwrap_or(a.get(2).copied().unwrap_or(FALSE)))
        });
        prim!($b, $set, 3, 3, ALLOCATES, |c, a| {
            let t = table(a[0], $set)?;
            check_kind(t, $kind, $set)?;
            ht::insert(t, a[1], a[2]);
            Ok(a[2])
        });
        prim!($b, $rem, 2, 2, 0, |c, a| {
            let t = table(a[0], $rem)?;
            check_kind(t, $kind, $rem)?;
            Ok(ht::remove(t, a[1]).unwrap_or(FALSE))
        });
        prim!($b, $get, 2, 2, 0, |c, a| {
            let t = strong_table(a[0], "scm_hash_fn_get_handle")?;
            check_kind(t, $kind, $get)?;
            Ok(ht::get_handle(t, a[1]).unwrap_or(FALSE))
        });
        prim!($b, $create, 3, 3, ALLOCATES, |c, a| {
            let t = strong_table(a[0], "scm_hash_fn_create_handle_x")?;
            check_kind(t, $kind, $create)?;
            Ok(ht::create_handle(t, a[1], a[2]))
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
    prim!(b, "make-hash-table", 0, 1, ALLOCATES, |c, a| Ok(ht::make(
        Kind::Equal,
        0,
        size_arg(a, 0, "make-hash-table")?
    )));
    prim!(b, "make-weak-key-hash-table", 0, 1, ALLOCATES, |c, a| Ok(ht::make(
        Kind::Equal,
        ht::WEAK_KEY,
        size_arg(a, 0, "make-weak-key-hash-table")?
    )));
    prim!(b, "make-weak-value-hash-table", 0, 1, ALLOCATES, |c, a| Ok(ht::make(
        Kind::Equal,
        ht::WEAK_VALUE,
        size_arg(a, 0, "make-weak-value-hash-table")?
    )));
    prim!(b, "make-doubly-weak-hash-table", 0, 1, ALLOCATES, |c, a| Ok(ht::make(
        Kind::Equal,
        ht::WEAK_KEY | ht::WEAK_VALUE,
        size_arg(a, 0, "make-doubly-weak-hash-table")?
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
    family!(b, Kind::Eq, "hashq-ref", "hashq-set!", "hashq-remove!", "hashq-get-handle", "hashq-create-handle!");
    family!(b, Kind::Eqv, "hashv-ref", "hashv-set!", "hashv-remove!", "hashv-get-handle", "hashv-create-handle!");
    family!(b, Kind::Equal, "hash-ref", "hash-set!", "hash-remove!", "hash-get-handle", "hash-create-handle!");
    prim!(b, "hash-clear!", 1, 1, 0, |c, a| {
        ht::clear(table(a[0], "hash-clear!")?);
        Ok(UNSPECIFIED)
    });
    prim!(b, "hash-count-entries", 1, 1, 0, |c, a| Ok(Value::fix(ht::count(table(a[0], "hash-count")?) as i64)));
    prim!(b, "%hash-handles", 1, 1, ALLOCATES, |c, a| Ok(o::list(&ht::handles(table(a[0], "hash-fold")?))));
    prim!(b, "%hash-reverse-lookup", 2, 2, 0, |c, a| {
        let t = table(a[0], "module-reverse-lookup")?;
        for h in ht::handles(t) {
            if o::get(h, 1) == a[1] {
                return Ok(o::get(h, 0));
            }
        }
        Ok(FALSE)
    });
    prim!(b, "%hashx-buckets", 1, 1, 0, |c, a| Ok(ht::buckets(strong_table(a[0], "hashx-ref")?)));
    prim!(b, "hashq", 2, 2, PURE, |c, a| bounded(Kind::Eq, a, "hashq"));
    prim!(b, "hashv", 2, 2, PURE, |c, a| bounded(Kind::Eqv, a, "hashv"));
    prim!(b, "hash", 2, 2, PURE, |c, a| bounded(Kind::Equal, a, "hash"));
    let _ = NIL;
}
