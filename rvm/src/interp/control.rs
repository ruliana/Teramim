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
use crate::runtime::{self, Builder, CONTROL, Error};
use std::sync::OnceLock;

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

struct Ids {
    apply: u16,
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
    make_resumed: u16,
    fluid_ref: u16,
    fluid_set: u16,
    make_fluid: u16,
    make_prompt_tag: u16,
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
            finalize: None,
        },
    );
    let c = CONTROL;
    let v = runtime::VARIADIC;
    let ids = Ids {
        apply: b.add("apply", 1, v, c, never),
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
        make_resumed: b.add("%make-resumed", 1, 1, 0, |_, a| {
            Ok(o::make_struct(o::intern("%resumed"), &[a[0]], false))
        }),
        fluid_ref: b.add("fluid-ref", 1, 1, 0, |_, a| {
            if !o::is_fluid(a[0]) {
                return Err(Error::wrong_type("fluid-ref", 1, "fluid", a[0]));
            }
            Ok(o::get(a[0], 0))
        }),
        fluid_set: b.add("fluid-set!", 2, 2, 0, |_, a| {
            if !o::is_fluid(a[0]) {
                return Err(Error::wrong_type("fluid-set!", 1, "fluid", a[0]));
            }
            o::set(a[0], 0, a[1]);
            Ok(o::UNSPECIFIED)
        }),
        make_fluid: b.add("make-fluid", 0, 1, 0, |_, a| Ok(o::make_fluid(a.first().copied().unwrap_or(FALSE)))),
        make_prompt_tag: b.add("make-prompt-tag", 0, 1, 0, |_, _| Ok(o::cons(o::intern("prompt"), NIL))),
    };
    b.add("%exit-uncaught", 1, 1, 0, exit_uncaught);
    // Collect at the next safepoint poll (GC only runs at polls).
    b.add("gc", 0, 0, 0, |_, _| {
        crate::heap::request_collection();
        Ok(o::UNSPECIFIED)
    });
    b.add("%make-parameter", 3, 3, 0, |_, a| Ok(o::make_struct(o::intern("<parameter>"), a, true)));
    b.add("%parameter?", 1, 1, 0, |_, a| {
        Ok(Value::bool(o::is_struct(a[0]) && o::get(a[0], 0) == o::intern("<parameter>")))
    });
    b.add("%exn-key", 1, 1, 0, |_, a| Ok(if is_throw(a[0]) { o::get(a[0], 1) } else { o::intern("%exception") }));
    b.add("%exn-args", 1, 1, 0, |_, a| Ok(if is_throw(a[0]) { o::get(a[0], 2) } else { o::list(&[a[0]]) }));
    b.add("%throw-key", 1, 1, 0, |_, a| Ok(if is_throw(a[0]) { o::get(a[0], 1) } else { FALSE }));
    b.add("%throw-args", 1, 1, 0, |_, a| Ok(if is_throw(a[0]) { o::get(a[0], 2) } else { NIL }));
    b.add("%make-throw", 2, 2, 0, |_, a| Ok(make_throw(a[0], a[1])));
    let _ = (ids.resumed, ids.resumed_vals, ids.make_resumed, ids.fluid_ref, ids.fluid_set, ids.make_fluid, ids.make_prompt_tag);
    IDS.set(ids).ok();
}

fn ids() -> &'static Ids {
    IDS.get().unwrap()
}

// --- exceptions ------------------------------------------------------------

fn throw_vtable() -> Value {
    o::intern("%throw")
}

/// A thrown (key . args) pair as a Scheme object.
pub fn make_throw(key: Value, args: Value) -> Value {
    o::make_struct(throw_vtable(), &[key, args], false)
}

fn is_throw(v: Value) -> bool {
    o::is_struct(v) && o::get(v, 0) == throw_vtable()
}

/// The Scheme exception object for a Rust error.
pub fn make_exception(e: &Error) -> Value {
    match e {
        Error::Object(v) => *v,
        _ => {
            let (k, a) = e.to_key_args();
            make_throw(k, a)
        }
    }
}

/// Recover a Rust error from a Scheme exception object (for the host).
pub fn exception_error(v: Value) -> Error {
    if is_throw(v) {
        let key = o::get(v, 1);
        let args = o::list_to_vec(o::get(v, 2)).unwrap_or_default();
        if let (Some(name), [subr, msg, fargs, rest]) = (o::symbol_name(key), args.as_slice()) {
            if o::is_string(*msg) {
                let subr = if o::is_string(*subr) { Some(o::string_to_rust(*subr)) } else { None };
                return Error::Throw {
                    key: name,
                    subr,
                    msg: o::string_to_rust(*msg),
                    args: o::list_to_vec(*fargs).unwrap_or_default(),
                    rest: o::list_to_vec(*rest),
                };
            }
        }
        return Error::Throw {
            key: o::symbol_name(key).unwrap_or("unknown"),
            subr: None,
            msg: "Throw to key `~A' with args ~S.".into(),
            args: vec![key, o::get(v, 2)],
            rest: None,
        };
    }
    Error::Object(v)
}

fn exit_uncaught(c: &mut runtime::Ctx, a: &[Value]) -> runtime::R<Value> {
    c.flush();
    eprintln!("error: {}", exception_error(a[0]).message());
    std::process::exit(1)
}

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
            Error::Object(make_throw(key, a))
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
            Error::Object(make_throw(key, a))
        }
        _ => Error::misc(None, &format!("throw ~A"), vec![key]),
    }
}

// --- dynamic stack -----------------------------------------------------------

/// Pop the top dynamic-stack entry, restoring a fluid's value. Returns the
/// entry.
pub fn unwind_one(t: &mut Thread) -> Option<Entry> {
    let e = t.dynstack.pop()?;
    if e.kind == DS_FLUID {
        o::set(e.a, 0, Value(e.b));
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
//   [4+n .. 4+n+5m)     entries: kind|escape<<8, id, a, b, c
// The slice ends with the header (delta, return address) of the capture
// call; the frames in it are walked with stack maps to find values.

const CONT_HDR: usize = 4;
const ENT_W: usize = 5;

fn cont_n(k: Value) -> usize {
    o::get_raw(k, 1) as usize
}
fn cont_m(k: Value) -> usize {
    o::get_raw(k, 2) as usize
}
fn cont_base(k: Value) -> usize {
    o::get_raw(k, 3) as usize
}
fn cont_entry(k: Value, i: usize) -> Entry {
    let at = CONT_HDR + cont_n(k) + i * ENT_W;
    let ke = o::get_raw(k, at);
    Entry {
        kind: ke as u8,
        escape: (ke >> 8) & 1 != 0,
        id: o::get_raw(k, at + 1),
        a: Value(o::get_raw(k, at + 2)),
        b: o::get_raw(k, at + 3),
        c: o::get_raw(k, at + 4),
    }
}

fn is_resumed(v: Value) -> bool {
    o::is_struct(v) && o::get(v, 0) == o::intern("%resumed")
}

/// Capture stack words `[lo, hi)` and dynamic-stack entries `from..`.
fn capture(t: &mut Thread, delimited: bool, lo: usize, hi: usize, from: usize) -> Value {
    let n = hi - lo;
    let m = t.dynstack.len() - from;
    let k = o::alloc_object(o::T_CONT, CONT_HDR + n + m * ENT_W, Value::fix(0));
    o::set_raw(k, 0, delimited as u64);
    o::set_raw(k, 1, n as u64);
    o::set_raw(k, 2, m as u64);
    o::set_raw(k, 3, lo as u64);
    for i in 0..n {
        o::set_raw(k, CONT_HDR + i, t.word(lo + i));
    }
    // Native frames resume in the interpreter (frames hold bytecode pcs).
    let base = unsafe { o::ptr(k).add(1 + CONT_HDR) };
    roots::walk_links(base, n, 0, &mut |_fp, h| unsafe { *base.add(h - 1) &= !RA_NATIVE });
    for (j, e) in t.dynstack[from..].iter().enumerate() {
        let at = CONT_HDR + n + j * ENT_W;
        let b = match e.kind {
            DS_PROMPT => e.b - lo as u64,
            // The value inside the extent: restored on rewind.
            DS_FLUID => o::get(e.a, 0).0,
            _ => e.b,
        };
        o::set_raw(k, at, e.kind as u64 | (e.escape as u64) << 8);
        o::set_raw(k, at + 1, e.id);
        o::set_raw(k, at + 2, e.a.0);
        o::set_raw(k, at + 3, b);
        o::set_raw(k, at + 4, e.c);
    }
    k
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
        f(unsafe { o::ptr(k).add(1 + at + 2) });
        if kind != DS_PROMPT {
            f(unsafe { o::ptr(k).add(1 + at + 3) });
        }
    }
}

// --- dispatch ----------------------------------------------------------------

/// Run control primitive `id`, called at `nfp` with `nargs` arguments from
/// the frame at `fp` (`t.fp`, `t.func` describe that frame). For a tail
/// call `nfp == fp`.
pub fn call(t: &mut Thread, id: u16, nfp: usize, nargs: usize, _fp: usize) -> Ctl {
    let ids = ids();
    let arg = |t: &Thread, i: usize| t.val(nfp + 1 + i);
    if id == ids.apply {
        // (apply f a ... lst)
        let lst = arg(t, nargs - 1);
        let items = match o::list_to_vec(lst) {
            Some(v) if nargs > 1 => v,
            None if nargs > 1 => return Ctl::Err(Error::wrong_type("apply", nargs, "list", lst)),
            _ => vec![],
        };
        let f = arg(t, 0);
        let fixed = nargs.saturating_sub(2);
        for i in 0..fixed {
            let v = t.word(nfp + 2 + i);
            t.set_word(nfp + 1 + i, v);
        }
        if nfp + 1 + fixed + items.len() + 64 > t.stack_words {
            return Ctl::Err(Error::stack_overflow());
        }
        for (i, v) in items.iter().enumerate() {
            t.set_word(nfp + 1 + fixed + i, v.0);
        }
        t.set_word(nfp, f.0);
        return Ctl::Redispatch(fixed + items.len());
    }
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
        let pfp = t.dynstack[idx].b as usize;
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
        // (%resume k start v ...): reinstate dynamic-stack entries start..
        // (the prelude has run their winders), then the stack slice, and
        // return the values to the capture point.
        let k = arg(t, 0);
        let start = arg(t, 1).fix_val() as usize;
        let vals: Vec<Value> = (2..nargs).map(|i| arg(t, i)).collect();
        let n = cont_n(k);
        let full = o::get_raw(k, 0) == 0;
        let base = if full { cont_base(k) } else { nfp - 2 };
        if base + n + vals.len() + 64 > t.stack_words {
            return Ctl::Err(Error::stack_overflow());
        }
        for i in start..cont_m(k) {
            let mut e = cont_entry(k, i);
            match e.kind {
                DS_PROMPT => e.b += base as u64,
                DS_FLUID => {
                    let inner = Value(e.b);
                    e.b = o::get(e.a, 0).0;
                    o::set(e.a, 0, inner);
                }
                _ => {}
            }
            t.dynstack.push(e);
        }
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
        let e = t.dynstack[idx];
        t.dynstack.truncate(idx);
        let vals: Vec<Value> = (1..nargs).map(|i| arg(t, i)).collect();
        let hfp = e.b as usize;
        let func = (e.c >> 32) as u32;
        let f = code::get(func);
        let out = hfp + f.out() as usize;
        for (i, v) in vals.iter().enumerate() {
            t.set_word(out + i, v.0);
        }
        t.fp = hfp;
        t.func = func;
        t.pc = (e.c & RA_PC_MASK) as u32;
        t.nret = vals.len();
        t.unwind_base = hfp - 2;
        t.unwind_kind = UNWIND_GOTO;
        return Ctl::Goto;
    }
    if id == ids.prompt_index {
        let tag = arg(t, 0);
        for (i, e) in t.dynstack.iter().enumerate().rev() {
            if e.kind == DS_PROMPT && e.a == tag {
                return Ctl::Value(Value::fix(i as i64));
            }
        }
        return Ctl::Value(FALSE);
    }
    if id == ids.prompt_escape {
        let idx = arg(t, 0).fix_val() as usize;
        return Ctl::Value(Value::bool(t.dynstack[idx].escape));
    }
    if id == ids.depth {
        return Ctl::Value(Value::fix(t.dynstack.len() as i64));
    }
    if id == ids.pop {
        return match unwind_one(t) {
            Some(e) if e.kind == DS_WIND => Ctl::Value(Value(e.b)),
            _ => Ctl::Value(FALSE),
        };
    }
    if id == ids.cont_common {
        let k = arg(t, 0);
        if o::get_raw(k, 0) != 0 {
            return Ctl::Value(FALSE);
        }
        let m = cont_m(k);
        let mut i = 0;
        while i < m && i < t.dynstack.len() && t.dynstack[i].id == cont_entry(k, i).id {
            i += 1;
        }
        return Ctl::Value(Value::fix(i as i64));
    }
    if id == ids.cont_count {
        return Ctl::Value(Value::fix(cont_m(arg(t, 0)) as i64));
    }
    if id == ids.cont_winder {
        let e = cont_entry(arg(t, 0), arg(t, 1).fix_val() as usize);
        return Ctl::Value(if e.kind == DS_WIND { e.a } else { FALSE });
    }
    Ctl::Err(Error::unsupported("control primitive"))
}

