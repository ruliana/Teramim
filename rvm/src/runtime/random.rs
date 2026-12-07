//! Random numbers (libguile/random.c): Guile's 32-bit multiply-with-carry
//! generator, bit for bit, so seeded sequences match stock Guile.
//!
//! A random state is a pointer-free object `[w, c, normal_next bits]`.
//! The optional state arguments default to `*random-state*`, which the
//! Scheme wrappers in runtime/kernel.scm pass explicitly.

use super::numbers::{self, Num};
use super::{Builder, Error, R, ALLOCATES};
use crate::object::{self as o, UNSPECIFIED, Value};
use crate::prim;
use dashu_base::{BitTest, UnsignedAbs};
use dashu_int::UBig;
use std::sync::OnceLock;

static T_RSTATE: OnceLock<u16> = OnceLock::new();
const A: u64 = 2131995753;

fn ty() -> u16 {
    *T_RSTATE.get().unwrap()
}

fn print_rstate(v: Value, _w: bool, out: &mut String) {
    out.push_str(&format!("#<random-state {:x}>", v.0));
}

fn make(w: u32, c: u32) -> Value {
    let s = o::alloc_object(ty(), 3, Value::fix(0));
    o::set_raw(s, 0, w as u64);
    o::set_raw(s, 1, c as u64);
    o::set_raw(s, 2, 0f64.to_bits());
    s
}

fn state(v: Value, who: &str, pos: usize) -> R<Value> {
    if o::is(v, ty()) { Ok(v) } else { Err(Error::wrong_type(who, pos, "random-state", v)) }
}

fn bits(s: Value) -> u32 {
    let x = A * o::get_raw(s, 0) + o::get_raw(s, 1);
    let w = x as u32;
    o::set_raw(s, 0, w as u64);
    o::set_raw(s, 1, x >> 32);
    w
}

/// `scm_i_init_rstate`: bytes are C `char`s (signed).
fn seeded(seed: &[u8]) -> Value {
    let (mut w, mut c) = (0u32, 0u32);
    for (i, &b) in seed.iter().enumerate() {
        let m = i % 8;
        let x = (b as i8 as i32) as u32;
        if m < 4 {
            w = w.wrapping_add(x.wrapping_shl(8 * m as u32));
        } else {
            c = c.wrapping_add(x.wrapping_shl(8 * (m - 4) as u32));
        }
    }
    if (w == 0 && c == 0) || (w == u32::MAX && c as u64 == A - 1) {
        c = c.wrapping_add(1);
    }
    make(w, c)
}

fn uniform01(s: Value) -> f64 {
    let x = bits(s) as f64 / 0xffffffffu32 as f64;
    (x + bits(s) as f64) / 0xffffffffu32 as f64
}

fn normal01(s: Value) -> f64 {
    let next = f64::from_bits(o::get_raw(s, 2));
    if next != 0.0 {
        o::set_raw(s, 2, 0f64.to_bits());
        return next;
    }
    let r = (-2.0 * uniform01(s).ln()).sqrt();
    let a = 2.0 * std::f64::consts::PI * uniform01(s);
    o::set_raw(s, 2, (r * a.cos()).to_bits());
    r * a.sin()
}

fn mask32(m: u32) -> u32 {
    if m == 0 { 0 } else { u32::MAX >> m.leading_zeros() }
}

fn random32(s: Value, m: u32) -> u32 {
    let mask = mask32(m);
    loop {
        let r = bits(s) & mask;
        if r < m {
            return r;
        }
    }
}

fn random64(s: Value, m: u64) -> u64 {
    if m <= u32::MAX as u64 {
        return random32(s, m as u32) as u64;
    }
    let mask = mask32((m >> 32) as u32);
    loop {
        let hi = (bits(s) & mask) as u64;
        let r = (hi << 32) | bits(s) as u64;
        if r < m {
            return r;
        }
    }
}

/// `scm_c_random_bignum`: 32-bit chunks from the most significant down.
fn random_big(s: Value, m: &UBig) -> UBig {
    let m_bits = m.bit_len();
    let end_bits = m_bits % 32;
    let n = m_bits / 32 + usize::from(end_bits != 0);
    loop {
        let mut chunks = vec![0u32; n];
        let mut i = n;
        if end_bits != 0 {
            i -= 1;
            chunks[i] = bits(s) & (u32::MAX >> (32 - end_bits));
        }
        while i > 0 {
            i -= 1;
            chunks[i] = bits(s);
        }
        let bytes: Vec<u8> = chunks.iter().flat_map(|c| c.to_le_bytes()).collect();
        let r = UBig::from_le_bytes(&bytes);
        if &r < m {
            return r;
        }
    }
}

fn seed_bytes(v: Value) -> R<Vec<u8>> {
    let v = if o::is_number(v) { o::string(&numbers::number_to_string(v, 10)?) } else { v };
    if !o::is_string(v) {
        return Err(Error::wrong_type("seed->random-state", 1, "string", v));
    }
    let chars: Vec<char> = (0..o::string_len(v)).map(|i| o::string_ref(v, i)).collect();
    if chars.iter().all(|&c| (c as u32) < 256) {
        Ok(chars.iter().map(|&c| c as u32 as u8).collect())
    } else {
        Ok(chars.iter().collect::<String>().into_bytes())
    }
}

fn f64_vector_fill(v: Value, who: &str, mut f: impl FnMut() -> f64) -> R<()> {
    if o::is_vector(v) {
        for i in 0..o::len_of(v) {
            o::set(v, i, o::flonum(f()));
        }
        Ok(())
    } else {
        Err(Error::wrong_type(who, 1, "rank 1 array", v))
    }
}

fn sum_squares(v: Value) -> f64 {
    (0..o::len_of(v)).map(|i| o::flonum_val(o::get(v, i))).map(|x| x * x).sum()
}

fn scale(v: Value, c: f64) {
    for i in 0..o::len_of(v) {
        let x = o::flonum_val(o::get(v, i));
        o::set(v, i, o::flonum(x * c));
    }
}

pub fn register(b: &mut Builder) {
    T_RSTATE.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "random-state",
            scan: o::Scan::None,
            print: Some(print_rstate),
            equal: None,
            finalize: None,
        })
    });
    prim!(b, "%random", 2, 2, ALLOCATES, |c, a| {
        let s = state(a[1], "random", 2)?;
        let n = a[0];
        match numbers::get(n) {
            Some(Num::I(i)) => {
                if i <= 0 {
                    return Err(Error::out_of_range("random", 1, n));
                }
                Ok(numbers::val(Num::I(random64(s, i as u64) as i64)))
            }
            Some(Num::F(f)) => Ok(o::flonum(f * uniform01(s))),
            Some(Num::B(bi)) => {
                if bi.sign() == dashu_int::Sign::Negative {
                    return Err(Error::out_of_range("random", 1, n));
                }
                let m = bi.unsigned_abs();
                Ok(numbers::val(Num::B(random_big(s, &m).into())))
            }
            _ => Err(Error::wrong_type_pos("random", 1, n)),
        }
    });
    prim!(b, "seed->random-state", 1, 1, ALLOCATES, |c, a| Ok(seeded(&seed_bytes(a[0])?)));
    prim!(b, "%copy-random-state", 1, 1, ALLOCATES, |c, a| {
        let s = state(a[0], "copy-random-state", 1)?;
        let n = make(o::get_raw(s, 0) as u32, o::get_raw(s, 1) as u32);
        o::set_raw(n, 2, o::get_raw(s, 2));
        Ok(n)
    });
    prim!(b, "random-state->datum", 1, 1, ALLOCATES, |c, a| {
        let s = state(a[0], "random-state->datum", 1)?;
        Ok(o::list(&[
            o::intern("multiply-with-carry"),
            Value::fix(o::get_raw(s, 0) as i64),
            Value::fix(o::get_raw(s, 1) as i64),
        ]))
    });
    prim!(b, "datum->random-state", 1, 1, ALLOCATES, |c, a| {
        let who = "scm_i_rstate_from_datum";
        let l = super::proper_list(a[0], who, 1)?;
        if l.len() != 3 || l[0] != o::intern("multiply-with-carry") {
            return Err(Error::wrong_type_pos(who, 1, a[0]));
        }
        let u = |v: Value| -> R<u32> {
            match numbers::to_i128(v) {
                Some(i) if (0..=u32::MAX as i128).contains(&i) => Ok(i as u32),
                _ => Err(Error::wrong_type_pos(who, 1, a[0])),
            }
        };
        Ok(make(u(l[1])?, u(l[2])?))
    });
    prim!(b, "random-state-from-platform", 0, 0, ALLOCATES, |c, a| {
        let mut buf = [0u8; 16];
        let ok = std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf))
            .is_ok();
        if !ok {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
                ^ std::process::id() as u128;
            buf = t.to_le_bytes();
        }
        Ok(seeded(&buf))
    });
    prim!(b, "%random:uniform", 1, 1, ALLOCATES, |c, a| Ok(o::flonum(uniform01(state(
        a[0],
        "random:uniform",
        1
    )?))));
    prim!(b, "%random:normal", 1, 1, ALLOCATES, |c, a| Ok(o::flonum(normal01(state(
        a[0],
        "random:normal",
        1
    )?))));
    prim!(b, "%random:exp", 1, 1, ALLOCATES, |c, a| Ok(o::flonum(-uniform01(state(a[0], "random:exp", 1)?).ln())));
    prim!(b, "%random:normal-vector!", 2, 2, ALLOCATES, |c, a| {
        let s = state(a[1], "random:normal-vector!", 2)?;
        f64_vector_fill(a[0], "random:normal-vector!", || normal01(s))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "%random:hollow-sphere!", 2, 2, ALLOCATES, |c, a| {
        let s = state(a[1], "random:hollow-sphere!", 2)?;
        f64_vector_fill(a[0], "random:hollow-sphere!", || normal01(s))?;
        scale(a[0], 1.0 / sum_squares(a[0]).sqrt());
        Ok(UNSPECIFIED)
    });
    prim!(b, "%random:solid-sphere!", 2, 2, ALLOCATES, |c, a| {
        let s = state(a[1], "random:solid-sphere!", 2)?;
        f64_vector_fill(a[0], "random:solid-sphere!", || normal01(s))?;
        let n = o::len_of(a[0]) as f64;
        scale(a[0], uniform01(s).powf(1.0 / n) / sum_squares(a[0]).sqrt());
        Ok(UNSPECIFIED)
    });
}
