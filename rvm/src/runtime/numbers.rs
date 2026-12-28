//! Numbers plugin: Guile's numeric tower. Fixnums and flonums are
//! immediate or kernel objects with inline fast paths in the interpreter
//! and the JIT; everything else comes here. Bignums (`dashu` IBig),
//! exact rationals (`dashu` RBig) and complex numbers (two f64s, as Guile
//! has no exact complex numbers) are kernel types:
//!
//! - bignum: pointer-free; payload word 0 is the sign (1 = negative),
//!   then little-endian 64-bit limbs of the magnitude. Never fits a fixnum.
//! - fraction: payload [numerator, denominator], each a fixnum or bignum;
//!   reduced, denominator > 1.
//! - complex: pointer-free; payload [re bits, im bits]. As in Guile, an
//!   inexact zero imaginary part stays complex; an exact zero makes a real.

use super::{Builder, Error, PURE, R, VARIADIC, huge};
use crate::object::{self as o, FALSE, TRUE, Value, flonum, flonum_val, is_flonum};
use crate::prim;
use dashu_base::{Abs, BitTest, DivRem, Gcd, Signed, UnsignedAbs};
use dashu_int::{IBig, Sign, UBig};
use dashu_ratio::RBig;
use std::cmp::Ordering;

// ---------------------------------------------------------------- values

/// A number taken apart for the generic (slow) paths.
#[derive(Clone, Debug)]
pub enum Num {
    I(i64),
    B(IBig),
    Q(RBig),
    F(f64),
    C(f64, f64),
}

impl Num {
    fn rank(&self) -> u8 {
        match self {
            Num::I(_) | Num::B(_) => 0,
            Num::Q(_) => 1,
            Num::F(_) => 2,
            Num::C(..) => 3,
        }
    }
    fn exact(&self) -> bool {
        self.rank() <= 1
    }
    fn ibig(&self) -> IBig {
        match self {
            Num::I(i) => IBig::from(*i),
            Num::B(b) => b.clone(),
            _ => unreachable!(),
        }
    }
    fn rbig(&self) -> RBig {
        match self {
            Num::I(i) => RBig::from(*i),
            Num::B(b) => RBig::from(b.clone()),
            Num::Q(q) => q.clone(),
            _ => unreachable!(),
        }
    }
    pub fn f64(&self) -> f64 {
        match self {
            Num::I(i) => *i as f64,
            Num::B(b) => b.to_f64().value(),
            Num::Q(q) => q.to_f64().value(),
            Num::F(f) => *f,
            Num::C(re, _) => *re,
        }
    }
    fn complex(&self) -> (f64, f64) {
        match self {
            Num::C(re, im) => (*re, *im),
            n => (n.f64(), 0.0),
        }
    }
    fn is_zero(&self) -> bool {
        match self {
            Num::I(i) => *i == 0,
            Num::B(_) | Num::Q(_) => false,
            Num::F(f) => *f == 0.0,
            Num::C(re, im) => *re == 0.0 && *im == 0.0,
        }
    }
    fn is_int(&self) -> bool {
        match self {
            Num::I(_) | Num::B(_) => true,
            Num::F(f) => f.is_finite() && f.fract() == 0.0,
            _ => false,
        }
    }
}

fn norm_int(b: IBig) -> Num {
    match i64::try_from(&b) {
        Ok(i) if Value::fits_fix(i) => Num::I(i),
        _ => Num::B(b),
    }
}

fn norm_rat(q: RBig) -> Num {
    if q.denominator().is_one() {
        norm_int(q.numerator().clone())
    } else {
        Num::Q(q)
    }
}

pub fn norm_i128(i: i128) -> Num {
    if i >= o::FIX_MIN as i128 && i <= o::FIX_MAX as i128 {
        Num::I(i as i64)
    } else {
        Num::B(IBig::from(i))
    }
}

fn big_of(v: Value) -> IBig {
    let n = o::len_of(v) - 1;
    let words: Vec<u64> = (0..n).map(|i| o::get_raw(v, 1 + i)).collect();
    let mag = UBig::from_words(&words);
    let sign = if o::get_raw(v, 0) == 1 { Sign::Negative } else { Sign::Positive };
    IBig::from_parts(sign, mag)
}

/// The number `v`, if it is one.
pub fn get(v: Value) -> Option<Num> {
    if v.is_fix() {
        return Some(Num::I(v.fix_val()));
    }
    if is_flonum(v) {
        return Some(Num::F(flonum_val(v)));
    }
    if !v.is_heap() {
        return None;
    }
    match o::type_of(v) {
        o::T_BIGNUM => Some(Num::B(big_of(v))),
        o::T_FRACTION => {
            let n = get(o::get(v, 0))?.ibig();
            let d = get(o::get(v, 1))?.ibig();
            Some(Num::Q(RBig::from_parts(n, d.unsigned_abs())))
        }
        o::T_COMPLEX => Some(Num::C(f64::from_bits(o::get_raw(v, 0)), f64::from_bits(o::get_raw(v, 1)))),
        _ => None,
    }
}

/// The tower rank of a number (as `Num::rank`: 0 integer, 1 fraction,
/// 2 flonum, 3 complex), read from its tag alone: type predicates need
/// no `Num` (which copies a bignum).
fn rank_of(v: Value) -> Option<u8> {
    if v.is_fix() {
        return Some(0);
    }
    if is_flonum(v) {
        return Some(2);
    }
    if !v.is_heap() {
        return None;
    }
    match o::type_of(v) {
        o::T_BIGNUM => Some(0),
        o::T_FRACTION => Some(1),
        o::T_COMPLEX => Some(3),
        _ => None,
    }
}

pub fn num(v: Value, who: &str, pos: usize) -> R<Num> {
    get(v).ok_or_else(|| Error::wrong_type_pos(who, pos, v))
}

fn real(v: Value, who: &str, pos: usize) -> R<Num> {
    match get(v) {
        Some(Num::C(..)) | None => Err(Error::wrong_type(who, pos, "real number", v)),
        Some(n) => Ok(n),
    }
}

fn integer(v: Value, who: &str, pos: usize) -> R<Num> {
    match get(v) {
        Some(n) if n.is_int() => Ok(n),
        _ => Err(Error::wrong_type(who, pos, "integer", v)),
    }
}

fn exact_int(v: Value, who: &str, pos: usize) -> R<IBig> {
    match get(v) {
        Some(n @ (Num::I(_) | Num::B(_))) => Ok(n.ibig()),
        _ => Err(Error::wrong_type(who, pos, "exact integer", v)),
    }
}

fn alloc(ty: u16, len: usize, immortal: bool) -> Value {
    if immortal { o::alloc_immortal_object(ty, len, Value(0)) } else { o::alloc_object(ty, len, Value(0)) }
}

fn make(n: Num, immortal: bool) -> Value {
    match n {
        Num::I(i) => Value::fix(i),
        Num::B(b) => {
            if let Ok(i) = i64::try_from(&b) {
                if Value::fits_fix(i) {
                    return Value::fix(i);
                }
            }
            let (sign, mag) = b.into_parts();
            let words = mag.as_words();
            let v = alloc(o::T_BIGNUM, 1 + words.len(), immortal);
            o::set_raw(v, 0, (sign == Sign::Negative) as u64);
            for (i, &w) in words.iter().enumerate() {
                o::set_raw(v, 1 + i, w);
            }
            v
        }
        Num::Q(q) => {
            if q.denominator().is_one() {
                return make(Num::B(q.numerator().clone()), immortal);
            }
            let (n, d) = q.into_parts();
            let nv = make(Num::B(n), immortal);
            let dv = make(Num::B(IBig::from(d)), immortal);
            let v = alloc(o::T_FRACTION, 2, immortal);
            o::init(v, 0, nv);
            o::init(v, 1, dv);
            v
        }
        Num::F(f) => {
            if immortal { o::immortal_flonum(f) } else { flonum(f) }
        }
        Num::C(re, im) => {
            let v = alloc(o::T_COMPLEX, 2, immortal);
            o::set_raw(v, 0, re.to_bits());
            o::set_raw(v, 1, im.to_bits());
            v
        }
    }
}

/// A heap or immediate value for `n`.
pub fn val(n: Num) -> Value {
    make(n, false)
}

/// As `val`, for literals in code (never collected).
pub fn literal(n: Num) -> Value {
    make(n, true)
}

pub fn from_i128(i: i128) -> R<Value> {
    Ok(val(norm_i128(i)))
}

pub fn to_f64(v: Value, who: &str) -> R<f64> {
    Ok(real(v, who, 1)?.f64())
}

/// Exact integer value of `v`, if it is one that fits.
pub fn to_i128(v: Value) -> Option<i128> {
    match get(v)? {
        Num::I(i) => Some(i as i128),
        Num::B(b) => i128::try_from(&b).ok(),
        _ => None,
    }
}

// `scm->u64/truncate`: the low 64 bits of an exact integer (two's
/// complement).
pub fn scm_to_u64_truncate(v: Value, who: &str) -> R<u64> {
    if let Some(i) = to_i128(v) {
        return Ok(i as u64);
    }
    let b = exact_int(v, who, 1)?;
    let m = IBig::from(1u8) << 64;
    let r = ((b % &m) + &m) % &m;
    Ok(u64::try_from(r).unwrap_or(0))
}

/// The exact value of a finite double.
fn f64_to_exact(f: f64) -> Num {
    if f.fract() == 0.0 && f.abs() < 9.0e15 {
        return Num::I(f as i64);
    }
    let bits = f.to_bits();
    let neg = bits >> 63 == 1;
    let exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1 << 52) - 1);
    let (m, e) = if exp == 0 { (frac, -1074) } else { (frac | (1 << 52), exp - 1075) };
    let mut m = IBig::from(m);
    if neg {
        m = -m;
    }
    if e >= 0 {
        norm_int(m << e as usize)
    } else {
        norm_rat(RBig::from_parts(m, UBig::ONE << (-e) as usize))
    }
}

// ---------------------------------------------------------------- arithmetic

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

fn op_name(op: Op) -> &'static str {
    match op {
        Op::Add => "+",
        Op::Sub => "-",
        Op::Mul => "*",
        Op::Div => "/",
    }
}

fn cmul(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

/// Complex division as libguile does it (numbers.c, scm_divide): scaled
/// by the larger part of the divisor, so that squares do not overflow.
fn cdiv(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    if b.0.abs() <= b.1.abs() {
        let t = b.0 / b.1;
        let d = b.1 * (1.0 + t * t);
        ((a.0 * t + a.1) / d, (a.1 * t - a.0) / d)
    } else {
        let t = b.1 / b.0;
        let d = b.0 * (1.0 + t * t);
        ((a.0 + a.1 * t) / d, (a.1 - a.0 * t) / d)
    }
}

/// A real divided by a complex number (same scaling; no imaginary part
/// of the dividend to turn a zero into a NaN).
fn rcdiv(a: f64, b: (f64, f64)) -> (f64, f64) {
    if b.0.abs() <= b.1.abs() {
        let t = b.0 / b.1;
        let d = b.1 * (1.0 + t * t);
        ((a * t) / d, -a / d)
    } else {
        let t = b.1 / b.0;
        let d = b.0 * (1.0 + t * t);
        (a / d, -(a * t) / d)
    }
}

pub fn arith_num(op: Op, x: Num, y: Num) -> R<Num> {
    let rank = x.rank().max(y.rank());
    Ok(match rank {
        0 => {
            if let (Num::I(a), Num::I(b)) = (&x, &y) {
                let (a, b) = (*a as i128, *b as i128);
                match op {
                    Op::Add => return Ok(norm_i128(a + b)),
                    Op::Sub => return Ok(norm_i128(a - b)),
                    Op::Mul => return Ok(norm_i128(a * b)),
                    Op::Div => {
                        if b == 0 {
                            return Err(Error::overflow("divide"));
                        }
                        if a % b == 0 {
                            return Ok(norm_i128(a / b));
                        }
                    }
                }
            }
            let (a, b) = (x.ibig(), y.ibig());
            match op {
                Op::Add => norm_int(a + b),
                Op::Sub => norm_int(a - b),
                Op::Mul => norm_int(huge::mul(a, b)?),
                Op::Div => {
                    if b.is_zero() {
                        return Err(Error::overflow("divide"));
                    }
                    norm_rat(RBig::from_parts_signed(a, b))
                }
            }
        }
        1 => {
            let (a, b) = (x.rbig(), y.rbig());
            match op {
                Op::Add => norm_rat(a + b),
                Op::Sub => norm_rat(a - b),
                Op::Mul => norm_rat(a * b),
                Op::Div => {
                    if b.is_zero() {
                        return Err(Error::overflow("divide"));
                    }
                    norm_rat(a / b)
                }
            }
        }
        2 => {
            // As Guile: (- 0 y) is (- y), so (- 0 0.0) is -0.0.
            if op == Op::Sub && x.exact() && x.is_zero() {
                return Ok(Num::F(-y.f64()));
            }
            if op == Op::Div && y.exact() && y.is_zero() {
                return Err(Error::overflow("divide"));
            }
            let (a, b) = (x.f64(), y.f64());
            Num::F(match op {
                Op::Add => a + b,
                Op::Sub => a - b,
                Op::Mul => a * b,
                Op::Div => a / b,
            })
        }
        _ => {
            if op == Op::Sub && x.exact() && x.is_zero() {
                let (re, im) = y.complex();
                return Ok(Num::C(-re, -im));
            }
            if op == Op::Div && y.exact() && y.is_zero() {
                return Err(Error::overflow("divide"));
            }
            // A real operand has no imaginary part (libguile): the
            // other's goes through untouched, signed zeros and NaNs too.
            let (re, im) = match (&x, &y) {
                (Num::C(xr, xi), Num::C(yr, yi)) => {
                    let (a, b) = ((*xr, *xi), (*yr, *yi));
                    match op {
                        Op::Add => (a.0 + b.0, a.1 + b.1),
                        Op::Sub => (a.0 - b.0, a.1 - b.1),
                        Op::Mul => cmul(a, b),
                        Op::Div => cdiv(a, b),
                    }
                }
                (Num::C(xr, xi), _) => {
                    let r = y.f64();
                    match op {
                        Op::Add => (xr + r, *xi),
                        Op::Sub => (xr - r, *xi),
                        Op::Mul => (xr * r, xi * r),
                        Op::Div => (xr / r, xi / r),
                    }
                }
                (_, Num::C(yr, yi)) => {
                    let r = x.f64();
                    match op {
                        Op::Add => (r + yr, *yi),
                        Op::Sub => (r - yr, -yi),
                        Op::Mul => (r * yr, r * yi),
                        Op::Div => rcdiv(r, (*yr, *yi)),
                    }
                }
                _ => unreachable!(),
            };
            Num::C(re, im)
        }
    })
}

/// Both operands as doubles when one is a flonum and the other a
/// flonum or a fixnum (Guile converts the fixnum, as scm_sum does).
#[inline(always)]
fn flo_pair(a: Value, b: Value) -> Option<(f64, f64)> {
    let fa = if a.is_imm_flonum() { Some(a.imm_flonum_val()) } else { None };
    let fb = if b.is_imm_flonum() { Some(b.imm_flonum_val()) } else { None };
    match (fa, fb) {
        (Some(x), Some(y)) => Some((x, y)),
        (Some(x), None) if b.is_fix() => Some((x, b.fix_val() as f64)),
        (None, Some(y)) if a.is_fix() => Some((a.fix_val() as f64, y)),
        _ => None,
    }
}

/// Doubles for an exact comparison: fixnums only where the conversion is
/// exact (|i| <= 2^53).
#[inline(always)]
fn flo_pair_cmp(a: Value, b: Value) -> Option<(f64, f64)> {
    const LIM: i64 = 1 << 53;
    let ok = |v: Value| !v.is_fix() || (-LIM..=LIM).contains(&v.fix_val());
    if ok(a) && ok(b) { flo_pair(a, b) } else { None }
}

pub fn arith(op: Op, a: Value, b: Value) -> R<Value> {
    // Two fixnums and a fixnum result: the common case, without `Num`.
    if a.is_fix() && b.is_fix() {
        let (x, y) = (a.fix_val(), b.fix_val());
        let r = match op {
            Op::Add => x.checked_add(y),
            Op::Sub => x.checked_sub(y),
            Op::Mul => x.checked_mul(y),
            Op::Div => None,
        };
        if let Some(r) = r.filter(|&r| Value::fits_fix(r)) {
            return Ok(Value::fix(r));
        }
    }
    if let Some((x, y)) = flo_pair(a, b) {
        return Ok(flonum(match op {
            Op::Add => x + y,
            // As Guile: (- 0 y) with an exact 0 is (- y), so -0.0 for 0.0.
            Op::Sub if a.is_fix() && a.fix_val() == 0 => -y,
            Op::Sub => x - y,
            Op::Mul => x * y,
            // As Guile: an exact zero divisor is an error, 0.0 is not.
            Op::Div if b.is_fix() && b.fix_val() == 0 => return Err(Error::overflow("divide")),
            Op::Div => x / y,
        }));
    }
    let who = op_name(op);
    let x = num(a, who, 1)?;
    let y = num(b, who, 2)?;
    Ok(val(arith_num(op, x, y)?))
}

/// Numeric comparison of reals. None when unordered (NaN).
fn cmp_num(x: &Num, y: &Num) -> Option<Ordering> {
    match (x, y) {
        (Num::I(a), Num::I(b)) => Some(a.cmp(b)),
        (Num::F(a), Num::F(b)) => a.partial_cmp(b),
        (Num::F(f), e) if e.exact() => cmp_float_exact(*f, e),
        (e, Num::F(f)) if e.exact() => cmp_float_exact(*f, e).map(Ordering::reverse),
        (a, b) if a.rank() == 0 && b.rank() == 0 => Some(a.ibig().cmp(&b.ibig())),
        (a, b) => Some(a.rbig().cmp(&b.rbig())),
    }
}

fn cmp_float_exact(f: f64, e: &Num) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f.is_infinite() {
        return Some(if f > 0.0 { Ordering::Greater } else { Ordering::Less });
    }
    let x = f64_to_exact(f);
    cmp_num(&x, e)
}

pub fn compare(a: Value, b: Value, who: &str) -> R<Option<Ordering>> {
    if let Some((x, y)) = flo_pair_cmp(a, b) {
        return Ok(x.partial_cmp(&y));
    }
    let x = real(a, who, 1)?;
    let y = real(b, who, 2)?;
    Ok(cmp_num(&x, &y))
}

pub fn lt(a: Value, b: Value) -> R<bool> {
    if a.is_fix() && b.is_fix() {
        return Ok(a.fix_val() < b.fix_val());
    }
    Ok(compare(a, b, "<")? == Some(Ordering::Less))
}
pub fn le(a: Value, b: Value) -> R<bool> {
    if a.is_fix() && b.is_fix() {
        return Ok(a.fix_val() <= b.fix_val());
    }
    Ok(matches!(compare(a, b, "<=")?, Some(Ordering::Less | Ordering::Equal)))
}
pub fn num_eq(a: Value, b: Value) -> R<bool> {
    if a.is_fix() && b.is_fix() {
        return Ok(a == b);
    }
    if let Some((x, y)) = flo_pair_cmp(a, b) {
        return Ok(x == y);
    }
    let x = num(a, "=", 1)?;
    let y = num(b, "=", 2)?;
    if let (Num::C(..), _) | (_, Num::C(..)) = (&x, &y) {
        // Like Guile: a complex equals an exact number only when its
        // imaginary part is zero and its real part equals it exactly.
        let part = |n: &Num, imag: bool| match n {
            Num::C(r, i) => Num::F(if imag { *i } else { *r }),
            _ if imag => Num::I(0),
            n => n.clone(),
        };
        return Ok(cmp_num(&part(&x, false), &part(&y, false)) == Some(Ordering::Equal)
            && cmp_num(&part(&x, true), &part(&y, true)) == Some(Ordering::Equal));
    }
    Ok(cmp_num(&x, &y) == Some(Ordering::Equal))
}

pub fn is_integer(v: Value) -> bool {
    v.is_fix() || get(v).is_some_and(|n| n.is_int())
}

// ---------------------------------------------------------------- division

#[derive(Clone, Copy)]
pub enum IntDiv {
    Quo,
    Rem,
    Mod,
}

/// Rounding mode of an integer division.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Round {
    Floor,
    Ceiling,
    Truncate,
    Round,
    Euclidean,
    Centered,
}

/// Exact quotient rounding: q such that r = x - q*y.
fn exact_quotient(x: &RBig, y: &RBig, mode: Round) -> IBig {
    let t = x / y; // exact
    let (n, d) = (t.numerator().clone(), IBig::from(t.denominator().clone()));
    let floor = |n: &IBig, d: &IBig| -> IBig {
        let (q, r) = n.clone().div_rem(d.clone());
        if !r.is_zero() && (r.signum() != d.signum()) { q - IBig::ONE } else { q }
    };
    match mode {
        Round::Floor => floor(&n, &d),
        Round::Ceiling => -floor(&(-n), &d),
        Round::Truncate => n.div_rem(d).0,
        Round::Round => {
            // Nearest, ties to even.
            let two = IBig::from(2);
            let f = floor(&n, &d);
            let rem2 = (&n - &f * &d) * &two; // 2*(t - floor(t)) * d
            match rem2.cmp(&d) {
                Ordering::Less => f,
                Ordering::Greater => f + IBig::ONE,
                Ordering::Equal => {
                    if f.bit(0) { f + IBig::ONE } else { f }
                }
            }
        }
        Round::Euclidean => {
            if y.is_positive() { floor(&n, &d) } else { -floor(&(-n), &d) }
        }
        Round::Centered => {
            // q = round-half-up of x/y in the sense of -|y|/2 <= r < |y|/2.
            // y > 0: q = floor(t + 1/2); y < 0: q = ceiling(t - 1/2).
            let two = IBig::from(2);
            if y.is_positive() {
                floor(&(&n * &two + &d), &(&d * &two))
            } else {
                -floor(&(-(&n * &two) + &d), &(&d * &two))
            }
        }
    }
}

fn float_quotient(x: f64, y: f64, mode: Round) -> f64 {
    let t = x / y;
    match mode {
        Round::Floor => t.floor(),
        Round::Ceiling => t.ceil(),
        Round::Truncate => t.trunc(),
        Round::Round => round_even(t),
        Round::Euclidean => {
            if y > 0.0 { t.floor() } else { t.ceil() }
        }
        Round::Centered => {
            if y > 0.0 { (t + 0.5).floor() } else { (t - 0.5).ceil() }
        }
    }
}

fn round_name(mode: Round) -> &'static str {
    match mode {
        Round::Floor => "floor",
        Round::Ceiling => "ceiling",
        Round::Truncate => "truncate",
        Round::Round => "round",
        Round::Euclidean => "euclidean",
        Round::Centered => "centered",
    }
}

/// (quotient, remainder) of x by y under `mode`.
pub fn divide(mode: Round, a: Value, b: Value, who: &str) -> R<(Value, Value)> {
    let x = real(a, who, 1)?;
    let y = real(b, who, 2)?;
    // Any zero divisor, exact or not (libguile scm_num_overflow), under
    // the name libguile reports: `euclidean` is `floor` there for this
    // divisor, and floor/ of two exact numbers is "floor-divide".
    if y.is_zero() {
        let name = who.trim_start_matches('%').replace("euclidean", "floor");
        return Err(Error::overflow(&match name.strip_suffix('/') {
            Some(stem) if x.exact() && y.exact() => format!("{}-divide", stem),
            _ => name,
        }));
    }
    if x.exact() && y.exact() {
        if let (Num::I(a), Num::I(b)) = (&x, &y) {
            let (a, b) = (*a, *b);
            let (q0, r0) = (a / b, a % b);
            let q = match mode {
                Round::Truncate => q0,
                Round::Floor => if r0 != 0 && ((r0 < 0) != (b < 0)) { q0 - 1 } else { q0 },
                Round::Ceiling => if r0 != 0 && ((r0 < 0) == (b < 0)) { q0 + 1 } else { q0 },
                Round::Euclidean => {
                    if r0 < 0 { if b > 0 { q0 - 1 } else { q0 + 1 } } else { q0 }
                }
                _ => exact_quotient(&RBig::from(a), &RBig::from(b), mode).try_into().unwrap_or(0),
            };
            let r = a as i128 - q as i128 * b as i128;
            return Ok((val(norm_i128(q as i128)), val(norm_i128(r))));
        }
        // Two integers: one truncating division, then the mode's
        // adjustment. (The rational path below reduces x/y with a gcd,
        // which was 60% of a bignum spigot.)
        if x.rank() == 0 && y.rank() == 0 && !matches!(mode, Round::Round | Round::Centered) {
            let d = y.ibig();
            let (q0, r0) = huge::div_rem(x.ibig(), d.clone())?;
            let same = r0.signum() == d.signum();
            let step: i8 = match mode {
                _ if r0.is_zero() => 0,
                Round::Truncate => 0,
                Round::Floor => if same { 0 } else { -1 },
                Round::Ceiling => if same { 1 } else { 0 },
                // Euclidean: floor for a positive divisor, ceiling otherwise.
                _ if d.is_positive() => if same { 0 } else { -1 },
                _ => if same { 1 } else { 0 },
            };
            let (q, r) = match step {
                0 => (q0, r0),
                1 => (q0 + IBig::ONE, r0 - d),
                _ => (q0 - IBig::ONE, r0 + d),
            };
            return Ok((val(norm_int(q)), val(norm_int(r))));
        }
        let (xr, yr) = (x.rbig(), y.rbig());
        let q = exact_quotient(&xr, &yr, mode);
        let r = xr - RBig::from(q.clone()) * yr;
        return Ok((val(norm_int(q)), val(norm_rat(r))));
    }
    let (xf, yf) = (x.f64(), y.f64());
    let q = float_quotient(xf, yf, mode);
    Ok((flonum(q), flonum(xf - q * yf)))
}

pub fn int_div(op: IntDiv, a: Value, b: Value) -> R<Value> {
    if a.is_fix() && b.is_fix() && b.fix_val() != 0 {
        // Fixnums: no overflow except MIN / -1, which fits in i128.
        let (x, y) = (a.fix_val() as i128, b.fix_val() as i128);
        let r = match op {
            IntDiv::Quo => x / y,
            IntDiv::Rem => x % y,
            IntDiv::Mod => {
                let m = x % y;
                if m != 0 && (m < 0) != (y < 0) { m + y } else { m }
            }
        };
        return Ok(val(norm_i128(r)));
    }
    // libguile checks the arguments under the R5RS name and divides with
    // the procedure the name stands for (which a zero divisor reports).
    let (who, divider, mode) = match op {
        IntDiv::Quo => ("quotient", "truncate-quotient", Round::Truncate),
        IntDiv::Rem => ("remainder", "truncate-remainder", Round::Truncate),
        IntDiv::Mod => ("modulo", "floor-remainder", Round::Floor),
    };
    integer(a, who, 1)?;
    integer(b, who, 2)?;
    let (q, r) = divide(mode, a, b, divider)?;
    Ok(match op {
        IntDiv::Quo => q,
        _ => r,
    })
}

// ---------------------------------------------------------------- unary ops

/// Guile's scm_c_round: floor(x + 1/2), adjusted to even on ties (so
/// small negatives round to 0.0, not -0.0).
fn round_even(x: f64) -> f64 {
    if x == x.floor() {
        return x;
    }
    let plus_half = x + 0.5;
    let result = plus_half.floor();
    if plus_half == result && plus_half / 2.0 != (plus_half / 2.0).floor() { result - 1.0 } else { result }
}

fn rounding(v: Value, mode: Round) -> R<Value> {
    let who = round_name(mode);
    Ok(match real(v, who, 1)? {
        Num::I(_) | Num::B(_) => v,
        Num::Q(q) => val(norm_int(exact_quotient(&q, &RBig::ONE, mode))),
        Num::F(f) => flonum(match mode {
            Round::Floor => f.floor(),
            Round::Ceiling => f.ceil(),
            Round::Truncate => f.trunc(),
            _ => round_even(f),
        }),
        Num::C(..) => unreachable!(),
    })
}

pub fn abs(v: Value) -> R<Value> {
    if v.is_fix() && v.fix_val() != o::FIX_MIN {
        return Ok(Value::fix(v.fix_val().abs()));
    }
    Ok(match real(v, "abs", 1)? {
        Num::I(i) => val(norm_i128((i as i128).abs())),
        Num::B(b) => val(Num::B(b.abs())),
        Num::Q(q) => val(Num::Q(q.abs())),
        Num::F(f) => flonum(f.abs()),
        Num::C(..) => unreachable!(),
    })
}

fn to_exact(v: Value, who: &str) -> R<Value> {
    match num(v, who, 1)? {
        Num::F(f) if f.is_finite() => Ok(val(f64_to_exact(f))),
        Num::F(_) => Err(Error::out_of_range(who, 1, v)),
        Num::C(..) => Err(Error::wrong_type(who, 1, "real number", v)),
        _ => Ok(v),
    }
}

pub fn to_inexact(v: Value, who: &str) -> R<Value> {
    Ok(match num(v, who, 1)? {
        Num::C(..) => v,
        n => flonum(n.f64()),
    })
}

fn isqrt(b: &IBig) -> R<(IBig, IBig)> {
    let (s, r) = huge::sqrt_rem(&b.unsigned_abs())?;
    Ok((IBig::from(s), IBig::from(r)))
}

fn csqrt(re: f64, im: f64) -> (f64, f64) {
    let m = (re * re + im * im).sqrt();
    let r = ((m + re) / 2.0).sqrt();
    let i = ((m - re) / 2.0).sqrt();
    (r, i.copysign(im))
}

/// Square root of a non-negative exact integer as a flonum, also when
/// the integer itself is beyond the flonum range (like Guile, which
/// scales by an even power of two first).
fn big_sqrt_f64(b: &IBig) -> f64 {
    let bits = b.bit_len();
    if bits <= 1000 {
        return b.to_f64().value().sqrt();
    }
    let sh = (bits - 106) & !1;
    let m = (b >> sh).to_f64().value();
    let half = (sh / 2) as i32;
    if half > 1100 {
        return f64::INFINITY;
    }
    m.sqrt() * 2f64.powi(half)
}

/// Square root of the positive ratio n/d as a flonum, also when n, d or
/// n/d is beyond the flonum range: the quotient is taken with about 128
/// significant bits, scaled by an even power of two.
fn ratio_sqrt_f64(n: &IBig, d: &IBig) -> f64 {
    let s = (128 - (n.bit_len() as i64 - d.bit_len() as i64)) & !1;
    let q = if s >= 0 { (n << s as usize) / d } else { n / (d << (-s) as usize) };
    // sqrt(q) * 2^(-s/2), in two steps so that the power itself stays in
    // range.
    let k = -s / 2;
    let (k1, k2) = (k / 2, k - k / 2);
    q.to_f64().value().sqrt() * 2f64.powi(k1 as i32) * 2f64.powi(k2 as i32)
}

pub fn sqrt(v: Value) -> R<Value> {
    Ok(match num(v, "sqrt", 1)? {
        n @ (Num::I(_) | Num::B(_)) => {
            let b = n.ibig();
            if b.is_negative() {
                let (s, r) = isqrt(&b)?;
                if r.is_zero() {
                    // Guile has no exact complex numbers.
                    return Ok(val(Num::C(0.0, s.to_f64().value())));
                }
                return Ok(val(Num::C(0.0, big_sqrt_f64(&-b))));
            }
            let (s, r) = isqrt(&b)?;
            if r.is_zero() { val(norm_int(s)) } else { flonum(big_sqrt_f64(&b)) }
        }
        Num::Q(q) => {
            let (n, d) = (q.numerator(), IBig::from(q.denominator().clone()));
            if q.is_positive() {
                let (sn, rn) = isqrt(n)?;
                let (sd, rd) = isqrt(&d)?;
                if rn.is_zero() && rd.is_zero() {
                    return Ok(val(norm_rat(RBig::from_parts_signed(sn, sd))));
                }
                flonum(ratio_sqrt_f64(n, &d))
            } else {
                val(Num::C(0.0, ratio_sqrt_f64(&-n, &d)))
            }
        }
        Num::F(f) if f < 0.0 => val(Num::C(0.0, (-f).sqrt())),
        Num::F(f) => flonum(f.sqrt()),
        Num::C(re, im) => {
            let (a, b) = csqrt(re, im);
            val(Num::C(a, b))
        }
    })
}

fn exact_integer_sqrt(v: Value) -> R<(Value, Value)> {
    let b = exact_int(v, "exact-integer-sqrt", 1)?;
    if b.is_negative() {
        return Err(Error::wrong_type("exact-integer-sqrt", 1, "exact non-negative integer", v));
    }
    let (s, r) = isqrt(&b)?;
    Ok((val(norm_int(s)), val(norm_int(r))))
}

fn cexp(re: f64, im: f64) -> (f64, f64) {
    let m = re.exp();
    (m * im.cos(), m * im.sin())
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CDouble {
    re: f64,
    im: f64,
}
unsafe extern "C" {
    // libm's C99 complex functions (`double _Complex` is passed and
    // returned like this struct on the SysV ABI), as libguile uses them.
    #[link_name = "clog"]
    fn c_clog(z: CDouble) -> CDouble;
}

fn clog(re: f64, im: f64) -> (f64, f64) {
    let r = unsafe { c_clog(CDouble { re, im }) };
    (r.re, r.im)
}

/// libguile's `log_of_shifted_double`: log(x * 2^shift).
fn log_shifted(x: f64, shift: i64) -> Value {
    let ans = x.abs().ln() + shift as f64 * std::f64::consts::LN_2;
    if x.is_sign_negative() && !x.is_nan() {
        val(Num::C(ans, std::f64::consts::PI))
    } else {
        flonum(ans)
    }
}

/// `scm_integer_frexp_z`: |significand| in [0.5, 1) (truncated to 53
/// bits, like `mpz_get_d_2exp`) and the exponent.
fn big_frexp(b: &IBig) -> (f64, i64) {
    let bits = b.bit_len();
    let mag = b.unsigned_abs();
    let top: u64 = if bits > 53 { u64::try_from(&(mag >> (bits - 53))).unwrap() } else { u64::try_from(&mag).unwrap() << (53 - bits) };
    let f = top as f64 / (1u64 << 53) as f64;
    (if b.is_negative() { -f } else { f }, bits as i64)
}

/// libguile's `log_of_exact_integer`.
fn log_exact_int(n: &IBig) -> Value {
    let (f, e) = big_frexp(n);
    log_shifted(f, e)
}

/// libguile's `log_of_fraction`: log(n/d) for exact non-zero n, d.
fn log_fraction(n: &IBig, d: &IBig) -> R<Value> {
    let (ns, ds) = (integer_length(n) as i64, integer_length(d) as i64);
    if (ns - ds).abs() > 1 {
        return arith(Op::Sub, log_exact_int(n), log_exact_int(d));
    }
    let q = |num: IBig| Num::Q(RBig::from_parts(num, d.unsigned_abs())).f64();
    if !n.is_negative() {
        Ok(flonum(q(n - d).ln_1p()))
    } else {
        Ok(val(Num::C(q(IBig::from(n.unsigned_abs()) - d).ln_1p(), std::f64::consts::PI)))
    }
}

fn exp(v: Value) -> R<Value> {
    Ok(match num(v, "exp", 1)? {
        Num::I(0) => Value::fix(1),
        Num::C(re, im) => {
            let (a, b) = cexp(re, im);
            val(Num::C(a, b))
        }
        n => flonum(n.f64().exp()),
    })
}

fn log(v: Value) -> R<Value> {
    Ok(match num(v, "log", 1)? {
        Num::C(re, im) => {
            let (a, b) = clog(re, im);
            val(Num::C(a, b))
        }
        Num::F(f) => log_shifted(f, 0),
        Num::I(0) => return Err(Error::overflow("log")),
        Num::I(i) => log_shifted(i as f64, 0),
        Num::B(b) => log_exact_int(&b),
        Num::Q(q) => log_fraction(q.numerator(), &IBig::from(q.denominator().clone()))?,
    })
}

fn log10(v: Value) -> R<Value> {
    let log10e = std::f64::consts::LOG10_E;
    Ok(match num(v, "log10", 1)? {
        Num::C(re, im) => {
            // glibc's clog10, which macOS lacks: log10 of the modulus, the
            // argument over ln 10.
            val(Num::C(re.hypot(im).log10(), im.atan2(re) * log10e))
        }
        Num::I(0) => return Err(Error::overflow("log10")),
        n @ (Num::F(_) | Num::I(_)) => {
            let re = n.f64();
            let l = re.abs().log10();
            if re.is_sign_negative() && !re.is_nan() {
                val(Num::C(l, log10e * std::f64::consts::PI))
            } else {
                flonum(l)
            }
        }
        Num::B(b) => arith(Op::Mul, flonum(log10e), log_exact_int(&b))?,
        Num::Q(q) => arith(Op::Mul, flonum(log10e), log_fraction(q.numerator(), &IBig::from(q.denominator().clone()))?)?,
    })
}

/// b^e, for a result of at most 2^32 bits (as `ash`).
fn exact_pow(b: &IBig, e: u64) -> R<IBig> {
    if (b.bit_len() as u128).saturating_sub(1) * e as u128 > 1 << 32 {
        return Err(Error::overflow("integer-expt"));
    }
    huge::pow(b, e as usize)
}

fn expt(a: Value, b: Value) -> R<Value> {
    let x = num(a, "expt", 1)?;
    let y = num(b, "expt", 2)?;
    match (&x, &y) {
        (Num::I(-1 | 0 | 1), Num::I(_) | Num::B(_)) => {
            let e = y.ibig();
            return Ok(match x {
                _ if e.is_zero() => Value::fix(1),
                Num::I(0) if e.is_negative() => flonum(f64::NAN),
                Num::I(-1) if !e.bit(0) => Value::fix(1),
                _ => a,
            });
        }
        (_, Num::I(e)) if x.exact() => {
            // x^|e| = n/d; a negative exponent turns it over.
            let (n, d) = match &x {
                Num::Q(q) => (q.numerator().clone(), IBig::from(q.denominator().clone())),
                _ => (x.ibig(), IBig::ONE),
            };
            let (up, down) = (exact_pow(&n, e.unsigned_abs())?, exact_pow(&d, e.unsigned_abs())?);
            let p = |n: IBig, d: IBig| val(norm_rat(RBig::from_parts_signed(n, d)));
            return Ok(if *e >= 0 { p(up, down) } else { p(down, up) });
        }
        // An inexact base: by squaring (integer-expt), which gives exact 1
        // for a zero exponent and 5e-324 for (expt 2.0 -1074).
        (_, Num::I(_) | Num::B(_)) if !x.exact() => return integer_expt(a, b),
        // An inexact integer exponent (libguile, scm_expt): the same with
        // the exponent made exact, so that squaring a negative or complex
        // number picks up no imaginary round-off; the result is inexact.
        (_, Num::F(f)) if f.is_finite() && f.fract() == 0.0 => {
            let base = to_inexact(a, "expt")?;
            let r = integer_expt(base, val(f64_to_exact(*f)))?;
            return to_inexact(r, "expt");
        }
        (_, Num::B(_)) if x.exact() => {
            // More digits than there is memory for.
            return Err(Error::overflow("integer-expt"));
        }
        _ => {}
    }
    if let (Num::C(..), _) | (_, Num::C(..)) = (&x, &y) {
        let (lr, li) = clog_num(&x);
        let (yr, yi) = y.complex();
        let (er, ei) = cmul((lr, li), (yr, yi));
        let (a, b) = cexp(er, ei);
        return Ok(val(Num::C(a, b)));
    }
    let (xf, yf) = (x.f64(), y.f64());
    if xf < 0.0 && yf.fract() != 0.0 {
        let (lr, li) = clog(xf, 0.0);
        let (a, b) = cexp(lr * yf, li * yf);
        return Ok(val(Num::C(a, b)));
    }
    Ok(flonum(xf.powf(yf)))
}

fn clog_num(x: &Num) -> (f64, f64) {
    let (re, im) = x.complex();
    clog(re, im)
}

/// A transcendental function as libguile defines it (numbers.c): `f` on
/// a real inside `domain`, `cf` on a complex number or a real outside.
/// `v` is 0 or 1 where the function has the exact value `y`.
fn exact_at(v: Value, x: i64, y: i64, f: impl FnOnce() -> R<Value>) -> R<Value> {
    if v == Value::fix(x) { Ok(Value::fix(y)) } else { f() }
}

fn float_fn(v: Value, who: &str, f: fn(f64) -> f64, domain: fn(f64) -> bool, cf: fn(C) -> C) -> R<Value> {
    let z = match num(v, who, 1)? {
        Num::C(re, im) => (re, im),
        n => {
            let x = n.f64();
            if domain(x) {
                return Ok(flonum(f(x)));
            }
            (x, 0.0)
        }
    };
    let (re, im) = cf(z);
    Ok(val(Num::C(re, im)))
}

type C = (f64, f64);
fn everywhere(_: f64) -> bool {
    true
}
fn unit(x: f64) -> bool {
    (-1.0..=1.0).contains(&x)
}
fn csin((x, y): C) -> C {
    (x.sin() * y.cosh(), x.cos() * y.sinh())
}
fn ccos((x, y): C) -> C {
    (x.cos() * y.cosh(), -x.sin() * y.sinh())
}
fn ctan((x, y): C) -> C {
    let (x, y) = (2.0 * x, 2.0 * y);
    let w = x.cos() + y.cosh();
    (x.sin() / w, y.sinh() / w)
}
fn csinh((x, y): C) -> C {
    (x.sinh() * y.cos(), x.cosh() * y.sin())
}
fn ccosh((x, y): C) -> C {
    (x.cosh() * y.cos(), x.sinh() * y.sin())
}
fn ctanh((x, y): C) -> C {
    let (x, y) = (2.0 * x, 2.0 * y);
    let w = x.cosh() + y.cos();
    (x.sinh() / w, y.sin() / w)
}
/// log(z + sqrt(z^2 + 1))
fn casinh(z: C) -> C {
    let q = cmul(z, z);
    let r = csqrt(q.0 + 1.0, q.1);
    clog(z.0 + r.0, z.1 + r.1)
}
/// log(z + sqrt(z^2 - 1))
fn cacosh(z: C) -> C {
    let q = cmul(z, z);
    let r = csqrt(q.0 - 1.0, q.1);
    clog(z.0 + r.0, z.1 + r.1)
}
/// log((1 + z) / (1 - z)) / 2
fn catanh(z: C) -> C {
    // A real quotient is on the upper side of the cut of `log`.
    let q = if z.1 == 0.0 { ((1.0 + z.0) / (1.0 - z.0), 0.0) } else { cdiv((1.0 + z.0, z.1), (1.0 - z.0, -z.1)) };
    let l = clog(q.0, q.1);
    (l.0 / 2.0, l.1 / 2.0)
}
/// -i asinh(iz)
fn casin((x, y): C) -> C {
    // (0 - y: a real number is on the side of the cut that +0 is on.)
    cmul((0.0, -1.0), casinh((0.0 - y, x)))
}
/// pi/2 + i asinh(iz)
fn cacos((x, y): C) -> C {
    let w = cmul((0.0, 1.0), casinh((0.0 - y, x)));
    (std::f64::consts::FRAC_PI_2 + w.0, w.1)
}
/// log((i - z) / (i + z)) / 2i
fn catan((x, y): C) -> C {
    let q = cdiv((-x, 1.0 - y), (x, 1.0 + y));
    let l = clog(q.0, q.1);
    cdiv(l, (0.0, 2.0))
}

// ---------------------------------------------------------------- integers

fn gcd2(a: &Num, b: &Num) -> Num {
    match (a, b) {
        (Num::I(x), Num::I(y)) => {
            let (mut x, mut y) = ((*x as i128).abs(), (*y as i128).abs());
            while y != 0 {
                (x, y) = (y, x % y);
            }
            norm_i128(x)
        }
        _ => norm_int(IBig::from(a.ibig().gcd(b.ibig()))),
    }
}

fn int_args(args: &[Value], who: &str) -> R<(Vec<Num>, bool)> {
    let mut inexact = false;
    let mut v = Vec::with_capacity(args.len());
    for (i, &a) in args.iter().enumerate() {
        let n = integer(a, who, i + 1)?;
        if let Num::F(f) = n {
            inexact = true;
            v.push(f64_to_exact(f));
        } else {
            v.push(n);
        }
    }
    Ok((v, inexact))
}

fn finish_int(n: Num, inexact: bool) -> Value {
    if inexact { flonum(n.f64()) } else { val(n) }
}

fn gcd(args: &[Value]) -> R<Value> {
    let (ns, inexact) = int_args(args, "gcd")?;
    let mut acc = Num::I(0);
    for n in &ns {
        acc = gcd2(&acc, n);
    }
    Ok(finish_int(acc, inexact))
}

fn lcm(args: &[Value]) -> R<Value> {
    let (ns, inexact) = int_args(args, "lcm")?;
    let mut acc = Num::I(1);
    for n in &ns {
        if n.is_zero() {
            return Ok(finish_int(Num::I(0), inexact));
        }
        let g = gcd2(&acc, n);
        let p = arith_num(Op::Mul, acc.clone(), n.clone())?;
        let q = arith_num(Op::Div, p, g)?;
        acc = match q {
            Num::I(i) => norm_i128((i as i128).abs()),
            Num::B(b) => Num::B(b.abs()),
            q => q,
        };
    }
    Ok(finish_int(acc, inexact))
}

/// Two's-complement bit operations, with a fixnum fast path.
#[derive(Clone, Copy)]
pub enum Log {
    And,
    Ior,
    Xor,
    Sub,
}

pub fn logop(op: Log, a: Value, b: Value, who: &str) -> R<Value> {
    if a.is_fix() && b.is_fix() {
        let (i, j) = (a.fix_val(), b.fix_val());
        return Ok(Value::fix(match op {
            Log::And => i & j,
            Log::Ior => i | j,
            Log::Xor => i ^ j,
            Log::Sub => i & !j,
        }));
    }
    let x = exact_int(a, who, 1)?;
    let y = exact_int(b, who, 2)?;
    Ok(val(norm_int(match op {
        Log::And => x & y,
        Log::Ior => x | y,
        Log::Xor => x ^ y,
        Log::Sub => x & !y,
    })))
}

/// Arithmetic shift: n * 2^s, rounding toward -inf for s < 0.
pub fn ash(a: Value, s: i64, who: &str) -> R<Value> {
    if a.is_fix() {
        let n = a.fix_val();
        if s <= 0 {
            return Ok(Value::fix(n >> (-s).min(63)));
        }
        if n == 0 {
            return Ok(a);
        }
        if s < 64 {
            return Ok(val(norm_i128((n as i128) << s)));
        }
    }
    let x = exact_int(a, who, 1)?;
    if s >= 0 {
        if s > (1 << 32) {
            return Err(Error::overflow(who));
        }
        Ok(val(norm_int(x << s as usize)))
    } else {
        let k = (-s) as usize;
        if k >= x.bit_len() + 1 {
            return Ok(Value::fix(if x.is_negative() { -1 } else { 0 }));
        }
        // Floor division by 2^k.
        let d = IBig::from(UBig::ONE << k);
        let (q, r) = x.div_rem(&d);
        Ok(val(norm_int(if r.is_negative() { q - IBig::ONE } else { q })))
    }
}

fn shift_count(v: Value, who: &str) -> R<i64> {
    match get(v) {
        Some(Num::I(i)) => Ok(i),
        Some(Num::B(b)) => Ok(if b.is_negative() { i64::MIN / 2 } else { i64::MAX / 2 }),
        _ => Err(Error::wrong_type(who, 2, "exact integer", v)),
    }
}

fn integer_length(x: &IBig) -> usize {
    if x.is_negative() { (!x.clone()).bit_len() } else { x.bit_len() }
}

fn logcount(x: &IBig) -> usize {
    if x.is_negative() { (!x.clone()).unsigned_abs().count_ones() } else { x.unsigned_abs().count_ones() }
}

fn logbit(i: usize, x: &IBig) -> bool {
    if x.is_negative() { !(!x.clone()).unsigned_abs().bit(i) } else { x.unsigned_abs().bit(i) }
}

pub fn is_exact_integer(v: Value) -> bool {
    matches!(num(v, "", 1), Ok(Num::I(_) | Num::B(_)))
}

pub fn from_u64(x: u64) -> Value {
    val(norm_int(IBig::from(x)))
}

fn integer_expt(n: Value, k: Value) -> R<Value> {
    let who = "integer-expt";
    let kn = num(k, who, 2)?;
    if !matches!(kn, Num::I(_) | Num::B(_)) {
        return Err(Error::wrong_type(who, 2, "exact integer", k));
    }
    let x = num(n, who, 1)?;
    if kn.is_zero() {
        return Ok(Value::fix(1));
    }
    if matches!(x, Num::I(-1)) {
        return Ok(if kn.ibig().bit(0) { n } else { Value::fix(1) });
    }
    if x.is_zero() {
        return Ok(if kn.ibig().is_positive() { n } else { flonum(f64::NAN) });
    }
    if x.exact() {
        return expt(n, k);
    }
    let mut e = kn.ibig();
    let mut base = x;
    if e.is_negative() {
        base = arith_num(Op::Div, Num::I(1), base)?;
        e = -e;
    }
    let mut e = e.unsigned_abs();
    let mut acc = Num::I(1);
    loop {
        if e.bit(0) {
            acc = arith_num(Op::Mul, acc, base.clone())?;
        }
        e >>= 1;
        if e.is_zero() {
            break;
        }
        base = arith_num(Op::Mul, base.clone(), base)?;
    }
    Ok(val(acc))
}

fn modulo_expt(n: Value, k: Value, m: Value) -> R<Value> {
    let who = "modulo-expt";
    let n = exact_int(n, who, 1)?;
    let mut k = exact_int(k, who, 2)?;
    let m = exact_int(m, who, 3)?;
    if m.is_zero() {
        return Err(Error::overflow(who));
    }
    let floor_mod = |x: IBig| -> R<IBig> {
        let r = huge::div_rem(x, m.clone())?.1;
        Ok(if !r.is_zero() && r.signum() != m.signum() { r + &m } else { r })
    };
    let mut base = floor_mod(n)?;
    if k.is_negative() {
        // Inverse modulo m.
        let (g, s, _) = dashu_base::ExtendedGcd::gcd_ext(base.clone(), m.clone());
        if !IBig::from(g).is_one() {
            return Err(Error::overflow(who));
        }
        base = floor_mod(s)?;
        k = -k;
    }
    let mut acc = floor_mod(IBig::ONE)?;
    let mut e = k.unsigned_abs();
    while !e.is_zero() {
        if e.bit(0) {
            acc = floor_mod(huge::mul(acc, base.clone())?)?;
        }
        base = floor_mod(huge::mul(base.clone(), base)?)?;
        e >>= 1;
    }
    Ok(val(norm_int(acc)))
}

// ---------------------------------------------------------------- printing

fn digits(b: &IBig, radix: u32) -> String {
    let sign = if b.is_negative() { "-" } else { "" };
    format!("{sign}{}", huge::digits(&b.unsigned_abs(), radix))
}

fn float_str(f: f64) -> String {
    crate::printer::format_flonum(f)
}

/// A flonum in `radix` (2..=36): libguile's `idbl2str` (Burger and
/// Dybvig's free-format algorithm), digit for digit.
fn float_str_radix(dbl: f64, radix: u32) -> String {
    if radix == 10 {
        return float_str(dbl);
    }
    const CH: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut a: Vec<u8> = Vec::new();
    let mut dbl = dbl;
    if dbl.is_infinite() {
        return if dbl > 0.0 { "+inf.0".into() } else { "-inf.0".into() };
    } else if dbl > 0.0 {
    } else if dbl < 0.0 {
        dbl = -dbl;
        a.push(b'-');
    } else if dbl == 0.0 {
        if dbl.is_sign_negative() {
            a.push(b'-');
        }
        a.extend_from_slice(b"0.0");
        return String::from_utf8(a).unwrap();
    } else {
        return "+nan.0".into();
    }
    const MANT: i32 = 53;
    const MIN_EXP: i32 = -1021;
    // frexp: dbl = m * 2^e, 0.5 <= m < 1.
    let (mut f, mut e) = {
        let bits = dbl.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & ((1u64 << 52) - 1);
        if exp == 0 {
            // Subnormal: normalize.
            let lz = frac.leading_zeros() as i32 - 11;
            (IBig::from(frac << lz), -1021 - lz)
        } else {
            (IBig::from(frac | (1u64 << 52)), exp - 1022)
        }
    };
    if e < MIN_EXP {
        f = f >> (MIN_EXP - e) as usize;
        e = MIN_EXP;
    }
    e -= MANT;
    let f_is_even = !f.bit(0);
    let f_is_odd = !f_is_even;
    let min_normal = IBig::ONE << (MANT as usize - 1);
    let (mut r, mut s, mut mplus, mut mminus);
    if e < 0 {
        mminus = IBig::ONE;
        if f != min_normal || e == MIN_EXP - MANT {
            mplus = IBig::ONE;
            r = &f << 1;
            s = &mminus << (1 - e) as usize;
        } else {
            mplus = IBig::from(2);
            r = &f << 2;
            s = &mminus << (2 - e) as usize;
        }
    } else {
        mminus = IBig::ONE << e as usize;
        if f != min_normal {
            mplus = mminus.clone();
            r = &f << (1 + e) as usize;
            s = IBig::from(2);
        } else {
            mplus = &mminus << 1;
            r = &f << (2 + e) as usize;
            s = IBig::from(4);
        }
    }
    let rad = IBig::from(radix);
    let cmp = |a: &IBig, b: &IBig| -> i32 {
        match a.cmp(b) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    };
    let odd = f_is_odd as i32;
    let even = f_is_even as i32;
    let mut hi = &r + &mplus;
    let mut k: i32 = 0;
    while cmp(&hi, &s) >= odd {
        s = &s * &rad;
        k += 1;
    }
    if k == 0 {
        hi = &hi * &rad;
        while cmp(&hi, &s) < odd {
            r = &r * &rad;
            mplus = &mplus * &rad;
            mminus = &mminus * &rad;
            hi = &hi * &rad;
            k -= 1;
        }
    }
    let expon = k - 1;
    let mut show_exp = false;
    if k <= 0 {
        if k <= -3 {
            show_exp = true;
            k = 1;
        } else {
            a.extend_from_slice(b"0.");
            let mut i = 0;
            while i > k {
                a.push(b'0');
                i -= 1;
            }
        }
    }
    loop {
        mplus = &mplus * &rad;
        mminus = &mminus * &rad;
        r = &r * &rad;
        let (digit, rem) = r.div_rem(&s);
        r = rem;
        let mut d: u32 = u32::try_from(&digit).unwrap_or(0);
        hi = &r + &mplus;
        let end1 = cmp(&r, &mminus) < even;
        let end2 = cmp(&s, &hi) < even;
        if end1 || end2 {
            r = &r << 1;
            if !end2 {
            } else if !end1 {
                d += 1;
            } else if cmp(&r, &s) >= (d & 1 == 0) as i32 {
                d += 1;
            }
            a.push(CH[d as usize]);
            k -= 1;
            if k == 0 {
                a.push(b'.');
            }
            break;
        } else {
            a.push(CH[d as usize]);
            k -= 1;
            if k == 0 {
                a.push(b'.');
            }
        }
    }
    if k > 0 {
        if expon >= 7 && k >= 4 && expon >= k {
            k -= expon;
            let ch = a.len() as i32;
            let at = (ch + k) as usize;
            a.insert(at, b'.');
            show_exp = true;
        } else {
            while k > 0 {
                a.push(b'0');
                k -= 1;
            }
            a.push(b'.');
        }
    }
    if k == 0 {
        a.push(b'0');
    }
    let mut out = String::from_utf8(a).unwrap();
    if show_exp {
        out.push('e');
        out.push_str(&digits(&IBig::from(expon), radix));
    }
    out
}

pub fn num_to_string(n: &Num, radix: u32) -> String {
    match n {
        Num::F(f) if radix != 10 => float_str_radix(*f, radix),
        Num::C(re, im) if radix != 10 => {
            let mut out = float_str_radix(*re, radix);
            if im.is_sign_positive() && im.is_finite() {
                out.push('+');
            }
            out.push_str(&float_str_radix(*im, radix));
            out.push('i');
            out
        }
        Num::I(i) => digits(&IBig::from(*i), radix),
        Num::B(b) => digits(b, radix),
        Num::Q(q) => format!("{}/{}", digits(q.numerator(), radix), digits(&IBig::from(q.denominator().clone()), radix)),
        Num::F(f) => float_str(*f),
        Num::C(re, im) => {
            let i = float_str(*im);
            let sign = if i.starts_with('-') || i.starts_with('+') { "" } else { "+" };
            format!("{}{}{}i", float_str(*re), sign, i)
        }
    }
}

pub fn number_to_string(v: Value, radix: i64) -> R<String> {
    let n = num(v, "number->string", 1)?;
    if !(2..=36).contains(&radix) {
        return Err(Error::out_of_range("number->string", 2, Value::fix(radix)));
    }
    Ok(num_to_string(&n, radix as u32))
}

fn print_heap(v: Value, _write: bool, out: &mut String) {
    if let Some(n) = get(v) {
        out.push_str(&num_to_string(&n, 10));
    }
}

fn hash_heap(v: Value) -> Option<u64> {
    if !v.is_heap() {
        return None;
    }
    let mix = |h: u64, x: u64| (h ^ x).wrapping_mul(0x100000001b3).rotate_left(29);
    match o::type_of(v) {
        o::T_BIGNUM | o::T_COMPLEX => {
            let mut h = 0xcbf29ce484222325u64 ^ o::type_of(v) as u64;
            for i in 0..o::len_of(v) {
                h = mix(h, o::get_raw(v, i));
            }
            Some(h)
        }
        o::T_FRACTION => {
            let a = hash_heap(o::get(v, 0)).unwrap_or(o::get(v, 0).0);
            let b = hash_heap(o::get(v, 1)).unwrap_or(o::get(v, 1).0);
            Some(mix(mix(0x9e3779b97f4a7c15, a), b))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- reading

/// Parse Scheme number syntax (R7RS with Guile's prefixes). Pure: no heap.
// ---------------------------------------------------------------- reading
//
// libguile's number syntax (numbers.c: mem2uinteger, mem2decimal_from_point,
// mem2ureal, mem2complex, scm_i_string_to_number), function for function.

#[derive(Clone, Copy, PartialEq)]
enum Exactness {
    Unstated,
    Inexact,
    Exact,
}

/// Why a string is no number.
enum Bad {
    Syntax,
    /// `#e` on an exponent past the range of a double, which reads as an
    /// infinity (Guile 3.0.12): Guile's `inexact->exact' of it fails.
    InfiniteExact,
}

/// An unsigned real as read: an exact number, or decimal digits `m` times
/// ten to the `p` (kept apart so that a short one becomes a flonum without
/// bignum arithmetic).
enum Ureal {
    N(Num),
    Dec { m: IBig, p: i64 },
}

impl Ureal {
    fn exact(self) -> Num {
        match self {
            Ureal::N(n) => n,
            Ureal::Dec { m, p } => {
                let ten = IBig::from(10u8);
                if p >= 0 { norm_int(huge::product(m, huge::raise(&ten, p as usize))) } else { norm_rat(RBig::from_parts_signed(m, huge::raise(&ten, (-p) as usize))) }
            }
        }
    }
    fn inexact(self) -> f64 {
        const TEN: [f64; 23] = [
            1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18,
            1e19, 1e20, 1e21, 1e22,
        ];
        match self {
            // Both the digits and the power of ten are exact doubles, so
            // one multiplication or division rounds correctly.
            Ureal::Dec { m, p } if m.bit_len() <= 53 && p.abs() <= 22 => {
                let f = m.to_f64().value();
                if p >= 0 { f * TEN[p as usize] } else { f / TEN[(-p) as usize] }
            }
            u => u.exact().f64(),
        }
    }
}

/// The text of a number, a byte for each character: a decimal digit that
/// is not ASCII is `OTHER_DIGIT` plus its value, and any other character
/// that is not ASCII, which no number has, is 0xff.
struct NumReader<'a> {
    b: &'a [u8],
    i: usize,
}

const OTHER_DIGIT: u8 = 0x80;

fn number_byte(c: char) -> u8 {
    match c {
        c if c.is_ascii() => c as u8,
        c => super::unicode::decimal_value(c).map_or(0xff, |d| OTHER_DIGIT + d),
    }
}

/// The value of a decimal digit of any script (Guile takes them all, but
/// for the first digit of an integer).
fn decimal_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        OTHER_DIGIT..=0x89 => Some(c - OTHER_DIGIT),
        _ => None,
    }
}

/// The integer that `digits` (none: 0) write in `radix`, at most 36.
fn digits_value(digits: &str, radix: u32) -> IBig {
    if radix == 10 && digits.len() <= 18 {
        IBig::from(digits.bytes().fold(0i64, |n, c| n * 10 + (c - b'0') as i64))
    } else {
        huge::parse(digits, radix).into()
    }
}

impl NumReader<'_> {
    fn at_end(&self) -> bool {
        self.i == self.b.len()
    }

    /// Digits of `radix`, then `#`s standing for zeros (which make the
    /// number inexact).
    fn uinteger(&mut self, radix: u32, x: &mut Exactness) -> Result<IBig, Bad> {
        let ascii = |c: u8| decimal_digit(c).map_or(c, |d| b'0' + d) as char;
        let digit = |c: u8| ascii(c).to_digit(36).is_some_and(|d| d < radix);
        let rest = &self.b[self.i..];
        if !rest.first().is_some_and(|&c| c.is_ascii() && digit(c)) {
            return Err(Bad::Syntax);
        }
        let digits = rest.iter().take_while(|&&c| digit(c)).count();
        let hashes = rest[digits..].iter().take_while(|&&c| c == b'#').count();
        self.i += digits + hashes;
        if hashes > 0 {
            *x = Exactness::Inexact;
        }
        let zeros = std::iter::repeat_n('0', hashes);
        let text: String = rest[..digits].iter().map(|&c| ascii(c)).chain(zeros).collect();
        Ok(if radix <= 36 {
            digits_value(&text, radix)
        } else {
            // (Guile's radixes go past 36, its digits do not.)
            text.chars().fold(IBig::ZERO, |n, c| n * radix + c.to_digit(36).unwrap_or(0))
        })
    }

    /// The rest of a decimal number after its integer part `int`: a
    /// fraction and an exponent, each optional.
    fn decimal_from_point(&mut self, int: IBig, x: &mut Exactness) -> Result<Ureal, Bad> {
        if self.at_end() {
            return Ok(Ureal::N(norm_int(int)));
        }
        let (mut m, mut p) = (int, 0i64);
        let mut lx = *x;
        let mut decimal = false;
        if self.b[self.i] == b'.' {
            self.i += 1;
            let mut digits = String::new();
            while !self.at_end() {
                let c = self.b[self.i];
                let d = if let Some(d) = decimal_digit(c) {
                    if lx == Exactness::Inexact {
                        return Err(Bad::Syntax);
                    }
                    d
                } else if c == b'#' {
                    lx = Exactness::Inexact;
                    0
                } else {
                    break;
                };
                self.i += 1;
                digits.push((b'0' + d) as char);
            }
            p = -(digits.len() as i64);
            m = huge::product(m, huge::raise(&IBig::from(10u8), digits.len())) + digits_value(&digits, 10);
            lx = Exactness::Inexact;
            decimal = true;
        }
        if !self.at_end() && matches!(self.b[self.i].to_ascii_lowercase(), b'd' | b'e' | b'f' | b'l' | b's') {
            self.i += 1;
            let negative = match self.b.get(self.i) {
                Some(b'-') => {
                    self.i += 1;
                    true
                }
                Some(b'+') => {
                    self.i += 1;
                    false
                }
                _ => false,
            };
            if self.b.get(self.i).copied().and_then(decimal_digit).is_none() {
                return Err(Bad::Syntax);
            }
            // DBL_MAX_10_EXP; DBL_DIG + 1 more for a negative exponent.
            const MAXEXP: i64 = 308;
            let mut e = 0i64;
            while let Some(d) = self.b.get(self.i).copied().and_then(decimal_digit) {
                if e <= MAXEXP {
                    e = e * 10 + d as i64;
                }
                self.i += 1;
            }
            if e > if negative { MAXEXP + 15 + 1 } else { MAXEXP } {
                // Infinity or zero, and the rest of the text taken as
                // read (mem2decimal_from_point since Guile 3.0.12).
                self.i = self.b.len();
                *x = Exactness::Inexact;
                return Ok(Ureal::N(Num::F(if negative { 0.0 } else { f64::INFINITY })));
            }
            p += if negative { -e } else { e };
            lx = Exactness::Inexact;
            decimal = true;
        }
        if lx == Exactness::Inexact {
            *x = lx;
        }
        Ok(if decimal { Ureal::Dec { m, p } } else { Ureal::N(norm_int(m)) })
    }

    fn ureal(&mut self, radix: u32, forced: Exactness, signed: bool) -> Result<Num, Bad> {
        let (b, i) = (self.b, self.i);
        if self.at_end() {
            return Err(Bad::Syntax);
        }
        // inf.0 and nan.0 need a sign before them.
        if signed && forced != Exactness::Exact && i + 5 <= b.len() {
            if b[i..i + 5].eq_ignore_ascii_case(b"inf.0") {
                self.i += 5;
                return Ok(Num::F(f64::INFINITY));
            }
            if b[i..i + 4].eq_ignore_ascii_case(b"nan.") {
                self.i += 4;
                // The fraction could name the NaN's payload; only 0 is read.
                let mut x = Exactness::Unstated;
                if !self.uinteger(10, &mut x)?.is_zero() {
                    return Err(Bad::Syntax);
                }
                return Ok(Num::F(f64::NAN));
            }
        }
        let mut implicit = Exactness::Unstated;
        let u = if b[i] == b'.' {
            if radix != 10 || b.get(i + 1).copied().and_then(decimal_digit).is_none() {
                return Err(Bad::Syntax);
            }
            self.decimal_from_point(IBig::ZERO, &mut implicit)?
        } else {
            let n = self.uinteger(radix, &mut implicit)?;
            if self.at_end() {
                Ureal::N(norm_int(n))
            } else if self.b[self.i] == b'/' {
                self.i += 1;
                let d = self.uinteger(radix, &mut implicit)?;
                if d.is_zero() {
                    return Err(Bad::Syntax);
                }
                Ureal::N(norm_rat(RBig::from_parts_signed(n, d)))
            } else if radix == 10 {
                self.decimal_from_point(n, &mut implicit)?
            } else {
                Ureal::N(norm_int(n))
            }
        };
        Ok(match (forced, implicit) {
            (Exactness::Exact, _) | (Exactness::Unstated, Exactness::Unstated | Exactness::Exact) => match u {
                Ureal::N(Num::F(f)) if f.is_infinite() => return Err(Bad::InfiniteExact),
                Ureal::N(Num::F(f)) => f64_to_exact(f),
                u => u.exact(),
            },
            _ => Num::F(u.inexact()),
        })
    }

    /// `ureal`, leaving the position alone when there is none.
    fn ureal_opt(&mut self, radix: u32, forced: Exactness, signed: bool) -> Result<Option<Num>, Bad> {
        let start = self.i;
        match self.ureal(radix, forced, signed) {
            Ok(n) => Ok(Some(n)),
            Err(Bad::Syntax) => {
                self.i = start;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// `+` or `-` here: 1 or -1, and past it; 0 otherwise.
    fn sign(&mut self) -> i64 {
        let s = match self.b.get(self.i) {
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return 0,
        };
        self.i += 1;
        s
    }

    fn complex(&mut self, radix: u32, forced: Exactness) -> Result<Num, Bad> {
        let signed = |n: Num, sign: i64| if sign == -1 { negate(n) } else { n };
        let last = |r: &Self| if r.at_end() { Ok(()) } else { Err(Bad::Syntax) };
        let sign = self.sign();
        let Some(ureal) = self.ureal_opt(radix, forced, sign != 0)? else {
            // +i or -i
            if sign == 0 || !self.b.get(self.i).is_some_and(|c| c.eq_ignore_ascii_case(&b'i')) {
                return Err(Bad::Syntax);
            }
            self.i += 1;
            last(self)?;
            return Ok(rectangular(Num::I(0), Num::I(sign)));
        };
        let ureal = signed(ureal, sign);
        if self.at_end() {
            return Ok(ureal);
        }
        let c = self.b[self.i];
        self.i += 1;
        match c {
            // +<ureal>i or -<ureal>i
            b'i' | b'I' => {
                if sign == 0 {
                    return Err(Bad::Syntax);
                }
                last(self)?;
                Ok(rectangular(Num::I(0), ureal))
            }
            // <real>@<real>
            b'@' => {
                let sign = self.sign();
                let angle = self.ureal(radix, forced, sign != 0)?;
                last(self)?;
                Ok(polar(ureal, signed(angle, sign)))
            }
            // <real>[+-]<ureal>?i
            b'+' | b'-' => {
                let sign = if c == b'+' { 1 } else { -1 };
                let imag = match self.ureal_opt(radix, forced, true)? {
                    Some(n) => signed(n, sign),
                    None => Num::I(sign),
                };
                if !self.b.get(self.i).is_some_and(|c| c.eq_ignore_ascii_case(&b'i')) {
                    return Err(Bad::Syntax);
                }
                self.i += 1;
                last(self)?;
                Ok(rectangular(ureal, imag))
            }
            _ => Err(Bad::Syntax),
        }
    }
}

fn negate(n: Num) -> Num {
    match n {
        Num::I(i) => norm_i128(-(i as i128)),
        Num::B(b) => norm_int(-b),
        Num::Q(q) => Num::Q(-q),
        Num::F(f) => Num::F(-f),
        Num::C(re, im) => Num::C(-re, -im),
    }
}

/// `make-rectangular`: an exact zero imaginary part gives the real part.
fn rectangular(re: Num, im: Num) -> Num {
    if im.exact() && im.is_zero() { re } else { Num::C(re.f64(), im.f64()) }
}

/// `make-polar`: an exact zero magnitude or angle gives the magnitude.
fn polar(mag: Num, ang: Num) -> Num {
    if (mag.exact() && mag.is_zero()) || (ang.exact() && ang.is_zero()) {
        return mag;
    }
    let (m, a) = (mag.f64(), ang.f64());
    if !a.is_finite() {
        // No direction: zero stays zero, anything else is lost.
        return if m == 0.0 { Num::C(0.0, 0.0) } else { Num::C(f64::NAN, f64::NAN) };
    }
    Num::C(m * a.cos(), m * a.sin())
}

fn read_number(s: &str, radix: u32) -> Result<Num, Bad> {
    let bytes: Vec<u8>;
    let b = if s.is_ascii() {
        s.as_bytes()
    } else {
        bytes = s.chars().map(number_byte).collect();
        &bytes
    };
    let mut i = 0;
    let mut forced = Exactness::Unstated;
    let mut stated_radix = None;
    // <prefix R>: a radix and an exactness, once each, in either order.
    while i + 2 < b.len() && b[i] == b'#' {
        let (r, x) = match b[i + 1].to_ascii_lowercase() {
            b'b' => (Some(2), None),
            b'o' => (Some(8), None),
            b'd' => (Some(10), None),
            b'x' => (Some(16), None),
            b'i' => (None, Some(Exactness::Inexact)),
            b'e' => (None, Some(Exactness::Exact)),
            _ => return Err(Bad::Syntax),
        };
        if (r.is_some() && stated_radix.is_some()) || (x.is_some() && forced != Exactness::Unstated) {
            return Err(Bad::Syntax);
        }
        stated_radix = stated_radix.or(r);
        forced = x.unwrap_or(forced);
        i += 2;
    }
    NumReader { b, i }.complex(stated_radix.unwrap_or(radix), forced)
}

/// The number `s` denotes, if any.
pub fn parse(s: &str, radix: u32) -> Option<Num> {
    read_number(s, radix).ok()
}

/// `string->number`: #f for no number, an error where Guile raises one.
fn string_to_number(s: &str, radix: u32) -> R<Value> {
    match read_number(s, radix) {
        Ok(n) => Ok(val(n)),
        Err(Bad::Syntax) => Ok(FALSE),
        Err(Bad::InfiniteExact) => to_exact(val(Num::F(f64::INFINITY)), "inexact->exact"),
    }
}

// ---------------------------------------------------------------- primitives

fn fold_arith(args: &[Value], init: i64, op: Op) -> R<Value> {
    if args.is_empty() {
        return Ok(Value::fix(init));
    }
    // Each argument is checked here, for its position in the message
    // (`arith` knows only two).
    let check = |a: Value, pos: usize| if a.is_fix() { Ok(()) } else { num(a, op_name(op), pos).map(drop) };
    // Fixnums all the way: no `arith` per argument (`apply` on a list).
    let mut acc = 0i64;
    let mut i = 0;
    while let Some(&a) = args.get(i)
        && a.is_fix()
    {
        let x = a.fix_val();
        let r = if i == 0 {
            Some(x)
        } else {
            match op {
                Op::Add => acc.checked_add(x),
                Op::Sub => acc.checked_sub(x),
                Op::Mul => acc.checked_mul(x),
                Op::Div => None,
            }
        };
        match r.filter(|&r| Value::fits_fix(r)) {
            Some(r) => acc = r,
            None => break,
        }
        i += 1;
    }
    if i == args.len() {
        return Ok(Value::fix(acc));
    }
    check(args[0], 1)?;
    let mut acc = args[0];
    for (i, &a) in args[1..].iter().enumerate() {
        check(a, i + 2)?;
        acc = arith(op, acc, a)?;
    }
    Ok(acc)
}

fn compare_chain(args: &[Value], ok: fn(Ordering) -> bool, who: &str) -> R<Value> {
    // As libguile: pair by pair up to the answer, so one argument alone and
    // those after the answer may be anything.
    for (i, w) in args.windows(2).enumerate() {
        if !matches!(cmp_reals(w[0], w[1], who, i + 1)?, Some(o) if ok(o)) {
            return Ok(FALSE);
        }
    }
    Ok(TRUE)
}

/// Order of reals `a` (argument `pos`) and `b`; None when unordered
/// (NaN). Fixnums and flonums without decoding into `Num`.
fn cmp_reals(a: Value, b: Value, who: &str, pos: usize) -> R<Option<Ordering>> {
    if a.is_fix() && b.is_fix() {
        return Ok(Some(a.fix_val().cmp(&b.fix_val())));
    }
    if let Some((x, y)) = flo_pair_cmp(a, b) {
        return Ok(x.partial_cmp(&y));
    }
    let (x, y) = (real(a, who, pos)?, real(b, who, pos + 1)?);
    Ok(cmp_num(&x, &y))
}

fn num_eq_chain(args: &[Value]) -> R<Value> {
    for (i, w) in args.windows(2).enumerate() {
        num(w[0], "=", i + 1)?;
        num(w[1], "=", i + 2)?;
        if !num_eq(w[0], w[1])? {
            return Ok(FALSE);
        }
    }
    Ok(TRUE)
}

fn sign_test(v: Value, who: &str) -> R<Ordering> {
    if v.is_fix() {
        return Ok(v.fix_val().cmp(&0));
    }
    let n = real(v, who, 1)?;
    Ok(match n {
        Num::I(i) => i.cmp(&0),
        Num::B(b) => if b.is_negative() { Ordering::Less } else { Ordering::Greater },
        Num::Q(q) => if q.is_negative() { Ordering::Less } else { Ordering::Greater },
        Num::F(f) => f.partial_cmp(&0.0).unwrap_or(Ordering::Equal),
        Num::C(..) => unreachable!(),
    })
}

fn parity(v: Value, who: &str) -> R<bool> {
    if v.is_fix() {
        return Ok(v.fix_val() & 1 == 0);
    }
    Ok(match integer(v, who, 1)? {
        Num::I(i) => i & 1 == 0,
        Num::B(b) => !b.bit(0),
        Num::F(f) => f % 2.0 == 0.0,
        _ => unreachable!(),
    })
}

fn pair(c: &mut super::Ctx, (a, b): (Value, Value)) -> R<Value> {
    let _ = c;
    Ok(o::cons(a, b))
}

pub fn register(b: &mut Builder) {
    o::register_kernel_type(
        o::T_BIGNUM,
        o::TypeDesc { name: "bignum", scan: o::Scan::None, print: Some(print_heap), equal: None },
    );
    o::register_kernel_type(
        o::T_FRACTION,
        o::TypeDesc { name: "fraction", scan: o::Scan::From(0), print: Some(print_heap), equal: None },
    );
    o::register_kernel_type(
        o::T_COMPLEX,
        o::TypeDesc { name: "complex", scan: o::Scan::None, print: Some(print_heap), equal: None },
    );
    let _ = o::hashtab::NUMBER_HASH.set(hash_heap);

    prim!(b, "+", 0, VARIADIC, PURE, |_c, a| fold_arith(a, 0, Op::Add));
    prim!(b, "*", 0, VARIADIC, PURE, |_c, a| fold_arith(a, 1, Op::Mul));
    prim!(b, "-", 1, VARIADIC, PURE, |_c, a| if a.len() == 1 {
        num(a[0], "-", 1)?;
        arith(Op::Sub, Value::fix(0), a[0])
    } else {
        fold_arith(a, 0, Op::Sub)
    });
    prim!(b, "/", 1, VARIADIC, PURE, |_c, a| if a.len() == 1 {
        num(a[0], "/", 1)?;
        arith(Op::Div, Value::fix(1), a[0])
    } else {
        fold_arith(a, 1, Op::Div)
    });
    prim!(b, "<", 0, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_lt(), "<"));
    prim!(b, ">", 0, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_gt(), ">"));
    prim!(b, "<=", 0, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_le(), "<="));
    prim!(b, ">=", 0, VARIADIC, PURE, |_c, a| compare_chain(a, |o| o.is_ge(), ">="));
    prim!(b, "=", 0, VARIADIC, PURE, |_c, a| num_eq_chain(a));
    prim!(b, "quotient", 2, 2, PURE, |_c, a| int_div(IntDiv::Quo, a[0], a[1]));
    prim!(b, "remainder", 2, 2, PURE, |_c, a| int_div(IntDiv::Rem, a[0], a[1]));
    prim!(b, "modulo", 2, 2, PURE, |_c, a| int_div(IntDiv::Mod, a[0], a[1]));
    macro_rules! divs {
        ($mode:expr, $q:literal, $r:literal, $both:literal) => {
            prim!(b, $q, 2, 2, PURE, |_c, a| Ok(divide($mode, a[0], a[1], $q)?.0));
            prim!(b, $r, 2, 2, PURE, |_c, a| Ok(divide($mode, a[0], a[1], $r)?.1));
            prim!(b, $both, 2, 2, PURE, |c, a| pair(c, divide($mode, a[0], a[1], $both)?));
        };
    }
    divs!(Round::Floor, "floor-quotient", "floor-remainder", "%floor/");
    divs!(Round::Ceiling, "ceiling-quotient", "ceiling-remainder", "%ceiling/");
    divs!(Round::Truncate, "truncate-quotient", "truncate-remainder", "%truncate/");
    divs!(Round::Round, "round-quotient", "round-remainder", "%round/");
    divs!(Round::Euclidean, "euclidean-quotient", "euclidean-remainder", "%euclidean/");
    divs!(Round::Centered, "centered-quotient", "centered-remainder", "%centered/");
    fn minmax(a: &[Value], who: &str, is_max: bool, take: fn(&Num, &Num) -> bool) -> R<Value> {
        if a.iter().all(|x| x.is_fix()) {
            let it = a.iter().copied();
            return Ok(if is_max { it.max_by_key(|x| x.fix_val()) } else { it.min_by_key(|x| x.fix_val()) }.unwrap());
        }
        let mut m = real(a[0], who, 1)?;
        let mut mv = a[0];
        let mut inexact = !m.exact();
        for (i, &x) in a[1..].iter().enumerate() {
            let n = real(x, who, i + 2)?;
            inexact |= !n.exact();
            if n.f64().is_nan() {
                return Ok(flonum(f64::NAN));
            }
            let tie_zero = || {
                let (a0, b0) = (m.f64(), n.f64());
                a0 == 0.0 && b0 == 0.0 && {
                    let (sa, sb) = (!m.exact() && a0.is_sign_negative(), !n.exact() && b0.is_sign_negative());
                    if is_max { sa && !sb } else { sb && !sa }
                }
            };
            if take(&m, &n) || tie_zero() {
                m = n;
                mv = x;
            }
        }
        if inexact { Ok(flonum(m.f64())) } else { Ok(mv) }
    }
    prim!(b, "max", 1, VARIADIC, PURE, |_c, a| minmax(a, "max", true, |m, x| cmp_num(m, x) == Some(Ordering::Less)));
    prim!(b, "min", 1, VARIADIC, PURE, |_c, a| minmax(a, "min", false, |m, x| cmp_num(x, m) == Some(Ordering::Less)));
    // numbers.c defines these with two optional arguments and a rest.
    for name in ["+", "*", "-", "/", "<", ">", "<=", ">=", "=", "max", "min"] {
        let id = b.id(name);
        b.declare_arity(id, 0, 2, true);
    }
    prim!(b, "abs", 1, 1, PURE, |_c, a| abs(a[0]));
    prim!(b, "magnitude", 1, 1, PURE, |_c, a| match num(a[0], "magnitude", 1)? {
        Num::C(re, im) => Ok(flonum(re.hypot(im))),
        _ => abs(a[0]),
    });
    prim!(b, "angle", 1, 1, PURE, |_c, a| match num(a[0], "angle", 1)? {
        Num::C(re, im) => Ok(flonum(im.atan2(re))),
        Num::F(f) => Ok(flonum(if f < 0.0 || (f == 0.0 && f.is_sign_negative()) { std::f64::consts::PI } else { 0.0 })),
        n => Ok(if cmp_num(&n, &Num::I(0)) == Some(Ordering::Less) { flonum(std::f64::consts::PI) } else { flonum(0.0) }),
    });
    prim!(b, "real-part", 1, 1, PURE, |_c, a| match num(a[0], "real-part", 1)? {
        Num::C(re, _) => Ok(flonum(re)),
        _ => Ok(a[0]),
    });
    prim!(b, "imag-part", 1, 1, PURE, |_c, a| match num(a[0], "imag-part", 1)? {
        Num::C(_, im) => Ok(flonum(im)),
        _ => Ok(Value::fix(0)),
    });
    prim!(b, "make-rectangular", 2, 2, PURE, |_c, a| {
        let re = real(a[0], "make-rectangular", 1)?;
        let im = real(a[1], "make-rectangular", 2)?;
        if im.exact() && im.is_zero() {
            return Ok(a[0]);
        }
        Ok(val(Num::C(re.f64(), im.f64())))
    });
    prim!(b, "make-polar", 2, 2, PURE, |_c, a| {
        let m = real(a[0], "make-polar", 1)?;
        let t = real(a[1], "make-polar", 2)?;
        if (t.exact() && t.is_zero()) || (m.exact() && m.is_zero()) {
            return Ok(a[0]);
        }
        let (m, t) = (m.f64(), t.f64());
        Ok(val(Num::C(m * t.cos(), m * t.sin())))
    });
    prim!(b, "sqrt", 1, 1, PURE, |_c, a| sqrt(a[0]));
    prim!(b, "%exact-integer-sqrt", 1, 1, PURE, |c, a| pair(c, exact_integer_sqrt(a[0])?));
    prim!(b, "expt", 2, 2, PURE, |_c, a| expt(a[0], a[1]));
    prim!(b, "integer-expt", 2, 2, PURE, |_c, a| integer_expt(a[0], a[1]));
    prim!(b, "exp", 1, 1, PURE, |_c, a| exp(a[0]));
    prim!(b, "log", 1, 1, PURE, |_c, a| log(a[0]));
    prim!(b, "log10", 1, 1, PURE, |_c, a| log10(a[0]));
    prim!(b, "sin", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "sin", f64::sin, everywhere, csin)));
    prim!(b, "cos", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 1, || float_fn(a[0], "cos", f64::cos, everywhere, ccos)));
    prim!(b, "tan", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "tan", f64::tan, everywhere, ctan)));
    prim!(b, "asin", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "asin", f64::asin, unit, casin)));
    prim!(b, "acos", 1, 1, PURE, |_c, a| exact_at(a[0], 1, 0, || float_fn(a[0], "acos", f64::acos, unit, cacos)));
    prim!(b, "sinh", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "sinh", f64::sinh, everywhere, csinh)));
    prim!(b, "cosh", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 1, || float_fn(a[0], "cosh", f64::cosh, everywhere, ccosh)));
    prim!(b, "tanh", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "tanh", f64::tanh, everywhere, ctanh)));
    prim!(b, "asinh", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "asinh", f64::asinh, everywhere, casinh)));
    prim!(b, "acosh", 1, 1, PURE, |_c, a| exact_at(a[0], 1, 0, || float_fn(a[0], "acosh", f64::acosh, |x| !(x < 1.0), cacosh)));
    prim!(b, "atanh", 1, 1, PURE, |_c, a| exact_at(a[0], 0, 0, || float_fn(a[0], "atanh", f64::atanh, unit, catanh)));
    prim!(b, "atan", 1, 2, PURE, |_c, a| if a.len() == 2 {
        Ok(flonum(to_f64(a[0], "atan")?.atan2(to_f64(a[1], "atan")?)))
    } else if a[0] == Value::fix(0) {
        Ok(a[0])
    } else {
        float_fn(a[0], "atan", f64::atan, everywhere, catan)
    });
    // The CPS primcall for two-argument atan.
    prim!(b, "atan2", 2, 2, PURE, |_c, a| Ok(flonum(to_f64(a[0], "atan")?.atan2(to_f64(a[1], "atan")?))));
    // Known to Guile's compiler and defined by (rnrs arithmetic fixnums) and
    // flonums in terms of themselves: no module binds these two, code that
    // uses them as values gets them by name.
    b.begin_extension("rvm_cps_number_predicates");
    prim!(b, "fixnum?", 1, 1, PURE, |_c, a| Ok(Value::bool(a[0].is_fix())));
    prim!(b, "flonum?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_flonum(a[0]))));
    b.end_extension();
    prim!(b, "exact->inexact", 1, 1, PURE, |_c, a| to_inexact(a[0], "exact->inexact"));
    prim!(b, "inexact->exact", 1, 1, PURE, |_c, a| to_exact(a[0], "inexact->exact"));
    prim!(b, "floor", 1, 1, PURE, |_c, a| rounding(a[0], Round::Floor));
    prim!(b, "ceiling", 1, 1, PURE, |_c, a| rounding(a[0], Round::Ceiling));
    prim!(b, "truncate", 1, 1, PURE, |_c, a| rounding(a[0], Round::Truncate));
    prim!(b, "round", 1, 1, PURE, |_c, a| rounding(a[0], Round::Round));
    prim!(b, "numerator", 1, 1, PURE, |_c, a| match real(a[0], "numerator", 1)? {
        Num::Q(q) => Ok(val(norm_int(q.numerator().clone()))),
        Num::F(f) if f.is_finite() => match f64_to_exact(f) {
            Num::Q(q) => Ok(flonum(q.numerator().to_f64().value())),
            _ => Ok(a[0]),
        },
        Num::F(_) => Ok(a[0]),
        _ => Ok(a[0]),
    });
    prim!(b, "denominator", 1, 1, PURE, |_c, a| match real(a[0], "denominator", 1)? {
        Num::Q(q) => Ok(val(norm_int(IBig::from(q.denominator().clone())))),
        Num::F(f) if f.is_finite() => match f64_to_exact(f) {
            Num::Q(q) => Ok(flonum(q.denominator().to_f64().value())),
            _ => Ok(flonum(1.0)),
        },
        Num::F(_) => Ok(flonum(1.0)),
        _ => Ok(Value::fix(1)),
    });
    prim!(b, "rationalize", 2, 2, PURE, |_c, a| {
        let x = real(a[0], "rationalize", 1)?;
        let y = real(a[1], "rationalize", 2)?;
        let inexact = !x.exact() || !y.exact();
        if inexact && (x.f64().is_nan() || y.f64().is_nan()) {
            return Ok(flonum(f64::NAN));
        }
        if inexact && y.f64().is_infinite() {
            return Ok(flonum(if x.f64().is_infinite() { f64::NAN } else { 0.0 }));
        }
        let ex = |n: Num| match n {
            Num::F(f) => f64_to_exact(f).rbig(),
            n => n.rbig(),
        };
        let (xr, yr) = (ex(x), ex(y).abs());
        let (lo, hi) = (&xr - &yr, &xr + &yr);
        let r = if lo.is_zero() || hi.is_zero() || (lo.is_negative() != hi.is_negative()) {
            RBig::ZERO
        } else if lo == hi {
            lo
        } else {
            simplest_closed(&lo, &hi)
        };
        Ok(if inexact { flonum(r.to_f64().value()) } else { val(norm_rat(r)) })
    });
    prim!(b, "zero?", 1, 1, PURE, |_c, a| {
        if a[0].is_fix() {
            return Ok(Value::bool(a[0].fix_val() == 0));
        }
        Ok(Value::bool(num(a[0], "zero?", 1)?.is_zero()))
    });
    prim!(b, "positive?", 1, 1, PURE, |_c, a| Ok(Value::bool(sign_test(a[0], "positive?")? == Ordering::Greater)));
    prim!(b, "negative?", 1, 1, PURE, |_c, a| Ok(Value::bool(sign_test(a[0], "negative?")? == Ordering::Less)));
    prim!(b, "even?", 1, 1, PURE, |_c, a| Ok(Value::bool(parity(a[0], "even?")?)));
    prim!(b, "odd?", 1, 1, PURE, |_c, a| Ok(Value::bool(!parity(a[0], "odd?")?)));
    prim!(b, "1+", 1, 1, PURE, |_c, a| arith(Op::Add, a[0], Value::fix(1)));
    prim!(b, "1-", 1, 1, PURE, |_c, a| arith(Op::Sub, a[0], Value::fix(1)));
    prim!(b, "number?", 1, 1, PURE, |_c, a| Ok(Value::bool(rank_of(a[0]).is_some())));
    prim!(b, "complex?", 1, 1, PURE, |_c, a| Ok(Value::bool(rank_of(a[0]).is_some())));
    prim!(b, "real?", 1, 1, PURE, |_c, a| Ok(Value::bool(matches!(rank_of(a[0]), Some(r) if r < 3))));
    prim!(b, "rational?", 1, 1, PURE, |_c, a| Ok(Value::bool(match get(a[0]) {
        Some(Num::F(f)) => f.is_finite(),
        Some(n) => n.exact(),
        None => false,
    })));
    prim!(b, "integer?", 1, 1, PURE, |_c, a| Ok(Value::bool(is_integer(a[0]))));
    fn exactness(v: Value, who: &str) -> R<bool> {
        rank_of(v).map(|r| r <= 1).ok_or_else(|| Error::wrong_type_pos(who, 1, v))
    }
    prim!(b, "exact?", 1, 1, PURE, |_c, a| Ok(Value::bool(exactness(a[0], "exact?")?)));
    prim!(b, "inexact?", 1, 1, PURE, |_c, a| Ok(Value::bool(!exactness(a[0], "inexact?")?)));
    prim!(b, "exact-integer?", 1, 1, PURE, |_c, a| Ok(Value::bool(rank_of(a[0]) == Some(0))));
    prim!(b, "nan?", 1, 1, PURE, |_c, a| Ok(Value::bool(match real(a[0], "nan?", 1)? {
        Num::F(f) => f.is_nan(),
        _ => false,
    })));
    prim!(b, "inf?", 1, 1, PURE, |_c, a| Ok(Value::bool(match real(a[0], "inf?", 1)? {
        Num::F(f) => f.is_infinite(),
        _ => false,
    })));
    prim!(b, "finite?", 1, 1, PURE, |_c, a| Ok(Value::bool(match real(a[0], "finite?", 1)? {
        Num::F(f) => f.is_finite(),
        _ => true,
    })));
    prim!(b, "number->string", 1, 2, PURE, |_c, a| {
        let radix = a.get(1).map_or(Ok(10), |&r| super::in_range(r, 2, 36))?;
        Ok(o::string(&number_to_string(a[0], radix)?))
    });
    prim!(b, "string->number", 1, 2, PURE, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("string->number", 1, "string", a[0]));
        }
        let radix = a.get(1).map_or(Ok(10), |&r| super::in_range(r, 2, i32::MAX as u32))?;
        string_to_number(&o::string_to_rust(a[0]), radix)
    });
    fn logfold(a: &[Value], init: i64, op: Log, name: &str) -> R<Value> {
        let Some((&first, rest)) = a.split_first() else { return Ok(Value::fix(init)) };
        // (One number alone is the answer, an integer or not: libguile.)
        num(first, name, 1)?;
        rest.iter().try_fold(first, |acc, &x| logop(op, acc, x, name))
    }
    prim!(b, "logand", 0, VARIADIC, PURE, |_c, a| logfold(a, -1, Log::And, "logand"));
    prim!(b, "logior", 0, VARIADIC, PURE, |_c, a| logfold(a, 0, Log::Ior, "logior"));
    prim!(b, "logxor", 0, VARIADIC, PURE, |_c, a| logfold(a, 0, Log::Xor, "logxor"));
    prim!(b, "lognot", 1, 1, PURE, |_c, a| {
        if a[0].is_fix() {
            return Ok(Value::fix(!a[0].fix_val()));
        }
        Ok(val(norm_int(!exact_int(a[0], "lognot", 1)?)))
    });
    prim!(b, "logtest", 2, 2, PURE, |_c, a| {
        let r = logop(Log::And, a[0], a[1], "logtest")?;
        Ok(Value::bool(r != Value::fix(0)))
    });
    prim!(b, "logbit?", 2, 2, PURE, |_c, a| {
        let i = super::size_arg(a[0])?;
        Ok(Value::bool(logbit(i, &exact_int(a[1], "logbit?", 2)?)))
    });
    prim!(b, "logcount", 1, 1, PURE, |_c, a| Ok(Value::fix(logcount(&exact_int(a[0], "logcount", 1)?) as i64)));
    prim!(b, "integer-length", 1, 1, PURE, |_c, a| {
        Ok(Value::fix(integer_length(&exact_int(a[0], "integer-length", 1)?) as i64))
    });
    prim!(b, "ash", 2, 2, PURE, |_c, a| ash(a[0], shift_count(a[1], "ash")?, "ash"));
    prim!(b, "round-ash", 2, 2, PURE, |_c, a| {
        let s = shift_count(a[1], "round-ash")?;
        if s >= 0 {
            return ash(a[0], s, "round-ash");
        }
        let x = exact_int(a[0], "round-ash", 1)?;
        // |x| / 2^k < 1/2 rounds to 0 (and 2^k may not fit in memory).
        if (-(s as i128)) as u128 > x.bit_len() as u128 + 1 {
            return Ok(Value::fix(0));
        }
        let q = exact_quotient(&RBig::from(x), &RBig::from(IBig::from(UBig::ONE << (-s) as usize)), Round::Round);
        Ok(val(norm_int(q)))
    });
    prim!(b, "bit-extract", 3, 3, PURE, |_c, a| {
        let x = exact_int(a[0], "bit-extract", 1)?;
        let (s, e) = (super::size_arg(a[1])?, super::size_arg(a[2])?);
        if e < s {
            return Err(Error::out_of_range("bit-extract", 3, a[2]));
        }
        let shifted = ash(val(norm_int(x)), -(s.min(i64::MAX as usize) as i64), "bit-extract")?;
        let shifted = exact_int(shifted, "bit-extract", 1)?;
        // The bits past the end of a number that is not negative are zero.
        let width = if shifted.is_negative() { e - s } else { (e - s).min(shifted.bit_len()) };
        let mask = exact_int(ash(Value::fix(1), width.min(i64::MAX as usize) as i64, "bit-extract")?, "bit-extract", 1)? - IBig::ONE;
        Ok(val(norm_int(shifted & mask)))
    });
    prim!(b, "gcd", 0, VARIADIC, PURE, |_c, a| gcd(a));
    prim!(b, "lcm", 0, VARIADIC, PURE, |_c, a| lcm(a));
    prim!(b, "modulo-expt", 3, 3, PURE, |_c, a| modulo_expt(a[0], a[1], a[2]));
}

/// Simplest rational in [lo, hi], 0 < lo < hi (Stern-Brocot).
fn simplest_closed(lo: &RBig, hi: &RBig) -> RBig {
    if lo.is_negative() {
        return -simplest_closed(&-hi.clone(), &-lo.clone());
    }
    let fl = exact_quotient(lo, &RBig::ONE, Round::Floor);
    let flr = RBig::from(fl.clone());
    if flr == *lo {
        return flr;
    }
    if RBig::from(fl.clone() + IBig::ONE) <= *hi {
        return RBig::from(fl + IBig::ONE);
    }
    // Same integer part: recurse on the reciprocals of the fractional parts.
    let a = lo - &flr;
    let b = hi - &flr;
    let r = simplest_closed(&(RBig::ONE / b), &(RBig::ONE / a));
    flr + RBig::ONE / r
}
