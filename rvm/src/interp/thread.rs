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
    /// Highest frame pointer + frame length allowed (stack overflow check).
    pub limit: usize,
    /// Native code: argument count of a pending tail call (status TAILCALL).
    pub nargs: usize,
    /// Native code: function id of a pending known tail call, or u32::MAX.
    pub tail_func: u32,
    /// Lowest stack word a control transfer rewrote (status UNWIND); the
    /// interpreter activation whose entry frame is at or below it resumes.
    pub unwind_base: usize,
    /// 1: return `nret` values from the frame at `fp`. 2: resume `func` at
    /// `pc` in the frame at `fp`.
    pub unwind_kind: u8,
    /// Error raised by native code or a helper (status ERROR or FATAL).
    pub err: Option<crate::runtime::Error>,
    /// Argument count of the raise call `setup_raise` placed.
    pub nargs_raise: usize,
}

pub const STACK_WORDS: usize = 1 << 25;

/// Margin kept free above the deepest frame for raising stack overflow.
pub const STACK_MARGIN: usize = 1 << 16;

pub const UNWIND_RETURN: u8 = 1;
pub const UNWIND_GOTO: u8 = 2;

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
            limit: 0,
            nargs: 0,
            tail_func: u32::MAX,
            unwind_base: 0,
            unwind_kind: 0,
            err: None,
            nargs_raise: 1,
        });
        t.limit = words - STACK_MARGIN.min(words / 4);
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
