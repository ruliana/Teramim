//! Vectors plugin (the layout and inline instructions are kernel).

use super::{ALLOCATES, Builder, Error, FRESH, FRESH_LIST, PURE, R, VARIADIC, proper_list, vector_index, writes};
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
    prim!(b, "vector", 0, VARIADIC, ALLOCATES | FRESH, |_c, a| Ok(o::vector(a)));
    prim!(b, "make-vector", 1, 2, ALLOCATES | FRESH, |_c, a| {
        Ok(o::make_vector(super::vector_size(a[0])?, a.get(1).copied().unwrap_or(UNSPECIFIED)))
    });
    prim!(b, "vector-length", 1, 1, PURE, |_c, a| Ok(Value::fix(o::len_of(vec_arg(a[0], "vector-length")?) as i64)));
    prim!(b, "vector-ref", 2, 2, PURE, |_c, a| {
        let v = vec_arg(a[0], "vector-ref")?;
        Ok(o::get(v, vector_index(a[1], o::len_of(v), "vector-ref")?))
    });
    prim!(b, "vector-set!", 3, 3, writes(0), |_c, a| {
        if !o::is_mut(a[0], o::T_VECTOR) {
            return Err(Error::wrong_type("vector-set!", 1, "mutable vector", a[0]));
        }
        let i = vector_index(a[1], o::len_of(a[0]), "vector-set!")?;
        o::set(a[0], i, a[2]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "vector->list", 1, 1, ALLOCATES | FRESH_LIST, |_c, a| {
        if !o::is_vector(a[0]) {
            if let Some(items) = super::arrays::rank1_items(a[0]) {
                return Ok(o::list(&items));
            }
        }
        Ok(o::list(&o::vector_items(vec_arg(a[0], "vector->list")?)))
    });
    prim!(b, "list->vector", 1, 1, ALLOCATES | FRESH, |_c, a| Ok(o::vector(&proper_list(a[0], "list->vector", 1)?)));
    prim!(b, "vector-fill!", 2, 4, writes(0), |_c, a| {
        if !o::is_mut(a[0], o::T_VECTOR) {
            return Err(Error::wrong_type("vector-fill!", 1, "mutable vector", a[0]));
        }
        let (start, end) = super::range_arg(a, 2, o::len_of(a[0]))?;
        for i in start..end {
            o::set(a[0], i, a[1]);
        }
        Ok(UNSPECIFIED)
    });
    /// Elements [start, end) of `from` into `to` at `at`, one after the
    /// other from the first, or from the last: an overlap shows the order.
    fn move_items(to: Value, at: usize, from: Value, (start, end): (usize, usize), forward: bool) {
        let one = |i: usize| o::set(to, at + (i - start), o::get(from, i));
        if forward { (start..end).for_each(one) } else { (start..end).rev().for_each(one) }
    }
    prim!(b, "vector-copy!", 3, 5, writes(0), |_c, a| {
        const WHO: &str = "vector-copy!";
        if !o::is_mut(a[0], o::T_VECTOR) {
            return Err(Error::wrong_type(WHO, 1, "mutable vector", a[0]));
        }
        if !o::is_vector(a[2]) {
            return Err(Error::wrong_type(WHO, 3, "vector", a[2]));
        }
        let (room, len) = (o::len_of(a[0]), o::len_of(a[2]));
        let at = super::size_arg(a[1])?;
        // As `range_arg`, with this procedure's own errors.
        let bound = |i: usize, lo: usize, default: usize| -> R<usize> {
            let Some(&v) = a.get(i) else { return Ok(default) };
            let n = super::size_arg(v)?;
            if n < lo || n > len { Err(Error::out_of_range(WHO, i + 1, v)) } else { Ok(n) }
        };
        let start = bound(3, 0, 0)?;
        let end = bound(4, start, len)?;
        if at > room || end - start > room - at {
            return Err(Error::out_of_range(WHO, 2, a[1]));
        }
        move_items(a[0], at, a[2], (start, end), at <= start);
        Ok(UNSPECIFIED)
    });
    fn vector_move(a: &[Value], who: &str, forward: bool) -> R<Value> {
        let from = vec_arg(a[0], who)?;
        if !o::is_mut(a[3], o::T_VECTOR) {
            return Err(Error::wrong_type(who, 4, "mutable vector", a[3]));
        }
        let (start, end) = super::range_arg(a, 1, o::len_of(from))?;
        let at = super::in_range(a[4], 0, o::len_of(a[3]))?;
        if end - start > o::len_of(a[3]) - at {
            return Err(Error::out_of_range(who, 5, a[4]));
        }
        move_items(a[3], at, from, (start, end), forward);
        Ok(UNSPECIFIED)
    }
    prim!(b, "vector-move-left!", 5, 5, writes(3), |_c, a| vector_move(a, "vector-move-left!", true));
    prim!(b, "vector-move-right!", 5, 5, writes(3), |_c, a| vector_move(a, "vector-move-right!", false));
    prim!(b, "vector-copy", 1, 3, ALLOCATES | FRESH, |_c, a| {
        let items = if o::is_vector(a[0]) {
            o::vector_items(a[0])
        } else {
            super::arrays::rank1_items(a[0]).ok_or_else(|| Error::wrong_type("vector-copy", 1, "vector", a[0]))?
        };
        let (start, end) = super::range_arg(a, 1, items.len())?;
        Ok(o::vector(&items[start..end]))
    });
}
