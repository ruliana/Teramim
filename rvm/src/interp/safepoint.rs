//! Safepoint slow path (kernel). The thread has published its top frame
//! (`t.fp`, `t.func`, `t.pc` at an `Enter` or `Loop`); every slot the poll
//! map names holds a value, so the collector can scan the stack exactly.

use super::thread::Thread;
use crate::heap;
use std::sync::atomic::Ordering::Relaxed;

#[cold]
#[inline(never)]
pub fn poll_slow(t: &mut Thread) {
    t.poll.store(0, Relaxed);
    heap::safepoint(t as *mut Thread as *mut u8);
}

/// Ask the thread to stop at its next poll (used by the collector and by
/// GC stress mode).
pub fn request(t: &Thread) {
    t.poll.store(1, Relaxed);
}
