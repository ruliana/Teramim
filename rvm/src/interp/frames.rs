//! Frames for debug tools (kernel): what a captured stack says about the
//! calls in it. A stack is a continuation object (`control::capture`), so
//! the frames here are a copy that no running code changes, and the
//! values in them are the ones the collector keeps alive with the stack
//! maps. A frame is named by its continuation and `h`, the index of the
//! header (delta, return address) its callee wrote: the return address
//! says where the frame stopped.
//!
//! Either tier leaves the same frames (native code runs on the VM stack
//! and flushes its registers before a call), so nothing here knows
//! about the JIT.

use super::control::{cont_entry, cont_m, cont_slice};
use super::roots::frame_map;
use super::thread::*;
use crate::code::{self, StackMaps, bytecode::*, debug::Dbg};
use crate::object::{self as o, FALSE, Value};
use crate::prim;
use crate::runtime::{ALLOCATES, Builder, Error, R};

fn fix(x: usize) -> Value {
    Value::fix(x as i64)
}

/// The stack words of continuation `k`.
fn slice(who: &str, k: Value) -> R<&'static [u64]> {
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

fn is_prim(ra: u64) -> bool {
    (ra >> 32) as u32 == NATIVE_TOP
}

/// The slots of a frame that hold values.
fn live_slots(ra: u64) -> Vec<usize> {
    if is_prim(ra) {
        return (0..=(ra & RA_PC_MASK) as usize).collect();
    }
    frame_map(ra).map_or(vec![], |(_, m)| StackMaps::slots(m).collect())
}

fn sym(d: &Dbg, i: u32) -> Value {
    o::intern(d.strs.get(i as usize).map_or("_", |s| s))
}

pub fn register(b: &mut Builder) {
    // (%stack-frames k): the headers of the frames of K, newest first.
    prim!(b, "%stack-frames", 1, 1, ALLOCATES, |c, a| {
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
        Ok(o::list(&hs))
    });
    // (%frame-data k h) -> #(kind function pc fp nlocals), or #f when H
    // is not the header of a frame. KIND is `call' (suspended in the
    // call at PC), `raise' (raised an error at PC; #f when a tail call
    // had replaced the frame), `poll' (interrupted at the poll at PC) or
    // `primitive' (FUNCTION is the primitive itself, not a function id).
    prim!(b, "%frame-data", 2, 2, ALLOCATES, |c, a| {
        let Some((w, fp, ra)) = frame("%frame-data", a[0], a[1])? else { return Ok(FALSE) };
        let pc = (ra & RA_PC_MASK) as usize;
        if is_prim(ra) {
            return Ok(o::vector(&[o::intern("primitive"), Value(w[0]), FALSE, fix(fp), fix(pc + 1)]));
        }
        let func = (ra >> 32) as u32;
        let (kind, pc) = match ra & (RA_RAISE | RA_GENERIC) {
            // The return address is the instruction after the call.
            0 => ("call", fix(pc - 1)),
            RA_GENERIC => ("poll", fix(pc)),
            _ if pc as u64 == RA_PC_MASK => ("raise", FALSE),
            _ => ("raise", fix(pc)),
        };
        let nslots = code::get(func).nslots as usize;
        Ok(o::vector(&[o::intern(kind), fix(func as usize), pc, fix(fp), fix(nslots)]))
    });
    // (%frame-live-slots k h): the slots that hold values, ascending.
    prim!(b, "%frame-live-slots", 2, 2, ALLOCATES, |c, a| {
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
        slice("%stack-prompt-fp", a[0])?;
        Ok((0..cont_m(a[0]))
            .rev()
            .map(|i| cont_entry(a[0], i))
            .find(|e| e.kind == DS_PROMPT && e.a == a[1])
            .map_or(FALSE, |e| fix(e.b as usize)))
    });
    // (%procedure-function proc): the function id of a closure, or #f.
    prim!(b, "%procedure-function", 1, 1, 0, |c, a| {
        Ok(if o::is_closure(a[0]) { fix(o::closure_code(a[0]) as usize) } else { FALSE })
    });
    prim!(b, "%function-count", 0, 0, 0, |c, a| Ok(fix(code::table().len())));
    prim!(b, "%function-name", 1, 1, 0, |c, a| {
        let id = if a[0].is_fix() { a[0].fix_val() } else { -1 };
        Ok(u32::try_from(id).ok().and_then(code::try_get).map_or(FALSE, |f| f.name))
    });
    prim!(b, "%continuation?", 1, 1, 0, |c, a| Ok(Value::bool(o::is(a[0], o::T_CONT))));
    // A primitive's index in the registry, and back.
    prim!(b, "%primitive-index", 1, 1, 0, |c, a| {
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
        let Some(f) = u32::try_from(id).ok().and_then(code::try_get) else { return Ok(FALSE) };
        let d = Dbg::decode(&f.dbg);
        let mut files: Vec<Value> = Vec::new();
        let srcs: Vec<Value> = d
            .srcs
            .iter()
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
