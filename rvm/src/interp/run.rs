//! The dispatch loop.

use super::control::{self, Ctl};
use super::globals::{CompileEnv, globals};
use super::ops;
use super::safepoint;
use super::thread::*;
use crate::backend;
use crate::code::bytecode::*;
use crate::code::{self, Func};
use crate::ir::cps::Program;
use crate::object::{self as o, FALSE, NIL, UNDEFINED, Value};
use crate::passes::Options;
use crate::runtime::{self, CONTROL, Error};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

/// `load_program`, also adding the compiled unit to a code-cache writer.
pub fn load_program_into(
    prog: Program,
    opts: Options,
    mut cache: Option<&mut code::cache::Writer>,
) -> Result<Value, String> {
    crate::ir::sexp::Sexp::new_literal_unit();
    if cache.is_some() {
        code::cache::start_recording();
    }
    let r = load_program_inner(prog, opts, &mut cache);
    if cache.is_some() {
        code::cache::stop_recording();
    }
    r
}

fn load_program_inner(
    prog: Program,
    opts: Options,
    cache: &mut Option<&mut code::cache::Writer>,
) -> Result<Value, String> {
    let mut prog = prog;
    let t0 = std::time::Instant::now();
    let eff = crate::passes::effects::analyze(&prog);
    crate::passes::run_passes(&mut prog, &crate::passes::default_passes(), opts);
    if std::env::var_os("RVM_TIME").is_some() {
        eprintln!("[time] passes {:?}", t0.elapsed());
    }
    let prog = Arc::new(prog);
    let nfuns = prog
        .conts
        .iter()
        .filter(|c| matches!(c, crate::ir::cps::Cont::Kfun { .. }))
        .count();
    let base = code::table().reserve(nfuns);
    let mut env = CompileEnv::default();
    let (mut funcs, entry) = backend::compile_program(&prog, base, &mut env, opts)?;
    // Function ids follow the order of `kfun` labels (backend::compile_program).
    let fid: rustc_hash::FxHashMap<u32, u32> = funcs
        .iter()
        .filter_map(|f| f.cps.as_ref().map(|(_, l)| (*l, f.id)))
        .collect();
    for f in funcs.iter_mut() {
        let Some((_, l)) = f.cps.as_ref() else { continue };
        if let Some(s) = eff.get(l) {
            use crate::backend::Env;
            f.eff = code::EffInfo {
                local: s.local,
                callees: s.callees.iter().filter_map(|c| fid.get(c).copied()).collect(),
                tops: s.tops.iter().map(|(k, n)| (env.cache_cell(k), n.clone())).collect(),
            };
        } else {
            f.eff.local = crate::passes::effects::UNKNOWN;
        }
    }
    if let Some(w) = cache.as_mut() {
        let rec = code::cache::stop_recording();
        if !w.unit(&funcs, entry, &rec) {
            w.ok = false;
        }
    }
    let ids: Vec<u32> = funcs.iter().map(|f| f.id).collect();
    for f in funcs {
        code::table().install(f);
    }
    // (Printing a constant procedure reads its installed code.)
    for id in ids.into_iter().filter(|_| opts.dump) {
        backend::dump(code::get(id));
    }
    Ok(o::immortal_closure(entry))
}

/// Call `proc` with `args` from the host; returns its values.
pub fn call_closure(t: &mut Thread, proc_: Value, args: &[Value]) -> Result<Vec<Value>, Error> {
    let fp = 2;
    t.set_word(0, 0);
    t.set_word(1, 0);
    t.set_word(fp, proc_.0);
    for (i, a) in args.iter().enumerate() {
        t.set_word(fp + 1 + i, a.0);
    }
    let rfp = match run(t, fp, args.len(), Start::Dispatch)? {
        Exit::Ret(rfp) => rfp,
        Exit::Unwind => return Err(Error::misc(None, "control transfer below the host boundary", vec![])),
    };
    Ok((0..t.nret).map(|i| t.val(rfp + i)).collect())
}

/// Call `proc` from native code that a blocking primitive called (a C
/// callback). The primitive's frame is published (`t.fp`, NATIVE_TOP);
/// the new frames go above its arguments and link to it, so a stack walk
/// passes through.
pub fn call_from_native(t: &mut Thread, proc_: Value, args: &[Value]) -> Result<Value, Error> {
    assert!(t.func == super::thread::NATIVE_TOP, "a C callback outside a foreign call");
    let (sfp, sn) = (t.fp, t.native_nargs);
    let fp = sfp + 1 + sn + 2;
    if fp + args.len() + 64 > t.cx.limit {
        return Err(Error::stack_overflow());
    }
    t.set_word(fp - 2, (fp - sfp) as u64);
    t.set_word(fp - 1, ra(super::thread::NATIVE_TOP, sn as u32));
    t.set_word(fp, proc_.0);
    for (i, a) in args.iter().enumerate() {
        t.set_word(fp + 1 + i, a.0);
    }
    t.can_native = false;
    t.callbacks += 1;
    let r = run(t, fp, args.len(), Start::Dispatch);
    t.callbacks -= 1;
    t.fp = sfp;
    t.func = super::thread::NATIVE_TOP;
    t.native_nargs = sn;
    t.can_native = true;
    match r? {
        Exit::Ret(rfp) => Ok(if t.nret > 0 { t.val(rfp) } else { crate::object::UNSPECIFIED }),
        Exit::Unwind => Err(Error::misc(None, "control transfer out of a C callback", vec![])),
    }
}

/// How an interpreter activation ends.
pub enum Exit {
    /// The entry frame returned `t.nret` values at this frame pointer.
    Ret(usize),
    /// A control transfer (`t.unwind_kind`) targets a frame below this
    /// activation's entry frame: the caller must pass it down.
    Unwind,
}

/// How an interpreter activation starts.
#[derive(Clone, Copy)]
pub enum Start {
    /// Dispatch the procedure in the entry frame's slot 0.
    Dispatch,
    /// Enter this function at pc 0 (a known call: slot 0 may not hold it).
    Func(u32),
    /// Return the `t.nret` values at `t.fp` to the frame below (a fiber
    /// resumes where it suspended).
    Resume,
    /// Go on in the frame at `t.fp`, function `t.func`, at `t.pc` (the
    /// other engine stopped there).
    Goto,
}

/// How one engine stops.
enum Step {
    Exit(Exit),
    /// The other engine goes on (`Start::Goto`).
    Switch,
}

/// Run until the frame at `fp0` returns to its caller (the host or native
/// code). The procedure is at `stack[fp0]` with `nargs0` arguments after
/// it; the frame header at `fp0-2`, `fp0-1` is already written. Returns the
/// frame pointer where the values are (`t.nret` of them).
///
/// There are two engines, as in Guile: the regular one, and the debug
/// engine, which calls the VM hooks and never enters native code. A
/// thread is in the debug engine while its trace level is positive or
/// a hook runs; an engine notices at a safepoint poll that the other
/// one is due, and hands over there.
pub fn run(t: &mut Thread, fp0: usize, nargs0: usize, start: Start) -> Result<Exit, Error> {
    let (mut nargs, mut start) = (nargs0, start);
    loop {
        let step = if t.trace_level > 0 || !t.hook_runs.is_empty() {
            engine::<true>(t, fp0, nargs, start)?
        } else {
            engine::<false>(t, fp0, nargs, start)?
        };
        match step {
            Step::Exit(e) => return Ok(e),
            Step::Switch => {
                start = Start::Goto;
                nargs = t.sw_nargs;
            }
        }
    }
}

#[inline(always)]
fn ra_func(ra: u64) -> u32 {
    (ra >> 32) as u32
}

/// Place a call to the Scheme procedure `throw` in a new frame at
/// `callee`, `delta` words above its caller's frame, which `ra`
/// describes. Returns `callee`, with the call set up.
fn place_raise(t: &mut Thread, callee: usize, delta: usize, ra: u64, e: &Error) -> Result<usize, Error> {
    // As Guile's scm_error: (throw key subr message args rest).
    let (name, args) = match e {
        Error::Raise(v) => ("raise-exception", vec![*v]),
        _ => {
            let (key, rest) = e.to_key_args();
            let mut args = vec![key];
            args.extend(o::list_to_vec(rest).unwrap_or_default());
            ("throw", args)
        }
    };
    let proc_ = match globals().lookup(name) {
        Some(r) if o::is_procedure(r) => r,
        _ => return Err(e.clone()),
    };
    if callee + 64 > t.cx.stack_words {
        return Err(e.clone());
    }
    t.set_word(callee - 2, delta as u64);
    t.set_word(callee - 1, ra);
    t.set_word(callee, proc_.0);
    for (i, a) in args.iter().enumerate() {
        t.set_word(callee + 1 + i, a.0);
    }
    t.nargs_raise = args.len();
    Ok(callee)
}

/// Raise `e` above the frame at `fp`, which raised at `pc` (or
/// `RA_PC_MASK`: frame has no live slots).
pub fn setup_raise(t: &mut Thread, fp: usize, func: u32, pc: u64, e: &Error) -> Result<usize, Error> {
    let delta = code::get(func).frame_len as usize + 2;
    place_raise(t, fp + delta, delta, ra(func, pc as u32) | RA_RAISE, e)
}

/// Raise `e` above the frame of the primitive that failed: the primitive
/// at `p` and its `nargs` arguments, which stay on the stack as a frame
/// (as `call_from_native` lays one out).
fn setup_prim_raise(t: &mut Thread, p: usize, nargs: usize, e: &Error) -> Result<usize, Error> {
    let delta = 1 + nargs + 2;
    place_raise(t, p + delta, delta, ra(super::thread::NATIVE_TOP, nargs as u32) | RA_RAISE, e)
}

/// One engine of `run`. DEBUG: call the VM hooks, stay out of native code.
fn engine<const DEBUG: bool>(t: &mut Thread, fp0: usize, nargs0: usize, start: Start) -> Result<Step, Error> {
    let reg = runtime::registry();
    let fslots = code::slots();
    let st: *mut u64 = t.cx.stack;
    let mut limit = t.cx.limit;
    let jit_on = crate::jit::enabled();
    let threshold = crate::jit::threshold();
    let mut fp: usize = fp0;
    let mut nargs: usize = nargs0;
    let mut nret: usize = 0;
    let mut func: u32 = u32::MAX;
    let mut fun: &'static Func = code::placeholder();
    let mut pc: usize = 0;
    let mut code: &'static [I] = &[];
    let mut nfp: usize;

    macro_rules! raw {
        ($s:expr) => {
            unsafe { *st.add(fp + $s as usize) }
        };
    }
    macro_rules! setraw {
        ($s:expr, $v:expr) => {{
            let v: u64 = $v;
            unsafe { *st.add(fp + $s as usize) = v };
        }};
    }
    macro_rules! get {
        ($s:expr) => {
            Value(raw!($s))
        };
    }
    macro_rules! set {
        ($s:expr, $v:expr) => {{
            let v: Value = $v;
            setraw!($s, v.0);
        }};
    }
    macro_rules! w {
        ($i:expr) => {
            unsafe { *st.add($i) }
        };
    }
    macro_rules! setw {
        ($i:expr, $v:expr) => {{
            let v: u64 = $v;
            unsafe { *st.add($i) = v };
        }};
    }

    // The loop body yields an error to raise and the pc the frame raised
    // at; the outer loop turns it into a call to `raise-exception`.
    let mut err_pc: u64;
    nfp = fp;
    let mut tail = true;
    // The initial procedure is dispatched like a tail call into fp0.
    let mut resume = matches!(start, Start::Resume);
    let mut pending_dispatch = matches!(start, Start::Dispatch | Start::Func(_));
    // A known callee (CallK-like) for the next dispatch, or u32::MAX.
    let mut pending_known: u32 = match start {
        Start::Dispatch | Start::Resume | Start::Goto => u32::MAX,
        Start::Func(f) => f,
    };
    if let Start::Goto = start {
        fp = t.fp;
        nret = t.nret;
        func = t.func;
        fun = code::get_in(fslots, func);
        code = &fun.code;
        pc = t.pc as usize;
    }
    // The debug engine: the events (HOOK_* bits) the hook runner is
    // called for, the instruction (frame pointer, pc) that has had its
    // hooks (the runner has just returned to it), and an abort to
    // announce.
    const NOWHERE: (usize, usize) = (0, usize::MAX);
    let kernel_end = code::KERNEL_END.load(Relaxed);
    let mut hook_ev: u8 = 0;
    let mut hooked = NOWHERE;
    let mut abort_ev: u8 = 0;
    // Hand over to the other engine at the instruction at `$at`.
    macro_rules! switch_at {
        ($at:expr) => {{
            t.fp = fp;
            t.func = func;
            t.pc = $at as u32;
            t.nret = nret;
            t.sw_nargs = nargs;
            return Ok(Step::Switch);
        }};
    }
    loop {
        let e: Error = 'run: loop {
            // Return from the frame at `fp` with `nret` values at fp.
            macro_rules! ret_from {
                () => {{
                    let delta = w!(fp - 2) as usize;
                    let ra_ = w!(fp - 1);
                    if delta == 0 || fp == fp0 {
                        t.nret = nret;
                        return Ok(Step::Exit(Exit::Ret(fp)));
                    }
                    let rv = if nret > 0 { Value(w!(fp)) } else { crate::object::UNSPECIFIED };
                    fp -= delta;
                    func = ra_func(ra_);
                    if DEBUG && ra_ & RA_HOOKED != 0 {
                        // The hook runner returned.
                        t.end_hook_runs(fp);
                        hooked = (fp, (ra_ & RA_PC_MASK) as usize);
                    }
                    if DEBUG && func == super::thread::RETURN_TOP {
                        // A return hook ran: the frame goes on returning.
                        t.fp = fp;
                        t.nret = (ra_ & RA_PC_MASK) as usize;
                        hooked = NOWHERE;
                        resume = true;
                        continue 'run;
                    }
                    if ra_ & (RA_GENERIC | RA_RAISE) == RA_GENERIC {
                        // Asyncs ran at a safepoint poll: take the poll again.
                        fun = code::get_in(fslots, func);
                        code = &fun.code;
                        pc = (ra_ & RA_PC_MASK) as usize;
                    } else if ra_ & RA_GENERIC != 0 {
                        // A primitive generic completed an instruction.
                        fun = code::get_in(fslots, func);
                        code = &fun.code;
                        let at = (ra_ & RA_PC_MASK) as usize;
                        pc = crate::runtime::goops::op_generic_resume(&code[at], at, rv, &mut |d, v| {
                            unsafe { *st.add(fp + d as usize) = v.0 }
                        });
                    } else {
                        if ra_ & RA_RAISE != 0 {
                            // The frame raises again where it raised.
                            if func == super::thread::NATIVE_TOP {
                                t.prim_frame = fp;
                                t.prim_nargs = (ra_ & RA_PC_MASK) as usize;
                                func = ra_func(w!(fp - 1));
                            }
                            err_pc = ra_ & RA_PC_MASK;
                            break 'run Error::misc(None, "non-continuable exception handler returned", vec![]);
                        }
                        fun = code::get_in(fslots, func);
                        code = &fun.code;
                        pc = (ra_ & RA_PC_MASK) as usize;
                    }
                }};
            }
            // Act on a control transfer (abort or reinstatement) described
            // by `t.unwind_*`.
            macro_rules! unwind {
                () => {{
                    if t.unwind_kind >= UNWIND_SUSPEND || t.unwind_base + 2 < fp0 {
                        return Ok(Step::Exit(Exit::Unwind));
                    }
                    fp = t.fp;
                    nret = t.nret;
                    // A hook that leaves non-locally ends its run (Guile
                    // leaves the trace level at 0 then: tracing stops
                    // without a word).
                    t.end_hook_runs(fp);
                    if DEBUG && t.unwind_kind != UNWIND_RETURN && t.trace_level > 0 {
                        abort_ev = t.hooks & HOOK_ABORT;
                    }
                    if t.cx.overflow_limit != 0 {
                        super::thread::leave_overflow(t, fp);
                    }
                    limit = t.cx.limit;
                    if t.unwind_kind == UNWIND_RETURN {
                        ret_from!();
                    } else {
                        func = t.func;
                        fun = code::get_in(fslots, func);
                        code = &fun.code;
                        pc = t.pc as usize;
                    }
                    pending_dispatch = false;
                    continue 'run;
                }};
            }
            // Native code ran the frame at `$xfp` and stopped with `$st`.
            macro_rules! native_done {
                ($xfp:expr, $st:expr) => {{
                    let xfp: usize = $xfp;
                    match $st {
                        crate::jit::RETURN => {
                            fp = xfp;
                            nret = t.nret;
                            ret_from!();
                            pending_dispatch = false;
                            continue 'run;
                        }
                        crate::jit::TAILCALL => {
                            nfp = xfp;
                            fp = xfp;
                            func = t.func;
                            nargs = t.nargs;
                            pending_known = t.tail_func;
                            tail = true;
                            pending_dispatch = true;
                            continue 'run;
                        }
                        crate::jit::UNWIND => unwind!(),
                        crate::jit::ERROR => {
                            fp = t.fp;
                            func = t.func;
                            err_pc = t.pc as u64;
                            break 'run t.err.take().unwrap();
                        }
                        _ => return Err(t.err.take().unwrap()),
                    }
                }};
            }
            // --- call dispatch -------------------------------------------
            // Dispatch the procedure at stack[nfp] with `nargs` arguments.
            // `tail`: the callee frame replaces the frame at `fp`.
            if resume {
                resume = false;
                pending_dispatch = false;
                fp = t.fp;
                nret = t.nret;
                ret_from!();
                continue 'run;
            }
            if pending_dispatch {
                loop {
                    // A failed tail call has overwritten its frame's slots.
                    let dpc = if tail { RA_PC_MASK } else { (pc as u64).wrapping_sub(1) };
                    let known = std::mem::replace(&mut pending_known, u32::MAX);
                    let p = Value(w!(nfp));
                    if known == u32::MAX && !p.is_heap() {
                        err_pc = dpc;
                        break 'run Error::not_a_procedure(p);
                    }
                    let h = if known == u32::MAX { o::header(p) } else { o::T_CLOSURE as u64 };
                    match h as u16 {
                        o::T_CLOSURE => {
                            func = if known == u32::MAX { o::closure_code(p) } else { known };
                            fun = code::get_in(fslots, func);
                            fp = nfp;
                            if fp + fun.frame_len as usize > limit {
                                err_pc = RA_PC_MASK;
                                break 'run Error::stack_overflow();
                            }
                            let n = fun.native.load(std::sync::atomic::Ordering::Acquire);
                            if !DEBUG && !n.is_null() {
                                let st = crate::jit::enter(n, t, fp, nargs, 0);
                                native_done!(fp, st);
                            }
                            code = &fun.code;
                            pc = 0;
                            break;
                        }
                        o::T_PRIM => {
                            let id = o::prim_id(p);
                            let pd = &reg.prims[id as usize];
                            if nargs < pd.min || nargs > pd.max {
                                err_pc = dpc;
                                break 'run Error::wrong_num_args(p);
                            }
                            #[cfg(feature = "check")]
                            if pd.flags & CONTROL != 0 {
                                fun.observed.fetch_or(crate::passes::effects::CAPTURE, Relaxed);
                            }
                            if pd.flags & CONTROL != 0 {
                                t.fp = fp;
                                t.func = func;
                                match control::call(t, id, nfp, nargs, fp) {
                                    Ctl::Value(v) => {
                                        setw!(nfp, v.0);
                                        nret = 1;
                                    }
                                    Ctl::Values(n) => nret = n,
                                    Ctl::Redispatch(n) => {
                                        nargs = n;
                                        continue;
                                    }
                                    Ctl::Return | Ctl::Goto => unwind!(),
                                    Ctl::Err(e) => {
                                        err_pc = dpc;
                                        break 'run e;
                                    }
                                }
                            } else {
                                let args: &[Value] = unsafe {
                                    std::slice::from_raw_parts(st.add(nfp + 1) as *const Value, nargs)
                                };
                                let (sfp, sfunc) = (t.fp, t.func);
                                if pd.flags & crate::runtime::BLOCKS != 0 {
                                    // Publish the frame: the primitive may
                                    // enter native code (thread::blocking).
                                    t.fp = nfp;
                                    t.func = super::thread::NATIVE_TOP;
                                    t.native_nargs = nargs;
                                    t.can_native = true;
                                }
                                #[cfg(feature = "check")]
                                fun.observed.fetch_or(crate::passes::effects::prim_effects(pd.flags), Relaxed);
                                let r = runtime::call_prim(&mut t.ctx, pd, p, args);
                    t.can_native = false;
                                t.fp = sfp;
                                t.func = sfunc;
                                match r {
                                    Ok(v) => {
                                        if t.ctx.drain != FALSE {
                                            // Hand buffered output to Scheme,
                                            // which returns `v`.
                                            let port = std::mem::replace(&mut t.ctx.drain, FALSE);
                                            match crate::runtime::ports::drain_proc() {
                                                Some(d) => {
                                                    setw!(nfp, d.0);
                                                    setw!(nfp + 1, port.0);
                                                    setw!(nfp + 2, v.0);
                                                    nargs = 2;
                                                    continue;
                                                }
                                                None => {}
                                            }
                                        }
                                        setw!(nfp, v.0);
                                        nret = 1;
                                    }
                                    Err(Error::Redirect(f, about)) => {
                                        if nfp + nargs + 66 > t.cx.stack_words {
                                            err_pc = dpc;
                                            break 'run Error::stack_overflow();
                                        }
                                        for i in (1..=nargs).rev() {
                                            let w = unsafe { *st.add(nfp + i) };
                                            setw!(nfp + i + 2, w);
                                        }
                                        setw!(nfp + 2, about.0);
                                        setw!(nfp + 1, p.0);
                                        setw!(nfp, f.0);
                                        nargs += 2;
                                        continue;
                                    }
                                    Err(e) => {
                                        t.prim_frame = nfp;
                                        t.prim_nargs = nargs;
                                        err_pc = dpc;
                                        break 'run e;
                                    }
                                }
                            }
                            if tail {
                                // Values are at fp: return from this frame.
                                ret_from!();
                            }
                            break;
                        }
                        o::T_STRUCT if h & o::F_APPLICABLE != 0 => {
                            setw!(nfp, o::get(p, 1).0);
                            continue;
                        }
                        o::T_STRUCT if h & o::F_DISPATCH != 0 => {
                            let m = crate::runtime::goops::dispatch_target(p, nargs, &|i| Value(w!(nfp + 1 + i)));
                            setw!(nfp, m.0);
                            continue;
                        }
                        o::T_CONT => {
                            let apply = match globals().lookup("%continuation-apply") {
                                Some(a) => a,
                                None => {
                                    err_pc = dpc;
                                    break 'run Error::unsupported("continuations without the prelude");
                                }
                            };
                            for i in (1..=nargs).rev() {
                                setw!(nfp + i + 1, w!(nfp + i));
                            }
                            setw!(nfp + 1, p.0);
                            setw!(nfp, apply.0);
                            nargs += 1;
                            continue;
                        }
                        _ => {
                            err_pc = dpc;
                            break 'run Error::not_a_procedure(p);
                        }
                    }
                }
            }

            // --- instruction loop ----------------------------------------
            loop {
                let ins: &I = unsafe { code.get_unchecked(pc) };
                if DEBUG {
                    // Hooks run before the instruction, once: apply at a
                    // function's entry poll, next and abort at the first
                    // instruction of a label (where the stack map is
                    // exact), unless it takes the values of a call or
                    // the arguments.
                    if hooked != (fp, pc) {
                        hooked = NOWHERE;
                    }
                    if t.trace_level > 0 && hooked == NOWHERE && func >= kernel_end {
                        let mut ev = 0;
                        if let I::Enter = ins {
                            ev = t.hooks & HOOK_APPLY;
                        }
                        if (t.hooks & HOOK_NEXT) | abort_ev != 0
                            && !matches!(ins, I::Arity { .. } | I::ArityKw { .. } | I::Recv { .. } | I::Recv1 { .. })
                            && (matches!(ins, I::Enter) || fun.maps.at_label(pc as u32).is_some())
                        {
                            ev |= (t.hooks & HOOK_NEXT) | std::mem::take(&mut abort_ev);
                        }
                        if ev != 0 {
                            hook_ev = ev;
                            err_pc = pc as u64;
                            break 'run Error::Interrupt;
                        }
                    }
                }
                pc += 1;
                macro_rules! fail {
                    ($e:expr) => {{
                        err_pc = pc as u64 - 1;
                        break 'run $e;
                    }};
                }
                macro_rules! tryv {
                    ($e:expr) => {
                        match $e {
                            Ok(v) => v,
                            Err(e) => fail!(e),
                        }
                    };
                }
                macro_rules! do_return {
                    () => {{
                        if DEBUG && t.trace_level > 0 && t.hooks & HOOK_RETURN != 0 && func >= kernel_end {
                            hook_ev = HOOK_RETURN;
                            err_pc = pc as u64 - 1;
                            break 'run Error::Interrupt;
                        }
                        ret_from!();
                    }};
                }
                match *ins {
                    I::Mov(d, s) => setraw!(d, raw!(s)),
                    I::Const(d, v) => set!(d, v),
                    I::Raw(d, v) => setraw!(d, v),
                    I::Code(d, v) => setraw!(d, v as u64),
                    I::Jmp(tg) => pc = tg as usize,
                    I::Loop(tg) => {
                        let loop_pc = pc - 1;
                        pc = tg as usize;
                        if bump(&fun.counter) == threshold && jit_on {
                            crate::jit::tier_up(func, unsafe { st.add(fp) }, loop_pc as u32);
                        }
                        if t.poll.load(Relaxed) != 0 {
                            t.fp = fp;
                            t.func = func;
                            t.pc = loop_pc as u32;
                            if safepoint::poll_slow(t) || (!DEBUG && t.trace_level > 0) {
                                err_pc = loop_pc as u64;
                                break 'run Error::Interrupt;
                            }
                            if DEBUG && t.trace_level == 0 && t.hook_runs.is_empty() {
                                switch_at!(loop_pc);
                            }
                        }
                        // On-stack replacement at the loop head.
                        let n = fun.native.load(std::sync::atomic::Ordering::Acquire);
                        if !DEBUG && !n.is_null() {
                            t.nret = nret;
                            let st = crate::jit::enter(n, t, fp, nargs, tg);
                            native_done!(fp, st);
                        }
                    }
                    I::Decode => {
                        fun = code::full(func);
                        code = &fun.code;
                        pc -= 1;
                        if fp + fun.frame_len as usize > limit {
                            err_pc = RA_PC_MASK;
                            break 'run Error::stack_overflow();
                        }
                        continue;
                    }
                    I::Enter => {
                        if bump(&fun.counter) == threshold && jit_on {
                            crate::jit::tier_up(func, unsafe { st.add(fp) }, pc as u32 - 1);
                        }
                        #[cfg(feature = "check")]
                        {
                            t.max_sp = t.max_sp.max(fp);
                            t.fresh.retain(|x| x.0 < fp);
                        }
                        if t.poll.load(Relaxed) != 0 {
                            t.fp = fp;
                            t.func = func;
                            t.pc = (pc - 1) as u32;
                            if safepoint::poll_slow(t) || (!DEBUG && t.trace_level > 0) {
                                err_pc = pc as u64 - 1;
                                break 'run Error::Interrupt;
                            }
                            if DEBUG && t.trace_level == 0 && t.hook_runs.is_empty() {
                                switch_at!(pc - 1);
                            }
                        }
                    }
                    I::BrFalse { neg, a, t: tg } => {
                        if ((get!(a).0 | o::FALSE_MASK) == (FALSE.0 | o::FALSE_MASK)) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrEq { neg, a, b, t: tg } => {
                        if o::eq(Value(raw!(a)), Value(raw!(b))) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::Br1 { op, neg, a, t: tg } => {
                        if tryv!(ops::br1(op, get!(a))) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::Br2 { op, neg, a, b, t: tg } => {
                        if tryv!(ops::br2(op, get!(a), get!(b))) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrLt { neg, a, b, t: tg } => {
                        let (x, y) = (get!(a), get!(b));
                        let c = if x.is_fix() && y.is_fix() {
                            (x.0 as i64) < (y.0 as i64)
                        } else {
                            tryv!(ops::lt(x, y))
                        };
                        if c != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrNumEq { neg, a, b, t: tg } => {
                        let (x, y) = (get!(a), get!(b));
                        let c = if x.is_fix() && y.is_fix() {
                            x == y
                        } else {
                            tryv!(ops::num_eq(x, y))
                        };
                        if c != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrConst { neg, a, t: tg, c } => {
                        if (get!(a) == c) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrCode { neg, a, t: tg, code } => {
                        let v = get!(a);
                        if (o::is_closure(v) && o::closure_code(v) == code) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrImm { op, neg, a, t: tg, imm } => {
                        if ops::br_imm(op, raw!(a), imm) != neg {
                            pc = tg as usize;
                        }
                    }
                    I::BrCmpI { op, neg, a, t: tg, imm } => {
                        let x = get!(a);
                        let c = if x.is_fix() {
                            let (x, y) = (x.fix_val(), imm as i64);
                            match op {
                                CmpI::Lt => x < y,
                                CmpI::Gt => x > y,
                                CmpI::Le => x <= y,
                                CmpI::Ge => x >= y,
                                CmpI::Eq => x == y,
                            }
                        } else {
                            tryv!(ops::cmp_imm(op, x, imm))
                        };
                        if c != neg {
                            pc = tg as usize;
                        }
                    }
                    I::Switch { a, table } => {
                        let i = raw!(a) as usize;
                        let tab = &fun.tables[table as usize];
                        pc = tab[i.min(tab.len() - 1)] as usize;
                    }
                    I::ArityKw { req, opt, rest, alt, kw } => {
                        if nargs < req as usize {
                            if alt == NO_ALT {
                                let p = get!(0);
                                err_pc = RA_PC_MASK;
                                break 'run Error::wrong_num_args_to(p, fun);
                            }
                            pc = alt as usize;
                            continue;
                        }
                        let spec = &fun.kwargs[kw as usize];
                        match ops::bind_kwargs(
                            st, fp, nargs, req as usize, opt as usize, rest, spec, get!(0), alt != NO_ALT,
                        ) {
                            Ok(true) => {}
                            Ok(false) => {
                                pc = alt as usize;
                                continue;
                            }
                            Err(e) => {
                                err_pc = RA_PC_MASK;
                                break 'run e;
                            }
                        }
                    }
                    I::Arity { req, opt, rest, alt } => {
                        let (req, opt) = (req as usize, opt as usize);
                        let ok = nargs >= req && (rest || nargs <= req + opt);
                        if !ok {
                            if alt == NO_ALT {
                                let p = get!(0);
                                err_pc = RA_PC_MASK;
                                break 'run Error::wrong_num_args_to(p, fun);
                            }
                            pc = alt as usize;
                            continue;
                        }
                        for i in nargs..req + opt {
                            set!(1 + i, UNDEFINED);
                        }
                        if rest {
                            let mut l = NIL;
                            let start = req + opt;
                            if nargs > start {
                                for i in (start..nargs).rev() {
                                    l = o::cons(get!(1 + i), l);
                                }
                            }
                            set!(1 + start, l);
                        }
                    }
                    I::Call { f, nargs: n } => {
                        nfp = fp + f as usize;
                        setw!(nfp - 2, f as u64);
                        setw!(nfp - 1, ra(func, pc as u32));
                        nargs = n as usize;
                        tail = false;
                        pending_dispatch = true;
                        continue 'run;
                    }
                    I::CallK { f, nargs: n, func: target } => {
                        nfp = fp + f as usize;
                        setw!(nfp - 2, f as u64);
                        setw!(nfp - 1, ra(func, pc as u32));
                        nargs = n as usize;
                        func = target;
                        fun = code::get_in(fslots, func);
                        fp = nfp;
                        if fp + fun.frame_len as usize > limit {
                            err_pc = RA_PC_MASK;
                            break 'run Error::stack_overflow();
                        }
                        let nat = fun.native.load(std::sync::atomic::Ordering::Acquire);
                        if !DEBUG && !nat.is_null() {
                            let st = crate::jit::enter(nat, t, fp, nargs, 0);
                            native_done!(fp, st);
                        }
                        code = &fun.code;
                        pc = 0;
                    }
                    I::TailCall { f, nargs: n } => {
                        let src = fp + f as usize;
                        let n = n as usize;
                        unsafe { std::ptr::copy(st.add(src), st.add(fp), n + 1) };
                        nfp = fp;
                        nargs = n;
                        tail = true;
                        pending_dispatch = true;
                        continue 'run;
                    }
                    I::TailCallK { f, nargs: n, func: target } => {
                        let src = fp + f as usize;
                        let n = n as usize;
                        unsafe { std::ptr::copy(st.add(src), st.add(fp), n + 1) };
                        nargs = n;
                        func = target;
                        fun = code::get_in(fslots, func);
                        if fp + fun.frame_len as usize > limit {
                            err_pc = RA_PC_MASK;
                            break 'run Error::stack_overflow();
                        }
                        let nat = fun.native.load(std::sync::atomic::Ordering::Acquire);
                        if !DEBUG && !nat.is_null() {
                            let st = crate::jit::enter(nat, t, fp, nargs, 0);
                            native_done!(fp, st);
                        }
                        code = &fun.code;
                        pc = 0;
                    }
                    I::Recv1 { f, d } => {
                        if nret != 1 {
                            fail!(Error::misc(
                                None,
                                &format!("Wrong number of values returned to continuation (expected 1, got {})", nret),
                                vec![]
                            ));
                        }
                        setraw!(d, raw!(f));
                    }
                    I::Recv { f, rest, list } => {
                        let ds = &fun.lists[list as usize];
                        let n = ds.len();
                        if nret < n || (rest == NO_REST && nret != n) {
                            fail!(Error::misc(
                                None,
                                &format!(
                                    "Wrong number of values returned to continuation (expected {}, got {})",
                                    n, nret
                                ),
                                vec![]
                            ));
                        }
                        let base = fp + f as usize;
                        let mut l = NIL;
                        if rest < DROP_REST {
                            for i in (n..nret).rev() {
                                l = o::cons(Value(w!(base + i)), l);
                            }
                        }
                        for (i, &d) in ds.iter().enumerate() {
                            setraw!(d, w!(base + i));
                        }
                        if rest < DROP_REST {
                            set!(rest, l);
                        }
                    }
                    I::Ret1(s) => {
                        setw!(fp, raw!(s));
                        nret = 1;
                        do_return!();
                    }
                    I::Ret { list } => {
                        let ss = &fun.lists[list as usize];
                        // Sources may overlap destinations: go through a buffer.
                        let mut buf = [0u64; 16];
                        if ss.len() <= 16 {
                            for (i, &s) in ss.iter().enumerate() {
                                buf[i] = raw!(s);
                            }
                            for i in 0..ss.len() {
                                setw!(fp + i, buf[i]);
                            }
                        } else {
                            let v: Vec<u64> = ss.iter().map(|&s| raw!(s)).collect();
                            for (i, x) in v.into_iter().enumerate() {
                                setw!(fp + i, x);
                            }
                        }
                        nret = ss.len();
                        do_return!();
                    }

                    I::Add { d, a, b } => {
                        let (x, y) = (get!(a), get!(b));
                        if x.is_fix() && y.is_fix() {
                            if let Some(r) = (x.0 as i64).checked_add((y.0 as i64) - 1) {
                                setraw!(d, r as u64);
                                continue;
                            }
                        }
                        set!(d, tryv!(ops::add(x, y)));
                    }
                    I::Sub { d, a, b } => {
                        let (x, y) = (get!(a), get!(b));
                        if x.is_fix() && y.is_fix() {
                            if let Some(r) = (x.0 as i64).checked_sub((y.0 as i64) - 1) {
                                setraw!(d, r as u64);
                                continue;
                            }
                        }
                        set!(d, tryv!(ops::sub(x, y)));
                    }
                    I::AddImm { d, a, imm } => {
                        let x = get!(a);
                        if x.is_fix() {
                            if let Some(r) = (x.0 as i64).checked_add(imm << 2) {
                                setraw!(d, r as u64);
                                continue;
                            }
                        }
                        set!(d, tryv!(ops::add(x, Value::fix(imm))));
                    }
                    I::SubImm { d, a, imm } => {
                        let x = get!(a);
                        if x.is_fix() {
                            if let Some(r) = (x.0 as i64).checked_sub(imm << 2) {
                                setraw!(d, r as u64);
                                continue;
                            }
                        }
                        set!(d, tryv!(ops::sub(x, Value::fix(imm))));
                    }
                    I::Op1 { op, d, a } => {
                        let r = tryv!(ops::op1(op, get!(a)));
                        setraw!(d, r);
                    }
                    I::Op2 { op, d, a, b } => {
                        let r = tryv!(ops::op2(op, get!(a), get!(b)));
                        #[cfg(feature = "check")]
                        if op == O2::Cons {
                            t.fresh.push((fp, Value(r)));
                        }
                        setraw!(d, r);
                    }
                    I::OpI { op, d, a, imm } => {
                        let r = tryv!(ops::opi(op, get!(a), imm));
                        setraw!(d, r);
                    }
                    I::Set2 { op, a, b } => {
                        #[cfg(feature = "check")]
                        // A write to a pair this call made is no effect of
                        // the function (`passes::effects`, WRITE).
                        if op != O2Set::CacheSet && !t.fresh.contains(&(fp, get!(a))) {
                            fun.observed.fetch_or(crate::passes::effects::WRITE, Relaxed);
                        }
                        tryv!(ops::set2(op, get!(a), get!(b)))
                    }
                    I::Set3 { op, a, b, c } => {
                        #[cfg(feature = "check")]
                        fun.observed.fetch_or(crate::passes::effects::WRITE, Relaxed);
                        tryv!(ops::set3(op, get!(a), get!(b), get!(c)))
                    }
                    I::SetI { op, a, b, imm } => tryv!(ops::seti(op, get!(a), imm, get!(b))),
                    I::MakeClosure { d, nfree } => {
                        set!(d, o::closure(u32::MAX, nfree as usize));
                    }
                    I::SetCode { c, code: cs } => {
                        let x = get!(c);
                        o::set_raw(x, 0, raw!(cs));
                    }
                    I::MakePairEnv { d } => set!(d, o::cons(FALSE, FALSE)),
                    I::BailCount => {}
                    I::PrimFast { d, id, a, b, two, t: tg } => match crate::jit::prim_fast(id, 1 + two as u16, raw!(a), raw!(b)) {
                        Some(v) => setraw!(d, v),
                        None => pc = tg as usize,
                    },
                    I::PrimCall { d, id, f, nargs: n } => {
                        let pd = &reg.prims[id as usize];
                        #[cfg(feature = "check")]
                        fun.observed.fetch_or(crate::passes::effects::prim_effects(pd.flags), Relaxed);

                        let n = n as usize;
                        if n < pd.min || n > pd.max {
                            fail!(Error::wrong_num_args(reg.objects[id as usize]));
                        }
                        let args: &[Value] = unsafe {
                            std::slice::from_raw_parts(st.add(fp + f as usize + 1) as *const Value, n)
                        };
                        let r = tryv!((pd.f)(&mut t.ctx, args));
                        set!(d, r);
                    }
                    I::Throw { idx, list } => {
                        let (key, param) = fun.throws[idx as usize];
                        let args: Vec<Value> = fun.lists[list as usize].iter().map(|&s| get!(s)).collect();
                        fail!(control::throw_error(key, param, &args));
                    }
                    I::Prompt { tag, escape, handler } => {
                        #[cfg(feature = "check")]
                        fun.observed.fetch_or(crate::passes::effects::CAPTURE, Relaxed);

                        let id = t.fresh_id();
                        t.cx.dynstack.push(Entry {
                            kind: DS_PROMPT,
                            escape,
                            id,
                            fp,
                            a: get!(tag),
                            b: 0,
                            c: ra(func, handler),
                        });
                    }
                    I::Unwind => {
                        control::unwind_one(t);
                    }
                    I::Wind { a, b } => {
                        #[cfg(feature = "check")]
                        fun.observed.fetch_or(crate::passes::effects::CAPTURE, Relaxed);

                        let id = t.fresh_id();
                        t.cx.dynstack.push(Entry {
                            kind: DS_WIND,
                            escape: false,
                            id,
                            fp,
                            a: get!(a),
                            b: raw!(b),
                            c: 0,
                        });
                    }
                    I::PushFluid { a, b } => {
                        #[cfg(feature = "check")]
                        fun.observed.fetch_or(crate::passes::effects::CAPTURE, Relaxed);

                        let fl = get!(a);
                        if !o::is_fluid(fl) {
                            fail!(Error::wrong_type("with-fluids", 1, "fluid", fl));
                        }
                        let old = Value(o::fluid_raw(fl));
                        o::fluid_set(fl, get!(b));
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
                    }
                    I::PushState { a } => {
                        #[cfg(feature = "check")]
                        fun.observed.fetch_or(crate::passes::effects::CAPTURE, Relaxed);

                        tryv!(crate::runtime::tasks::push_dynamic_state(t, get!(a), fp));
                    }
                    I::PopFluid => {
                        control::unwind_one(t);
                    }
                    I::Unreachable => fail!(Error::misc(None, "unreachable code reached", vec![])),
                }
            }
        };
        // Raise `e` from the frame at fp, which stopped at err_pc.
        let prim_frame = std::mem::take(&mut t.prim_frame);
        if func == u32::MAX {
            return Err(e);
        }
        if let Some(b) = crate::jit::spec::bail(err_pc) {
            // Inlined code (tier 2) stopped: the frame goes on at the call
            // it inlined, or the inlined calls become real frames and go
            // on where it stopped; either does what the plain code does.
            drop(e);
            match b {
                crate::jit::spec::Bail::Rerun(at) => pc = at,
                crate::jit::spec::Bail::Deopt(idx) => {
                    // SAFETY: tier-2 code stopped in the frame at fp, with
                    // its slots above it in the stack.
                    let (nfp, nf, at) = unsafe { crate::jit::spec::materialize(idx, st, fp) };
                    fp = nfp;
                    func = nf;
                    pc = at;
                }
            }
            fun = code::full(func);
            code = &fun.code;
            pending_dispatch = false;
            continue;
        }
        if let Error::Interrupt = e {
            if !DEBUG && t.trace_level > 0 && err_pc != RA_PC_MASK {
                switch_at!(err_pc);
            }
            // Call the kernel's async runner above the interrupted frame;
            // its return resumes the frame at the poll.  In the debug
            // engine the runner is the hook runner: it gets the events
            // and runs with the trace level at 0; the instruction it
            // returns to has had its hooks (so does one that polls again
            // after its hooks).
            let ev = std::mem::take(&mut hook_ev);
            let hooks = DEBUG && (ev != 0 || hooked == (fp, err_pc as usize));
            let f = code::get(func);
            let mut callee = fp + f.frame_len as usize + 2;
            let mut ra_ = ra(func, err_pc as u32) | RA_GENERIC;
            if ev == HOOK_RETURN {
                // The frame is now its values.
                callee = callee.max(fp + nret + 2);
                ra_ = ra(super::thread::RETURN_TOP, nret as u32) | RA_GENERIC;
            }
            match globals().lookup(if hooks { "%rvm-run-hooks" } else { "%rvm-run-asyncs" }) {
                Some(run) if o::is_procedure(run) && callee + 64 <= t.cx.stack_words && err_pc != RA_PC_MASK => {
                    t.set_word(callee - 2, (callee - fp) as u64);
                    t.set_word(callee, run.0);
                    nfp = callee;
                    nargs = 0;
                    if hooks {
                        ra_ |= RA_HOOKED;
                        t.set_word(callee + 1, Value::fix(ev as i64).0);
                        nargs = 1;
                        t.hook_runs.push(HookRun { fp: callee, level: t.trace_level, ret: (func, err_pc as u32) });
                        t.trace_level = 0;
                    }
                    t.set_word(callee - 1, ra_);
                    tail = false;
                    pending_dispatch = true;
                    let _ = (&mut pc, &mut code);
                    continue;
                }
                _ => return Err(e),
            }
        }
        if err_pc != RA_PC_MASK {
            let f = code::get(func);
            let get = |sl: u16| Value(t.word(fp + sl as usize));
            if let Some((g, args)) = crate::runtime::goops::op_generic(&f.code[err_pc as usize], &e, &get) {
                let callee = fp + f.frame_len as usize + 2;
                if callee + args.len() + 64 <= t.cx.stack_words {
                    t.set_word(callee - 2, (callee - fp) as u64);
                    t.set_word(callee - 1, ra(func, err_pc as u32) | RA_RAISE | RA_GENERIC);
                    t.set_word(callee, g.0);
                    for (i, a) in args.iter().enumerate() {
                        t.set_word(callee + 1 + i, a.0);
                    }
                    nfp = callee;
                    nargs = args.len();
                    tail = false;
                    pending_dispatch = true;
                    let _ = (&mut pc, &mut code);
                    continue;
                }
            }
        }
        if let Error::Throw { key, .. } = &e {
            if *key == "stack-overflow" {
                super::thread::enter_overflow(t);
                limit = t.cx.limit;
            }
        }
        let callee = if prim_frame != 0 {
            if prim_frame != fp {
                // Not a tail call: the primitive's caller is suspended
                // in the call.
                t.set_word(prim_frame - 2, (prim_frame - fp) as u64);
                t.set_word(prim_frame - 1, ra(func, err_pc as u32 + 1));
            }
            setup_prim_raise(t, prim_frame, t.prim_nargs, &e)?
        } else {
            setup_raise(t, fp, func, err_pc, &e)?
        };
        nfp = callee;
        nargs = t.nargs_raise;
        tail = false;
        pending_dispatch = true;
        let _ = (&mut pc, &mut code);
    }
}


/// Tier-up counter increment: a plain load and store (not a locked
/// read-modify-write); lost updates between threads do not matter.
#[inline(always)]
fn bump(c: &std::sync::atomic::AtomicU32) -> u32 {
    let n = c.load(Relaxed).wrapping_add(1);
    c.store(n, Relaxed);
    n
}
