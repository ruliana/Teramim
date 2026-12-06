//! Primitive procedures written in Rust. Procedures that take Scheme
//! callbacks (map, for-each, ...) live in runtime/prelude.scm instead, so
//! no Rust frame ever sits between Scheme frames.

use crate::num::{self, N};
use crate::printer;
use crate::value::*;
use std::sync::Mutex;

pub type R<T> = Result<T, String>;
pub type PrimFn = fn(&mut String, &[Value]) -> R<Value>;

pub struct PrimDef {
    pub name: &'static str,
    pub min: usize,
    /// usize::MAX = variadic
    pub max: usize,
    pub f: PrimFn,
}

/// Intrinsics handled directly by the VM's call path.
pub const APPLY: u16 = 0;
pub const VALUES: u16 = 1;

const V: usize = usize::MAX;

fn wrong_type(who: &str, pos: usize, what: &str, v: Value) -> String {
    format!(
        "In procedure {}: Wrong type argument in position {} (expecting {}): {}",
        who,
        pos,
        what,
        printer::to_string(v, true)
    )
}

fn pair_parts(v: Value, who: &str) -> R<(Value, Value)> {
    match v.heap() {
        Some(Obj::Pair(a, d)) => Ok((a.get(), d.get())),
        _ => Err(wrong_type(who, 1, "pair", v)),
    }
}

fn proper(v: Value, who: &str) -> R<Vec<Value>> {
    list_to_vec(v).ok_or_else(|| wrong_type(who, 1, "list", v))
}

fn int_arg(v: Value, who: &str, pos: usize) -> R<i64> {
    if v.is_fix() {
        Ok(v.fix_val())
    } else {
        Err(wrong_type(who, pos, "exact integer", v))
    }
}

fn index(v: Value, len: usize, who: &str, pos: usize) -> R<usize> {
    let i = int_arg(v, who, pos)?;
    if i < 0 || i as usize >= len {
        return Err(format!(
            "In procedure {}: Argument {} out of range: {}",
            who, pos, i
        ));
    }
    Ok(i as usize)
}

fn vec_items(v: Value, who: &str) -> R<&'static [Field]> {
    match v.heap() {
        Some(Obj::Vector(items)) => Ok(items),
        _ => Err(wrong_type(who, 1, "vector", v)),
    }
}

fn str_chars(v: Value, who: &str, pos: usize) -> R<&'static Mutex<Vec<char>>> {
    match v.heap() {
        Some(Obj::Str(s)) => Ok(s),
        _ => Err(wrong_type(who, pos, "string", v)),
    }
}

fn fold_arith(args: &[Value], init: i64, op: num::Op) -> R<Value> {
    let mut acc = Value::fix(init);
    for &a in args {
        acc = num::arith(op, acc, a)?;
    }
    Ok(acc)
}

fn compare_chain(args: &[Value], ok: fn(std::cmp::Ordering) -> bool, who: &str) -> R<Value> {
    for w in args.windows(2) {
        match num::compare(w[0], w[1], who)? {
            Some(o) if ok(o) => {}
            _ => {
                // still type-check the rest like Guile
                for &a in args {
                    num::num(a, who)?;
                }
                return Ok(FALSE);
            }
        }
    }
    if args.len() == 1 {
        num::num(args[0], who)?;
    }
    Ok(TRUE)
}

fn mem_generic(x: Value, l: Value, eq: fn(Value, Value) -> bool) -> Value {
    let mut l = l;
    while let Some(Obj::Pair(a, d)) = l.heap() {
        if eq(x, a.get()) {
            return l;
        }
        l = d.get();
    }
    FALSE
}

fn ass_generic(x: Value, l: Value, eq: fn(Value, Value) -> bool) -> Value {
    let mut l = l;
    while let Some(Obj::Pair(a, d)) = l.heap() {
        if let Some(k) = car(a.get()) {
            if eq(x, k) {
                return a.get();
            }
        }
        l = d.get();
    }
    FALSE
}

fn cxr(v: Value, path: &str, who: &str) -> R<Value> {
    // path applied right to left, e.g. "ad" for cadr
    let mut v = v;
    for c in path.chars().rev() {
        let (a, d) = pair_parts(v, who)?;
        v = if c == 'a' { a } else { d };
    }
    Ok(v)
}

fn round_even(f: f64) -> f64 {
    let r = f.round();
    if (f - f.trunc()).abs() == 0.5 {
        2.0 * (f / 2.0).round()
    } else {
        r
    }
}

fn float_op(v: Value, who: &str, f: fn(f64) -> f64) -> R<Value> {
    match num::num(v, who)? {
        N::I(_) => Ok(v),
        N::F(x) => Ok(flonum(f(x))),
    }
}

macro_rules! prim {
    ($name:expr, $min:expr, $max:expr, |$out:ident, $a:ident| $body:expr) => {
        PrimDef {
            name: $name,
            min: $min,
            max: $max,
            f: {
                #[allow(unused_variables)]
                fn f($out: &mut String, $a: &[Value]) -> R<Value> {
                    $body
                }
                f
            },
        }
    };
}

pub fn table() -> Vec<PrimDef> {
    vec![
        // Intrinsics: bodies unused, the VM handles them.
        prim!("apply", 1, V, |o, a| Err("apply".into())),
        prim!("values", 0, V, |o, a| Err("values".into())),
        // Output
        prim!("display", 1, 2, |o, a| {
            printer::print(a[0], false, o);
            Ok(UNSPECIFIED)
        }),
        prim!("write", 1, 2, |o, a| {
            printer::print(a[0], true, o);
            Ok(UNSPECIFIED)
        }),
        prim!("newline", 0, 1, |o, a| {
            o.push('\n');
            Ok(UNSPECIFIED)
        }),
        prim!("write-char", 1, 2, |o, a| {
            if !a[0].is_char() {
                return Err(wrong_type("write-char", 1, "character", a[0]));
            }
            o.push(a[0].char_val());
            Ok(UNSPECIFIED)
        }),
        prim!("error", 0, V, |o, a| {
            let mut msg = String::from("error:");
            for (i, &x) in a.iter().enumerate() {
                msg.push(' ');
                msg.push_str(&printer::to_string(x, i > 0));
            }
            Err(msg)
        }),
        // Pairs and lists
        prim!("cons", 2, 2, |o, a| Ok(cons(a[0], a[1]))),
        prim!("car", 1, 1, |o, a| Ok(pair_parts(a[0], "car")?.0)),
        prim!("cdr", 1, 1, |o, a| Ok(pair_parts(a[0], "cdr")?.1)),
        prim!("caar", 1, 1, |o, a| cxr(a[0], "aa", "caar")),
        prim!("cadr", 1, 1, |o, a| cxr(a[0], "ad", "cadr")),
        prim!("cdar", 1, 1, |o, a| cxr(a[0], "da", "cdar")),
        prim!("cddr", 1, 1, |o, a| cxr(a[0], "dd", "cddr")),
        prim!("caddr", 1, 1, |o, a| cxr(a[0], "add", "caddr")),
        prim!("cdddr", 1, 1, |o, a| cxr(a[0], "ddd", "cdddr")),
        prim!("cadddr", 1, 1, |o, a| cxr(a[0], "addd", "cadddr")),
        prim!("set-car!", 2, 2, |o, a| match a[0].heap() {
            Some(Obj::Pair(x, _)) => {
                x.set(a[1]);
                Ok(UNSPECIFIED)
            }
            _ => Err(wrong_type("set-car!", 1, "pair", a[0])),
        }),
        prim!("set-cdr!", 2, 2, |o, a| match a[0].heap() {
            Some(Obj::Pair(_, x)) => {
                x.set(a[1]);
                Ok(UNSPECIFIED)
            }
            _ => Err(wrong_type("set-cdr!", 1, "pair", a[0])),
        }),
        prim!("list", 0, V, |o, a| Ok(list(a))),
        prim!("cons*", 1, V, |o, a| Ok(list_with_tail(
            &a[..a.len() - 1],
            a[a.len() - 1]
        ))),
        prim!("length", 1, 1, |o, a| Ok(Value::fix(
            proper(a[0], "length")?.len() as i64
        ))),
        prim!("append", 0, V, |o, a| {
            if a.is_empty() {
                return Ok(NIL);
            }
            let mut acc = a[a.len() - 1];
            for &l in a[..a.len() - 1].iter().rev() {
                acc = list_with_tail(&proper(l, "append")?, acc);
            }
            Ok(acc)
        }),
        prim!("reverse", 1, 1, |o, a| {
            let mut acc = NIL;
            for x in proper(a[0], "reverse")? {
                acc = cons(x, acc);
            }
            Ok(acc)
        }),
        prim!("list-copy", 1, 1, |o, a| Ok(list(&proper(
            a[0],
            "list-copy"
        )?))),
        prim!("list-tail", 2, 2, |o, a| {
            let mut l = a[0];
            for _ in 0..int_arg(a[1], "list-tail", 2)? {
                l = pair_parts(l, "list-tail")?.1;
            }
            Ok(l)
        }),
        prim!("list-ref", 2, 2, |o, a| {
            let mut l = a[0];
            for _ in 0..int_arg(a[1], "list-ref", 2)? {
                l = pair_parts(l, "list-ref")?.1;
            }
            Ok(pair_parts(l, "list-ref")?.0)
        }),
        prim!("last-pair", 1, 1, |o, a| {
            let mut l = a[0];
            while let Some(d) = cdr(l) {
                if !d.is_pair() {
                    break;
                }
                l = d;
            }
            Ok(l)
        }),
        prim!("memq", 2, 2, |o, a| Ok(
            mem_generic(a[0], a[1], |x, y| x == y)
        )),
        prim!("memv", 2, 2, |o, a| Ok(mem_generic(a[0], a[1], eqv))),
        prim!("member", 2, 2, |o, a| Ok(mem_generic(a[0], a[1], equal))),
        prim!("assq", 2, 2, |o, a| Ok(
            ass_generic(a[0], a[1], |x, y| x == y)
        )),
        prim!("assv", 2, 2, |o, a| Ok(ass_generic(a[0], a[1], eqv))),
        prim!("assoc", 2, 2, |o, a| Ok(ass_generic(a[0], a[1], equal))),
        // Predicates
        prim!("eq?", 2, 2, |o, a| Ok(Value::bool(a[0] == a[1]))),
        prim!("eqv?", 2, 2, |o, a| Ok(Value::bool(eqv(a[0], a[1])))),
        prim!("equal?", 2, 2, |o, a| Ok(Value::bool(equal(a[0], a[1])))),
        prim!("not", 1, 1, |o, a| Ok(Value::bool(!a[0].is_true()))),
        prim!("null?", 1, 1, |o, a| Ok(Value::bool(a[0] == NIL))),
        prim!("pair?", 1, 1, |o, a| Ok(Value::bool(a[0].is_pair()))),
        prim!("list?", 1, 1, |o, a| Ok(Value::bool(
            list_to_vec(a[0]).is_some()
        ))),
        prim!("symbol?", 1, 1, |o, a| Ok(Value::bool(a[0].is_symbol()))),
        prim!("string?", 1, 1, |o, a| Ok(Value::bool(matches!(
            a[0].heap(),
            Some(Obj::Str(_))
        )))),
        prim!("vector?", 1, 1, |o, a| Ok(Value::bool(matches!(
            a[0].heap(),
            Some(Obj::Vector(_))
        )))),
        prim!("char?", 1, 1, |o, a| Ok(Value::bool(a[0].is_char()))),
        prim!("boolean?", 1, 1, |o, a| Ok(Value::bool(
            a[0] == TRUE || a[0] == FALSE
        ))),
        prim!("procedure?", 1, 1, |o, a| Ok(Value::bool(
            a[0].is_procedure()
        ))),
        prim!("number?", 1, 1, |o, a| Ok(Value::bool(a[0].is_number()))),
        prim!("real?", 1, 1, |o, a| Ok(Value::bool(a[0].is_number()))),
        prim!("integer?", 1, 1, |o, a| Ok(Value::bool(num::is_integer(
            a[0]
        )))),
        prim!("exact?", 1, 1, |o, a| {
            num::num(a[0], "exact?")?;
            Ok(Value::bool(a[0].is_fix()))
        }),
        prim!("inexact?", 1, 1, |o, a| {
            num::num(a[0], "inexact?")?;
            Ok(Value::bool(a[0].is_flonum()))
        }),
        prim!("exact-integer?", 1, 1, |o, a| Ok(Value::bool(
            a[0].is_fix()
        ))),
        // Numbers
        prim!("+", 0, V, |o, a| fold_arith(a, 0, num::Op::Add)),
        prim!("*", 0, V, |o, a| fold_arith(a, 1, num::Op::Mul)),
        prim!("-", 1, V, |o, a| if a.len() == 1 {
            num::arith(num::Op::Sub, Value::fix(0), a[0])
        } else {
            let mut acc = a[0];
            for &x in &a[1..] {
                acc = num::arith(num::Op::Sub, acc, x)?;
            }
            Ok(acc)
        }),
        prim!("/", 1, V, |o, a| if a.len() == 1 {
            num::arith(num::Op::Div, Value::fix(1), a[0])
        } else {
            let mut acc = a[0];
            for &x in &a[1..] {
                acc = num::arith(num::Op::Div, acc, x)?;
            }
            Ok(acc)
        }),
        prim!("<", 1, V, |o, a| compare_chain(a, |o| o.is_lt(), "<")),
        prim!(">", 1, V, |o, a| compare_chain(a, |o| o.is_gt(), ">")),
        prim!("<=", 1, V, |o, a| compare_chain(a, |o| o.is_le(), "<=")),
        prim!(">=", 1, V, |o, a| compare_chain(a, |o| o.is_ge(), ">=")),
        prim!("=", 1, V, |o, a| compare_chain(a, |o| o.is_eq(), "=")),
        prim!("quotient", 2, 2, |o, a| num::int_div(
            num::IntDiv::Quo,
            a[0],
            a[1]
        )),
        prim!("remainder", 2, 2, |o, a| num::int_div(
            num::IntDiv::Rem,
            a[0],
            a[1]
        )),
        prim!("modulo", 2, 2, |o, a| num::int_div(
            num::IntDiv::Mod,
            a[0],
            a[1]
        )),
        prim!("max", 1, V, |o, a| {
            let mut m = a[0];
            let mut inexact = a[0].is_flonum();
            for &x in &a[1..] {
                inexact |= x.is_flonum();
                if num::lt(m, x)? {
                    m = x;
                }
            }
            if inexact {
                Ok(flonum(num::to_f64(m, "max")?))
            } else {
                Ok(m)
            }
        }),
        prim!("min", 1, V, |o, a| {
            let mut m = a[0];
            let mut inexact = a[0].is_flonum();
            for &x in &a[1..] {
                inexact |= x.is_flonum();
                if num::lt(x, m)? {
                    m = x;
                }
            }
            if inexact {
                Ok(flonum(num::to_f64(m, "min")?))
            } else {
                Ok(m)
            }
        }),
        prim!("abs", 1, 1, |o, a| match num::num(a[0], "abs")? {
            N::I(i) => num::from_i128((i as i128).abs()),
            N::F(f) => Ok(flonum(f.abs())),
        }),
        prim!("sqrt", 1, 1, |o, a| sqrt(a[0])),
        prim!(
            "expt",
            2,
            2,
            |o, a| match (num::num(a[0], "expt")?, num::num(a[1], "expt")?) {
                (N::I(b), N::I(e)) if e >= 0 => {
                    let mut acc: i128 = 1;
                    for _ in 0..e {
                        acc = acc
                            .checked_mul(b as i128)
                            .ok_or("integer overflow: bignums are not supported yet")?;
                        num::from_i128(acc)?;
                    }
                    num::from_i128(acc)
                }
                (b, e) => {
                    let f = |n| match n {
                        N::I(i) => i as f64,
                        N::F(f) => f,
                    };
                    Ok(flonum(f(b).powf(f(e))))
                }
            }
        ),
        prim!("exact->inexact", 1, 1, |o, a| Ok(flonum(num::to_f64(
            a[0],
            "exact->inexact"
        )?))),
        prim!("inexact", 1, 1, |o, a| Ok(flonum(num::to_f64(
            a[0], "inexact"
        )?))),
        prim!("inexact->exact", 1, 1, |o, a| to_exact(a[0])),
        prim!("exact", 1, 1, |o, a| to_exact(a[0])),
        prim!("floor", 1, 1, |o, a| float_op(a[0], "floor", f64::floor)),
        prim!("ceiling", 1, 1, |o, a| float_op(a[0], "ceiling", f64::ceil)),
        prim!("truncate", 1, 1, |o, a| float_op(
            a[0],
            "truncate",
            f64::trunc
        )),
        prim!("round", 1, 1, |o, a| float_op(a[0], "round", round_even)),
        prim!("zero?", 1, 1, |o, a| Ok(Value::bool(num::num_eq(
            a[0],
            Value::fix(0)
        )?))),
        prim!("positive?", 1, 1, |o, a| Ok(Value::bool(num::lt(
            Value::fix(0),
            a[0]
        )?))),
        prim!("negative?", 1, 1, |o, a| Ok(Value::bool(num::lt(
            a[0],
            Value::fix(0)
        )?))),
        prim!("even?", 1, 1, |o, a| {
            let r = num::int_div(num::IntDiv::Rem, a[0], Value::fix(2))?;
            Ok(Value::bool(num::num_eq(r, Value::fix(0))?))
        }),
        prim!("odd?", 1, 1, |o, a| {
            let r = num::int_div(num::IntDiv::Rem, a[0], Value::fix(2))?;
            Ok(Value::bool(!num::num_eq(r, Value::fix(0))?))
        }),
        prim!("1+", 1, 1, |o, a| num::arith(
            num::Op::Add,
            a[0],
            Value::fix(1)
        )),
        prim!("1-", 1, 1, |o, a| num::arith(
            num::Op::Sub,
            a[0],
            Value::fix(1)
        )),
        prim!("number->string", 1, 2, |o, a| {
            num::num(a[0], "number->string")?;
            let radix = match a.get(1) {
                Some(&r) => int_arg(r, "number->string", 2)?,
                None => 10,
            };
            if radix != 10 && a[0].is_fix() {
                let mut n = a[0].fix_val();
                let neg = n < 0;
                let mut digits = Vec::new();
                loop {
                    let d = (n % radix).unsigned_abs() as u32;
                    digits.push(std::char::from_digit(d, radix as u32).unwrap());
                    n /= radix;
                    if n == 0 {
                        break;
                    }
                }
                if neg {
                    digits.push('-');
                }
                return Ok(string(&digits.iter().rev().collect::<String>()));
            }
            Ok(string(&printer::to_string(a[0], false)))
        }),
        prim!("make-string", 1, 2, |o, a| {
            let n = int_arg(a[0], "make-string", 1)?;
            let c = match a.get(1) {
                Some(c) if c.is_char() => c.char_val(),
                Some(&c) => return Err(wrong_type("make-string", 2, "character", c)),
                None => ' ',
            };
            Ok(alloc(Obj::Str(Mutex::new(vec![c; n.max(0) as usize]))))
        }),
        prim!("string-upcase", 1, 1, |o, a| {
            let s: String = str_chars(a[0], "string-upcase", 1)?
                .lock()
                .unwrap()
                .iter()
                .collect();
            Ok(string(&s.to_uppercase()))
        }),
        prim!("string-downcase", 1, 1, |o, a| {
            let s: String = str_chars(a[0], "string-downcase", 1)?
                .lock()
                .unwrap()
                .iter()
                .collect();
            Ok(string(&s.to_lowercase()))
        }),
        prim!("char-upcase", 1, 1, |o, a| char_map(
            a[0],
            "char-upcase",
            |c| c.to_uppercase().next().unwrap_or(c)
        )),
        prim!("char-downcase", 1, 1, |o, a| char_map(
            a[0],
            "char-downcase",
            |c| c.to_lowercase().next().unwrap_or(c)
        )),
        prim!("char-alphabetic?", 1, 1, |o, a| char_pred(
            a[0],
            "char-alphabetic?",
            char::is_alphabetic
        )),
        prim!("char-numeric?", 1, 1, |o, a| char_pred(
            a[0],
            "char-numeric?",
            char::is_numeric
        )),
        prim!("char-whitespace?", 1, 1, |o, a| char_pred(
            a[0],
            "char-whitespace?",
            char::is_whitespace
        )),
        prim!("char=?", 2, 2, |o, a| char_cmp(a, |x, y| x == y)),
        prim!("char<?", 2, 2, |o, a| char_cmp(a, |x, y| x < y)),
        prim!("string->number", 1, 2, |o, a| {
            let s: String = str_chars(a[0], "string->number", 1)?
                .lock()
                .unwrap()
                .iter()
                .collect();
            Ok(crate::reader::parse_number(&s).unwrap_or(FALSE))
        }),
        // Vectors
        prim!("vector", 0, V, |o, a| Ok(vector(a.to_vec()))),
        prim!("make-vector", 1, 2, |o, a| {
            let n = int_arg(a[0], "make-vector", 1)?;
            if n < 0 {
                return Err(format!(
                    "In procedure make-vector: Argument 1 out of range: {}",
                    n
                ));
            }
            Ok(vector(vec![
                a.get(1).copied().unwrap_or(UNSPECIFIED);
                n as usize
            ]))
        }),
        prim!("vector-length", 1, 1, |o, a| Ok(Value::fix(
            vec_items(a[0], "vector-length")?.len() as i64
        ))),
        prim!("vector-ref", 2, 2, |o, a| {
            let v = vec_items(a[0], "vector-ref")?;
            Ok(v[index(a[1], v.len(), "vector-ref", 2)?].get())
        }),
        prim!("vector-set!", 3, 3, |o, a| {
            let v = vec_items(a[0], "vector-set!")?;
            v[index(a[1], v.len(), "vector-set!", 2)?].set(a[2]);
            Ok(UNSPECIFIED)
        }),
        prim!("vector->list", 1, 1, |o, a| {
            let v = vec_items(a[0], "vector->list")?;
            Ok(list(&v.iter().map(|f| f.get()).collect::<Vec<_>>()))
        }),
        prim!("list->vector", 1, 1, |o, a| Ok(vector(proper(
            a[0],
            "list->vector"
        )?))),
        prim!("vector-fill!", 2, 2, |o, a| {
            for f in vec_items(a[0], "vector-fill!")? {
                f.set(a[1]);
            }
            Ok(UNSPECIFIED)
        }),
        // Strings, chars, symbols
        prim!("string-length", 1, 1, |o, a| Ok(Value::fix(
            str_chars(a[0], "string-length", 1)?.lock().unwrap().len() as i64
        ))),
        prim!("string-ref", 2, 2, |o, a| {
            let s = str_chars(a[0], "string-ref", 1)?.lock().unwrap();
            Ok(Value::chr(s[index(a[1], s.len(), "string-ref", 2)?]))
        }),
        prim!("string-set!", 3, 3, |o, a| {
            let mut s = str_chars(a[0], "string-set!", 1)?.lock().unwrap();
            let i = index(a[1], s.len(), "string-set!", 2)?;
            if !a[2].is_char() {
                return Err(wrong_type("string-set!", 3, "character", a[2]));
            }
            s[i] = a[2].char_val();
            Ok(UNSPECIFIED)
        }),
        prim!("string-append", 0, V, |o, a| {
            let mut out = Vec::new();
            for (i, &s) in a.iter().enumerate() {
                out.extend(str_chars(s, "string-append", i + 1)?.lock().unwrap().iter());
            }
            Ok(alloc(Obj::Str(Mutex::new(out))))
        }),
        prim!("substring", 2, 3, |o, a| {
            let s = str_chars(a[0], "substring", 1)?.lock().unwrap();
            let start = int_arg(a[1], "substring", 2)? as usize;
            let end = match a.get(2) {
                Some(&e) => int_arg(e, "substring", 3)? as usize,
                None => s.len(),
            };
            if start > end || end > s.len() {
                return Err("In procedure substring: Argument out of range".into());
            }
            Ok(alloc(Obj::Str(Mutex::new(s[start..end].to_vec()))))
        }),
        prim!("string=?", 1, V, |o, a| {
            let first = str_chars(a[0], "string=?", 1)?.lock().unwrap().clone();
            for (i, &s) in a[1..].iter().enumerate() {
                if *str_chars(s, "string=?", i + 2)?.lock().unwrap() != first {
                    return Ok(FALSE);
                }
            }
            Ok(TRUE)
        }),
        prim!("string<?", 2, 2, |o, a| {
            let x = str_chars(a[0], "string<?", 1)?.lock().unwrap().clone();
            let y = str_chars(a[1], "string<?", 2)?.lock().unwrap().clone();
            Ok(Value::bool(x < y))
        }),
        prim!("string", 0, V, |o, a| {
            let mut out = Vec::new();
            for (i, &c) in a.iter().enumerate() {
                if !c.is_char() {
                    return Err(wrong_type("string", i + 1, "character", c));
                }
                out.push(c.char_val());
            }
            Ok(alloc(Obj::Str(Mutex::new(out))))
        }),
        prim!("string->list", 1, 1, |o, a| {
            let s = str_chars(a[0], "string->list", 1)?.lock().unwrap();
            Ok(list(&s.iter().map(|&c| Value::chr(c)).collect::<Vec<_>>()))
        }),
        prim!("list->string", 1, 1, |o, a| {
            let mut out = Vec::new();
            for c in proper(a[0], "list->string")? {
                if !c.is_char() {
                    return Err(wrong_type("list->string", 1, "character", c));
                }
                out.push(c.char_val());
            }
            Ok(alloc(Obj::Str(Mutex::new(out))))
        }),
        prim!("symbol->string", 1, 1, |o, a| match symbol_name(a[0]) {
            Some(s) => Ok(string(s)),
            None => Err(wrong_type("symbol->string", 1, "symbol", a[0])),
        }),
        prim!("string->symbol", 1, 1, |o, a| {
            let s: String = str_chars(a[0], "string->symbol", 1)?
                .lock()
                .unwrap()
                .iter()
                .collect();
            Ok(intern(&s))
        }),
        prim!("char->integer", 1, 1, |o, a| if a[0].is_char() {
            Ok(Value::fix(a[0].char_val() as i64))
        } else {
            Err(wrong_type("char->integer", 1, "character", a[0]))
        }),
        prim!("integer->char", 1, 1, |o, a| {
            let i = int_arg(a[0], "integer->char", 1)?;
            char::from_u32(i as u32)
                .map(Value::chr)
                .ok_or_else(|| "In procedure integer->char: out of range".into())
        }),
    ]
}

pub fn sqrt(v: Value) -> R<Value> {
    match num::num(v, "sqrt")? {
        N::I(i) if i >= 0 => {
            let r = (i as f64).sqrt().round() as i64;
            if r * r == i {
                Ok(Value::fix(r))
            } else {
                Ok(flonum((i as f64).sqrt()))
            }
        }
        N::I(_) => Err("complex numbers are not supported yet".into()),
        N::F(f) if f >= 0.0 || f.is_nan() => Ok(flonum(f.sqrt())),
        N::F(_) => Err("complex numbers are not supported yet".into()),
    }
}

fn to_exact(v: Value) -> R<Value> {
    match num::num(v, "inexact->exact")? {
        N::I(_) => Ok(v),
        N::F(f) if f.is_finite() && f.fract() == 0.0 => num::from_i128(f as i128),
        N::F(_) => Err("exact rationals are not supported yet".into()),
    }
}

fn char_map(v: Value, who: &str, f: fn(char) -> char) -> R<Value> {
    if !v.is_char() {
        return Err(wrong_type(who, 1, "character", v));
    }
    Ok(Value::chr(f(v.char_val())))
}

fn char_pred(v: Value, who: &str, f: fn(char) -> bool) -> R<Value> {
    if !v.is_char() {
        return Err(wrong_type(who, 1, "character", v));
    }
    Ok(Value::bool(f(v.char_val())))
}

fn char_cmp(a: &[Value], f: fn(char, char) -> bool) -> R<Value> {
    for (i, &c) in a.iter().enumerate() {
        if !c.is_char() {
            return Err(wrong_type("char comparison", i + 1, "character", c));
        }
    }
    Ok(Value::bool(f(a[0].char_val(), a[1].char_val())))
}
