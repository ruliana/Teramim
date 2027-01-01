//! Control primitives (kernel): apply, values, continuations, prompts, the
//! dynamic stack, and turning Rust errors into Scheme exceptions.
//!
//! Anything that has to call Scheme (winders, unwinders, exception
//! handlers) lives in the prelude; these primitives only move stack words
//! and dynamic-stack entries. See docs/architecture.md, section 4.

use super::roots;
use super::thread::*;
use crate::code::{self, bytecode::*};
use crate::object::{self as o, FALSE, NIL, Value};
use crate::runtime::{self, Builder, CONTROL, Error, FRESH_LIST, READS_STATE};
use crate::sync::OnceLock;

/// What the dispatch loop does after a control primitive.
pub enum Ctl {
    /// One value, to be stored at the callee position.
    Value(Value),
    /// `n` values already stored at the callee position.
    Values(usize),
    /// The callee position holds a new procedure with `n` arguments.
    Redispatch(usize),
    /// Return `t.nret` values stored at `t.fp` from the frame at `t.fp`.
    Return,
    /// Continue in frame `t.fp`, function `t.func`, at `t.pc`, with
    /// `t.nret` values at the frame's outgoing area.
    Goto,
    Err(Error),
}

pub struct Ids {
    pub apply: u16,
    values: u16,
    capture_full: u16,
    capture_delimited: u16,
    resume: u16,
    abort: u16,
    prompt_index: u16,
    prompt_escape: u16,
    depth: u16,
    pop: u16,
    cont_common: u16,
    cont_count: u16,
    cont_winder: u16,
    resumed: u16,
    resumed_vals: u16,
    resumed_cont: u16,
    resumed_start: u16,
    cont_push: u16,
    push_barrier: u16,
    push_task: u16,
    push_dynamic_state: u16,
    frame_continuation: u16,
    make_resumed: u16,
    fluid_ref: u16,
    fluid_set: u16,
    make_fluid: u16,
    make_prompt_tag: u16,
    fluid_ref_star: u16,
    suspendable: u16,
}

static IDS: OnceLock<Ids> = OnceLock::new();

fn never(_: &mut runtime::Ctx, _: &[Value]) -> runtime::R<Value> {
    unreachable!("control primitives are dispatched by the interpreter")
}

/// Register the control primitives and the continuation type.
pub fn register(b: &mut Builder) {
    o::register_kernel_type(
        o::T_CONT,
        o::TypeDesc {
            name: "continuation",
            scan: o::Scan::Custom(scan_cont),
            print: None,
            equal: None,
        },
    );
    let c = CONTROL;
    let v = runtime::VARIADIC;
    let ids = Ids {
        apply: b.add("apply", 2, v, c, never),
        values: b.add("values", 0, v, c, never),
        capture_full: b.add("%capture-full", 0, 0, c, never),
        capture_delimited: b.add("%capture-delimited", 1, 1, c, never),
        resume: b.add("%resume", 2, v, c, never),
        abort: b.add("%abort", 2, v, c, never),
        prompt_index: b.add("%prompt-index", 1, 1, c, never),
        prompt_escape: b.add("%prompt-escape?", 1, 1, c, never),
        depth: b.add("%dynstack-depth", 0, 0, c, never),
        pop: b.add("%dynstack-pop!", 0, 0, c, never),
        cont_common: b.add("%cont-common", 1, 1, c, never),
        cont_count: b.add("%cont-entries", 1, 1, c, never),
        cont_winder: b.add("%cont-winder", 2, 2, c, never),
        resumed: b.add("%resumed?", 1, 1, 0, |_, a| Ok(Value::bool(is_resumed(a[0])))),
        resumed_vals: b.add("%resumed-values", 1, 1, 0, |_, a| Ok(o::get(a[0], 1))),
        // (%make-resumed vals k start): what a resumed capture point gets.
        make_resumed: b.add("%make-resumed", 3, 3, 0, |_, a| {
            Ok(o::make_struct(o::intern("%resumed"), &[a[0], a[1], a[2], Value::fix(0)], false))
        }),
        resumed_cont: b.add("%resumed-continuation", 1, 1, 0, |_, a| Ok(o::get(a[0], R_CONT))),
        resumed_start: b.add("%resumed-start", 1, 1, 0, |_, a| Ok(o::get(a[0], 3))),
        cont_push: b.add("%cont-push!", 2, 2, c, never),
        push_barrier: b.add("%push-barrier!", 0, 0, c, never),
        // The boundary under a stolen fork (kernel.scm `%run-stolen').
        push_task: b.add("%push-task!", 0, 0, c, never),
        push_dynamic_state: b.add("%push-dynamic-state", 1, 1, c, never),
        // (%frame-continuation k h tag top): see `continuation_of_frame`;
        // #f when the prompt is not around the frame.
        frame_continuation: b.add("%frame-continuation", 4, 4, runtime::ALLOCATES | READS_STATE, |_, a| {
            for i in [0, 3] {
                if !o::is(a[i], o::T_CONT) {
                    return Err(Error::wrong_type("%frame-continuation", i + 1, "continuation", a[i]));
                }
            }
            let h = if a[1].is_fix() { a[1].fix_val() as usize } else { 0 };
            Ok(continuation_of_frame(a[0], h, a[2], a[3]).unwrap_or(FALSE))
        }),
        // (The inline instruction itself.)
        fluid_ref: b.add("fluid-ref", 1, 1, crate::runtime::ALLOCATES | READS_STATE, |_, a| super::ops::op1(O1::FluidRef, a[0]).map(Value)),
        fluid_set: b.add("fluid-set!", 2, 2, 0, |_, a| {
            if !o::is_fluid(a[0]) {
                return Err(Error::wrong_type("fluid-set!", 1, "fluid", a[0]));
            }
            o::fluid_set(a[0], a[1]);
            Ok(o::UNSPECIFIED)
        }),
        make_fluid: b.add("make-fluid", 0, 1, crate::runtime::ALLOCATES, |_, a| Ok(o::make_fluid(a.first().copied().unwrap_or(FALSE)))),
        make_prompt_tag: b.add("make-prompt-tag", 0, 1, crate::runtime::ALLOCATES | FRESH_LIST, |_, _| Ok(o::cons(o::intern("prompt"), NIL))),
        fluid_ref_star: b.add("fluid-ref*", 2, 2, c, never),
        suspendable: {
            b.begin_extension("scm_init_ice_9_control");
            let id = b.add("suspendable-continuation?", 1, 1, c, never);
            b.end_extension();
            id
        },
    };
    // The frame of a blocking primitive is published, as at a poll, so the
    // collection runs here; without one it runs at the next poll.
    b.add("gc", 0, 0, crate::runtime::BLOCKS, |_, _| {
        // (In turns the others get theirs anyway.)
        if let Some(owed) = crate::heap::owed_to_others().filter(|_| !super::schedule::turns()) {
            super::thread::blocking(|| std::thread::sleep(owed));
        }
        super::schedule::takes(std::time::Duration::from_millis(1));
        crate::heap::request_full_collection();
        let t = super::thread::current();
        if unsafe { (*t).can_native } {
            super::safepoint::collect(unsafe { &mut *t });
        }
        Ok(o::UNSPECIFIED)
    });
    b.add("gc-disable", 0, 0, 0, |_, _| {
        crate::heap::disable();
        Ok(o::UNSPECIFIED)
    });
    b.add("gc-enable", 0, 0, 0, |_, _| {
        crate::heap::enable();
        Ok(o::UNSPECIFIED)
    });
    let _ = (ids.frame_continuation, ids.resumed_cont, ids.resumed_start, ids.resumed, ids.resumed_vals, ids.make_resumed, ids.fluid_ref, ids.fluid_set, ids.make_fluid, ids.make_prompt_tag);
    IDS.set(ids).ok();
}

pub fn ids() -> &'static Ids {
    IDS.get().unwrap()
}

// --- exceptions ------------------------------------------------------------

/// The error for a CPS `throw` term.
pub fn throw_error(key: Value, param: Value, args: &[Value]) -> Error {
    let k = o::symbol_name(key).unwrap_or("throw");
    match k {
        "raise-type-error" => {
            // param: #(subr pos expected)
            let it = o::vector_items(param);
            let subr = it.first().and_then(|s| o::string_or_symbol(*s)).unwrap_or_default();
            let pos = it.get(1).map(|p| p.fix_val() as usize).unwrap_or(1);
            let what = it.get(2).and_then(|s| o::string_or_symbol(*s)).unwrap_or_default();
            Error::wrong_type(&subr, pos, &what, args[0])
        }
        "raise-range-error" => {
            let it = o::vector_items(param);
            let subr = it.first().and_then(|s| o::string_or_symbol(*s)).unwrap_or_default();
            let pos = it.get(1).map(|p| p.fix_val() as usize).unwrap_or(1);
            Error::out_of_range(&subr, pos, args[0])
        }
        "throw" => {
            // (throw key . args) with param #f
            let key = args[0];
            let a = if args.len() > 1 { args[1] } else { NIL };
            if key == o::intern("unbound-variable") {
                if let Some(v) = o::list_to_vec(a) {
                    if let Some(name) = v.get(2).and_then(|l| o::car(*l)) {
                        return Error::unbound_variable(name);
                    }
                }
            }
            Error::KeyArgs(key, a)
        }
        "throw/value" | "throw/value+data" => {
            // param: key or #(key subr msg); args: (value)
            let (key, subr, msg) = if o::is_vector(param) {
                let it = o::vector_items(param);
                (it[0], it.get(1).copied().unwrap_or(FALSE), it.get(2).copied().unwrap_or(FALSE))
            } else {
                (param, FALSE, FALSE)
            };
            let v = args[0];
            if key == o::intern("unbound-variable") {
                return Error::unbound_variable(v);
            }
            let rest = if k == "throw/value+data" { o::list(&[v]) } else { FALSE };
            let a = o::list(&[subr, msg, o::list(&[v]), rest]);
            Error::KeyArgs(key, a)
        }
        "raise-exception" => Error::Raise(args[0]),
        _ => Error::misc(None, &format!("throw ~A"), vec![key]),
    }
}

fn is_barrier(kind: u8) -> bool {
    matches!(kind, DS_BARRIER | DS_TASK)
}

// --- dynamic stack -----------------------------------------------------------

/// Pop the top dynamic-stack entry, restoring a fluid's value. Returns the
/// entry.
pub fn unwind_one(t: &mut Thread) -> Option<Entry> {
    if t.latent.len() > t.latent_head && t.cx.dynstack.last().is_some_and(|e| matches!(e.kind, DS_FLUID | DS_DYNSTATE)) {
        crate::runtime::tasks::closing(t);
    }
    let e = t.cx.dynstack.pop()?;
    match e.kind {
        DS_FLUID => {
            if e.c != 0 {
                o::set(Value(e.c), 0, Value(o::fluid_raw(e.a)));
            }
            o::fluid_set_raw(e.a, e.b)
        }
        DS_DYNSTATE => {
            crate::runtime::tasks::swap_dynamic_state(t, e.a);
        }
        _ => {}
    }
    Some(e)
}

// --- continuations -----------------------------------------------------------
//
// A continuation object holds:
//   [0] kind: fixnum 0 = full, 1 = delimited
//   [1] number of stack words (n)
//   [2] number of dynamic-stack entries (m)
//   [3] absolute base of the slice when captured (fixnum)
//   [4 .. 4+n)          the stack words (frames with relative links)
//   [4+n .. 4+n+6m)     entries: kind|escape<<8, id, fp, a, b, c, with fp
//                       counted from the base
// The slice ends with the header (delta, return address) of the capture
// call; the frames in it are walked with stack maps to find values.

const CONT_HDR: usize = 4;
const ENT_W: usize = 6;

fn cont_n(k: Value) -> usize {
    o::get_raw(k, 1) as usize
}
pub(super) fn cont_m(k: Value) -> usize {
    o::get_raw(k, 2) as usize
}
/// The stack words of `k`. They never move or change: continuations are
/// written once, by `capture`.
pub(super) fn cont_slice(k: Value) -> &'static [u64] {
    unsafe { std::slice::from_raw_parts(o::ptr(k).add(1 + CONT_HDR), cont_n(k)) }
}
fn cont_base(k: Value) -> usize {
    o::get_raw(k, 3) as usize
}
pub(super) fn cont_entry(k: Value, i: usize) -> Entry {
    let at = CONT_HDR + cont_n(k) + i * ENT_W;
    let ke = o::get_raw(k, at);
    Entry {
        kind: ke as u8,
        escape: (ke >> 8) & 1 != 0,
        id: o::get_raw(k, at + 1),
        fp: o::get_raw(k, at + 2) as usize,
        a: Value(o::get_raw(k, at + 3)),
        b: o::get_raw(k, at + 4),
        c: o::get_raw(k, at + 5),
    }
}

/// Fields of a resume marker: the continuation, and the base its slice
/// was reinstated at.
const R_CONT: usize = 2;
const R_BASE: usize = 4;

fn is_resumed(v: Value) -> bool {
    o::is_struct(v) && o::get(v, 0) == o::intern("%resumed")
}

/// Capture stack words `[lo, hi)` and dynamic-stack entries `from..`.
fn capture(t: &mut Thread, delimited: bool, lo: usize, hi: usize, from: usize) -> Value {
    let n = hi - lo;
    let m = t.cx.dynstack.len() - from;
    // The state inside a `with-dynamic-state` extent: restored on rewind.
    let inner = match t.cx.dynstack[from..].iter().any(|e| e.kind == DS_DYNSTATE) {
        true => crate::runtime::tasks::current_dynamic_state().0,
        false => 0,
    };
    let k = alloc_cont(delimited, n, m, lo);
    for i in 0..n {
        o::init(k, CONT_HDR + i, Value(t.word(lo + i)));
    }
    for (j, e) in t.cx.dynstack[from..].iter_mut().enumerate() {
        // A fluid binding shares a box with its copies: the value inside
        // the extent when it is left, restored on rewind.
        if e.kind == DS_FLUID && e.c == 0 {
            e.c = o::cons(Value(o::fluid_raw(e.a)), NIL).0;
        }
        let b = match e.kind {
            DS_DYNSTATE => inner,
            _ => e.b,
        };
        set_cont_entry(k, j, Entry { fp: e.fp - lo, b, ..*e });
    }
    k
}

fn alloc_cont(delimited: bool, n: usize, m: usize, base: usize) -> Value {
    let k = o::alloc_object(o::T_CONT, CONT_HDR + n + m * ENT_W, Value::fix(0));
    o::set_raw(k, 0, delimited as usize);
    o::set_raw(k, 1, n as usize);
    o::set_raw(k, 2, m as usize);
    o::set_raw(k, 3, base as usize);
    k
}

fn set_cont_entry(k: Value, i: usize, e: Entry) {
    let at = CONT_HDR + cont_n(k) + i * ENT_W;
    o::set_raw(k, at, e.kind as usize | (e.escape as usize) << 8);
    o::set_raw(k, at + 1, o::Word::bits(e.id));
    o::set_raw(k, at + 2, e.fp as usize);
    o::init(k, at + 3, e.a);
    o::init(k, at + 4, Value(e.b));
    o::init(k, at + 5, Value(e.c));
}

/// The frame that called the header at `h`: its frame pointer.
fn caller(w: &[u64], h: usize) -> Option<usize> {
    let delta = *w.get(h.checked_sub(2)?)? as usize;
    if delta == 0 { None } else { h.checked_sub(delta) }
}

/// What is left to do, up to the prompt with `tag`, once a frame of a
/// captured stack returns: a delimited continuation in which the newest
/// frame of `top` stands in for that frame. The frame is the one under
/// header `h` of the full continuation `k`; `top` was captured by the
/// procedure that will run in its place (`%call-in-frame`, kernel.scm).
fn continuation_of_frame(k: Value, h: usize, tag: Value, top: Value) -> Option<Value> {
    let (w, tw) = (cont_slice(k), cont_slice(top));
    let fp = caller(w, h)?;
    let new = &tw[caller(tw, tw.len())?..];
    // The entries that the frame and those it called made are left out.
    let entries: Vec<Entry> = (0..cont_m(k)).map(|i| cont_entry(k, i)).collect();
    let kept = entries.partition_point(|e| e.fp < fp);
    let from = entries[..kept].iter().rposition(|e| e.kind == DS_PROMPT && e.a == tag)?;
    // As `%capture-delimited`: from the frame that the prompt's called.
    let mut lo = fp;
    while caller(w, lo)? != entries[from].fp {
        lo = caller(w, lo)?;
    }
    let lo = lo - 2;
    let old = &w[lo..fp];
    let c = alloc_cont(true, old.len() + new.len(), kept - from - 1, 0);
    for (i, &x) in old.iter().chain(new).enumerate() {
        o::init(c, CONT_HDR + i, Value(x));
    }
    for i in from + 1..kept {
        let mut e = entries[i];
        e.fp -= lo;
        // The value inside the extent of a binding (of a dynamic state) is
        // what the next one of that fluid (the next state) replaced.
        match e.kind {
            DS_FLUID => {
                let inner = entries[i + 1..].iter().find(|x| x.kind == DS_FLUID && x.a == e.a);
                let inner = inner.map_or(o::get(Value(e.c), 0), |x| Value(x.b));
                e.c = o::cons(inner, NIL).0;
            }
            DS_DYNSTATE => {
                if let Some(x) = entries[i + 1..].iter().find(|x| x.kind == DS_DYNSTATE) {
                    e.b = x.a.0;
                }
            }
            _ => {}
        }
        set_cont_entry(c, i - from - 1, e);
    }
    Some(c)
}

/// GC scan of a continuation: the stack words that hold values, by the
/// stack maps of the frames in the slice, plus entry values.
fn scan_cont(k: Value, f: &mut dyn FnMut(*mut u64)) {
    let n = cont_n(k);
    let m = cont_m(k);
    let base = unsafe { o::ptr(k).add(1 + CONT_HDR) };
    // The slice ends with the capture call's header; its frame is below.
    roots::walk_slice(base, n, &mut |slot| f(unsafe { base.add(slot) }));
    for j in 0..m {
        let at = CONT_HDR + n + j * ENT_W;
        let kind = o::get_raw(k, at) as u8;
        f(unsafe { o::ptr(k).add(1 + at + 3) });
        if kind != DS_PROMPT {
            f(unsafe { o::ptr(k).add(1 + at + 4) });
            f(unsafe { o::ptr(k).add(1 + at + 5) });
        }
    }
}

// --- dispatch ----------------------------------------------------------------

/// The frame at `nfp` calls `(apply f a ... lst)`: make it call `f`
/// itself. Returns the argument count.
pub fn spread(t: &mut Thread, nfp: usize, nargs: usize) -> Result<usize, Error> {
    let lst = t.val(nfp + nargs);
    // Length first (a proper list), then the items straight into the
    // frame: nothing allocates in between.
    let Some(len) = o::list_len(lst) else {
        return Err(Error::throw("wrong-type-arg", Some("apply"), "Apply to non-list: ~S", vec![lst], Some(vec![lst])));
    };
    let fixed = nargs - 2;
    if nfp + 1 + fixed + len + 64 > t.cx.stack_words {
        return Err(Error::stack_overflow());
    }
    for i in 0..=fixed {
        let v = t.word(nfp + 1 + i);
        t.set_word(nfp + i, v);
    }
    let mut l = lst;
    for i in 0..len {
        t.set_word(nfp + 1 + fixed + i, o::get(l, 0).0);
        l = o::get(l, 1);
    }
    Ok(fixed + len)
}

/// Run control primitive `id`, called at `nfp` with `nargs` arguments from
/// the frame at `fp` (`t.fp`, `t.func` describe that frame). For a tail
/// call `nfp == fp`.
pub fn call(t: &mut Thread, id: u16, nfp: usize, nargs: usize, fp: usize) -> Ctl {
    if let Some(c) = super::fiber::call(t, id, nfp, nargs) {
        return c;
    }
    let ids = ids();
    let arg = |t: &Thread, i: usize| t.val(nfp + 1 + i);
    if id == ids.values {
        for i in 0..nargs {
            let v = t.word(nfp + 1 + i);
            t.set_word(nfp + i, v);
        }
        return Ctl::Values(nargs);
    }
    if id == ids.capture_full {
        // Everything below the capture call, from the host boundary.
        let k = capture(t, false, 0, nfp, 0);
        return Ctl::Value(k);
    }
    if id == ids.capture_delimited {
        let idx = arg(t, 0).fix_val() as usize;
        let pfp = t.cx.dynstack[idx].fp;
        // The bottom frame of the slice is the one called by the prompt's frame.
        let mut h = nfp;
        loop {
            let delta = t.word(h - 2) as usize;
            if delta == 0 {
                return Ctl::Err(Error::misc(None, "prompt frame not found", vec![]));
            }
            if h - delta == pfp {
                break;
            }
            h -= delta;
        }
        let k = capture(t, true, h - 2, nfp, idx + 1);
        return Ctl::Value(k);
    }
    if id == ids.resume {
        // (%resume k marker): reinstate the stack slice and return the
        // marker to the capture point, which rewinds the dynamic stack on
        // the reinstated stack (`%cont-push!`).
        let k = arg(t, 0);
        let vals: Vec<Value> = (1..nargs).map(|i| arg(t, i)).collect();
        let n = cont_n(k);
        let full = o::get_raw(k, 0) == 0;
        let base = if full { cont_base(k) } else { nfp - 2 };
        if base + n + vals.len() + 64 > t.cx.stack_words {
            return Ctl::Err(Error::stack_overflow());
        }
        o::set(vals[0], R_BASE, Value::fix(base as i64));
        // A delimited slice keeps the invoker's header (its first 2 words).
        let skip = if full { 0 } else { 2 };
        for i in skip..n {
            t.set_word(base + i, o::get_raw(k, CONT_HDR + i));
        }
        let top = base + n;
        for (i, v) in vals.iter().enumerate() {
            t.set_word(top + i, v.0);
        }
        t.fp = top;
        t.nret = vals.len();
        t.unwind_base = base;
        t.unwind_kind = UNWIND_RETURN;
        return Ctl::Return;
    }
    if id == ids.abort {
        // (%abort idx k arg ...): the prelude has unwound above idx.
        let idx = arg(t, 0).fix_val() as usize;
        let e = t.cx.dynstack[idx];
        t.cx.dynstack.truncate(idx);
        let vals: Vec<Value> = (1..nargs).map(|i| arg(t, i)).collect();
        let hfp = e.fp;
        let func = (e.c >> 32) as u32;
        let f = code::get(func);
        let out = hfp + f.out() as usize;
        for (i, v) in vals.iter().enumerate() {
            t.set_word(out + i, v.0);
        }
        t.fp = hfp;
        t.func = func;
        t.pc = e.c as u32;
        t.nret = vals.len();
        t.unwind_base = hfp - 2;
        t.unwind_kind = UNWIND_GOTO;
        return Ctl::Goto;
    }
    if id == ids.prompt_index {
        let tag = arg(t, 0);
        for (i, e) in t.cx.dynstack.iter().enumerate().rev().take_while(|(_, e)| e.kind != DS_TASK) {
            if e.kind == DS_PROMPT && e.a == tag {
                return Ctl::Value(Value::fix(i as i64));
            }
        }
        return Ctl::Value(FALSE);
    }
    if id == ids.prompt_escape {
        let idx = arg(t, 0).fix_val() as usize;
        return Ctl::Value(Value::bool(t.cx.dynstack[idx].escape));
    }
    if id == ids.depth {
        return Ctl::Value(Value::fix(t.cx.dynstack.len() as i64));
    }
    if id == ids.pop {
        // The unwinder runs in a guard, which takes the entry's place.
        let next = t.fresh_id();
        return match t.cx.dynstack.last_mut() {
            Some(e) if e.kind == DS_WIND && e.a != FALSE => {
                let unwinder = Value(e.b);
                (e.id, e.a, e.b) = (next, FALSE, FALSE.0);
                Ctl::Value(unwinder)
            }
            _ => {
                unwind_one(t);
                Ctl::Value(FALSE)
            }
        };
    }
    if id == ids.cont_common {
        let k = arg(t, 0);
        let m = cont_m(k);
        if o::get_raw(k, 0) != 0 {
            // A slice with a barrier in it has frames that are not ours
            // to copy in libguile.
            if (0..m).any(|i| is_barrier(cont_entry(k, i).kind)) {
                return Ctl::Err(Error::throw(
                    "wrong-type-arg",
                    None,
                    "Wrong type (expecting ~A): ~S",
                    vec![o::string("resumable continuation"), k],
                    Some(vec![k]),
                ));
            }
            return Ctl::Value(FALSE);
        }
        // The innermost barrier here and in the continuation must be the
        // same one (libguile's continuation root).
        let here = t.cx.dynstack.iter().rev().find(|e| is_barrier(e.kind)).map(|e| e.id);
        let there = (0..m).rev().map(|i| cont_entry(k, i)).find(|e| is_barrier(e.kind)).map(|e| e.id);
        if here != there {
            return Ctl::Err(Error::misc(
                Some("%continuation-call"),
                "invoking continuation would cross continuation barrier: ~A",
                vec![k],
            ));
        }
        let mut i = 0;
        while i < m && i < t.cx.dynstack.len() && t.cx.dynstack[i].id == cont_entry(k, i).id {
            i += 1;
        }
        return Ctl::Value(Value::fix(i as i64));
    }
    if id == ids.cont_push {
        // (%cont-push! marker i): entry i of the continuation is entered
        // again (its winder has run).
        let (r, i) = (arg(t, 0), arg(t, 1).fix_val() as usize);
        let mut e = cont_entry(o::get(r, R_CONT), i);
        e.fp += o::get(r, R_BASE).fix_val() as usize;
        match e.kind {
            DS_FLUID => {
                let inner = o::get_raw(Value(e.c), 0);
                e.b = o::fluid_raw(e.a);
                o::fluid_set_raw(e.a, inner);
            }
            DS_DYNSTATE => {
                e.a = crate::runtime::tasks::swap_dynamic_state(t, Value(e.b));
                e.b = 0;
            }
            _ => {}
        }
        t.cx.dynstack.push(e);
        return Ctl::Value(o::UNSPECIFIED);
    }
    if id == ids.push_barrier || id == ids.push_task {
        let kind = if id == ids.push_task { DS_TASK } else { DS_BARRIER };
        let id = t.fresh_id();
        t.cx.dynstack.push(Entry { kind, escape: false, id, fp, a: FALSE, b: 0, c: 0 });
        return Ctl::Value(o::UNSPECIFIED);
    }
    if id == ids.push_dynamic_state {
        return match crate::runtime::tasks::push_dynamic_state(t, arg(t, 0), fp) {
            Ok(()) => Ctl::Value(o::UNSPECIFIED),
            Err(e) => Ctl::Err(e),
        };
    }
    if id == ids.cont_count {
        return Ctl::Value(Value::fix(cont_m(arg(t, 0)) as i64));
    }
    if id == ids.cont_winder {
        let e = cont_entry(arg(t, 0), arg(t, 1).fix_val() as usize);
        return Ctl::Value(if e.kind == DS_WIND { e.a } else { FALSE });
    }
    if id == ids.suspendable {
        // Every frame up to a prompt is a VM frame we can copy.
        let tag = arg(t, 0);
        // ... unless a barrier is in the way.
        let found = t.cx.dynstack.iter().rev().take_while(|e| !is_barrier(e.kind)).any(|e| e.kind == DS_PROMPT && e.a == tag);
        return Ctl::Value(Value::bool(found));
    }
    if id == ids.fluid_ref_star {
        // The value of a fluid `depth` dynamic bindings ago: binding
        // entries save the value they replaced.
        let (fl, d) = (arg(t, 0), arg(t, 1));
        if !o::is_fluid(fl) {
            return Ctl::Err(Error::wrong_type("fluid-ref*", 1, "fluid", fl));
        }
        let depth = match crate::runtime::to_ulong(d) {
            Ok(n) => n as usize,
            Err(e) => return Ctl::Err(e),
        };
        let mut v = o::fluid_ref(fl);
        let mut n = 0;
        if depth > 0 {
            for e in t.cx.dynstack.iter().rev() {
                // A binding entry saves the value it replaced; a dynamic
                // state entry counts when the state outside has a value.
                let old = match e.kind {
                    DS_FLUID if e.a == fl => Some(if e.b == 0 { o::get(fl, 0) } else { Value(e.b) }),
                    DS_DYNSTATE => crate::runtime::tasks::dynamic_state_value(e.a, fl),
                    _ => None,
                };
                if let Some(old) = old {
                    v = old;
                    n += 1;
                    if n == depth {
                        break;
                    }
                }
            }
            // Fewer bindings than `depth`: the default value, as Guile.
            // (A stolen task starts from a snapshot whose values are not
            // the defaults; the handler chain must still end.)
            if n < depth {
                v = o::get(fl, 0);
            }
        }
        if v == o::UNDEFINED {
            return Ctl::Err(Error::throw("unbound-fluid", Some("fluid-ref*"), "Unbound fluid: ~S", vec![fl], None));
        }
        return Ctl::Value(v);
    }
    Ctl::Err(Error::unsupported("control primitive"))
}

