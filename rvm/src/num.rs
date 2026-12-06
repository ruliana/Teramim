//! Generic arithmetic on fixnums and flonums.
//! Bignums and exact rationals are not supported yet (milestone 1).

use crate::value::*;

pub type R<T> = Result<T, String>;

#[derive(Clone, Copy)]
pub enum N {
    I(i64),
    F(f64),
}

pub fn num(v: Value, who: &str) -> R<N> {
    if v.is_fix() {
        return Ok(N::I(v.fix_val()));
    }
    match v.heap() {
        Some(Obj::Flonum(f)) => Ok(N::F(*f)),
        _ => Err(format!(
            "In procedure {}: Wrong type argument (expecting number): {}",
            who,
            crate::printer::to_string(v, true)
        )),
    }
}

pub fn from_i128(i: i128) -> R<Value> {
    if i >= FIX_MIN as i128 && i <= FIX_MAX as i128 {
        Ok(Value::fix(i as i64))
    } else {
        Err("integer overflow: bignums are not supported yet".into())
    }
}

pub fn to_value(n: N) -> R<Value> {
    match n {
        N::I(i) => from_i128(i as i128),
        N::F(f) => Ok(flonum(f)),
    }
}

pub fn to_f64(v: Value, who: &str) -> R<f64> {
    Ok(match num(v, who)? {
        N::I(i) => i as f64,
        N::F(f) => f,
    })
}

#[derive(Clone, Copy)]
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
    let (x, y) = (num(a, who)?, num(b, who)?);
    match (x, y) {
        (N::I(x), N::I(y)) => {
            let (x, y) = (x as i128, y as i128);
            match op {
                Op::Add => from_i128(x + y),
                Op::Sub => from_i128(x - y),
                Op::Mul => from_i128(x * y),
                Op::Div => {
                    if y == 0 {
                        Err("In procedure /: Numerical overflow".into())
                    } else if x % y == 0 {
                        from_i128(x / y)
                    } else {
                        Err("exact rationals are not supported yet".into())
                    }
                }
            }
        }
        _ => {
            let fx = match x {
                N::I(i) => i as f64,
                N::F(f) => f,
            };
            let fy = match y {
                N::I(i) => i as f64,
                N::F(f) => f,
            };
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
    match (num(a, who)?, num(b, who)?) {
        (N::I(x), N::I(y)) => {
            if y == 0 {
                return Err(format!("In procedure {}: Numerical overflow", who));
            }
            let r = match op {
                IntDiv::Quo => x.wrapping_div(y),
                IntDiv::Rem => x.wrapping_rem(y),
                IntDiv::Mod => x.rem_euclid(y) + if y < 0 && x.rem_euclid(y) != 0 { y } else { 0 },
            };
            from_i128(r as i128)
        }
        (x, y) => {
            let f = |n| match n {
                N::I(i) => i as f64,
                N::F(f) => f,
            };
            let (x, y) = (f(x), f(y));
            if x.fract() != 0.0 || y.fract() != 0.0 {
                return Err(format!(
                    "In procedure {}: Wrong type argument (expecting integer)",
                    who
                ));
            }
            Ok(flonum(match op {
                IntDiv::Quo => (x / y).trunc(),
                IntDiv::Rem => x % y,
                IntDiv::Mod => {
                    let r = x % y;
                    if r != 0.0 && (r < 0.0) != (y < 0.0) {
                        r + y
                    } else {
                        r
                    }
                }
            }))
        }
    }
}

/// Numeric comparison. Returns Ordering, None for NaN.
pub fn compare(a: Value, b: Value, who: &str) -> R<Option<std::cmp::Ordering>> {
    match (num(a, who)?, num(b, who)?) {
        (N::I(x), N::I(y)) => Ok(Some(x.cmp(&y))),
        (x, y) => {
            let f = |n| match n {
                N::I(i) => i as f64,
                N::F(f) => f,
            };
            Ok(f(x).partial_cmp(&f(y)))
        }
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
    matches!(v.heap(), Some(Obj::Flonum(f)) if f.is_finite() && f.fract() == 0.0)
}
