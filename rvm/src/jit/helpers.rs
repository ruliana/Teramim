//! Slow paths native code calls (J1). Each one is `extern "C"` and works on
//! frame slots or values; failures store the error in `t.err` and return a
//! nonzero status, and the caller exits through its error block.

use super::{ERROR, FATAL, RETURN, TAILCALL, UNWIND};
use crate::code::{self, bytecode::*};
use crate::interp::call::{self, Callee};
use crate::interp::control;
use crate::interp::ops;
use crate::interp::run::{Exit, Start, run};
use crate::interp::safepoint;
use crate::interp::thread::*;
use crate::object::{self as o, FALSE, NIL, UNDEFINED, Value};
use crate::runtime::{self, Error};
use std::sync::atomic::Ordering::{Acquire, Relaxed};

#[inline(always)]
fn th<'a>(t: *mut Thread) -> &'a mut Thread {
    unsafe { &mut *t }
}

#[inline(always)]
fn fail(t: &mut Thread, e: Error) -> u32 {
    t.err = Some(e);
    1
}

/// Call primitive `id` (not a control primitive; arity checked by the
/// compiler) with the frame at address `base`: what `dispatch` does for
/// it, without the dispatch. `tail` as there.
pub unsafe extern "C" fn prim(t: *mut Thread, base: *mut u64, nargs: usize, id: u32, tail: u32) -> u32 {
    let t = th(t);
    let reg = runtime::registry();
    let pd = &reg.prims[id as usize];
    let nfp = unsafe { base.offset_from(t.cx.stack) } as usize;
    let p = reg.objects[id as usize];
    let r = call::run(t, pd, p, nfp, nargs);
    if let Ok(v) = r {
        if t.ctx.drain == FALSE {
            unsafe { *base = v.0 };
            t.nret = 1;
            return RETURN;
        }
    }
    prim_slow(t, nfp, nargs, p, r, tail)
}

/// A GOOPS dispatcher `d` at a call site (stencils.rs, `unwrap_struct`;
/// `g`: the applicable struct whose procedure it is, or 0): what to call
/// for the `nargs` arguments at `args`; refills the site's cache.
pub unsafe extern "C" fn goops_dispatch(g: u64, d: u64, args: *const u64, nargs: u64, site: *const u64) -> u64 {
    let site = unsafe { std::slice::from_raw_parts(site as *const std::sync::atomic::AtomicU64, 2) };
    runtime::goops::dispatch_site(Value(g), Value(d), nargs as usize, &|i| Value(unsafe { *args.add(i) }), site).0
}

/// Call the primitive object in the callee slot of the frame at `base`
/// (a callee that turned out to be a primitive: `(sort l <)`). What
/// `prim` cannot do itself (a wrong argument count, a control
/// primitive) goes to `dispatch`.
pub unsafe extern "C" fn prim_object(t: *mut Thread, base: *mut u64, nargs: usize) -> u32 {
    let id = o::prim_id(Value(unsafe { *base }));
    let nfp = unsafe { base.offset_from(th(t).cx.stack) } as usize;
    if let Some(v) = call::short(th(t), nfp, id, nargs) {
        unsafe { *base = v };
        th(t).nret = 1;
        return RETURN;
    }
    let pd = &runtime::registry().prims[id as usize];
    if pd.flags & runtime::CONTROL != 0 || nargs < pd.min || nargs > pd.max {
        let nfp = unsafe { base.offset_from(th(t).cx.stack) } as usize;
        return unsafe { dispatch(t, nfp, nargs, u32::MAX, 0) };
    }
    unsafe { prim(t, base, nargs, id as u32, 0) }
}

/// `read-char` and `peek-char` on a character already buffered; 0 (no
/// value is 0) when the primitive itself has to run.
pub extern "C" fn read_char_fast(p: u64) -> u64 {
    runtime::ports::buffered_char(Value(p), false).map_or(0, |v| v.0)
}
pub extern "C" fn peek_char_fast(p: u64) -> u64 {
    runtime::ports::buffered_char(Value(p), true).map_or(0, |v| v.0)
}

/// `write-char` of an ASCII character into room left in the buffer.
pub extern "C" fn write_char_fast(ch: u64, p: u64) -> u64 {
    if runtime::ports::buffered_put(Value(p), Value(ch)) { crate::object::UNSPECIFIED.0 } else { 0 }
}
/// `string-ref` and `string-set!` of any string (the stencils do plain
/// ASCII ones themselves); 0 when an operand is not right. (`utf8::locate`
/// counts bits, which every machine the stencils run on does in one
/// instruction.)
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "popcnt"))]
pub unsafe extern "C" fn string_ref(s: u64, i: u64, to: *mut u64) -> u32 {
    let (s, i) = (Value(s), Value(i));
    if !o::is_string(s) || !i.is_fix() {
        return 0;
    }
    let Some(c) = o::string_get(s, i.fix_val() as usize) else { return 0 };
    unsafe { *to = Value::chr(c).0 };
    1
}
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "popcnt"))]
pub unsafe extern "C" fn string_set(s: u64, i: u64, c: u64) -> u32 {
    let (s, i, c) = (Value(s), Value(i), Value(c));
    let ok = o::is_mut(s, o::T_STRING) && i.is_fix() && (i.fix_val() as usize) < o::string_len(s) && c.is_char();
    if ok {
        o::string_set(s, i.fix_val() as usize, c.char_val());
    }
    ok as u32
}
fn char_test(x: u64, f: fn(char) -> bool) -> u64 {
    let v = Value(x);
    if v.is_char() { Value::bool(f(v.char_val())).0 } else { 0 }
}
pub extern "C" fn char_whitespace_fast(x: u64) -> u64 {
    char_test(x, runtime::charsets::is_whitespace)
}
pub extern "C" fn char_alphabetic_fast(x: u64) -> u64 {
    char_test(x, runtime::charsets::is_alphabetic)
}
pub extern "C" fn char_numeric_fast(x: u64) -> u64 {
    char_test(x, runtime::charsets::is_numeric)
}

#[cold]
#[inline(never)]
fn prim_slow(t: &mut Thread, nfp: usize, mut nargs: usize, p: Value, r: runtime::R<Value>, tail: u32) -> u32 {
    match call::ended(t, nfp, &mut nargs, p, r) {
        None => unsafe { dispatch(t, nfp, nargs, u32::MAX, tail) },
        Some(Callee::Raise) => {
            // A known primitive is called without its object in the frame.
            t.set_word(nfp, p.0);
            raise_at_call(t, nfp, tail != 0)
        }
        Some(_) => RETURN,
    }
}

/// Publish where a failed call raises `t.err`: in the caller's frame at the
/// call, or (a tail call, whose frame is gone) in the callee's frame.
#[inline(always)]
fn raise_at_call(t: &mut Thread, nfp: usize, tail: bool) -> u32 {
    if tail {
        t.fp = nfp;
        t.pc = NO_PC;
    } else {
        let delta = t.word(nfp - 2) as usize;
        let ra_ = t.word(nfp - 1);
        t.fp = nfp - delta;
        t.func = (ra_ >> 32) as u32;
        t.pc = ra_ as u32 - 1;
    }
    ERROR
}

/// Call or tail-call the procedure in the frame at `nfp` with `nargs`
/// arguments (`known`: function id when the callee is known, else
/// u32::MAX). `tail`: the frame replaced its caller's frame, whose
/// function is `t.func`; otherwise the caller wrote the frame header.
pub unsafe extern "C" fn dispatch(t: *mut Thread, nfp: usize, nargs: usize, known: u32, tail: u32) -> u32 {
    let t = th(t);
    let (mut nargs, mut known, mut tail) = (nargs, known, tail != 0);
    let site = t.site;
    loop {
        t.site = site;
        let next = if known != u32::MAX { Callee::Function(known) } else { call::callee(t, nfp, &mut nargs, tail) };
        let id = match next {
            Callee::Function(id) => id,
            Callee::Done => return RETURN,
            Callee::Unwind => return UNWIND,
            Callee::Raise => return raise_at_call(t, nfp, tail),
        };
        let mut f = code::get(id);
        if f.native.load(Acquire).is_null() {
            f = code::full(id);
        }
        if nfp + f.frame_len as usize > t.cx.limit {
            t.fp = nfp;
            t.func = id;
            t.pc = NO_PC;
            t.err = Some(Error::stack_overflow());
            return ERROR;
        }
        let n = f.native.load(Acquire);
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

/// `call_slow`'s status for a call native code could not make itself.
pub const NOT_CALLED: u32 = 7;

/// The slow end of the call `*ins` (in a function's code, which never
/// moves) of the frame at address `fp`: make the call when native code could not
/// (`st` is `NOT_CALLED`: the callee is not a compiled closure, or its
/// frame does not fit), and dispatch a tail call the callee handed
/// back (`TAILCALL`). Returns the call's status; on `RETURN` the values
/// are where `dispatch` leaves them.
pub unsafe extern "C" fn call_slow(t: *mut Thread, fp: usize, ins: usize) -> u32 {
    const _: () = assert!(align_of::<I>() == 8);
    let (ins, st) = ((ins & !7) as *const I, ins as u32 & 7);
    let (fs, nargs, known) = match unsafe { super::spec::ins(ins) } {
        I::Call { f, nargs } => (f, nargs, u32::MAX),
        I::CallK { f, nargs, func } => (f, nargs, func),
        _ => unreachable!("call_slow at a non-call"),
    };
    let base = (fp + 8 * fs as usize) as *mut u64;
    let nfp = unsafe { base.offset_from(th(t).cx.stack) } as usize;
    let mut st = st;
    if st == NOT_CALLED {
        let x = Value(unsafe { *base });
        st = if known == u32::MAX && x.is_heap() && o::is(x, o::T_PRIM) {
            unsafe { prim_object(t, base, nargs as usize) }
        } else {
            unsafe { dispatch(t, nfp, nargs as usize, known, 0) }
        };
    }
    if st == TAILCALL {
        let tt = th(t);
        let (n, k) = (tt.nargs, tt.tail_func);
        st = unsafe { dispatch(t, nfp, n, k, 1) };
    }
    st
}

/// Nonzero: asyncs are pending, or VM hooks are on (the debug engine
/// takes over); the native code leaves through its error exit and the
/// interpreter goes on from this poll.
pub unsafe extern "C" fn poll(t: *mut Thread, fp: usize, func: u32, pc: u32) -> u32 {
    let t = th(t);
    t.fp = fp;
    t.func = func;
    t.pc = pc;
    if safepoint::poll_slow(t) || t.trace_level > 0 {
        t.err = Some(crate::runtime::Error::Interrupt);
        return 1;
    }
    0
}

/// `poll` of code that counts its polls (`Func::warm`). Nonzero: as for
/// `poll`, or 2: the count is up and the frame leaves for the code that
/// took this one's place.
pub unsafe extern "C" fn poll_counted(t: *mut Thread, fp: usize, func: u32, pc: u32) -> u32 {
    let f = code::get(func);
    if f.warm.load(Relaxed) >= super::hot(f) {
        super::tier_two(func, unsafe { th(t).cx.stack.add(fp) }, pc);
        // Not an error, but the way out is that of one.
        th(t).err = Some(Error::Interrupt);
        return 2;
    }
    unsafe { poll(t, fp, func, pc) }
}

/// A call to function `func` with the wrong number of arguments.
pub unsafe extern "C" fn arity_error(t: *mut Thread, func: u32, slot0: u64) {
    th(t).err = Some(Error::wrong_num_args_to(Value(slot0), code::get(func)));
}

/// Errors native code detects inline.
pub const E_OVERFLOW: u32 = 1;
pub const E_VALUES: u32 = 2;

pub unsafe extern "C" fn error(t: *mut Thread, kind: u32, v: u64) {
    let t = th(t);
    t.err = Some(match kind {
        E_OVERFLOW => Error::stack_overflow(),
        E_VALUES => Error::misc(
            None,
            &format!("Wrong number of values returned to continuation (expected {}, got {})", v >> 32, v as u32),
            vec![],
        ),
        _ => Error::misc(None, "unreachable code reached", vec![]),
    });
}

/// The slow path of instruction `*ins` (in a function's code, which
/// never moves) on the frame at address `fp`: what the interpreter does for it. An
/// operation stores its result in the frame and returns 0; a test
/// returns its truth (the jump is the caller's); an error is 2, raised
/// by the caller at the instruction.
pub unsafe extern "C" fn slow(t: *mut Thread, fp: usize, ins: *const I) -> u32 {
    // Each kind runs out of line: inlined together they made this a
    // large function whose prologue every slow path paid.
    let fr = fp as *mut u64;
    let r = match unsafe { super::spec::ins(ins) } {
        I::Op1 { op, d, a } => slow_op1(fr, op, d, a),
        I::Op2 { op, d, a, b } => slow_op2(fr, op, d, a, b),
        I::OpI { op, d, a, imm } => slow_opi(fr, op, d, a, imm),
        I::Add { d, a, b } => slow_arith(fr, false, d, a, b, None),
        I::Sub { d, a, b } => slow_arith(fr, true, d, a, b, None),
        I::AddImm { d, a, imm } => slow_arith(fr, false, d, a, 0, Some(imm)),
        I::SubImm { d, a, imm } => slow_arith(fr, true, d, a, 0, Some(imm)),
        I::Set2 { op, a, b } => slow_set2(fr, op, a, b),
        I::Set3 { op, a, b, c } => slow_set3(fr, op, a, b, c),
        I::SetI { op, a, b, imm } => slow_seti(fr, op, a, b, imm),
        I::Br1 { op, a, .. } => slow_br1(fr, op, a),
        I::Br2 { op, a, b, .. } => slow_br2(fr, op, a, b),
        I::BrLt { a, b, .. } => slow_cmp(fr, true, a, b),
        I::BrNumEq { a, b, .. } => slow_cmp(fr, false, a, b),
        I::BrCmpI { op, a, imm, .. } => slow_cmpi(fr, op, a, imm),
        I::Recv { f, rest, list } => return recv(t, f, rest, list),
        ins => unreachable!("no slow path for {:?}", ins),
    };
    match r {
        Ok(v) => v,
        Err(e) => slow_fail(t, e),
    }
}

#[cold]
#[inline(never)]
fn slow_fail(t: *mut Thread, e: Error) -> u32 {
    th(t).err = Some(e);
    2
}

#[inline(always)]
fn sget(fr: *mut u64, s: S) -> Value {
    Value(unsafe { *fr.add(s as usize) })
}
#[inline(always)]
fn sput(fr: *mut u64, s: S, v: u64) -> u32 {
    unsafe { *fr.add(s as usize) = v };
    0
}

#[inline(never)]
fn slow_op1(fr: *mut u64, op: O1, d: S, a: S) -> runtime::R<u32> {
    ops::op1(op, sget(fr, a)).map(|v| sput(fr, d, v))
}
#[inline(never)]
fn slow_op2(fr: *mut u64, op: O2, d: S, a: S, b: S) -> runtime::R<u32> {
    ops::op2(op, sget(fr, a), sget(fr, b)).map(|v| sput(fr, d, v))
}
#[inline(never)]
fn slow_opi(fr: *mut u64, op: OI, d: S, a: S, imm: i64) -> runtime::R<u32> {
    ops::opi(op, sget(fr, a), imm).map(|v| sput(fr, d, v))
}
#[inline(never)]
fn slow_arith(fr: *mut u64, sub: bool, d: S, a: S, b: S, imm: Option<i64>) -> runtime::R<u32> {
    let (x, y) = (sget(fr, a), imm.map_or_else(|| sget(fr, b), Value::fix));
    if sub { ops::sub(x, y) } else { ops::add(x, y) }.map(|v| sput(fr, d, v.0))
}
#[inline(never)]
fn slow_set2(fr: *mut u64, op: O2Set, a: S, b: S) -> runtime::R<u32> {
    ops::set2(op, sget(fr, a), sget(fr, b)).map(|()| 0)
}
#[inline(never)]
fn slow_set3(fr: *mut u64, op: O3Set, a: S, b: S, c: S) -> runtime::R<u32> {
    ops::set3(op, sget(fr, a), sget(fr, b), sget(fr, c)).map(|()| 0)
}
#[inline(never)]
fn slow_seti(fr: *mut u64, op: OISet, a: S, b: S, imm: i64) -> runtime::R<u32> {
    ops::seti(op, sget(fr, a), imm, sget(fr, b)).map(|()| 0)
}
#[inline(never)]
fn slow_br1(fr: *mut u64, op: B1, a: S) -> runtime::R<u32> {
    ops::br1(op, sget(fr, a)).map(|b| b as u32)
}
#[inline(never)]
fn slow_br2(fr: *mut u64, op: B2, a: S, b: S) -> runtime::R<u32> {
    ops::br2(op, sget(fr, a), sget(fr, b)).map(|b| b as u32)
}
#[inline(never)]
fn slow_cmp(fr: *mut u64, lt: bool, a: S, b: S) -> runtime::R<u32> {
    let (x, y) = (sget(fr, a), sget(fr, b));
    if lt { ops::lt(x, y) } else { ops::num_eq(x, y) }.map(|b| b as u32)
}
#[inline(never)]
fn slow_cmpi(fr: *mut u64, op: CmpI, a: S, imm: i32) -> runtime::R<u32> {
    ops::cmp_imm(op, sget(fr, a), imm).map(|b| b as u32)
}

/// The allocation slow path (the inline bump found the hole full).
pub extern "C" fn alloc(words: u64) -> *mut u64 {
    crate::heap::alloc_words(words as usize)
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

/// Keyword clause binding (after the `nargs >= req` check): 0 bound,
/// 1 raised, 2 the clause does not match (try the alternate).
pub unsafe extern "C" fn bind_kw(t: *mut Thread, fp: usize, nargs: usize, func: u32, kw: u32, packed: u32) -> u32 {
    let t = th(t);
    let f = code::get(func);
    let (req, opt, rest) = ((packed & 0xffff) as usize, ((packed >> 16) & 0x3fff) as usize, packed >> 31 != 0);
    let has_alt = packed >> 30 & 1 != 0;
    let p = t.val(fp);
    match ops::bind_kwargs(t.cx.stack, fp, nargs, req, opt, rest, &f.kwargs[kw as usize], p, has_alt) {
        Ok(true) => 0,
        Ok(false) => 2,
        Err(e) => fail(t, e),
    }
}

fn recv(t: *mut Thread, f: S, rest: S, list: u32) -> u32 {
    let t = th(t);
    let (fp, nret) = (t.fp, t.nret);
    let ds = &code::get(t.func).lists[list as usize];
    let n = ds.len();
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
    let args: &[Value] = unsafe { std::slice::from_raw_parts(t.cx.stack.add(fp + f as usize + 1) as *const Value, n) };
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
    t.cx.dynstack.push(Entry {
        kind: DS_PROMPT,
        escape: escape != 0,
        id,
        fp,
        a: Value(tag),
        b: 0,
        c: ra(func, handler),
    });
}

pub unsafe extern "C" fn unwind(t: *mut Thread) {
    control::unwind_one(th(t));
}

pub unsafe extern "C" fn wind(t: *mut Thread, fp: usize, a: u64, b: u64) {
    let t = th(t);
    let id = t.fresh_id();
    t.cx.dynstack.push(Entry {
        kind: DS_WIND,
        escape: false,
        id,
        fp,
        a: Value(a),
        b,
        c: 0,
    });
}

pub unsafe extern "C" fn push_state(t: *mut Thread, fp: usize, a: u64) -> u32 {
    let t = th(t);
    match crate::runtime::tasks::push_dynamic_state(t, Value(a), fp) {
        Ok(()) => 0,
        Err(e) => fail(t, e),
    }
}

pub unsafe extern "C" fn push_fluid(t: *mut Thread, fp: usize, a: u64, b: u64) -> u32 {
    let t = th(t);
    let fl = Value(a);
    if !o::is_fluid(fl) {
        return fail(t, Error::wrong_type("with-fluids", 1, "fluid", fl));
    }
    let old = Value(o::fluid_raw(fl));
    o::fluid_set(fl, Value(b));
    let id = t.fresh_id();
    t.cx.dynstack.push(Entry {
        kind: DS_FLUID,
        escape: false,
        id,
        fp,
        a: fl,
        b: old.0,
        c: 0,
    });
    0
}

