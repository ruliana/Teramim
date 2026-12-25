//! Stack walking (kernel): which stack words hold values, from the stack
//! maps. Used by the collector for a stopped thread and for continuation
//! slices. Frames are linked by relative deltas, so the same walk works on
//! the live stack and on a copied slice.

use super::thread::*;
use crate::object::{Fluids, Value};
use crate::code::{self, StackMaps, bytecode::*};

/// Walk frame links downward. `h` is the frame pointer of a callee whose
/// header (`delta`, return address) is at `w[h-2]`, `w[h-1]`. For each
/// caller frame `fp` (with `fp >= lo + 2`) calls `visit(fp, h)`, where
/// `w[h-1]` is the return address into `fp`.
pub fn walk_links(w: *mut u64, mut h: usize, lo: usize, visit: &mut dyn FnMut(usize, usize)) {
    while h >= lo + 2 {
        let delta = unsafe { *w.add(h - 2) } as usize;
        if delta == 0 || h < lo + 2 + delta {
            break;
        }
        let fp = h - delta;
        visit(fp, h);
        h = fp;
    }
}

/// The live-slot map of a frame suspended with return address `ra`.
#[inline]
pub(super) fn frame_map(ra: u64) -> Option<(&'static StackMaps, &'static [u64])> {
    let func = (ra >> 32) as u32;
    let pc = (ra & RA_PC_MASK) as u32;
    let f = code::get(func);
    if ra & (RA_RAISE | RA_GENERIC) == RA_GENERIC {
        // Interrupted at a safepoint poll to run asyncs, or at the start
        // of a label to run VM hooks: both have exact maps.
        let m = f.maps.at_poll(pc).or_else(|| if ra & RA_HOOKED != 0 { f.maps.at_label(pc) } else { None });
        return match m {
            Some(m) => Some((&f.maps, m)),
            None => panic!("no poll map for {} at pc {}", crate::printer::to_string(f.name, true), pc),
        };
    }
    if ra & RA_RAISE != 0 {
        if pc as u64 == RA_PC_MASK {
            return None;
        }
        return f.maps.at_pc(pc).map(|m| (&f.maps, m));
    }
    match f.maps.at_call(pc) {
        Some(m) => Some((&f.maps, m)),
        None => panic!("no stack map for {} at return pc {}", crate::printer::to_string(f.name, true), pc),
    }
}

/// Visit the value slots (as word indices) of every frame below the header
/// at `w[h-2]`.
fn visit_frames(w: *mut u64, h: usize, lo: usize, f: &mut dyn FnMut(usize)) {
    walk_links(w, h, lo, &mut |fp, h| {
        let ra = unsafe { *w.add(h - 1) };
        if (ra >> 32) as u32 == RETURN_TOP {
            // Returned values that a return hook looks at.
            for i in 0..(ra & RA_PC_MASK) as usize {
                f(fp + i);
            }
        } else if (ra >> 32) as u32 == NATIVE_TOP {
            // A blocking primitive that native code called back from
            // (`run::call_from_native`): its arguments.
            for i in 1..=(ra & RA_PC_MASK) as usize {
                f(fp + i);
            }
        } else if let Some((_, m)) = frame_map(ra) {
            for s in StackMaps::slots(m) {
                f(fp + s);
            }
        }
    });
}

/// Visit the value slots of a continuation slice of `n` words whose last
/// two words are the capture call's header.
pub fn walk_slice(base: *mut u64, n: usize, f: &mut dyn FnMut(usize)) {
    visit_frames(base, n, 0, f);
}

/// Visit the roots of a context that is not running: the frames below
/// the header at `top` (0: no frames yet) and its dynamic state.
pub fn scan_context(cx: &mut Context, top: usize, f: &mut dyn FnMut(*mut u64)) {
    let st = cx.stack;
    visit_frames(st, top, 0, &mut |i| f(unsafe { st.add(i) }));
    scan_dynstack(cx, f);
    cx.fluids.scan(f);
}

fn scan_dynstack(cx: &mut Context, f: &mut dyn FnMut(*mut u64)) {
    for e in cx.dynstack.iter_mut() {
        f(&mut e.a as *mut _ as *mut u64);
        if e.kind != DS_PROMPT {
            f(&mut e.b as *mut u64);
            f(&mut e.c as *mut u64);
        }
    }
}

/// The dynamic states of a thread, whose fluids are weak: `scan_thread`
/// visits the values, and `forget_fluids` ends the marking.
fn states(t: &mut Thread) -> impl Iterator<Item = &mut Fluids> {
    let saved = t.tasks.iter_mut().flat_map(|s| [&mut s.fluids, &mut s.locals]);
    [&mut t.cx.fluids, &mut t.locals].into_iter().chain(saved)
}

/// Take the fluids that did not survive a collection out of a thread's
/// states.
pub fn forget_fluids(tp: *mut u8, live: &dyn Fn(Value) -> bool) {
    states(unsafe { &mut *(tp as *mut Thread) }).for_each(|s| s.forget(live));
}

/// Visit every root slot of a thread stopped at a safepoint poll.
pub fn scan_thread(tp: *mut u8, f: &mut dyn FnMut(*mut u64)) {
    let t = unsafe { &mut *(tp as *mut Thread) };
    let st = t.cx.stack;
    if t.func == NATIVE_TOP {
        // A blocking primitive's frame: its arguments, then its callers.
        for i in 1..=t.native_nargs {
            f(unsafe { st.add(t.fp + i) });
        }
        visit_frames(st, t.fp, 0, &mut |i| f(unsafe { st.add(i) }));
    } else if t.func != u32::MAX {
        let fun = code::get(t.func);
        let m = fun
            .maps
            .at_poll(t.pc)
            .unwrap_or_else(|| panic!("no poll map for {} at pc {}", crate::printer::to_string(fun.name, true), t.pc));
        for s in StackMaps::slots(m) {
            f(unsafe { st.add(t.fp + s) });
        }
        visit_frames(st, t.fp, 0, &mut |i| f(unsafe { st.add(i) }));
    }
    scan_dynstack(&mut t.cx, f);
    states(t).for_each(|s| s.scan_values(f));
    f(&mut t.ctx.busy_buffer.0 as *mut u64);
    for w in t.latent.iter_mut() {
        f(w as *mut u64);
    }
    // Fibers: the one running, and the resumers suspended under it.
    if t.fiber != 0 {
        f(&mut t.fiber as *mut u64);
    }
    if t.fiber_val != 0 {
        f(&mut t.fiber_val as *mut u64);
    }
    if t.sched_slot != 0 {
        f(&mut t.sched_slot as *mut u64);
    }
    for s in t.fiber_saves.iter_mut() {
        scan_context(&mut s.cx, s.nfp, f);
        if s.fiber != 0 {
            f(&mut s.fiber as *mut u64);
        }
    }
}

/// Process-wide roots: top-level variables, registered roots, running
/// threads. Code constants are immortal.
pub fn scan_globals(f: &mut dyn FnMut(*mut u64)) {
    super::globals::globals().scan(f);
    crate::object::scan_roots(f);
    crate::runtime::threads::scan_roots(f);
}
