//! Safepoint slow path (kernel). The thread has published its top frame
//! (`t.fp`, `t.func`, `t.pc` at an `Enter` or `Loop`); every slot the poll
//! map names holds a value, so the collector can scan the stack exactly.

use super::thread::Thread;
use crate::heap;
use std::sync::atomic::Ordering::{Relaxed, SeqCst};

/// GC stress mode (`RVM_GC_STRESS=N`): collect at every N-th safepoint
/// poll. Every poll takes the slow path.
/// Stress collections start once the program runs (boot-9 is not
/// stressed unless `RVM_GC_STRESS_BOOT` is set).
pub static STRESS_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn stress() -> Option<u64> {
    static S: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        std::env::var("RVM_GC_STRESS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&n: &u64| n > 0)
    })
}

/// Local-collection stress (`RVM_LOCAL_GC_STRESS=N`, property P15): in
/// parallel mode a task collects its own heap at every N-th poll.
pub fn local_stress() -> Option<u64> {
    static S: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        std::env::var("RVM_LOCAL_GC_STRESS").ok().and_then(|s| s.parse().ok()).filter(|&n: &u64| n > 0)
    })
}

/// Seeded random scheduler (`RVM_SCHED_SEED=N`, property P8): every poll
/// takes the slow path, which yields or sleeps briefly at random, so thread
/// interleavings vary with the seed.
pub fn sched_seed() -> Option<u64> {
    static S: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *S.get_or_init(|| std::env::var("RVM_SCHED_SEED").ok().and_then(|s| s.parse().ok()))
}

fn sched_step(t: &mut Thread) {
    // xorshift64*
    let mut x = t.rng;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    t.rng = x;
    let r = x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32;
    if r % 16 == 0 {
        std::thread::yield_now();
    } else if r % 251 == 0 {
        std::thread::sleep(std::time::Duration::from_micros(r % 200));
    }
}

/// Called at every slow-path poll (the scheduler's heartbeat, 10.5).
static POLL_HOOK: std::sync::OnceLock<fn(&mut Thread)> = std::sync::OnceLock::new();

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
    // (Not a plain store: what a thread did before it set the flag that this
    // clears is seen below.)
    t.poll.swap(if t.sticky_poll || t.trace_level > 0 { 1 } else { 0 }, SeqCst);
    if super::det::on() {
        t.poll.store(1, Relaxed);
        super::det::at_poll(t);
    }
    if let Some(h) = POLL_HOOK.get() {
        h(t);
    }
    if sched_seed().is_some() {
        t.poll.store(1, Relaxed);
        sched_step(t);
    }
    if let Some(n) = local_stress() {
        t.poll.store(1, Relaxed);
        t.polls += 1;
        if t.polls % n == 0 {
            heap::request_local_collection();
        }
    }
    if let Some(n) = stress() {
        t.poll.store(1, Relaxed);
        t.polls += 1;
        if t.polls % n == 0 && STRESS_ACTIVE.load(Relaxed) {
            heap::request_collection();
        }
    }
    collect(t);
    if crate::runtime::asyncs::blocked(t) {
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
