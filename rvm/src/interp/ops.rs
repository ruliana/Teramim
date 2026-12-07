//! Instruction semantics as standalone functions (J1). The interpreter
//! inlines them; native code calls the same functions through the
//! `extern "C"` shims in `jit`.

use super::globals::globals;
use crate::code::bytecode::*;
use crate::object::{self as o, FALSE, NIL, UNDEFINED, Value, flonum, flonum_val};
use crate::runtime::numbers::{self as num, IntDiv, Op};
use crate::runtime::{Error, R, index_arg, int_arg};

#[inline(always)]
fn fix(v: Value, who: &str) -> R<i64> {
    if v.is_fix() {
        Ok(v.fix_val())
    } else {
        Err(Error::wrong_type(who, 1, "exact integer", v))
    }
}

#[inline(never)]
pub fn add(x: Value, y: Value) -> R<Value> {
    num::arith(Op::Add, x, y)
}
#[inline(never)]
pub fn sub(x: Value, y: Value) -> R<Value> {
    num::arith(Op::Sub, x, y)
}
#[inline(never)]
pub fn lt(x: Value, y: Value) -> R<bool> {
    num::lt(x, y)
}
#[inline(never)]
pub fn num_eq(x: Value, y: Value) -> R<bool> {
    num::num_eq(x, y)
}

#[inline(always)]
pub fn br1(op: B1, v: Value) -> R<bool> {
    Ok(match op {
        B1::Null => v == NIL,
        B1::Pair => o::is_pair(v),
        B1::False => v == FALSE,
        B1::Nil => v == FALSE || v == NIL || v == o::ELISP_NIL,
        B1::HeapObject => v.is_heap(),
        B1::Fixnum => v.is_fix(),
        B1::Flonum => o::is_flonum(v),
        B1::HeapNumber => o::is(v, o::T_FLONUM),
        B1::Number => o::is_number(v),
        B1::Integer => num::is_integer(v),
        B1::ExactInteger => v.is_fix(),
        B1::Vector => o::is_vector(v),
        B1::String => o::is_string(v),
        B1::Symbol => o::is_symbol(v),
        B1::Keyword => o::is_keyword(v),
        B1::Char => v.is_char(),
        B1::Procedure => o::is_procedure(v),
        B1::Variable => o::is_variable(v),
        B1::Undefined => v == UNDEFINED,
        B1::Zero => num::num_eq(v, Value::fix(0))?,
        B1::Struct => o::is_struct(v),
        B1::Fluid => o::is_fluid(v),
        B1::Never => false,
    })
}

#[inline(always)]
pub fn br2(op: B2, x: Value, y: Value) -> R<bool> {
    let (rx, ry) = (x.0, y.0);
    Ok(match op {
        B2::Eq => x == y,
        B2::Eqv => o::eqv(x, y),
        B2::Equal => o::equal(x, y),
        B2::Lt => num::lt(x, y)?,
        B2::Le => num::le(x, y)?,
        B2::NumEq => num::num_eq(x, y)?,
        B2::U64Lt => rx < ry,
        B2::U64Eq => rx == ry,
        B2::S64Lt => (rx as i64) < (ry as i64),
        B2::S64Eq => rx == ry,
        B2::F64Lt => f64::from_bits(rx) < f64::from_bits(ry),
        B2::F64Le => f64::from_bits(rx) <= f64::from_bits(ry),
        B2::F64Eq => f64::from_bits(rx) == f64::from_bits(ry),
        B2::Logtest => fix(x, "logtest")? & fix(y, "logtest")? != 0,
    })
}

#[inline(always)]
pub fn br_imm(op: BImm, r: u64, imm: i32) -> bool {
    let imm = imm as i64;
    match op {
        BImm::U64Lt => r < imm as u64,
        BImm::ImmU64Lt => (imm as u64) < r,
        BImm::U64Eq => r == imm as u64,
        BImm::S64Lt => (r as i64) < imm,
        BImm::ImmS64Lt => imm < (r as i64),
        BImm::S64Eq => r as i64 == imm,
    }
}

#[inline(always)]
pub fn op1(op: O1, x: Value) -> R<u64> {
    let rx = x.0;
    Ok(match op {
        O1::Car => {
            if o::is_pair(x) {
                o::get(x, 0).0
            } else {
                return Err(Error::wrong_type("car", 1, "pair", x));
            }
        }
        O1::Cdr => {
            if o::is_pair(x) {
                o::get(x, 1).0
            } else {
                return Err(Error::wrong_type("cdr", 1, "pair", x));
            }
        }
        O1::VectorLength => {
            if o::is_vector(x) {
                Value::fix(o::len_of(x) as i64).0
            } else {
                return Err(Error::wrong_type("vector-length", 1, "vector", x));
            }
        }
        O1::StringLength => {
            if o::is_string(x) {
                Value::fix(o::string_len(x) as i64).0
            } else {
                return Err(Error::wrong_type("string-length", 1, "string", x));
            }
        }
        O1::BoxNew => o::variable(x, FALSE).0,
        O1::VarRef | O1::VarRefChecked => {
            if !o::is_variable(x) {
                return Err(Error::wrong_type("variable-ref", 1, "variable", x));
            }
            let v = o::get(x, 0);
            if v == UNDEFINED && op == O1::VarRefChecked {
                return Err(Error::unbound_variable(o::get(x, 1)));
            }
            v.0
        }
        O1::Sqrt => num::sqrt(x)?.0,
        O1::Abs => num::abs(x)?.0,
        O1::Inexact => flonum(num::to_f64(x, "exact->inexact")?).0,
        O1::ScmToF64 => num::to_f64(x, "scm->f64")?.to_bits(),
        O1::F64ToScm => flonum(f64::from_bits(rx)).0,
        O1::ScmToU64 | O1::ScmToS64 => fix(x, "scm->u64")? as u64,
        O1::U64ToScm => num::from_i128(rx as i128)?.0,
        O1::S64ToScm => num::from_i128(rx as i64 as i128)?.0,
        O1::UntagFixnum => x.fix_val() as u64,
        O1::TagFixnum => Value::fix(rx as i64).0,
        O1::UntagChar => rx >> 3,
        O1::TagChar => (rx << 3) | 4,
        O1::CharToInteger => {
            if !x.is_char() {
                return Err(Error::wrong_type("char->integer", 1, "character", x));
            }
            Value::fix(x.char_val() as i64).0
        }
        O1::IntegerToChar => {
            let i = int_arg(x, "integer->char", 1)?;
            Value::chr(char::from_u32(i as u32).ok_or_else(|| Error::out_of_range("integer->char", 1, x))?).0
        }
        O1::FSqrt => f64::from_bits(rx).sqrt().to_bits(),
        O1::FAbs => f64::from_bits(rx).abs().to_bits(),
        O1::FFloor => f64::from_bits(rx).floor().to_bits(),
        O1::FCeiling => f64::from_bits(rx).ceil().to_bits(),
        O1::S64ToF64 => (rx as i64 as f64).to_bits(),
        O1::U64ToF64 => (rx as f64).to_bits(),
        O1::Lognot => Value::fix(!fix(x, "lognot")?).0,
        O1::Identity => rx,
        O1::AllocVector => o::make_vector(rx as usize, FALSE).0,
        O1::Define | O1::Lookup => globals().variable(x).0,
        O1::LookupBound => {
            let var = globals().variable(x);
            if o::get(var, 0) == UNDEFINED {
                return Err(Error::unbound_variable(x));
            }
            var.0
        }
        O1::FluidRef => {
            if !o::is_fluid(x) {
                return Err(Error::wrong_type("fluid-ref", 1, "fluid", x));
            }
            o::get(x, 0).0
        }
        O1::StructVtable => {
            if !o::is_struct(x) {
                return Err(Error::wrong_type("struct-vtable", 1, "struct", x));
            }
            o::get(x, 0).0
        }
        O1::MakeFluid => o::make_fluid(x).0,
    })
}

#[inline(always)]
pub fn op2(op: O2, x: Value, y: Value) -> R<u64> {
    let (rx, ry) = (x.0, y.0);
    let fx = || f64::from_bits(rx);
    let fy = || f64::from_bits(ry);
    Ok(match op {
        O2::Cons => o::cons(x, y).0,
        O2::Mul => {
            if x.is_fix() && y.is_fix() {
                if let Some(r) = x.fix_val().checked_mul(y.fix_val()) {
                    if Value::fits_fix(r) {
                        return Ok(Value::fix(r).0);
                    }
                }
            }
            num::arith(Op::Mul, x, y)?.0
        }
        O2::Div => num::arith(Op::Div, x, y)?.0,
        O2::Quo => num::int_div(IntDiv::Quo, x, y)?.0,
        O2::Rem => num::int_div(IntDiv::Rem, x, y)?.0,
        O2::Mod => num::int_div(IntDiv::Mod, x, y)?.0,
        O2::VectorRef => {
            if !o::is_vector(x) {
                return Err(Error::wrong_type("vector-ref", 1, "vector", x));
            }
            o::get(x, index_arg(y, o::len_of(x), "vector-ref", 2)?).0
        }
        O2::StringRef => {
            if !o::is_string(x) {
                return Err(Error::wrong_type("string-ref", 1, "string", x));
            }
            Value::chr(o::string_ref(x, index_arg(y, o::string_len(x), "string-ref", 2)?)).0
        }
        O2::MakeVector => {
            let n = int_arg(x, "make-vector", 1)?;
            if n < 0 {
                return Err(Error::out_of_range("make-vector", 1, x));
            }
            o::make_vector(n as usize, y).0
        }
        O2::FAdd => (fx() + fy()).to_bits(),
        O2::FSub => (fx() - fy()).to_bits(),
        O2::FMul => (fx() * fy()).to_bits(),
        O2::FDiv => (fx() / fy()).to_bits(),
        O2::UAdd => rx.wrapping_add(ry),
        O2::USub => rx.wrapping_sub(ry),
        O2::UMul => rx.wrapping_mul(ry),
        O2::SAdd => (rx as i64).wrapping_add(ry as i64) as u64,
        O2::SSub => (rx as i64).wrapping_sub(ry as i64) as u64,
        O2::SMul => (rx as i64).wrapping_mul(ry as i64) as u64,
        O2::ULogand => rx & ry,
        O2::ULogior => rx | ry,
        O2::ULogxor => rx ^ ry,
        O2::ULogsub => rx & !ry,
        O2::URsh => if ry >= 64 { 0 } else { rx >> ry },
        O2::ULsh => if ry >= 64 { 0 } else { rx << ry },
        O2::SRsh => ((rx as i64) >> ry.min(63)) as u64,
        O2::Logand | O2::Logior | O2::Logxor | O2::Logsub | O2::Lsh | O2::Rsh => {
            let who = match op {
                O2::Logand => "logand",
                O2::Logior => "logior",
                O2::Logxor => "logxor",
                O2::Logsub => "logsub",
                _ => "ash",
            };
            let i = fix(x, who)?;
            // Guile's lsh/rsh take the count unboxed (u64).
            let j = if matches!(op, O2::Lsh | O2::Rsh) { y.0.min(1 << 20) as i64 } else { fix(y, who)? };
            let r: i128 = match op {
                O2::Logand => (i & j) as i128,
                O2::Logior => (i | j) as i128,
                O2::Logxor => (i ^ j) as i128,
                O2::Logsub => (i & !j) as i128,
                O2::Lsh => {
                    if i == 0 {
                        0
                    } else if j >= 64 {
                        return Err(Error::unsupported("integer overflow into bignums"));
                    } else {
                        (i as i128) << j
                    }
                }
                _ => (i >> j.min(63)) as i128,
            };
            num::from_i128(r)?.0
        }
        O2::Eq => Value::bool(x == y).0,
        O2::StructRef => {
            if !o::is_struct(x) {
                return Err(Error::wrong_type("struct-ref", 1, "struct", x));
            }
            let i = index_arg(y, o::len_of(x) - 1, "struct-ref", 2)?;
            o::get(x, 1 + i).0
        }
    })
}

#[inline(always)]
pub fn opi(op: OI, x: Value, imm: i64) -> R<u64> {
    let rx = x.0;
    Ok(match op {
        OI::MulImm => num::arith(Op::Mul, x, Value::fix(imm))?.0,
        OI::VectorRefImm => {
            if o::is_vector(x) && (imm as usize) < o::len_of(x) {
                o::get(x, imm as usize).0
            } else {
                return Err(Error::wrong_type("vector-ref", 1, "vector", x));
            }
        }
        OI::UAddImm => rx.wrapping_add(imm as u64),
        OI::USubImm => rx.wrapping_sub(imm as u64),
        OI::UMulImm => rx.wrapping_mul(imm as u64),
        OI::SAddImm => (rx as i64).wrapping_add(imm) as u64,
        OI::SSubImm => (rx as i64).wrapping_sub(imm) as u64,
        OI::SMulImm => (rx as i64).wrapping_mul(imm) as u64,
        OI::URshImm => rx >> imm,
        OI::ULshImm => rx << imm,
        OI::SRshImm => ((rx as i64) >> imm) as u64,
        OI::LshImm => num::from_i128((fix(x, "ash")? as i128) << imm)?.0,
        OI::RshImm => Value::fix(fix(x, "ash")? >> imm).0,
        OI::MakeVectorImm => o::make_vector(imm as usize, x).0,
        OI::FreeRef => o::get(x, 1 + imm as usize).0,
        OI::PairRef => o::get(x, imm as usize).0,
        OI::StructRefImm => {
            if !o::is_struct(x) {
                return Err(Error::wrong_type("struct-ref", 1, "struct", x));
            }
            o::get(x, 1 + imm as usize).0
        }
        OI::AllocStruct => {
            if !crate::runtime::structs::is_vtable(x) {
                return Err(Error::wrong_type("allocate-struct", 1, "vtable", x));
            }
            crate::runtime::structs::alloc(x, imm as usize).0
        }
    })
}

#[inline(always)]
pub fn set2(op: O2Set, x: Value, y: Value) -> R<()> {
    match op {
        O2Set::SetCar | O2Set::SetCdr => {
            if !o::is_mut(x, o::T_PAIR) {
                let who = if op == O2Set::SetCar { "set-car!" } else { "set-cdr!" };
                return Err(Error::wrong_type(who, 1, "mutable pair", x));
            }
            o::set(x, (op == O2Set::SetCdr) as usize, y);
        }
        O2Set::VarSet => {
            if !o::is_variable(x) {
                return Err(Error::wrong_type("variable-set!", 1, "variable", x));
            }
            o::set(x, 0, y);
        }
        O2Set::FluidSet => {
            if !o::is_fluid(x) {
                return Err(Error::wrong_type("fluid-set!", 1, "fluid", x));
            }
            o::set(x, 0, y);
        }
    }
    Ok(())
}

#[inline(always)]
pub fn set3(op: O3Set, x: Value, y: Value, z: Value) -> R<()> {
    match op {
        O3Set::VectorSet => {
            if !o::is_mut(x, o::T_VECTOR) {
                return Err(Error::wrong_type("vector-set!", 1, "mutable vector", x));
            }
            let i = index_arg(y, o::len_of(x), "vector-set!", 2)?;
            o::set(x, i, z);
        }
        O3Set::StringSet => {
            if !o::is_mut(x, o::T_STRING) {
                return Err(Error::wrong_type("string-set!", 1, "mutable string", x));
            }
            let i = index_arg(y, o::string_len(x), "string-set!", 2)?;
            if !z.is_char() {
                return Err(Error::wrong_type("string-set!", 3, "character", z));
            }
            o::string_set(x, i, z.char_val());
        }
        O3Set::StructSet => {
            if !o::is_struct(x) {
                return Err(Error::wrong_type("struct-set!", 1, "struct", x));
            }
            let i = index_arg(y, o::len_of(x) - 1, "struct-set!", 2)?;
            o::set(x, 1 + i, z);
        }
    }
    Ok(())
}

#[inline(always)]
pub fn seti(op: OISet, x: Value, imm: i64, y: Value) -> R<()> {
    let i = imm as usize;
    match op {
        OISet::VectorSetImm => {
            if !o::is_vector(x) || i >= o::len_of(x) {
                return Err(Error::wrong_type("vector-set!", 1, "vector", x));
            }
            o::set(x, i, y)
        }
        OISet::FreeSet => o::set(x, 1 + i, y),
        OISet::PairSet => o::set(x, i, y),
        OISet::StructSetImm => {
            if !o::is_struct(x) {
                return Err(Error::wrong_type("struct-set!", 1, "struct", x));
            }
            o::set(x, 1 + i, y)
        }
    }
    Ok(())
}

pub fn flonum_value(v: Value) -> f64 {
    flonum_val(v)
}

/// Slow path of `BrCmpI`: `x` is not a fixnum.
#[inline(never)]
pub fn cmp_imm(op: CmpI, x: Value, imm: i32) -> R<bool> {
    let y = Value::fix(imm as i64);
    match op {
        CmpI::Lt => lt(x, y),
        CmpI::Gt => lt(y, x),
        CmpI::Le => crate::runtime::numbers::le(x, y),
        CmpI::Ge => crate::runtime::numbers::le(y, x),
        CmpI::Eq => num_eq(x, y),
    }
}

/// Bind the arguments of a clause with keyword parameters, after the
/// arity check (`nargs >= req`). Arguments are at `st[fp+1..]`. Port of
/// Guile's `bind_kwargs` (libguile/vm.c): optionals take positional
/// arguments up to the first keyword; the rest list, if any, gets every
/// argument after the positionals; keyword slots not given are UNDEFINED.
pub fn bind_kwargs(
    st: *mut u64,
    fp: usize,
    nargs: usize,
    req: usize,
    opt: usize,
    rest: bool,
    spec: &crate::code::KwSpec,
    proc_: Value,
) -> R<()> {
    let arg = |i: usize| Value(unsafe { *st.add(fp + 1 + i) });
    let mut npos = req;
    while npos < nargs && npos < req + opt && !o::is_keyword(arg(npos)) {
        npos += 1;
    }
    let extra: Vec<Value> = (npos..nargs).map(arg).collect();
    let set = |s: S, v: Value| unsafe { *st.add(fp + s as usize) = v.0 };
    for i in npos..req + opt {
        set((1 + i) as S, UNDEFINED);
    }
    if rest {
        set(spec.rest_slot, o::list(&extra));
    }
    for &(_, s) in spec.keys.iter() {
        set(s, UNDEFINED);
    }
    let kwerr = |msg: &str, v: Value| {
        Error::throw(
            "keyword-argument-error",
            None,
            msg,
            vec![v],
            Some(vec![proc_]),
        )
    };
    let mut i = 0;
    while i < extra.len() {
        let k = extra[i];
        if o::is_keyword(k) {
            match spec.keys.iter().find(|&&(kw, _)| kw == k) {
                Some(&(_, s)) => {
                    if i + 1 < extra.len() {
                        set(s, extra[i + 1]);
                    } else {
                        return Err(kwerr("Keyword argument has no value", k));
                    }
                }
                None if !spec.allow_other => return Err(kwerr("Unrecognized keyword", k)),
                None => {}
            }
            i += 2;
        } else if !rest {
            return Err(kwerr("Invalid keyword", k));
        } else {
            i += 1;
        }
    }
    Ok(())
}
