//! Frames for debug tools (kernel): what a captured stack says about the
//! calls in it. A stack is a continuation object (`control::capture`), so
//! the frames here are a copy that no running code changes, and the
//! values in them are the ones the collector keeps alive with the stack
//! maps. A frame is named by its continuation and `h`, the index of the
//! header (delta, return address) its callee wrote: the return address
//! says where the frame stopped.
//!
//! While VM hooks run (`run::engine`), a hook's frame is live: `k` is
//! then the frame pointer of the hook runner, and the frames are the
//! thread's own stack below it, which stands still until the runner
//! returns. A live frame is refused once its run has ended.
//!
//! Either tier leaves the same frames (native code runs on the VM stack
//! and flushes its registers before a call), so nothing here knows
//! about the JIT.

use super::control::{cont_entry, cont_m, cont_slice};
use super::roots::frame_slots;
use super::thread::*;
use crate::code::{self, bytecode::*, debug::Dbg};
use crate::object::{self as o, FALSE, Value};
use crate::prim;
use crate::runtime::{ALLOCATES, Builder, Error, R, READS_STATE};

fn fix(x: usize) -> Value {
    Value::fix(x as i64)
}

fn me() -> &'static mut Thread {
    // SAFETY: the calling OS thread's own VM thread (primitives run on one).
    unsafe { &mut *super::thread::current() }
}

/// The variables that function `id` and the functions inside it name, in
/// code order: a variable, or for a reference that has not run yet what
/// it will look up, #(module name) or #(module-name name public?).
///
/// `passes::toplevel` makes every reference a cache cell, read first, and
/// a call of a kernel procedure that fills it: the cell answers once it
/// is filled, the arguments of the call before that.
fn references(id: u32) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen = rustc_hash::FxHashSet::default();
    let mut todo = vec![id];
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(f) = code::try_full(id) else { continue };
        // The constants and variables the slots hold, in straight-line code:
        // the arguments of such a call are all set up there.
        let mut slots: rustc_hash::FxHashMap<S, Value> = Default::default();
        for i in f.code.iter() {
            let made = match *i {
                I::Const(d, v) => {
                    if o::is_closure(v) {
                        todo.push(o::closure_code(v));
                    }
                    Some((d, v))
                }
                I::Mov(d, a) => slots.get(&a).map(|&v| (d, v)),
                I::Op1 { op: O1::VarRef | O1::VarRefChecked, d, a } => match slots.get(&a) {
                    // A variable of the root module stands for its value.
                    Some(&v) if o::is_variable(v) && o::get(v, 1).is_heap() => Some((d, v)),
                    Some(&cell) if o::is_variable(cell) => {
                        let v = o::get(cell, 0);
                        if o::is_variable(v) {
                            out.push(v);
                        }
                        Some((d, v))
                    }
                    _ => None,
                },
                I::Code(_, g) => {
                    todo.push(g);
                    None
                }
                I::Call { f, .. } => {
                    let name = slots.get(&f).filter(|&&v| o::is_variable(v)).and_then(|&v| o::symbol_name(o::get(v, 1)));
                    let args = match name {
                        Some("%rvm-toplevel-box") => 1..3,
                        Some("%rvm-module-box") => 1..4,
                        _ => 0..0,
                    };
                    let args: Option<Vec<Value>> = args.map(|k| slots.get(&(f + k as S)).copied()).collect();
                    // No module (#f): the unit that sets it has not run.
                    out.extend(args.filter(|a| a.first().is_some_and(|&m| m != FALSE)).map(|a| o::vector(&a)));
                    slots.clear();
                    None
                }
                _ => None,
            };
            i.writes(f, &mut |d| drop(slots.remove(&d)));
            if i.target().is_some() {
                slots.clear();
            }
            slots.extend(made);
        }
    }
    out
}

/// The stack words of continuation `k`, or of hook run `k`.
fn slice(who: &str, k: Value) -> R<&'static [u64]> {
    if k.is_fix() {
        let t = me();
        let at = k.fix_val() as usize;
        if !t.hook_runs.iter().any(|r| r.fp == at) {
            return Err(Error::misc(Some(who), "the frame is no longer live", vec![]));
        }
        return Ok(unsafe { std::slice::from_raw_parts(t.cx.stack, at) });
    }
    if !o::is(k, o::T_CONT) {
        return Err(Error::wrong_type(who, 1, "continuation", k));
    }
    Ok(cont_slice(k))
}

/// The frame under header `h` of `k`: its stack words from its frame
/// pointer on, the frame pointer and the return address into it. None
/// when `h` is no header (the oldest frame has no caller).
fn frame(who: &str, k: Value, h: Value) -> R<Option<(&'static [u64], usize, u64)>> {
    let w = slice(who, k)?;
    let hi = if h.is_fix() { h.fix_val() as usize } else { 0 };
    if hi < 2 || hi > w.len() {
        return Ok(None);
    }
    let delta = w[hi - 2] as usize;
    if delta == 0 || hi < delta + 2 {
        return Ok(None);
    }
    Ok(Some((&w[hi - delta..], hi - delta, w[hi - 1])))
}

/// The slots of a frame that hold values.
fn live_slots(ra: u64) -> Vec<usize> {
    // (The primitive itself is in the frame of one.)
    let mut slots = if let Waits::Primitive { .. } = Waits::of(ra) { vec![0] } else { vec![] };
    frame_slots(ra, &mut |s| slots.push(s));
    slots
}

fn sym(d: &Dbg, i: u32) -> Value {
    o::intern(d.strs.get(i as usize).map_or("_", |s| s))
}

pub fn register(b: &mut Builder) {
    // (%stack-frames k): a vector of the headers of the frames of K, newest first.
    prim!(b, "%stack-frames", 1, 1, ALLOCATES | READS_STATE, |c, a| {
        let w = slice("%stack-frames", a[0])?;
        let mut hs = Vec::new();
        let mut h = w.len();
        while h >= 2 {
            let delta = w[h - 2] as usize;
            if delta == 0 || h < delta + 2 {
                break;
            }
            hs.push(fix(h));
            h -= delta;
        }
        Ok(o::vector(&hs))
    });
    // (%frame-data k h) -> #(kind function pc fp nlocals), or #f when H
    // is not the header of a frame. KIND is `call' (suspended in the
    // call at PC), `raise' (raised an error at PC; #f when a tail call
    // had replaced the frame), `poll' (interrupted at the poll at PC),
    // `entry' (interrupted at its entry poll, at PC) or
    // `primitive' (FUNCTION is the primitive itself, not a function id).
    // `return': the frame's NLOCALS slots are the values it returns from
    // PC (a return hook runs).
    prim!(b, "%frame-data", 2, 2, ALLOCATES, |c, a| {
        let Some((w, fp, ra)) = frame("%frame-data", a[0], a[1])? else { return Ok(FALSE) };
        let at = |pc: u32| fix(pc as usize);
        let (kind, func, pc) = match Waits::of(ra) {
            Waits::Primitive { nargs, .. } => {
                return Ok(o::vector(&[o::intern("primitive"), Value(w[0]), FALSE, fix(fp), fix(nargs + 1)]));
            }
            Waits::Return { nret } => {
                // The header of the frame a return hook runs for is its
                // run's runner's.
                let hi = a[1].fix_val() as usize;
                let (func, pc) = me().hook_runs.iter().find(|r| r.fp == hi).map_or((0, 0), |r| r.ret);
                return Ok(o::vector(&[o::intern("return"), at(func), at(pc), fix(fp), fix(nret)]));
            }
            // It goes on after the call.
            Waits::Call { func, pc } => ("call", func, at(pc - 1)),
            Waits::Poll { func, pc, .. } if matches!(code::get(func).code.get(pc as usize), Some(I::Enter)) => ("entry", func, at(pc)),
            Waits::Poll { func, pc, .. } => ("poll", func, at(pc)),
            Waits::Raise { func, pc: NO_PC } => ("raise", func, FALSE),
            Waits::Raise { func, pc } | Waits::Operation { func, pc } => ("raise", func, at(pc)),
        };
        let nslots = code::get(func).nslots as usize;
        Ok(o::vector(&[o::intern(kind), fix(func as usize), pc, fix(fp), fix(nslots)]))
    });
    // (%frame-live-slots k h): the slots that hold values, ascending.
    prim!(b, "%frame-live-slots", 2, 2, ALLOCATES | READS_STATE, |c, a| {
        let slots = frame("%frame-live-slots", a[0], a[1])?.map_or(vec![], |(_, _, ra)| live_slots(ra));
        Ok(o::list(&slots.into_iter().map(fix).collect::<Vec<_>>()))
    });
    prim!(b, "%frame-local", 3, 3, 0, |c, a| {
        let f = frame("%frame-local", a[0], a[1])?;
        match (f, a[2].is_fix().then(|| a[2].fix_val() as usize)) {
            (Some((w, _, ra)), Some(i)) if live_slots(ra).contains(&i) => Ok(Value(w[i])),
            _ => Err(Error::out_of_range("%frame-local", 3, a[2])),
        }
    });
    // (%stack-prompt-fp k tag): the frame pointer of the frame that
    // installed the newest prompt with TAG, or #f.
    prim!(b, "%stack-prompt-fp", 2, 2, 0, |c, a| {
        let w = slice("%stack-prompt-fp", a[0])?;
        let found = |e: &Entry| e.kind == DS_PROMPT && e.a == a[1] && e.fp < w.len();
        Ok(if a[0].is_fix() {
            me().cx.dynstack.iter().rev().find(|e| found(e)).map_or(FALSE, |e| fix(e.fp))
        } else {
            (0..cont_m(a[0])).rev().map(|i| cont_entry(a[0], i)).find(found).map_or(FALSE, |e| fix(e.fp))
        })
    });
    // VM hooks (vm.c).  (%vm-trace-level), (%vm-set-trace-level! n):
    // hooks fire for the calling thread while the level is positive.
    prim!(b, "%vm-trace-level", 0, 0, 0, |c, a| Ok(Value::fix(me().trace_level)));
    prim!(b, "%vm-set-trace-level!", 1, 1, 0, |c, a| {
        if !a[0].is_fix() {
            return Err(Error::wrong_type("set-vm-trace-level!", 1, "integer", a[0]));
        }
        let t = me();
        t.trace_level = a[0].fix_val();
        // The engines look at the level at the next poll.
        t.poll.store(1, std::sync::atomic::Ordering::Relaxed);
        Ok(crate::object::UNSPECIFIED)
    });
    // (%vm-set-hooks! mask): which hooks have procedures (1 apply,
    // 2 return, 4 next, 8 abort).
    prim!(b, "%vm-set-hooks!", 1, 1, 0, |c, a| {
        me().hooks = if a[0].is_fix() { a[0].fix_val() as u8 } else { 0 };
        Ok(crate::object::UNSPECIFIED)
    });
    // (%vm-hook-frame): K of the frame the running hooks are for (its
    // header H is the same number), or #f.
    prim!(b, "%vm-hook-frame", 0, 0, 0, |c, a| Ok(me().hook_runs.last().map_or(FALSE, |r| fix(r.fp))));
    // (%procedure-function proc): the function id of a closure, or #f.
    prim!(b, "%procedure-function", 1, 1, 0, |c, a| {
        Ok(if o::is_closure(a[0]) { fix(o::closure_code(a[0]) as usize) } else { FALSE })
    });
    prim!(b, "%function-count", 0, 0, 0, |c, a| Ok(fix(code::table().len())));
    prim!(b, "%function-name", 1, 1, ALLOCATES, |c, a| {
        let id = if a[0].is_fix() { a[0].fix_val() } else { -1 };
        Ok(u32::try_from(id).ok().and_then(code::try_full).map_or(FALSE, |f| f.name))
    });
    // (%function-places id) => ((pc . entry?) ...): where a breakpoint can
    // stop, in order. ENTRY?: a clause has just taken its arguments.
    prim!(b, "%function-places", 1, 1, ALLOCATES, |c, a| {
        let id = if a[0].is_fix() { a[0].fix_val() } else { -1 };
        let Some(f) = u32::try_from(id).ok().and_then(code::try_full) else { return Ok(o::NIL) };
        // The debug engine runs no hook before an instruction that takes
        // arguments or values, and a loop's poll has a label of its own.
        let stops = |&(pc, poll): &(u32, bool)| {
            let ins = &f.code[pc as usize];
            if poll { matches!(ins, I::Enter) } else { !matches!(ins, I::Enter | I::Arity { .. } | I::ArityKw { .. } | I::Recv { .. } | I::Recv1 { .. }) }
        };
        let mut l: Vec<_> = f.maps().places().filter(stops).collect();
        l.sort();
        let l: Vec<Value> = l.into_iter().map(|(pc, entry)| o::cons(fix(pc as usize), Value::bool(entry))).collect();
        Ok(o::list(&l))
    });
    // (%function-stop! id pc): the frame of the function stops there, in
    // every thread, and `%rvm-run-hooks' calls the stop procedure.
    prim!(b, "%function-stop!", 2, 2, 0, |c, a| {
        let f = if a[0].is_fix() { u32::try_from(a[0].fix_val()).ok().and_then(code::try_full) } else { None };
        if let (Some(f), true) = (f, a[1].is_fix()) {
            f.stops.add(a[1].fix_val() as u32);
        }
        Ok(crate::object::UNSPECIFIED)
    });
    // (%function-references id): see `references`.
    prim!(b, "%function-references", 1, 1, ALLOCATES, |c, a| {
        let id = if a[0].is_fix() { a[0].fix_val() } else { -1 };
        Ok(o::list(&u32::try_from(id).map(references).unwrap_or_default()))
    });
    prim!(b, "%continuation?", 1, 1, ALLOCATES, |c, a| Ok(Value::bool(o::is(a[0], o::T_CONT))));
    // A primitive's index in the registry, and back.
    prim!(b, "%primitive-index", 1, 1, ALLOCATES, |c, a| {
        Ok(if o::is(a[0], o::T_PRIM) { fix(o::prim_id(a[0]) as usize) } else { FALSE })
    });
    prim!(b, "%primitive-ref", 1, 1, 0, |c, a| {
        let objects = &crate::runtime::registry().objects;
        let i = if a[0].is_fix() { a[0].fix_val() as usize } else { usize::MAX };
        Ok(objects.get(i).copied().unwrap_or(FALSE))
    });
    // (%function-debug id) -> #(name properties code-length sources
    // arities clauses bindings), or #f when there is no such function.
    //   sources:  (#(pc file line column) ...)
    //   arities:  (#(required optional rest keywords allow-other-keys?) ...)
    //   clauses:  ((pc . index-in-arities) ...)
    //   bindings: (#(pc slot name) ...)
    prim!(b, "%function-debug", 1, 1, ALLOCATES, |c, a| {
        let id = if a[0].is_fix() { a[0].fix_val() } else { -1 };
        let Some(f) = u32::try_from(id).ok().and_then(code::try_full) else { return Ok(FALSE) };
        let d = Dbg::decode(f.dbg);
        let mut files: Vec<Value> = Vec::new();
        // The kernel's procedures are C in Guile, with no source: the
        // compiler's arity warning reads a procedure's source file, and an
        // installed kernel names one of the machine that built it.
        let kernel = id < code::KERNEL_END.load(std::sync::atomic::Ordering::Relaxed) as i64;
        let srcs: Vec<Value> = d
            .srcs
            .iter()
            .filter(|_| !kernel)
            .map(|&(pc, file, line, col)| {
                let file = file as usize;
                if files.len() <= file {
                    files.resize(file + 1, FALSE);
                }
                if files[file] == FALSE {
                    files[file] = o::string(d.strs.get(file).map_or("", |s| s));
                }
                o::vector(&[fix(pc as usize), files[file], fix(line as usize), fix(col as usize)])
            })
            .collect();
        let names = |l: &[u32]| o::list(&l.iter().map(|&n| sym(&d, n)).collect::<Vec<_>>());
        let arities: Vec<Value> = d
            .arities
            .iter()
            .map(|ar| {
                let kws: Vec<Value> = ar.kws.iter().map(|&(k, s)| o::cons(o::keyword(sym(&d, k)), fix(s as usize))).collect();
                o::vector(&[
                    names(&ar.req),
                    names(&ar.opt),
                    ar.rest.map_or(FALSE, |r| sym(&d, r)),
                    o::list(&kws),
                    Value::bool(ar.allow_other_keys),
                ])
            })
            .collect();
        let clauses: Vec<Value> = d.clauses.iter().map(|&(pc, i)| o::cons(fix(pc as usize), fix(i as usize))).collect();
        let binds: Vec<Value> = d.binds.iter().map(|&(pc, s, n)| o::vector(&[fix(pc as usize), fix(s as usize), sym(&d, n)])).collect();
        Ok(o::vector(&[
            f.name,
            f.props,
            fix(f.code.len()),
            o::list(&srcs),
            o::list(&arities),
            o::list(&clauses),
            o::list(&binds),
        ]))
    });
}
