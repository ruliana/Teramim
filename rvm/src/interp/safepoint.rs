//! Safepoint slow path (kernel). The thread has published its top frame
//! (`t.fp`, `t.func`, `t.pc` at an `Enter` or `Loop`); every slot the poll
//! map names holds a value, so the collector can scan the stack exactly.

use super::thread::Thread;
use crate::heap;
use std::sync::atomic::Ordering::{Relaxed, SeqCst};

/// Called at every slow-path poll (the scheduler's heartbeat, 10.5).
static POLL_HOOK: crate::sync::OnceLock<fn(&mut Thread)> = crate::sync::OnceLock::new();

pub fn set_poll_hook(f: fn(&mut Thread)) {
    let _ = POLL_HOOK.set(f);
}

/// Run the collections asked for: `t` is this thread, at a poll or in a
/// blocking primitive.
pub fn collect(t: &mut Thread) {
    heap::safepoint(t as *mut Thread as *mut u8);
    t.trim_stacks();
}

#[cold]
#[inline(never)]
/// Returns whether the thread has asyncs to run now: the caller then
/// raises `Error::Interrupt` at the poll.
pub fn poll_slow(t: &mut Thread) -> bool {
    crate::sync::assert_quiet();
    // (Not a plain store: what a thread did before it set the flag that this
    // clears is seen below.)
    t.poll.swap(if t.trace_level > 0 { 1 } else { 0 }, SeqCst);
    super::schedule::event(t);
    if let Some(h) = POLL_HOOK.get() {
        h(t);
    }
    collect(t);
    if !t.intr.has_notice() || crate::runtime::asyncs::blocked(t) {
        return false;
    }
    // In a guard asyncs wait for its end: every poll until then asks again.
    // (The guard first: an async may arrive between two looks at `intr`.)
    if t.cx.in_guard() {
        if t.intr.pending() {
            t.poll.store(1, Relaxed);
        }
        return false;
    }
    t.intr.noticed()
}
