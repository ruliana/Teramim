//! Who may touch a heap: its `Own`. Here only is one made, with the heap.

use super::handshake::Stopped;
use super::tree::{Alloc, HeapRec, NO_ALLOC};
use std::cell::UnsafeCell;

/// The right to allocate in a heap, to merge it and to continue in it: the
/// task that made the heap has it. There is one for each heap, and it moves:
/// into the thread's `Mutator` (the heap its task runs in), into what a
/// thread keeps of a task it suspended, or into the heap below of the same
/// task. So a task cannot fold into the heap of another one, or touch its
/// bump pointer: it has nothing to do it with.
#[repr(transparent)]
pub struct Own(std::ptr::NonNull<HeapRec>);

impl Own {
    pub(super) fn new(h: HeapRec) -> Own {
        Own(std::ptr::NonNull::from(Box::leak(Box::new(h))))
    }
    pub(super) fn ptr(&self) -> *mut HeapRec {
        self.0.as_ptr()
    }
    pub(super) fn rec(&self) -> &'static HeapRec {
        // SAFETY: a record lives until it has merged, which takes its `Own`,
        // and a global collection ran.
        unsafe { self.0.as_ref() }
    }
    pub(super) fn alloc(&mut self) -> &mut Alloc {
        // SAFETY: there is one `Own`, and no collector runs beside it.
        unsafe { &mut *self.rec().private.alloc.get() }
    }
    /// The heap where the task continues once this one has merged into it.
    /// None: a base, whose parent belongs to the task that made the fork (or
    /// that has no parent).
    pub(super) fn above(&mut self) -> &mut Option<Own> {
        // SAFETY: as `alloc`.
        unsafe { &mut *self.rec().private.above.get() }
    }
    /// The heap that the task started in.
    pub(super) fn base(&mut self) -> &'static HeapRec {
        let h = self.rec();
        self.above().as_mut().map_or(h, Own::base)
    }
}

/// What only the holder of a heap's `Own` touches, and a collector that
/// stopped the world.
pub(super) struct Private {
    alloc: UnsafeCell<Alloc>,
    above: UnsafeCell<Option<Own>>,
}

impl Private {
    pub(super) fn new(above: Option<Own>) -> Private {
        Private { alloc: UnsafeCell::new(NO_ALLOC), above: UnsafeCell::new(above) }
    }
    /// (A collector takes every free part anew.)
    pub(super) fn forget_holes(&self, _: &Stopped) {
        // SAFETY: no thread runs that has the heap's `Own`.
        unsafe { *self.alloc.get() = NO_ALLOC };
    }
}
