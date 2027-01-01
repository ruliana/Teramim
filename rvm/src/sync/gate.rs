//! The gate that every lock of the runtime is behind: who holds or wants a
//! lock is inside, and `close` waits until nobody is.
//!
//! Compiled twice: for the program, and by `sync`'s tests with Loom's atomics.

use super::atomic::{AtomicBool, AtomicUsize, pause};
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};

/// One part of the count, in a cache line of its own: each thread counts in
/// one, so threads that take different locks do not meet here.
#[repr(align(128))]
pub struct Part(pub AtomicUsize);

pub struct Gate<const N: usize> {
    pub closed: AtomicBool,
    pub inside: [Part; N],
}

impl<const N: usize> Gate<N> {
    /// Counted first, then the look. `close` adds to the same count: it finds
    /// this thread in there, or this thread comes after it and sees `closed`.
    #[inline(always)]
    pub fn enter(&self, part: usize) {
        loop {
            self.inside[part].0.fetch_add(1, Acquire);
            if !self.closed.load(Relaxed) {
                return;
            }
            self.leave(part);
            while self.closed.load(Relaxed) {
                pause();
            }
        }
    }
    /// For who is inside already: the gate does not stop it.
    pub fn also(&self, part: usize) {
        self.inside[part].0.fetch_add(1, Relaxed);
    }
    #[inline(always)]
    pub fn leave(&self, part: usize) {
        self.inside[part].0.fetch_sub(1, Release);
    }
    pub fn close(&self) {
        self.closed.store(true, Relaxed);
        for p in &self.inside {
            let mut n = p.0.fetch_add(0, AcqRel);
            while n != 0 {
                pause();
                n = p.0.load(Acquire);
            }
        }
    }
    pub fn open(&self) {
        self.closed.store(false, Release);
    }
    /// In the child of a fork: who was about to look is gone.
    pub fn alone(&self) {
        for p in &self.inside {
            p.0.store(0, Relaxed);
        }
    }
}
