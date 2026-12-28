//! What a call calls (section 3): the interpreter and native code both ask
//! here, so a new kind of procedure, or a new way for a primitive to end, is
//! one more case in this file.

use super::control::{self, Ctl};
use super::globals::globals;
use super::thread::{NATIVE_TOP, Thread};
use crate::object::{self as o, FALSE, Value};
use crate::runtime::{self, BLOCKS, CONTROL, Error};

/// How far `callee` took a call.
pub enum Callee {
    /// This function is to run on the arguments.
    Function(u32),
    /// It is done: `t.nret` values are where the procedure was.
    Done,
    /// Control went elsewhere: `t.unwind_*` say where.
    Unwind,
    /// It failed with `t.err` (here it would make every answer as large as
    /// an error).
    Raise,
}

/// Take the call of the procedure in the frame at `nfp`, on `nargs`
/// arguments, to the function that runs, or to its end. What is no closure
/// is run here, or replaced in the frame by what it stands for.
///
/// `tail`: the frame replaced its caller's, whose function is `t.func`.
/// Otherwise the header below it names the caller.
#[inline(always)]
pub fn callee(t: &mut Thread, nfp: usize, nargs: &mut usize, tail: bool) -> Callee {
    let p = t.val(nfp);
    if p.is_heap() && o::is_closure(p) { Callee::Function(o::closure_code(p)) } else { other(t, nfp, nargs, tail) }
}

#[inline(always)]
fn other(t: &mut Thread, nfp: usize, nargs: &mut usize, tail: bool) -> Callee {
    loop {
        let p = t.val(nfp);
        if !p.is_heap() {
            return raise(t, Error::not_a_procedure(p));
        }
        let h = o::header(p);
        match h as u16 {
            o::T_CLOSURE => return Callee::Function(o::closure_code(p)),
            o::T_PRIM => {
                if let Some(end) = primitive(t, p, nfp, nargs, tail) {
                    return end;
                }
            }
            o::T_STRUCT if h & o::F_APPLICABLE != 0 => t.set_word(nfp, o::get(p, 1).0),
            o::T_STRUCT if h & o::F_DISPATCH != 0 => {
                let m = runtime::goops::dispatch_target(p, *nargs, &|i| t.val(nfp + 1 + i));
                t.set_word(nfp, m.0);
            }
            o::T_CONT => {
                let Some(apply) = globals().lookup("%continuation-apply") else {
                    return raise(t, Error::unsupported("continuations without the prelude"));
                };
                instead(t, nfp, nargs, apply, &[p]);
            }
            _ => return raise(t, Error::not_a_procedure(p)),
        }
    }
}

#[cold]
fn raise(t: &mut Thread, e: Error) -> Callee {
    t.err = Some(e);
    Callee::Raise
}

/// Call `f` in the frame at `nfp`, on `first` and then the arguments that
/// are there.
fn instead(t: &mut Thread, nfp: usize, nargs: &mut usize, f: Value, first: &[Value]) {
    let n = first.len();
    for i in (1..=*nargs).rev() {
        let w = t.word(nfp + i);
        t.set_word(nfp + i + n, w);
    }
    t.set_word(nfp, f.0);
    for (i, x) in first.iter().enumerate() {
        t.set_word(nfp + 1 + i, x.0);
    }
    *nargs += n;
}

/// Run the primitive `p`; None: the frame holds another call.
#[inline(always)]
fn primitive(t: &mut Thread, p: Value, nfp: usize, nargs: &mut usize, tail: bool) -> Option<Callee> {
    let id = o::prim_id(p);
    let pd = &runtime::registry().prims[id as usize];
    if *nargs < pd.min || *nargs > pd.max {
        return Some(raise(t, Error::wrong_num_args(p)));
    }
    if pd.flags & CONTROL == 0 {
        if let Some(v) = short(t, nfp, id, *nargs) {
            t.set_word(nfp, v);
            t.nret = 1;
            return Some(Callee::Done);
        }
        let r = run(t, pd, p, nfp, *nargs);
        return ended(t, nfp, nargs, p, r);
    }
    // The one that programs call all the time, and that needs no frame.
    if id == control::ids().apply {
        return match control::spread(t, nfp, *nargs) {
            Ok(n) => {
                *nargs = n;
                None
            }
            Err(e) => Some(raise(t, e)),
        };
    }
    if tail {
        t.fp = nfp;
    } else {
        t.fp = nfp - t.word(nfp - 2) as usize;
        t.func = (t.word(nfp - 1) >> 32) as u32;
    }
    let fp = t.fp;
    Some(match control::call(t, id, nfp, *nargs, fp) {
        Ctl::Value(v) => {
            t.set_word(nfp, v.0);
            t.nret = 1;
            Callee::Done
        }
        Ctl::Values(n) => {
            t.nret = n;
            Callee::Done
        }
        Ctl::Redispatch(n) => {
            *nargs = n;
            return None;
        }
        Ctl::Return | Ctl::Goto => Callee::Unwind,
        Ctl::Err(e) => raise(t, e),
    })
}

/// The short form of primitive `id` on the arguments of the frame at
/// `nfp` (see `stencil::fast_table`), when it has one and it decides.
#[inline(always)]
pub fn short(t: &Thread, nfp: usize, id: u16, nargs: usize) -> Option<u64> {
    crate::jit::prim_fast(id, nargs as u16, t.word(nfp + 1), if nargs == 2 { t.word(nfp + 2) } else { 0 })
}

/// Run primitive `p` (row `pd`, not a control primitive) on the `nargs`
/// arguments above `nfp`.
#[inline(always)]
pub fn run(t: &mut Thread, pd: &runtime::PrimDef, p: Value, nfp: usize, nargs: usize) -> runtime::R<Value> {
    // SAFETY: the caller put the arguments there.
    let args: &[Value] = unsafe { std::slice::from_raw_parts(t.cx.stack.add(nfp + 1) as *const Value, nargs) };
    if pd.flags & BLOCKS == 0 {
        return runtime::call_prim(&mut t.ctx, pd, p, args);
    }
    // Publish the frame: the primitive may enter native code
    // (thread::blocking).
    let (fp, func) = (t.fp, t.func);
    t.fp = nfp;
    t.func = NATIVE_TOP;
    t.native_nargs = nargs;
    t.can_native = true;
    let r = runtime::call_prim(&mut t.ctx, pd, p, args);
    t.can_native = false;
    t.fp = fp;
    t.func = func;
    r
}

/// Act on the result of primitive `p`, called with the frame at `nfp`.
/// None: the frame holds another call, of a slow path in Scheme.
#[inline(always)]
pub fn ended(t: &mut Thread, nfp: usize, nargs: &mut usize, p: Value, r: runtime::R<Value>) -> Option<Callee> {
    match r {
        Ok(v) => {
            t.set_word(nfp, v.0);
            t.nret = 1;
            if t.ctx.drain != FALSE {
                // Hand buffered output to Scheme, which returns `v`.
                let port = std::mem::replace(&mut t.ctx.drain, FALSE);
                if let Some((f, args)) = runtime::ports::drain(port, v) {
                    *nargs = 0;
                    instead(t, nfp, nargs, f, &args);
                    return None;
                }
            }
            Some(Callee::Done)
        }
        Err(Error::Redirect(f, about)) => {
            if nfp + *nargs + 66 > t.cx.stack_words {
                return Some(raise(t, Error::stack_overflow()));
            }
            instead(t, nfp, nargs, f, &[p, about]);
            None
        }
        Err(e) => {
            t.prim_frame = nfp;
            t.prim_nargs = *nargs;
            Some(raise(t, e))
        }
    }
}
