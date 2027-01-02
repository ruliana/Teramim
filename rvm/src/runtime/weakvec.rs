//! Weak vectors (weak-vector.c): a length and a weak-value table indexed
//! by position. A slot whose object was collected reads as #f.

use super::{ALLOCATES, Builder, Error, PURE, R, READS_STATE, VARIADIC, to_ulong};
use crate::object::{self as o, FALSE, UNDEFINED, UNSPECIFIED, Value, hashtab as ht};
use crate::prim;
use crate::sync::OnceLock;

static T_WEAK_VECTOR: OnceLock<u16> = OnceLock::new();

fn ty() -> u16 {
    *T_WEAK_VECTOR.get().unwrap()
}

fn len(wv: Value) -> usize {
    o::get(wv, 0).fix_val() as usize
}

fn at(wv: Value, i: usize) -> Value {
    ht::lookup(o::get(wv, 1), Value::fix(i as i64)).expect(ht::OWN_KEYS).unwrap_or(FALSE)
}

/// Memory for one element: its table entry and bucket.
const WEAK_SLOT: usize = 64;

fn make(items: &[Value]) -> Value {
    let wv = o::alloc_object(ty(), 2, FALSE);
    o::set(wv, 0, Value::fix(items.len() as i64));
    let t = ht::make(ht::Kind::Eqv, ht::WEAK_VALUE, items.len());
    o::set(wv, 1, t);
    for (i, &x) in items.iter().enumerate() {
        ht::insert(t, Value::fix(i as i64), x).expect(ht::OWN_KEYS);
    }
    wv
}

fn print(wv: Value, write: bool, out: &mut String) {
    out.push_str("#w(");
    for i in 0..len(wv) {
        if i > 0 {
            out.push(' ');
        }
        crate::printer::print(at(wv, i), write, out);
    }
    out.push(')');
}

fn equal(a: Value, b: Value, rec: &mut dyn FnMut(Value, Value) -> o::Eq) -> o::Eq {
    Ok(len(a) == len(b) && o::all_equal((0..len(a)).rev(), |i| rec(at(a, i), at(b, i)))?)
}

fn arg(v: Value, who: &str) -> R<Value> {
    if o::is(v, ty()) { Ok(v) } else { Err(Error::wrong_type(who, 1, "weak vector", v)) }
}

fn index(wv: Value, i: Value, who: &str) -> R<usize> {
    match to_ulong(i) {
        Ok(n) if (n as usize) < len(wv) => Ok(n as usize),
        Ok(_) => Err(Error::value_out_of_range(who, i)),
        Err(_) => Err(Error::wrong_type_pos(who, 2, i)),
    }
}

pub fn register(b: &mut Builder) {
    T_WEAK_VECTOR.get_or_init(|| {
        o::register_type(o::TypeDesc { name: "weak-vector", scan: o::Scan::From(0), print: Some(print), equal: Some(equal) })
    });
    b.begin_extension("scm_init_weak_vector_builtins");
    prim!(b, "make-weak-vector", 1, 2, ALLOCATES | READS_STATE, |_c, a| {
        let n = super::size_arg(a[0])?;
        // weak-vector.c: the byte count of the slots.
        if n > (usize::MAX >> 4) {
            return Err(Error::out_of_range("make-weak-vector", 1, a[0]));
        }
        super::room(n, WEAK_SLOT)?;
        let fill = match a.get(1) {
            Some(&v) if v != UNDEFINED => v,
            _ => UNSPECIFIED,
        };
        Ok(make(&vec![fill; n]))
    });
    prim!(b, "weak-vector", 0, VARIADIC, ALLOCATES | READS_STATE, |_c, a| Ok(make(a)));
    prim!(b, "list->weak-vector", 1, 1, ALLOCATES | READS_STATE, |_c, a| {
        let items = o::list_to_vec(a[0]).ok_or_else(|| Error::wrong_type_pos("weak-vector", 1, a[0]))?;
        Ok(make(&items))
    });
    prim!(b, "weak-vector?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is(a[0], ty()))));
    prim!(b, "weak-vector-length", 1, 1, ALLOCATES, |_c, a| Ok(o::get(arg(a[0], "weak-vector-length")?, 0)));
    prim!(b, "weak-vector-ref", 2, 2, ALLOCATES | READS_STATE, |_c, a| {
        let wv = arg(a[0], "weak-vector-ref")?;
        Ok(at(wv, index(wv, a[1], "weak-vector-ref")?))
    });
    prim!(b, "weak-vector-set!", 3, 3, 0, |_c, a| {
        let wv = arg(a[0], "weak-vector-set!")?;
        ht::insert(o::get(wv, 1), Value::fix(index(wv, a[1], "weak-vector-set!")? as i64), a[2])?;
        Ok(UNSPECIFIED)
    });
    b.end_extension();
}
