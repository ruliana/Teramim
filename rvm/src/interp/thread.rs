//! Per-thread VM state (J2: fixed layout, safepoint flag at offset 0).
//!
//! The VM stack is a separate allocation owned by the thread (section 3,
//! constraint 4): a fiber could later own its own stack.

use crate::heap;
use crate::object::Value;
use crate::runtime::Ctx;
use std::sync::atomic::AtomicU32;

/// Dynamic-stack entry kinds.
pub const DS_PROMPT: u8 = 1;
pub const DS_WIND: u8 = 2;
pub const DS_FLUID: u8 = 3;

/// One dynamic-stack entry. `a` and `b` hold values except for prompts,
/// where `b` is the frame pointer of the frame that installed the prompt.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub kind: u8,
    pub escape: bool,
    /// Unique per thread; continuations compare entries by id.
    pub id: u64,
    /// Prompt: tag. Wind: winder thunk. Fluid: the fluid.
    pub a: Value,
    /// Prompt: frame pointer (raw). Wind: unwinder thunk. Fluid: saved value.
    pub b: u64,
    /// Prompt: handler return address (function id << 32 | pc).
    pub c: u64,
}

#[repr(C)]
pub struct Thread {
    /// Nonzero: take the safepoint slow path at the next poll.
    pub poll: AtomicU32,
    /// Nonzero while the thread runs a blocking primitive ("in native").
    pub in_native: AtomicU32,
    /// Allocation buffer (offset 8).
    pub mutator: heap::Mutator,
    pub stack: *mut u64,
    pub stack_words: usize,
    /// Published state of the top frame while the thread is stopped at a
    /// safepoint or running a helper.
    pub fp: usize,
    pub func: u32,
    pub pc: u32,
    /// Number of values returned by the last return.
    pub nret: usize,
    pub ctx: Ctx,
    pub dynstack: Vec<Entry>,
    pub next_id: u64,
    /// Deepest stack position seen (property P1).
    pub max_sp: usize,
    /// Machine stack limit for native code.
    pub native_limit: usize,
    /// Slow-path polls taken (GC stress mode).
    pub polls: u64,
}

pub const STACK_WORDS: usize = 1 << 25;

/// VM stack size in words: `RVM_STACK_WORDS` or the default. A small
/// stack makes property P1 (tail calls run in constant space) observable.
fn stack_words() -> usize {
    std::env::var("RVM_STACK_WORDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n: &usize| n >= 1 << 12)
        .unwrap_or(STACK_WORDS)
}

impl Thread {
    pub fn new() -> Box<Thread> {
        let words = stack_words();
        let layout = std::alloc::Layout::array::<u64>(words).unwrap();
        let stack = unsafe { std::alloc::alloc_zeroed(layout) } as *mut u64;
        assert!(!stack.is_null(), "cannot allocate the VM stack");
        let mut t = Box::new(Thread {
            poll: AtomicU32::new(0),
            in_native: AtomicU32::new(0),
            mutator: heap::Mutator::empty(),
            stack,
            stack_words: words,
            fp: 0,
            func: 0,
            pc: 0,
            nret: 0,
            ctx: Ctx::new(),
            dynstack: Vec::new(),
            next_id: 1,
            max_sp: 0,
            native_limit: 0,
            polls: 0,
        });
        if super::safepoint::stress().is_some() {
            t.poll.store(1, std::sync::atomic::Ordering::Relaxed);
        }
        let tp = &mut *t as *mut Thread as *mut u8;
        heap::bind_mutator(&mut t.mutator, tp);
        t
    }

    #[inline(always)]
    pub fn word(&self, i: usize) -> u64 {
        unsafe { *self.stack.add(i) }
    }
    #[inline(always)]
    pub fn set_word(&mut self, i: usize, v: u64) {
        unsafe { *self.stack.add(i) = v }
    }
    #[inline(always)]
    pub fn val(&self, i: usize) -> Value {
        Value(self.word(i))
    }
    pub fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}
