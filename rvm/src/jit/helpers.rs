//! Slow paths native code calls (J1). Each one is `extern "C"` and works on
//! frame slots or values; failures store the error in `t.err` and return a
//! nonzero status, and the caller exits through its error block.

use super::{ERROR, FATAL, RETURN, TAILCALL, UNWIND};
use crate::code::{self, bytecode::*};
use crate::interp::control::{self, Ctl};
use crate::interp::globals::globals;
use crate::interp::ops;
use crate::interp::run::{Exit, Start, run};
use crate::interp::safepoint;
use crate::interp::thread::*;
use crate::object::{self as o, FALSE, NIL, UNDEFINED, Value};
use crate::runtime::{self, CONTROL, Error};
use std::sync::atomic::Ordering::Relaxed;

#[inline(always)]
fn th<'a>(t: *mut Thread) -> &'a mut Thread {
    unsafe { &mut *t }
}

#[inline(always)]
fn fail(t: &mut Thread, e: Error) -> u32 {
    t.err = Some(e);
    1
}

/// Call or tail-call the procedure in the frame at `nfp` with `nargs`
/// arguments (`known`: function id when the callee is known, else
/// u32::MAX). `tail`: the frame replaced its caller's frame, whose
/// function is `t.func`; otherwise the caller wrote the frame header.
pub unsafe extern "C" fn dispatch(t: *mut Thread, nfp: usize, nargs: usize, known: u32, tail: u32) -> u32 {
    let t = th(t);
    let reg = runtime::registry();
    let (mut nargs, mut known, mut tail) = (nargs, known, tail != 0);
    loop {
        macro_rules! raise {
            ($e:expr) => {{
                let e = $e;
                if tail {
                    t.fp = nfp;
                    t.pc = RA_PC_MASK as u32;
                } else {
                    let delta = t.word(nfp - 2) as usize;
                    let ra_ = t.word(nfp - 1);
                    t.fp = nfp - delta;
                    t.func = (ra_ >> 32) as u32;
                    t.pc = ((ra_ & RA_PC_MASK) - 1) as u32;
                }
                t.err = Some(e);
                return ERROR;
            }};
        }
        let id = if known != u32::MAX {
            std::mem::replace(&mut known, u32::MAX)
        } else {
            let p = t.val(nfp);
            if !p.is_heap() {
                raise!(Error::not_a_procedure(p));
            }
            let h = o::header(p);
            match h as u16 {
                o::T_CLOSURE => o::closure_code(p),
                o::T_PRIM => {
                    let id = o::prim_id(p);
                    let pd = &reg.prims[id as usize];
                    if nargs < pd.min || nargs > pd.max {
                        raise!(Error::wrong_num_args(p));
                    }
                    if pd.flags & CONTROL != 0 {
                        if !tail {
                            let delta = t.word(nfp - 2) as usize;
                            t.fp = nfp - delta;
                            t.func = (t.word(nfp - 1) >> 32) as u32;
                        } else {
                            t.fp = nfp;
                        }
                        let cfp = t.fp;
                        match control::call(t, id, nfp, nargs, cfp) {
                            Ctl::Value(v) => {
                                t.set_word(nfp, v.0);
                                t.nret = 1;
                                return RETURN;
                            }
                            Ctl::Values(n) => {
                                t.nret = n;
                                return RETURN;
                            }
                            Ctl::Redispatch(n) => {
                                nargs = n;
                                continue;
                            }
                            Ctl::Return | Ctl::Goto => return UNWIND,
                            Ctl::Err(e) => raise!(e),
                        }
                    }
                    let args: &[Value] =
                        unsafe { std::slice::from_raw_parts(t.stack.add(nfp + 1) as *const Value, nargs) };
                    let (sfp, sfunc) = (t.fp, t.func);
                    if pd.flags & runtime::BLOCKS != 0 {
                        t.fp = nfp;
                        t.func = crate::interp::thread::NATIVE_TOP;
                        t.native_nargs = nargs;
                        t.can_native = true;
                    }
                    let r = match crate::runtime::goops::before_prim(p, args) {
                                    Some(g) => Err(Error::Redirect(g)),
                                    None => {
                                        let r = (pd.f)(&mut t.ctx, args);
                                        if r.is_ok() && !(args.len() == 2 && r.as_ref().is_ok_and(|v| *v == crate::object::FALSE)) {
                                            r
                                        } else {
                                            crate::runtime::goops::after_prim(p, args, r)
                                        }
                                    }
                                };
                    t.can_native = false;
                    t.fp = sfp;
                    t.func = sfunc;
                    match r {
                        Ok(v) => {
                            if t.ctx.drain != FALSE {
                                let port = std::mem::replace(&mut t.ctx.drain, FALSE);
                                if let Some(d) = crate::runtime::ports::drain_proc() {
                                    t.set_word(nfp, d.0);
                                    t.set_word(nfp + 1, port.0);
                                    t.set_word(nfp + 2, v.0);
                                    nargs = 2;
                                    continue;
                                }
                            }
                            t.set_word(nfp, v.0);
                            t.nret = 1;
                            return RETURN;
                        }
                        Err(Error::Redirect(f)) => {
                            if nfp + nargs + 66 > t.stack_words {
                                raise!(Error::stack_overflow());
                            }
                            for i in (1..=nargs).rev() {
                                let w = t.word(nfp + i);
                                t.set_word(nfp + i + 1, w);
                            }
                            t.set_word(nfp + 1, p.0);
                            t.set_word(nfp, f.0);
                            nargs += 1;
                            continue;
                        }
                        Err(e) => raise!(e),
                    }
                }
                o::T_STRUCT if h & o::F_APPLICABLE != 0 => {
                    t.set_word(nfp, o::get(p, 1).0);
                    continue;
                }
                o::T_CONT => {
                    let apply = match globals().lookup("%continuation-apply") {
                        Some(a) => a,
                        None => raise!(Error::unsupported("continuations without the prelude")),
                    };
                    for i in (1..=nargs).rev() {
                        let v = t.word(nfp + i);
                        t.set_word(nfp + i + 1, v);
                    }
                    t.set_word(nfp + 1, p.0);
                    t.set_word(nfp, apply.0);
                    nargs += 1;
                    continue;
                }
                _ => raise!(Error::not_a_procedure(p)),
            }
        };
        let f = code::get(id);
        if nfp + f.frame_len as usize > t.limit {
            t.fp = nfp;
            t.func = id;
            t.pc = RA_PC_MASK as u32;
            t.err = Some(Error::stack_overflow());
            return ERROR;
        }
        let n = f.native.load(Relaxed);
        let st = if !n.is_null() {
            super::enter(n, t, nfp, nargs, 0)
        } else {
            match run(t, nfp, nargs, Start::Func(id)) {
                Ok(Exit::Ret(_)) => RETURN,
                Ok(Exit::Unwind) => UNWIND,
                Err(e) => {
                    t.err = Some(e);
                    FATAL
                }
            }
        };
        if st == TAILCALL {
            nargs = t.nargs;
            known = t.tail_func;
            tail = true;
            continue;
        }
        return st;
    }
}

pub unsafe extern "C" fn poll(t: *mut Thread, fp: usize, func: u32, pc: u32) {
    let t = th(t);
    t.fp = fp;
    t.func = func;
    t.pc = pc;
    safepoint::poll_slow(t);
}

/// Errors native code detects inline.
pub const E_ARGS: u32 = 0;
pub const E_OVERFLOW: u32 = 1;
pub const E_VALUES: u32 = 2;
pub const E_UNREACHABLE: u32 = 3;

pub unsafe extern "C" fn error(t: *mut Thread, kind: u32, v: u64) {
    let t = th(t);
    t.err = Some(match kind {
        E_ARGS => Error::wrong_num_args(Value(v)),
        E_OVERFLOW => Error::stack_overflow(),
        E_VALUES => Error::misc(
            None,
            &format!("Wrong number of values returned to continuation (expected 1, got {})", v),
            vec![],
        ),
        _ => Error::misc(None, "unreachable code reached", vec![]),
    });
}

/// Boolean result, or 2 on error.
macro_rules! test_result {
    ($t:expr, $r:expr) => {
        match $r {
            Ok(b) => b as u32,
            Err(e) => {
                $t.err = Some(e);
                2
            }
        }
    };
}

pub unsafe extern "C" fn br1(t: *mut Thread, op: u32, a: u64) -> u32 {
    let op: B1 = unsafe { std::mem::transmute(op as u8) };
    test_result!(th(t), ops::br1(op, Value(a)))
}
pub unsafe extern "C" fn br2(t: *mut Thread, op: u32, a: u64, b: u64) -> u32 {
    let op: B2 = unsafe { std::mem::transmute(op as u8) };
    test_result!(th(t), ops::br2(op, Value(a), Value(b)))
}
pub unsafe extern "C" fn lt(t: *mut Thread, a: u64, b: u64) -> u32 {
    test_result!(th(t), ops::lt(Value(a), Value(b)))
}
pub unsafe extern "C" fn num_eq(t: *mut Thread, a: u64, b: u64) -> u32 {
    test_result!(th(t), ops::num_eq(Value(a), Value(b)))
}
pub unsafe extern "C" fn cmpi(t: *mut Thread, op: u32, a: u64, imm: i64) -> u32 {
    let op: CmpI = unsafe { std::mem::transmute(op as u8) };
    test_result!(th(t), ops::cmp_imm(op, Value(a), imm as i32))
}
pub extern "C" fn br_imm(op: u32, r: u64, imm: i64) -> u32 {
    let op: BImm = unsafe { std::mem::transmute(op as u8) };
    ops::br_imm(op, r, imm as i32) as u32
}

/// Store a result word to `*out`; 0 on success, 1 on error.
macro_rules! out_result {
    ($t:expr, $out:expr, $r:expr) => {
        match $r {
            Ok(v) => {
                unsafe { *$out = v };
                0
            }
            Err(e) => fail($t, e),
        }
    };
}

pub unsafe extern "C" fn add(t: *mut Thread, a: u64, b: u64, out: *mut u64) -> u32 {
    out_result!(th(t), out, ops::add(Value(a), Value(b)).map(|v| v.0))
}
pub unsafe extern "C" fn sub(t: *mut Thread, a: u64, b: u64, out: *mut u64) -> u32 {
    out_result!(th(t), out, ops::sub(Value(a), Value(b)).map(|v| v.0))
}
pub unsafe extern "C" fn op1(t: *mut Thread, op: u32, a: u64, out: *mut u64) -> u32 {
    let op: O1 = unsafe { std::mem::transmute(op as u8) };
    out_result!(th(t), out, ops::op1(op, Value(a)))
}
pub unsafe extern "C" fn op2(t: *mut Thread, op: u32, a: u64, b: u64, out: *mut u64) -> u32 {
    let op: O2 = unsafe { std::mem::transmute(op as u8) };
    out_result!(th(t), out, ops::op2(op, Value(a), Value(b)))
}
pub unsafe extern "C" fn opi(t: *mut Thread, op: u32, a: u64, imm: i64, out: *mut u64) -> u32 {
    let op: OI = unsafe { std::mem::transmute(op as u8) };
    out_result!(th(t), out, ops::opi(op, Value(a), imm))
}

macro_rules! unit_result {
    ($t:expr, $r:expr) => {
        match $r {
            Ok(()) => 0,
            Err(e) => fail($t, e),
        }
    };
}

pub unsafe extern "C" fn set2(t: *mut Thread, op: u32, a: u64, b: u64) -> u32 {
    let op: O2Set = unsafe { std::mem::transmute(op as u8) };
    unit_result!(th(t), ops::set2(op, Value(a), Value(b)))
}
pub unsafe extern "C" fn set3(t: *mut Thread, op: u32, a: u64, b: u64, c: u64) -> u32 {
    let op: O3Set = unsafe { std::mem::transmute(op as u8) };
    unit_result!(th(t), ops::set3(op, Value(a), Value(b), Value(c)))
}
pub unsafe extern "C" fn seti(t: *mut Thread, op: u32, a: u64, imm: i64, b: u64) -> u32 {
    let op: OISet = unsafe { std::mem::transmute(op as u8) };
    unit_result!(th(t), ops::seti(op, Value(a), imm, Value(b)))
}

pub extern "C" fn make_closure(nfree: u64) -> u64 {
    o::closure(u32::MAX, nfree as usize).0
}
pub extern "C" fn set_code(c: u64, raw: u64) {
    o::set_raw(Value(c), 0, raw);
}
pub extern "C" fn make_pair_env() -> u64 {
    o::cons(crate::object::FALSE, crate::object::FALSE).0
}

/// Optional and rest arguments after a successful arity check.
pub unsafe extern "C" fn arity_fill(t: *mut Thread, fp: usize, nargs: usize, req: u32, opt: u32, rest: u32) {
    let t = th(t);
    let (req, opt) = (req as usize, opt as usize);
    for i in nargs..req + opt {
        t.set_word(fp + 1 + i, UNDEFINED.0);
    }
    if rest != 0 {
        let mut l = NIL;
        let start = req + opt;
        if nargs > start {
            for i in (start..nargs).rev() {
                l = o::cons(t.val(fp + 1 + i), l);
            }
        }
        t.set_word(fp + 1 + start, l.0);
    }
}

/// Keyword clause binding (after the `nargs >= req` check).
pub unsafe extern "C" fn bind_kw(t: *mut Thread, fp: usize, nargs: usize, func: u32, kw: u32, packed: u32) -> u32 {
    let t = th(t);
    let f = code::get(func);
    let (req, opt, rest) = ((packed & 0xffff) as usize, ((packed >> 16) & 0x7fff) as usize, packed >> 31 != 0);
    let p = t.val(fp);
    match ops::bind_kwargs(t.stack, fp, nargs, req, opt, rest, &f.kwargs[kw as usize], p) {
        Ok(()) => 0,
        Err(e) => fail(t, e),
    }
}

pub unsafe extern "C" fn recv(t: *mut Thread, fp: usize, func: u32, f: u32, rest: u32, list: u32, nret: usize) -> u32 {
    let t = th(t);
    let fun = code::get(func);
    let ds = &fun.lists[list as usize];
    let n = ds.len();
    let rest = rest as S;
    if nret < n || (rest == NO_REST && nret != n) {
        return fail(
            t,
            Error::misc(
                None,
                &format!("Wrong number of values returned to continuation (expected {}, got {})", n, nret),
                vec![],
            ),
        );
    }
    let base = fp + f as usize;
    let mut l = NIL;
    if rest < DROP_REST {
        for i in (n..nret).rev() {
            l = o::cons(t.val(base + i), l);
        }
    }
    for (i, &d) in ds.iter().enumerate() {
        let v = t.word(base + i);
        t.set_word(fp + d as usize, v);
    }
    if rest < DROP_REST {
        t.set_word(fp + rest as usize, l.0);
    }
    0
}

pub unsafe extern "C" fn ret_list(t: *mut Thread, fp: usize, func: u32, list: u32) {
    let t = th(t);
    let ss = &code::get(func).lists[list as usize];
    let v: Vec<u64> = ss.iter().map(|&s| t.word(fp + s as usize)).collect();
    for (i, x) in v.iter().enumerate() {
        t.set_word(fp + i, *x);
    }
    t.nret = v.len();
}

pub unsafe extern "C" fn prim_call(t: *mut Thread, fp: usize, d: u32, id: u32, f: u32, n: u32) -> u32 {
    let t = th(t);
    let reg = runtime::registry();
    let pd = &reg.prims[id as usize];
    let n = n as usize;
    if n < pd.min || n > pd.max {
        return fail(t, Error::wrong_num_args(reg.objects[id as usize]));
    }
    let args: &[Value] = unsafe { std::slice::from_raw_parts(t.stack.add(fp + f as usize + 1) as *const Value, n) };
    match (pd.f)(&mut t.ctx, args) {
        Ok(v) => {
            t.set_word(fp + d as usize, v.0);
            0
        }
        Err(e) => fail(t, e),
    }
}

pub unsafe extern "C" fn throw(t: *mut Thread, fp: usize, func: u32, idx: u32, list: u32) -> u32 {
    let t = th(t);
    let fun = code::get(func);
    let (key, param) = fun.throws[idx as usize];
    let args: Vec<Value> = fun.lists[list as usize].iter().map(|&s| t.val(fp + s as usize)).collect();
    fail(t, control::throw_error(key, param, &args))
}

pub unsafe extern "C" fn prompt(t: *mut Thread, fp: usize, func: u32, tag: u64, escape: u32, handler: u32) {
    let t = th(t);
    let id = t.fresh_id();
    t.dynstack.push(Entry {
        kind: DS_PROMPT,
        escape: escape != 0,
        id,
        a: Value(tag),
        b: fp as u64,
        c: ra(func, handler),
    });
}

pub unsafe extern "C" fn unwind(t: *mut Thread) {
    control::unwind_one(th(t));
}

pub unsafe extern "C" fn wind(t: *mut Thread, a: u64, b: u64) {
    let t = th(t);
    let id = t.fresh_id();
    t.dynstack.push(Entry {
        kind: DS_WIND,
        escape: false,
        id,
        a: Value(a),
        b,
        c: 0,
    });
}

pub unsafe extern "C" fn push_fluid(t: *mut Thread, a: u64, b: u64) -> u32 {
    let t = th(t);
    let fl = Value(a);
    if !o::is_fluid(fl) {
        return fail(t, Error::wrong_type("with-fluids", 1, "fluid", fl));
    }
    let old = Value(o::fluid_raw(fl));
    o::fluid_set(fl, Value(b));
    let id = t.fresh_id();
    t.dynstack.push(Entry {
        kind: DS_FLUID,
        escape: false,
        id,
        a: fl,
        b: old.0,
        c: 0,
    });
    0
}

pub extern "C" fn barrier(obj: u64, i: u64, x: u64) {
    crate::heap::write_barrier(Value(obj), i as usize, Value(x));
}

pub extern "C" fn cons(a: u64, b: u64) -> u64 {
    o::cons(Value(a), Value(b)).0
}

/// `eq?` across forwarding (feature `forwarding`, G1).
pub extern "C" fn eq_slow(a: u64, b: u64) -> u8 {
    o::eq_slow(Value(a), Value(b)) as u8
}

/// M5.1 spike: slow path of the read barrier (never taken in the
/// measurement: no object has the bit set).
pub extern "C" fn read_barrier(_obj: u64) {}
