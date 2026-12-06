//! Pairs and lists plugin.

use super::{ALLOCATES, Builder, Error, PURE, R, VARIADIC, int_arg, proper_list};
use crate::object::{self as o, FALSE, NIL, TRUE, Value, car, cons, eqv, equal, get, is_pair, list, list_with_tail};
use crate::prim;

fn pair_parts(v: Value, who: &str) -> R<(Value, Value)> {
    if is_pair(v) {
        Ok((get(v, 0), get(v, 1)))
    } else {
        Err(Error::wrong_type(who, 1, "pair", v))
    }
}

fn cxr(v: Value, path: &str, who: &str) -> R<Value> {
    let mut v = v;
    for c in path.chars().rev() {
        let (a, d) = pair_parts(v, who)?;
        v = if c == 'a' { a } else { d };
    }
    Ok(v)
}

fn mem_generic(x: Value, l: Value, eq: fn(Value, Value) -> bool) -> Value {
    let mut l = l;
    while is_pair(l) {
        if eq(x, get(l, 0)) {
            return l;
        }
        l = get(l, 1);
    }
    FALSE
}

fn ass_generic(x: Value, l: Value, eq: fn(Value, Value) -> bool) -> Value {
    let mut l = l;
    while is_pair(l) {
        let e = get(l, 0);
        if let Some(k) = car(e) {
            if eq(x, k) {
                return e;
            }
        }
        l = get(l, 1);
    }
    FALSE
}

pub fn register(b: &mut Builder) {
    prim!(b, "cons", 2, 2, ALLOCATES, |_c, a| Ok(cons(a[0], a[1])));
    prim!(b, "car", 1, 1, PURE, |_c, a| Ok(pair_parts(a[0], "car")?.0));
    prim!(b, "cdr", 1, 1, PURE, |_c, a| Ok(pair_parts(a[0], "cdr")?.1));
    prim!(b, "caar", 1, 1, PURE, |_c, a| cxr(a[0], "aa", "caar"));
    prim!(b, "cadr", 1, 1, PURE, |_c, a| cxr(a[0], "ad", "cadr"));
    prim!(b, "cdar", 1, 1, PURE, |_c, a| cxr(a[0], "da", "cdar"));
    prim!(b, "cddr", 1, 1, PURE, |_c, a| cxr(a[0], "dd", "cddr"));
    prim!(b, "caddr", 1, 1, PURE, |_c, a| cxr(a[0], "add", "caddr"));
    prim!(b, "cdddr", 1, 1, PURE, |_c, a| cxr(a[0], "ddd", "cdddr"));
    prim!(b, "cadddr", 1, 1, PURE, |_c, a| cxr(a[0], "addd", "cadddr"));
    prim!(b, "set-car!", 2, 2, 0, |_c, a| {
        if !o::is_mut(a[0], o::T_PAIR) {
            return Err(Error::wrong_type("set-car!", 1, "mutable pair", a[0]));
        }
        o::set(a[0], 0, a[1]);
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "set-cdr!", 2, 2, 0, |_c, a| {
        if !o::is_mut(a[0], o::T_PAIR) {
            return Err(Error::wrong_type("set-cdr!", 1, "mutable pair", a[0]));
        }
        o::set(a[0], 1, a[1]);
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "list", 0, VARIADIC, ALLOCATES, |_c, a| Ok(list(a)));
    prim!(b, "cons*", 1, VARIADIC, ALLOCATES, |_c, a| Ok(list_with_tail(&a[..a.len() - 1], a[a.len() - 1])));
    prim!(b, "length", 1, 1, PURE, |_c, a| Ok(Value::fix(proper_list(a[0], "length", 1)?.len() as i64)));
    prim!(b, "append", 0, VARIADIC, ALLOCATES, |_c, a| {
        if a.is_empty() {
            return Ok(NIL);
        }
        let mut acc = a[a.len() - 1];
        for (i, &l) in a[..a.len() - 1].iter().enumerate().rev() {
            acc = list_with_tail(&proper_list(l, "append", i + 1)?, acc);
        }
        Ok(acc)
    });
    prim!(b, "append!", 0, VARIADIC, ALLOCATES, |_c, a| {
        if a.is_empty() {
            return Ok(NIL);
        }
        let mut acc = a[a.len() - 1];
        for (i, &l) in a[..a.len() - 1].iter().enumerate().rev() {
            acc = list_with_tail(&proper_list(l, "append!", i + 1)?, acc);
        }
        Ok(acc)
    });
    prim!(b, "reverse", 1, 1, ALLOCATES, |_c, a| {
        let mut acc = NIL;
        for x in proper_list(a[0], "reverse", 1)? {
            acc = cons(x, acc);
        }
        Ok(acc)
    });
    prim!(b, "reverse!", 1, 2, ALLOCATES, |_c, a| {
        let mut acc = a.get(1).copied().unwrap_or(NIL);
        for x in proper_list(a[0], "reverse!", 1)? {
            acc = cons(x, acc);
        }
        Ok(acc)
    });
    prim!(b, "list-copy", 1, 1, ALLOCATES, |_c, a| Ok(list(&proper_list(a[0], "list-copy", 1)?)));
    prim!(b, "list-tail", 2, 2, PURE, |_c, a| {
        let mut l = a[0];
        for _ in 0..int_arg(a[1], "list-tail", 2)? {
            l = pair_parts(l, "list-tail")?.1;
        }
        Ok(l)
    });
    prim!(b, "list-ref", 2, 2, PURE, |_c, a| {
        let mut l = a[0];
        for _ in 0..int_arg(a[1], "list-ref", 2)? {
            l = pair_parts(l, "list-ref")?.1;
        }
        Ok(pair_parts(l, "list-ref")?.0)
    });
    prim!(b, "last-pair", 1, 1, PURE, |_c, a| {
        let mut l = a[0];
        while is_pair(l) && is_pair(get(l, 1)) {
            l = get(l, 1);
        }
        Ok(l)
    });
    prim!(b, "memq", 2, 2, PURE, |_c, a| Ok(mem_generic(a[0], a[1], |x, y| x == y)));
    prim!(b, "memv", 2, 2, PURE, |_c, a| Ok(mem_generic(a[0], a[1], eqv)));
    prim!(b, "member", 2, 2, PURE, |_c, a| Ok(mem_generic(a[0], a[1], equal)));
    prim!(b, "assq", 2, 2, PURE, |_c, a| Ok(ass_generic(a[0], a[1], |x, y| x == y)));
    prim!(b, "assv", 2, 2, PURE, |_c, a| Ok(ass_generic(a[0], a[1], eqv)));
    prim!(b, "assoc", 2, 2, PURE, |_c, a| Ok(ass_generic(a[0], a[1], equal)));
    prim!(b, "eq?", 2, 2, PURE, |_c, a| Ok(Value::bool(a[0] == a[1])));
    prim!(b, "eqv?", 2, 2, PURE, |_c, a| Ok(Value::bool(eqv(a[0], a[1]))));
    prim!(b, "equal?", 2, 2, PURE, |_c, a| Ok(Value::bool(equal(a[0], a[1]))));
    prim!(b, "not", 1, 1, PURE, |_c, a| Ok(Value::bool(!a[0].is_true())));
    prim!(b, "null?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == NIL)));
    prim!(b, "pair?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_pair(a[0]))));
    prim!(b, "list?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::list_to_vec(a[0]).is_some())));
    prim!(b, "boolean?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == TRUE || a[0] == FALSE)));
    prim!(b, "procedure?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_procedure(a[0]))));
}
