//! Safepoint slow path (kernel). The thread has published its top frame
//! (`t.fp`, `t.func`, `t.pc` at an `Enter` or `Loop`); every slot the poll
//! map names holds a value, so the collector can scan the stack exactly.

use super::thread::Thread;
use crate::heap;
use std::sync::atomic::Ordering::Relaxed;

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

#[cold]
#[inline(never)]
pub fn poll_slow(t: &mut Thread) {
    t.poll.store(0, Relaxed);
    if let Some(n) = stress() {
        t.poll.store(1, Relaxed);
        t.polls += 1;
        if t.polls % n == 0 && STRESS_ACTIVE.load(Relaxed) {
            heap::request_collection();
        }
    }
    heap::safepoint(t as *mut Thread as *mut u8);
}

/// Ask the thread to stop at its next poll (used by the collector and by
/// GC stress mode).
pub fn request(t: &Thread) {
    t.poll.store(1, Relaxed);
}
