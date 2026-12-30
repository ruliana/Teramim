//! Pairs and lists plugin.

use super::{ALLOCATES, Builder, COMPARES, EVERY_PAIR, Error, FRESH_LIST, PURE, R, VARIADIC, writes};
use crate::object::{self as o, FALSE, NIL, TRUE, Value, car, cons, equal, get, is_pair, list, list_with_tail};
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

/// A copy of the list `l`, the argument `pos` of `who`, that ends in `tail`.
fn copy_onto(l: Value, tail: Value, who: &str, pos: usize) -> R<Value> {
    o::copy_onto(l, tail).ok_or_else(|| Error::wrong_type(who, pos, "list", l))
}

/// The equalities the list operations take.
fn eq_(a: Value, b: Value) -> o::Eq {
    Ok(a == b)
}
fn eqv(a: Value, b: Value) -> o::Eq {
    Ok(o::eqv(a, b))
}

/// memq, memv, member (list.c): the list must end in ().
#[inline(always)]
fn mem_generic(x: Value, l0: Value, eq: impl Fn(Value, Value) -> o::Eq, who: &str) -> R<Value> {
    // `slow` goes at half the speed: they meet only on a circular list.
    let (mut l, mut slow, mut step) = (l0, l0, false);
    while is_pair(l) {
        if eq(x, get(l, 0))? {
            return Ok(l);
        }
        l = get(l, 1);
        if step {
            slow = get(slow, 1);
            if l == slow {
                break;
            }
        }
        step = !step;
    }
    if l == NIL || l == o::ELISP_NIL { Ok(FALSE) } else { Err(Error::wrong_type(who, 2, "list", l0)) }
}

/// assq, assv, assoc (alist.c): every element up to the match must be a
/// pair and the list must end in (). The sloppy forms are `assf` below.
#[inline(always)]
fn ass_generic(x: Value, l0: Value, eq: impl Fn(Value, Value) -> o::Eq, who: &str) -> R<Value> {
    let mut l = l0;
    while is_pair(l) {
        let e = get(l, 0);
        match car(e) {
            Some(k) => {
                if eq(x, k)? {
                    return Ok(e);
                }
            }
            None => return Err(Error::wrong_type(who, 2, "association list", l0)),
        }
        l = get(l, 1);
    }
    if l == NIL || l == o::ELISP_NIL { Ok(FALSE) } else { Err(Error::wrong_type(who, 2, "association list", l0)) }
}

pub fn memq(x: Value, l: Value) -> R<Value> {
    mem_generic(x, l, eq_, "memq")
}
pub fn assq(x: Value, l: Value) -> R<Value> {
    ass_generic(x, l, eq_, "assq")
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
    prim!(b, "set-car!", 2, 2, writes(0), |_c, a| {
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
    prim!(b, "list", 0, VARIADIC, ALLOCATES | FRESH_LIST, |_c, a| Ok(list(a)));
    prim!(b, "cons*", 1, VARIADIC, ALLOCATES, |_c, a| Ok(list_with_tail(&a[..a.len() - 1], a[a.len() - 1])));
    prim!(b, "length", 1, 1, PURE, |_c, a| {
        o::list_len(a[0]).map(|n| Value::fix(n as i64)).ok_or_else(|| Error::wrong_type_pos("length", 1, a[0]))
    });
    prim!(b, "append", 0, VARIADIC, ALLOCATES, |_c, a| {
        if a.is_empty() {
            return Ok(NIL);
        }
        let mut acc = a[a.len() - 1];
        for (i, &l) in a[..a.len() - 1].iter().enumerate().rev() {
            acc = copy_onto(l, acc, "append", i + 1)?;
        }
        Ok(acc)
    });
    /// Guile's scm_last_pair, with its circularity check.
    fn last_pair(l: Value) -> R<Value> {
        let (mut lst, mut tortoise) = (l, l);
        loop {
            let ahead = get(lst, 1);
            if !is_pair(ahead) {
                return Ok(lst);
            }
            lst = ahead;
            let ahead = get(lst, 1);
            if !is_pair(ahead) {
                return Ok(lst);
            }
            lst = ahead;
            tortoise = get(tortoise, 1);
            if lst == tortoise {
                return Err(Error::misc(Some("last-pair"), "Circular structure in position 1: ~S", vec![lst]));
            }
        }
    }
    prim!(b, "append!", 0, VARIADIC, 0, |_c, a| {
        // Guile's scm_append_x: splice in place.
        let Some(&last_arg) = a.last() else { return Ok(NIL) };
        let mut ret: Option<Value> = None;
        let mut loc: Option<Value> = None; // pair whose cdr receives the next list
        let put = |x: Value, ret: &mut Option<Value>, loc: Option<Value>| match loc {
            Some(p) => o::set(p, 1, x),
            None => *ret = Some(x),
        };
        for (i, &l) in a[..a.len() - 1].iter().enumerate() {
            put(l, &mut ret, loc);
            if l != NIL && l != o::ELISP_NIL {
                if !is_pair(l) {
                    return Err(Error::wrong_type("append!", i + 1, "pair", l));
                }
                let lp = last_pair(l)?;
                let t = get(lp, 1);
                if t != NIL && t != o::ELISP_NIL {
                    return Err(Error::wrong_type("append!", i + 1, "empty list", t));
                }
                loc = Some(lp);
            }
        }
        put(last_arg, &mut ret, loc);
        Ok(ret.unwrap())
    });
    prim!(b, "reverse", 1, 1, ALLOCATES | FRESH_LIST, |_c, a| {
        o::list_len(a[0]).ok_or_else(|| Error::wrong_type("reverse", 1, "list", a[0]))?;
        let (mut acc, mut l) = (NIL, a[0]);
        while is_pair(l) {
            acc = cons(get(l, 0), acc);
            l = get(l, 1);
        }
        Ok(acc)
    });
    prim!(b, "reverse!", 1, 2, writes(0) | EVERY_PAIR | FRESH_LIST, |_c, a| {
        o::list_len(a[0]).ok_or_else(|| Error::wrong_type("reverse!", 1, "list", a[0]))?;
        let mut acc = a.get(1).copied().unwrap_or(NIL);
        let mut l = a[0];
        while is_pair(l) {
            let next = get(l, 1);
            o::set(l, 1, acc);
            acc = l;
            l = next;
        }
        Ok(acc)
    });
    prim!(b, "list-copy", 1, 1, ALLOCATES | FRESH_LIST, |_c, a| copy_onto(a[0], NIL, "list-copy", 1));
    prim!(b, "list-tail", 2, 2, PURE, |_c, a| {
        let mut l = a[0];
        for _ in 0..crate::runtime::to_ulong(a[1])? {
            l = pair_parts(l, "list-tail")?.1;
        }
        Ok(l)
    });
    prim!(b, "list-ref", 2, 2, PURE, |_c, a| Ok(get(kth_pair(a[0], a[1], "list-ref")?, 0)));
    prim!(b, "last-pair", 1, 1, PURE, |_c, a| {
        let mut l = a[0];
        if !is_pair(l) && l != NIL {
            return Err(Error::wrong_type("last-pair", 1, "pair", l));
        }
        while is_pair(l) && is_pair(get(l, 1)) {
            l = get(l, 1);
        }
        Ok(l)
    });
    prim!(b, "memq", 2, 2, PURE, |_c, a| memq(a[0], a[1]));
    prim!(b, "memv", 2, 2, PURE, |_c, a| mem_generic(a[0], a[1], eqv, "memv"));
    // Unlike the two above, Guile looks at the whole list first.
    prim!(b, "member", 2, 2, PURE | COMPARES, |_c, a| {
        if o::list_len(a[1]).is_none() {
            return Err(Error::wrong_type("member", 2, "list", a[1]));
        }
        mem_generic(a[0], a[1], equal, "member")
    });
    prim!(b, "assq", 2, 2, PURE, |_c, a| assq(a[0], a[1]));
    prim!(b, "assv", 2, 2, PURE, |_c, a| ass_generic(a[0], a[1], eqv, "assv"));
    prim!(b, "assoc", 2, 2, PURE | COMPARES, |_c, a| ass_generic(a[0], a[1], equal, "assoc"));
    // libguile: (eq? x ...) holds when every neighbouring pair does.
    prim!(b, "eq?", 0, VARIADIC, PURE, |_c, a| Ok(Value::bool(a.windows(2).all(|w| crate::object::eq(w[0], w[1])))));
    prim!(b, "eqv?", 0, VARIADIC, PURE, |_c, a| Ok(Value::bool(a.windows(2).all(|w| o::eqv(w[0], w[1])))));
    prim!(b, "equal?", 0, VARIADIC, PURE, |_c, a| {
        Ok(Value::bool(o::all_equal(1..a.len(), |i| equal(a[i - 1], a[i]))?))
    });
    prim!(b, "not", 1, 1, PURE, |_c, a| Ok(Value::bool(!a[0].is_true())));
    prim!(b, "null?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == NIL || a[0] == o::ELISP_NIL)));
    prim!(b, "pair?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_pair(a[0]))));
    prim!(b, "list?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::list_len(a[0]).is_some())));
    prim!(b, "boolean?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == TRUE || a[0] == FALSE || a[0] == o::ELISP_NIL)));
    prim!(b, "procedure?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_procedure(a[0]))));

    // --- deletion (list.c) ---
    // The copying forms are the linear-update ones on `list-copy` of
    // the list, as in list.c (an improper list is `list-copy`'s error).
    fn del(x: Value, l: Value, eq: fn(Value, Value) -> o::Eq) -> R<Value> {
        del_x(x, copy_onto(l, NIL, "list-copy", 1)?, eq, false)
    }
    fn del_x(x: Value, l: Value, eq: fn(Value, Value) -> o::Eq, once: bool) -> R<Value> {
        let mut head = l;
        let mut prev: Option<Value> = None;
        let mut w = l;
        while is_pair(w) {
            let next = get(w, 1);
            if eq(x, get(w, 0))? {
                match prev {
                    None => head = next,
                    Some(p) => o::set(p, 1, next),
                }
                if once {
                    return Ok(head);
                }
            } else {
                prev = Some(w);
            }
            w = next;
        }
        Ok(head)
    }
    prim!(b, "delete", 2, 2, ALLOCATES | COMPARES, |_c, a| del(a[0], a[1], equal));
    prim!(b, "delete!", 2, 2, 0, |_c, a| del_x(a[0], a[1], equal, false));
    prim!(b, "delq", 2, 2, ALLOCATES, |_c, a| del(a[0], a[1], eq_));
    prim!(b, "delq!", 2, 2, 0, |_c, a| del_x(a[0], a[1], eq_, false));
    prim!(b, "delv", 2, 2, ALLOCATES, |_c, a| del(a[0], a[1], eqv));
    prim!(b, "delv!", 2, 2, 0, |_c, a| del_x(a[0], a[1], eqv, false));
    prim!(b, "delq1!", 2, 2, 0, |_c, a| del_x(a[0], a[1], eq_, true));
    prim!(b, "delv1!", 2, 2, 0, |_c, a| del_x(a[0], a[1], eqv, true));
    prim!(b, "delete1!", 2, 2, 0, |_c, a| del_x(a[0], a[1], equal, true));
    prim!(b, "make-list", 1, 2, ALLOCATES | FRESH_LIST, |_c, a| {
        // list.c: at most an unsigned int.
        let n = crate::runtime::room(crate::runtime::in_range(a[0], 0, u32::MAX as usize)?, 32)?;
        let fill = a.get(1).copied().unwrap_or(NIL);
        Ok(list(&vec![fill; n]))
    });
    // --- association lists (alist.c) ---
    fn assf(x: Value, l: Value, eq: fn(Value, Value) -> o::Eq) -> R<Option<Value>> {
        let mut l = l;
        while is_pair(l) {
            let e = get(l, 0);
            if is_pair(e) && eq(x, get(e, 0))? {
                return Ok(Some(e));
            }
            l = get(l, 1);
        }
        Ok(None)
    }
    fn aset(l: Value, k: Value, v: Value, eq: fn(Value, Value) -> o::Eq) -> R<Value> {
        Ok(match assf(k, l, eq)? {
            Some(h) => {
                o::set(h, 1, v);
                l
            }
            None => cons(cons(k, v), l),
        })
    }
    fn arem(l: Value, k: Value, eq: fn(Value, Value) -> o::Eq) -> R<Value> {
        match assf(k, l, eq)? {
            Some(h) => del_x(h, l, eq_, true),
            None => Ok(l),
        }
    }
    prim!(b, "acons", 3, 3, ALLOCATES, |_c, a| Ok(cons(cons(a[0], a[1]), a[2])));
    prim!(b, "assq-ref", 2, 2, PURE, |_c, a| Ok(assf(a[1], a[0], eq_)?.map(|h| get(h, 1)).unwrap_or(FALSE)));
    prim!(b, "assv-ref", 2, 2, PURE, |_c, a| Ok(assf(a[1], a[0], eqv)?.map(|h| get(h, 1)).unwrap_or(FALSE)));
    prim!(b, "assoc-ref", 2, 2, PURE | COMPARES, |_c, a| Ok(assf(a[1], a[0], equal)?.map(|h| get(h, 1)).unwrap_or(FALSE)));
    prim!(b, "assq-set!", 3, 3, 0, |_c, a| aset(a[0], a[1], a[2], eq_));
    prim!(b, "assv-set!", 3, 3, 0, |_c, a| aset(a[0], a[1], a[2], eqv));
    prim!(b, "assoc-set!", 3, 3, 0, |_c, a| aset(a[0], a[1], a[2], equal));
    prim!(b, "assq-remove!", 2, 2, 0, |_c, a| arem(a[0], a[1], eq_));
    prim!(b, "assv-remove!", 2, 2, 0, |_c, a| arem(a[0], a[1], eqv));
    prim!(b, "assoc-remove!", 2, 2, 0, |_c, a| arem(a[0], a[1], equal));
    // --- the remaining c[ad]{3,4}r ---
    prim!(b, "caaar", 1, 1, PURE, |_c, a| cxr(a[0], "aaa", "caaar"));
    prim!(b, "caadr", 1, 1, PURE, |_c, a| cxr(a[0], "aad", "caadr"));
    prim!(b, "cadar", 1, 1, PURE, |_c, a| cxr(a[0], "ada", "cadar"));
    prim!(b, "cdaar", 1, 1, PURE, |_c, a| cxr(a[0], "daa", "cdaar"));
    prim!(b, "cdadr", 1, 1, PURE, |_c, a| cxr(a[0], "dad", "cdadr"));
    prim!(b, "cddar", 1, 1, PURE, |_c, a| cxr(a[0], "dda", "cddar"));
    prim!(b, "caaaar", 1, 1, PURE, |_c, a| cxr(a[0], "aaaa", "caaaar"));
    prim!(b, "caaadr", 1, 1, PURE, |_c, a| cxr(a[0], "aaad", "caaadr"));
    prim!(b, "caadar", 1, 1, PURE, |_c, a| cxr(a[0], "aada", "caadar"));
    prim!(b, "caaddr", 1, 1, PURE, |_c, a| cxr(a[0], "aadd", "caaddr"));
    prim!(b, "cadaar", 1, 1, PURE, |_c, a| cxr(a[0], "adaa", "cadaar"));
    prim!(b, "cadadr", 1, 1, PURE, |_c, a| cxr(a[0], "adad", "cadadr"));
    prim!(b, "caddar", 1, 1, PURE, |_c, a| cxr(a[0], "adda", "caddar"));
    prim!(b, "cdaaar", 1, 1, PURE, |_c, a| cxr(a[0], "daaa", "cdaaar"));
    prim!(b, "cdaadr", 1, 1, PURE, |_c, a| cxr(a[0], "daad", "cdaadr"));
    prim!(b, "cdadar", 1, 1, PURE, |_c, a| cxr(a[0], "dada", "cdadar"));
    prim!(b, "cdaddr", 1, 1, PURE, |_c, a| cxr(a[0], "dadd", "cdaddr"));
    prim!(b, "cddaar", 1, 1, PURE, |_c, a| cxr(a[0], "ddaa", "cddaar"));
    prim!(b, "cddadr", 1, 1, PURE, |_c, a| cxr(a[0], "ddad", "cddadr"));
    prim!(b, "cdddar", 1, 1, PURE, |_c, a| cxr(a[0], "ddda", "cdddar"));
    prim!(b, "cddddr", 1, 1, PURE, |_c, a| cxr(a[0], "dddd", "cddddr"));
    prim!(b, "list-head", 2, 2, ALLOCATES, |_c, a| {
        // Checked first (an error leaves no garbage), then copied pair
        // by pair.
        let n = crate::runtime::to_ulong(a[1])?;
        let mut l = a[0];
        for _ in 0..n {
            l = pair_parts(l, "list-head")?.1;
        }
        let (mut l, mut first, mut last) = (a[0], NIL, NIL);
        for _ in 0..n {
            let p = cons(get(l, 0), NIL);
            if first == NIL {
                first = p;
            } else {
                o::set(last, 1, p);
            }
            last = p;
            l = get(l, 1);
        }
        Ok(first)
    });
    /// Guile's list-ref walk: the k-th pair, or out-of-range / wrong-type.
    fn kth_pair(l0: Value, k: Value, who: &str) -> R<Value> {
        let mut i = crate::runtime::to_ulong(k)?;
        let mut l = l0;
        while is_pair(l) {
            if i == 0 {
                return Ok(l);
            }
            i -= 1;
            l = get(l, 1);
        }
        if l == NIL || l == o::ELISP_NIL {
            Err(Error::out_of_range(who, 2, k))
        } else {
            Err(Error::wrong_type_pos(who, 1, l0))
        }
    }
    fn nth_pair(l: Value, k: Value, who: &str) -> R<Value> {
        let mut l = l;
        for _ in 0..crate::runtime::to_ulong(k)? {
            l = pair_parts(l, who)?.1;
        }
        Ok(l)
    }
    prim!(b, "list-set!", 3, 3, 0, |_c, a| {
        o::set(kth_pair(a[0], a[1], "list-set!")?, 0, a[2]);
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "list-cdr-ref", 2, 2, PURE, |_c, a| nth_pair(a[0], a[1], "list-cdr-ref"));
    prim!(b, "list-cdr-set!", 3, 3, 0, |_c, a| {
        o::set(kth_pair(a[0], a[1], "list-cdr-set!")?, 1, a[2]);
        Ok(a[2])
    });
    prim!(b, "sloppy-assq", 2, 2, PURE, |_c, a| Ok(assf(a[0], a[1], eq_)?.unwrap_or(FALSE)));
    prim!(b, "sloppy-assv", 2, 2, PURE, |_c, a| Ok(assf(a[0], a[1], eqv)?.unwrap_or(FALSE)));
    prim!(b, "sloppy-assoc", 2, 2, PURE | COMPARES, |_c, a| Ok(assf(a[0], a[1], equal)?.unwrap_or(FALSE)));
    // (scm_is_lisp_false: what Elisp takes for false.)
    prim!(b, "nil?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0] == o::ELISP_NIL || a[0] == FALSE || a[0] == NIL)));
}
