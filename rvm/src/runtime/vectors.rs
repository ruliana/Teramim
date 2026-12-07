//! Vectors plugin (the layout and inline instructions are kernel).

use super::{ALLOCATES, Builder, Error, PURE, R, VARIADIC, index_arg, int_arg, proper_list};
use crate::object::{self as o, UNSPECIFIED, Value};
use crate::prim;

fn vec_arg(v: Value, who: &str) -> R<Value> {
    if o::is_vector(v) {
        Ok(v)
    } else {
        Err(Error::wrong_type(who, 1, "vector", v))
    }
}

pub fn register(b: &mut Builder) {
    prim!(b, "vector?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_vector(a[0]))));
    prim!(b, "vector", 0, VARIADIC, ALLOCATES, |_c, a| Ok(o::vector(a)));
    prim!(b, "make-vector", 1, 2, ALLOCATES, |_c, a| {
        let n = int_arg(a[0], "make-vector", 1)?;
        if n < 0 {
            return Err(Error::out_of_range("make-vector", 1, a[0]));
        }
        Ok(o::make_vector(n as usize, a.get(1).copied().unwrap_or(UNSPECIFIED)))
    });
    prim!(b, "vector-length", 1, 1, PURE, |_c, a| Ok(Value::fix(o::len_of(vec_arg(a[0], "vector-length")?) as i64)));
    prim!(b, "vector-ref", 2, 2, PURE, |_c, a| {
        let v = vec_arg(a[0], "vector-ref")?;
        Ok(o::get(v, index_arg(a[1], o::len_of(v), "vector-ref", 2)?))
    });
    prim!(b, "vector-set!", 3, 3, 0, |_c, a| {
        if !o::is_mut(a[0], o::T_VECTOR) {
            return Err(Error::wrong_type("vector-set!", 1, "mutable vector", a[0]));
        }
        let i = index_arg(a[1], o::len_of(a[0]), "vector-set!", 2)?;
        o::set(a[0], i, a[2]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "vector->list", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_vector(a[0]) {
            if let Some(items) = super::arrays::rank1_items(a[0]) {
                return Ok(o::list(&items));
            }
        }
        Ok(o::list(&o::vector_items(vec_arg(a[0], "vector->list")?)))
    });
    prim!(b, "list->vector", 1, 1, ALLOCATES, |_c, a| Ok(o::vector(&proper_list(a[0], "list->vector", 1)?)));
    prim!(b, "vector-fill!", 2, 2, 0, |_c, a| {
        if !o::is_mut(a[0], o::T_VECTOR) {
            return Err(Error::wrong_type("vector-fill!", 1, "mutable vector", a[0]));
        }
        for i in 0..o::len_of(a[0]) {
            o::set(a[0], i, a[1]);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "vector-copy", 1, 3, ALLOCATES, |_c, a| {
        let items = if o::is_vector(a[0]) {
            o::vector_items(a[0])
        } else {
            super::arrays::rank1_items(a[0]).ok_or_else(|| Error::wrong_type("vector-copy", 1, "vector", a[0]))?
        };
        let n = items.len();
        let start = match a.get(1) {
            Some(&s) => { let k = int_arg(s, "vector-copy", 2)?; if k < 0 || k as usize > n { return Err(Error::out_of_range("vector-copy", 2, s)); } k as usize }
            None => 0,
        };
        let end = match a.get(2) {
            Some(&e) => { let k = int_arg(e, "vector-copy", 3)?; if k < start as i64 || k as usize > n { return Err(Error::out_of_range("vector-copy", 3, e)); } k as usize }
            None => n,
        };
        Ok(o::vector(&items[start..end]))
    });
}
