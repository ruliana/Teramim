//! Numbers plugin: generic arithmetic on fixnums and flonums (the slow
//! paths behind the interpreter's inline fixnum cases) and the numeric
//! primitives. Bignums and rationals (dashu) arrive in M3.

use super::{Builder, Error, PURE, R, VARIADIC, int_arg};
use crate::object::{self, FALSE, TRUE, Value, flonum, flonum_val, is_flonum};
use crate::prim;

#[derive(Clone, Copy)]
pub enum N {
    I(i64),
    F(f64),
}

impl N {
    #[inline]
    pub fn to_f64(self) -> f64 {
        match self {
            N::I(i) => i as f64,
            N::F(f) => f,
        }
    }
}

#[inline]
pub fn num(v: Value, who: &str, pos: usize) -> R<N> {
    if v.is_fix() {
        return Ok(N::I(v.fix_val()));
    }
    if is_flonum(v) {
        return Ok(N::F(flonum_val(v)));
    }
    Err(Error::wrong_type_pos(who, pos, v))
}

fn f(n: N) -> f64 {
    match n {
        N::I(i) => i as f64,
        N::F(f) => f,
    }
}

pub fn from_i128(i: i128) -> R<Value> {
    if i >= object::FIX_MIN as i128 && i <= object::FIX_MAX as i128 {
        Ok(Value::fix(i as i64))
    } else {
        Err(Error::unsupported("integer overflow into bignums"))
    }
}

pub fn to_f64(v: Value, who: &str) -> R<f64> {
    Ok(f(num(v, who, 1)?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

pub fn arith(op: Op, a: Value, b: Value) -> R<Value> {
    let who = match op {
        Op::Add => "+",
        Op::Sub => "-",
        Op::Mul => "*",
        Op::Div => "/",
    };
    let x = num(a, who, 1)?;
    let y = num(b, who, 2)?;
    match (x, y) {
        (N::I(x), N::I(y)) => {
            let (x, y) = (x as i128, y as i128);
            match op {
                Op::Add => from_i128(x + y),
                Op::Sub => from_i128(x - y),
                Op::Mul => from_i128(x * y),
                Op::Div => {
                    if y == 0 {
                        Err(Error::overflow("/"))
                    } else if x % y == 0 {
                        from_i128(x / y)
                    } else {
                        Err(Error::unsupported("exact rationals"))
                    }
                }
            }
        }
        (x, y) => {
            let (fx, fy) = (f(x), f(y));
            Ok(flonum(match op {
                Op::Add => fx + fy,
                Op::Sub => fx - fy,
                Op::Mul => fx * fy,
                Op::Div => fx / fy,
            }))
        }
    }
}

#[derive(Clone, Copy)]
pub enum IntDiv {
    Quo,
    Rem,
    Mod,
}

pub fn int_div(op: IntDiv, a: Value, b: Value) -> R<Value> {
    let who = match op {
        IntDiv::Quo => "quotient",
        IntDiv::Rem => "remainder",
        IntDiv::Mod => "modulo",
    };
    match (num(a, who, 1)?, num(b, who, 2)?) {
        (N::I(x), N::I(y)) => {
            if y == 0 {
                let w = match op {
                    IntDiv::Quo => "truncate-quotient",
                    IntDiv::Rem => "truncate-remainder",
                    IntDiv::Mod => "floor-remainder",
                };
                return Err(Error::overflow(w));
            }
            let r = match op {
                IntDiv::Quo => x.wrapping_div(y),
                IntDiv::Rem => x.wrapping_rem(y),
                IntDiv::Mod => {
                    let r = x.wrapping_rem(y);
                    if r != 0 && (r < 0) != (y < 0) { r + y } else { r }
                }
            };
            from_i128(r as i128)
        }
        (x, y) => {
            let (x, y) = (f(x), f(y));
            if x.fract() != 0.0 {
                return Err(Error::wrong_type(who, 1, "integer", a));
            }
            if y.fract() != 0.0 {
                return Err(Error::wrong_type(who, 2, "integer", b));
            }
            Ok(flonum(match op {
                IntDiv::Quo => (x / y).trunc(),
                IntDiv::Rem => x % y,
                IntDiv::Mod => {
                    let r = x % y;
                    if r != 0.0 && (r < 0.0) != (y < 0.0) { r + y } else { r }
                }
            }))
        }
    }
}

/// Numeric comparison. None for NaN.
pub fn compare(a: Value, b: Value, who: &str) -> R<Option<std::cmp::Ordering>> {
    match (num(a, who, 1)?, num(b, who, 2)?) {
        (N::I(x), N::I(y)) => Ok(Some(x.cmp(&y))),
        (x, y) => Ok(f(x).partial_cmp(&f(y))),
    }
}

pub fn lt(a: Value, b: Value) -> R<bool> {
    if a.is_fix() && b.is_fix() {
        return Ok(a.fix_val() < b.fix_val());
    }
    Ok(compare(a, b, "<")? == Some(std::cmp::Ordering::Less))
}
pub fn le(a: Value, b: Value) -> R<bool> {
    if a.is_fix() && b.is_fix() {
        return Ok(a.fix_val() <= b.fix_val());
    }
    Ok(matches!(
        compare(a, b, "<=")?,
        Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
    ))
}
pub fn num_eq(a: Value, b: Value) -> R<bool> {
    if a.is_fix() && b.is_fix() {
        return Ok(a == b);
    }
    Ok(compare(a, b, "=")? == Some(std::cmp::Ordering::Equal))
}

pub fn is_integer(v: Value) -> bool {
    if v.is_fix() {
        return true;
    }
    is_flonum(v) && {
        let x = flonum_val(v);
        x.is_finite() && x.fract() == 0.0
    }
}

pub fn sqrt(v: Value) -> R<Value> {
    match num(v, "sqrt", 1)? {
        N::I(i) if i >= 0 => {
            let r = (i as f64).sqrt();
            if r.fract() == 0.0 && (r as i64) * (r as i64) == i {
                Ok(Value::fix(r as i64))
            } else {
                Ok(flonum(r))
            }
        }
        N::I(_) => Err(Error::unsupported("complex numbers")),
        N::F(x) if x < 0.0 => Err(Error::unsupported("complex numbers")),
        N::F(x) => Ok(flonum(x.sqrt())),
    }
}

pub fn abs(v: Value) -> R<Value> {
    match num(v, "abs", 1)? {
        N::I(i) => from_i128((i as i128).abs()),
        N::F(x) => Ok(flonum(x.abs())),
    }
}

fn to_exact(v: Value) -> R<Value> {
    match num(v, "inexact->exact", 1)? {
        N::I(_) => Ok(v),
        N::F(x) if x.fract() == 0.0 && x.is_finite() => from_i128(x as i128),
        N::F(_) => Err(Error::unsupported("exact rationals")),
    }
}

fn round_even(f: f64) -> f64 {
    let r = f.round();
    if (f - f.trunc()).abs() == 0.5 {
        2.0 * (f / 2.0).round()
    } else {
        r
    }
}

fn float_op(v: Value, who: &str, op: fn(f64) -> f64) -> R<Value> {
    match num(v, who, 1)? {
        N::I(_) => Ok(v),
        N::F(x) => Ok(flonum(op(x))),
    }
}

fn fold_arith(args: &[Value], init: i64, op: Op) -> R<Value> {
    let mut acc = Value::fix(init);
    for &a in args {
        acc = arith(op, acc, a)?;
    }
    Ok(acc)
}

fn compare_chain(args: &[Value], ok: fn(std::cmp::Ordering) -> bool, who: &str) -> R<Value> {
    for (i, &a) in args.iter().enumerate() {
        num(a, who, i + 1)?;
    }
    for w in args.windows(2) {
        match compare(w[0], w[1], who)? {
            Some(o) if ok(o) => {}
            _ => return Ok(FALSE),
        }
    }
    Ok(TRUE)
}

pub fn number_to_string(v: Value, radix: i64) -> R<String> {
    num(v, "number->string", 1)?;
    if radix != 10 && v.is_fix() {
        let mut n = v.fix_val();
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
        return Ok(digits.iter().rev().collect());
    }
    Ok(crate::printer::to_string(v, false))
}

pub fn register(b: &mut Builder) {
    prim!(b, "+", 0, VARIADIC, PURE, |_c, a| fold_arith(a, 0, Op::Add));
    prim!(b, "*", 0, VARIADIC, PURE, |_c, a| fold_arith(a, 1, Op::Mul));
    prim!(b, "-", 1, VARIADIC, PURE, |_c, a| if a.len() == 1 {
        arith(Op::Sub, Value::fix(0), a[0])
    } else {
        let mut acc = a[0];
        for &x in &a[1..] {
            acc = arith(Op::Sub, acc, x)?;
        }
        Ok(acc)
    });
    prim!(b, "/", 1, VARIADIC, PURE, |_c, a| if a.len() == 1 {
        arith(Op::Div, Value::fix(1), a[0])
    } else {
        let mut acc = a[0];
        for &x in &a[1..] {
            acc = arith(Op::Div, acc, x)?;
        }
        Ok(acc)
    });
    prim!(b, "<", 1, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_lt(), "<"));
    prim!(b, ">", 1, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_gt(), ">"));
    prim!(b, "<=", 1, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_le(), "<="));
    prim!(b, ">=", 1, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_ge(), ">="));
    prim!(b, "=", 1, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_eq(), "="));
    prim!(b, "quotient", 2, 2, PURE, |_c, a| int_div(IntDiv::Quo, a[0], a[1]));
    prim!(b, "remainder", 2, 2, PURE, |_c, a| int_div(IntDiv::Rem, a[0], a[1]));
    prim!(b, "modulo", 2, 2, PURE, |_c, a| int_div(IntDiv::Mod, a[0], a[1]));
    fn minmax(a: &[Value], who: &str, take: fn(Value, Value) -> R<bool>) -> R<Value> {
        let mut m = a[0];
        num(m, who, 1)?;
        let mut inexact = is_flonum(a[0]);
        for (i, &x) in a[1..].iter().enumerate() {
            num(x, who, i + 2)?;
            inexact |= is_flonum(x);
            if take(m, x)? {
                m = x;
            }
        }
        if inexact { Ok(flonum(to_f64(m, who)?)) } else { Ok(m) }
    }
    prim!(b, "max", 1, VARIADIC, PURE, |_c, a| minmax(a, "max", lt));
    prim!(b, "min", 1, VARIADIC, PURE, |_c, a| minmax(a, "min", |m, x| lt(x, m)));
    prim!(b, "abs", 1, 1, PURE, |_c, a| abs(a[0]));
    prim!(b, "sqrt", 1, 1, PURE, |_c, a| sqrt(a[0]));
    prim!(b, "expt", 2, 2, PURE, |_c, a| match (num(a[0], "expt", 1)?, num(a[1], "expt", 2)?) {
        (N::I(base), N::I(e)) if e >= 0 => {
            let mut acc: i128 = 1;
            for _ in 0..e {
                acc = acc
                    .checked_mul(base as i128)
                    .ok_or_else(|| Error::unsupported("integer overflow into bignums"))?;
                from_i128(acc)?;
            }
            from_i128(acc)
        }
        (x, y) => Ok(flonum(x.to_f64().powf(y.to_f64()))),
    });
    prim!(b, "exp", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "exp")?.exp())));
    prim!(b, "log", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "log")?.ln())));
    prim!(b, "sin", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "sin")?.sin())));
    prim!(b, "cos", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "cos")?.cos())));
    prim!(b, "tan", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "tan")?.tan())));
    prim!(b, "atan", 1, 2, PURE, |_c, a| Ok(flonum(if a.len() == 2 {
        to_f64(a[0], "atan")?.atan2(to_f64(a[1], "atan")?)
    } else {
        to_f64(a[0], "atan")?.atan()
    })));
    prim!(b, "exact->inexact", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "exact->inexact")?)));
    prim!(b, "inexact", 1, 1, PURE, |_c, a| Ok(flonum(to_f64(a[0], "inexact")?)));
    prim!(b, "inexact->exact", 1, 1, PURE, |_c, a| to_exact(a[0]));
    prim!(b, "exact", 1, 1, PURE, |_c, a| to_exact(a[0]));
    prim!(b, "floor", 1, 1, PURE, |_c, a| float_op(a[0], "floor", f64::floor));
    prim!(b, "ceiling", 1, 1, PURE, |_c, a| float_op(a[0], "ceiling", f64::ceil));
    prim!(b, "truncate", 1, 1, PURE, |_c, a| float_op(a[0], "truncate", f64::trunc));
    prim!(b, "round", 1, 1, PURE, |_c, a| float_op(a[0], "round", round_even));
    prim!(b, "zero?", 1, 1, PURE, |_c, a| Ok(Value::bool(num_eq(a[0], Value::fix(0))?)));
    prim!(b, "positive?", 1, 1, PURE, |_c, a| Ok(Value::bool(lt(Value::fix(0), a[0])?)));
    prim!(b, "negative?", 1, 1, PURE, |_c, a| Ok(Value::bool(lt(a[0], Value::fix(0))?)));
    prim!(b, "even?", 1, 1, PURE, |_c, a| {
        let r = int_div(IntDiv::Rem, a[0], Value::fix(2))?;
        Ok(Value::bool(num_eq(r, Value::fix(0))?))
    });
    prim!(b, "odd?", 1, 1, PURE, |_c, a| {
        let r = int_div(IntDiv::Rem, a[0], Value::fix(2))?;
        Ok(Value::bool(!num_eq(r, Value::fix(0))?))
    });
    prim!(b, "1+", 1, 1, PURE, |_c, a| arith(Op::Add, a[0], Value::fix(1)));
    prim!(b, "1-", 1, 1, PURE, |_c, a| arith(Op::Sub, a[0], Value::fix(1)));
    prim!(b, "number?", 1, 1, PURE, |_c, a| Ok(Value::bool(object::is_number(a[0]))));
    prim!(b, "real?", 1, 1, PURE, |_c, a| Ok(Value::bool(object::is_number(a[0]))));
    prim!(b, "rational?", 1, 1, PURE, |_c, a| Ok(Value::bool(
        a[0].is_fix() || (is_flonum(a[0]) && flonum_val(a[0]).is_finite())
    )));
    prim!(b, "integer?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_integer(a[0]))));
    prim!(b, "exact?", 1, 1, PURE, |_c, a| {
        num(a[0], "exact?", 1)?;
        Ok(Value::bool(a[0].is_fix()))
    });
    prim!(b, "inexact?", 1, 1, PURE, |_c, a| {
        num(a[0], "inexact?", 1)?;
        Ok(Value::bool(is_flonum(a[0])))
    });
    prim!(b, "exact-integer?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0].is_fix())));
    prim!(b, "nan?", 1, 1, PURE, |_c, a| Ok(Value::bool(to_f64(a[0], "nan?")?.is_nan())));
    prim!(b, "number->string", 1, 2, PURE, |_c, a| {
        let radix = match a.get(1) {
            Some(&r) => int_arg(r, "number->string", 2)?,
            None => 10,
        };
        Ok(object::string(&number_to_string(a[0], radix)?))
    });
    prim!(b, "string->number", 1, 2, PURE, |_c, a| {
        if !object::is_string(a[0]) {
            return Err(Error::wrong_type("string->number", 1, "string", a[0]));
        }
        let s = object::string_to_rust(a[0]);
        Ok(match crate::ir::sexp::parse_number(&s) {
            Some(crate::ir::sexp::Sexp::Int(i)) => Value::fix(i),
            Some(crate::ir::sexp::Sexp::Flo(x)) => flonum(x),
            _ => FALSE,
        })
    });
    prim!(b, "logand", 0, VARIADIC, PURE, |_c, a| {
        let mut acc = -1i64;
        for (i, &x) in a.iter().enumerate() {
            acc &= int_arg(x, "logand", i + 1)?;
        }
        Ok(Value::fix(acc))
    });
    prim!(b, "logior", 0, VARIADIC, PURE, |_c, a| {
        let mut acc = 0i64;
        for (i, &x) in a.iter().enumerate() {
            acc |= int_arg(x, "logior", i + 1)?;
        }
        Ok(Value::fix(acc))
    });
    prim!(b, "logxor", 0, VARIADIC, PURE, |_c, a| {
        let mut acc = 0i64;
        for (i, &x) in a.iter().enumerate() {
            acc ^= int_arg(x, "logxor", i + 1)?;
        }
        Ok(Value::fix(acc))
    });
    prim!(b, "ash", 2, 2, PURE, |_c, a| {
        let n = int_arg(a[0], "ash", 1)?;
        let s = int_arg(a[1], "ash", 2)?;
        if s >= 0 {
            if s >= 64 {
                return if n == 0 { Ok(Value::fix(0)) } else { Err(Error::unsupported("integer overflow into bignums")) };
            }
            from_i128((n as i128) << s)
        } else {
            Ok(Value::fix(n >> (-s).min(63)))
        }
    });
}

/// Exact integer value of `v`, if it is one.
pub fn to_i128(v: Value) -> Option<i128> {
    if v.is_fix() { Some(v.fix_val() as i128) } else { None }
}
