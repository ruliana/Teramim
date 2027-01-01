//! One step: a store and the publishing it causes, a pin and what it finds.
//!
//! The only code that decides whether an object is shared and then writes to
//! it. `tree` says what an object is; the order of the operations is here,
//! over `Cell`, so that the tests below run this same code under Loom, with
//! the interleavings and the reorderings of the C11 memory model.

use std::sync::atomic::Ordering::{self, Acquire, Relaxed, Release, SeqCst};

/// A shared word: a slot of an object, or the word with its pin bit.
pub trait Cell {
    fn load(&self, o: Ordering) -> u64;
    fn store(&self, x: u64, o: Ordering);
    fn fetch_or(&self, x: u64, o: Ordering) -> u64;
    fn fetch_and(&self, x: u64, o: Ordering) -> u64;
    fn fence();
}

impl Cell for std::sync::atomic::AtomicU64 {
    #[inline(always)]
    fn load(&self, o: Ordering) -> u64 {
        self.load(o)
    }
    #[inline(always)]
    fn store(&self, x: u64, o: Ordering) {
        self.store(x, o)
    }
    #[inline(always)]
    fn fetch_or(&self, x: u64, o: Ordering) -> u64 {
        self.fetch_or(x, o)
    }
    #[inline(always)]
    fn fetch_and(&self, x: u64, o: Ordering) -> u64 {
        self.fetch_and(x, o)
    }
    #[inline(always)]
    fn fence() {
        std::sync::atomic::fence(SeqCst)
    }
}

/// The objects that can be shared, by address.
pub trait Objects {
    type Cell: Cell;
    /// The word and the bit of the object's pin; None: it never needs one
    /// (not a heap object, or in a global heap).
    fn pin(&self, a: u64) -> Option<(&Self::Cell, u64)>;
    fn slots(&self, a: u64, f: &mut dyn FnMut(&Self::Cell));
    /// Whether `a` is in a global heap now.
    fn global(&self, a: u64) -> bool;
    /// `a` got its pin from this call.
    fn pinned(&mut self, a: u64);
}

pub fn is_pinned<O: Objects>(h: &O, a: u64) -> bool {
    h.pin(a).is_some_and(|(w, bit)| w.load(Acquire) & bit != 0)
}

/// Whether other tasks may hold `a`. The pin first, then the heap: `join`
/// does the opposite, so one of the two says yes at any moment.
#[inline(always)]
pub fn is_shared<O: Objects>(h: &O, a: u64) -> bool {
    is_pinned(h, a) || h.global(a)
}

/// A heap joins a global one: `link` makes its objects global, and only then
/// do they lose their pins.
pub fn join<'a, C: Cell + 'a>(link: impl FnOnce(), between: fn(), pins: impl Iterator<Item = (&'a C, u64)>) {
    link();
    between();
    for (w, bit) in pins {
        w.fetch_and(!bit, Release);
    }
}

/// The first entry of a chain that threads share. Nothing else stores one.
pub trait Head {
    fn first(&self) -> u64;
    /// `to` in the place of `from`, in one step; false if `from` is not first.
    fn swap(&self, from: u64, to: u64) -> bool;
}

/// Put `entry` in front of a chain. `next` stores what comes after it.
pub fn push(head: &impl Head, entry: u64, next: impl Fn(u64)) {
    loop {
        let first = head.first();
        next(first);
        if head.swap(first, entry) {
            return;
        }
    }
}

/// Take the first entry of a chain: each goes to one. (An entry must not
/// come back while a `pop` runs.)
pub fn pop(head: &impl Head, end: u64, next: impl Fn(u64) -> u64) -> Option<u64> {
    loop {
        let first = head.first();
        if first == end {
            return None;
        }
        if head.swap(first, next(first)) {
            return Some(first);
        }
    }
}

/// Store the reference `x` into a slot: who reads it there sees what `x` was
/// filled with.
#[inline(always)]
pub fn write<C: Cell>(slot: &C, x: u64) {
    slot.store(x, Release);
}

/// Store `x` into an object `obj` that other tasks may share meanwhile, by
/// `write`. A pin of `obj` came before the first look, or finds `x` in the
/// slot, or is found by the second look.
pub fn store<O: Objects, T>(h: &mut O, obj: u64, x: u64, between: fn(), write: impl FnOnce() -> T) -> T {
    if is_pinned(h, obj) {
        pin(h, x);
    }
    between();
    let r = write();
    O::Cell::fence();
    if is_pinned(h, obj) {
        pin(h, x);
    }
    r
}

/// Pin `x` and everything reachable from it. The bit first, then the slots:
/// see `store`.
pub fn pin<O: Objects>(h: &mut O, x: u64) {
    let mut stack = vec![x];
    while let Some(a) = stack.pop() {
        let new = h.pin(a).is_some_and(|(w, bit)| w.load(Relaxed) & bit == 0 && w.fetch_or(bit, SeqCst) & bit == 0);
        if new {
            h.pinned(a);
            h.slots(a, &mut |s| stack.push(s.load(SeqCst)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loom::sync::atomic::{AtomicU64, fence};
    use loom::sync::Arc;
    use loom::thread;

    /// (Loom takes SeqCst loads for Acquire ones: the fence says the rest.)
    impl Cell for AtomicU64 {
        fn load(&self, o: Ordering) -> u64 {
            if o == SeqCst {
                fence(SeqCst);
            }
            self.load(if o == SeqCst { Acquire } else { o })
        }
        fn store(&self, x: u64, o: Ordering) {
            self.store(x, o)
        }
        fn fetch_or(&self, x: u64, o: Ordering) -> u64 {
            self.fetch_or(x, o)
        }
        fn fetch_and(&self, x: u64, o: Ordering) -> u64 {
            self.fetch_and(x, o)
        }
        fn fence() {
            fence(SeqCst)
        }
    }

    /// Objects 1..=N of one slot each, a pin word each. They are in one heap,
    /// global once `joined` is 1.
    const N: usize = 3;
    struct Heap {
        slot: [AtomicU64; N],
        pin: [AtomicU64; N],
        joined: AtomicU64,
    }
    #[derive(Clone)]
    struct Task(Arc<Heap>);
    impl Objects for Task {
        type Cell = AtomicU64;
        fn pin(&self, a: u64) -> Option<(&AtomicU64, u64)> {
            (a != 0 && !self.global(a)).then(|| (&self.0.pin[a as usize - 1], 1))
        }
        fn slots(&self, a: u64, f: &mut dyn FnMut(&AtomicU64)) {
            f(&self.0.slot[a as usize - 1])
        }
        fn global(&self, _: u64) -> bool {
            // (No fence here: it would hide one that `store` lacks.)
            self.0.joined.load(Acquire) == 1
        }
        fn pinned(&mut self, _: u64) {}
    }
    impl Task {
        fn new() -> Task {
            let words = || std::array::from_fn(|_| AtomicU64::new(0));
            Task(Arc::new(Heap { slot: words(), pin: words(), joined: AtomicU64::new(0) }))
        }
        fn set(&mut self, obj: u64, x: u64) {
            let h = self.0.clone();
            store(self, obj, x, || (), || write(&h.slot[obj as usize - 1], x));
        }
        /// What a pinned object refers to is pinned.
        fn check(&self) {
            for a in 1..=N as u64 {
                let x = Cell::load(&self.0.slot[a as usize - 1], Acquire);
                assert!(!is_pinned(self, a) || x == 0 || is_pinned(self, x), "{a} is pinned, {x} in it is not");
            }
        }
    }

    /// Runs `tasks` at once on objects made before, then looks at the pins:
    /// two in every interleaving, three in those where a thread is stopped
    /// at most three times.
    fn together(before: fn(&mut Task), tasks: &'static [fn(&mut Task)]) {
        let mut model = loom::model::Builder::new();
        model.preemption_bound = (tasks.len() > 2).then_some(3);
        model.check(move || {
            let mut t = Task::new();
            before(&mut t);
            let all: Vec<_> = tasks.iter().map(|f| (f, t.clone())).map(|(f, mut t)| thread::spawn(move || f(&mut t))).collect();
            all.into_iter().for_each(|j| j.join().unwrap());
            t.check();
        });
    }

    #[test]
    fn a_store_meets_a_pin() {
        together(|_| (), &[|t| t.set(1, 2), |t| pin(t, 1)]);
    }

    #[test]
    fn stores_in_a_chain_meet_a_pin() {
        together(|t| t.set(1, 2), &[|t| t.set(2, 3), |t| pin(t, 1)]);
    }

    #[test]
    fn two_pins_meet_a_store() {
        together(|t| t.set(1, 2), &[|t| t.set(2, 3), |t| pin(t, 1), |t| pin(t, 2)]);
    }

    /// An object that is pinned stays shared while its heap joins a global one.
    #[test]
    fn a_heap_joins_a_global_one() {
        loom::model(|| {
            let mut t = Task::new();
            pin(&mut t, 1);
            let h = t.0.clone();
            let j = thread::spawn(move || join(|| h.joined.store(1, SeqCst), || (), [(&h.pin[0], 1)].into_iter()));
            assert!(is_shared(&t, 1));
            j.join().unwrap();
            assert!(is_shared(&t, 1));
        });
    }

    /// Two threads put one entry each in a chain and take one: none is lost,
    /// none is given twice.
    #[test]
    fn threads_share_a_chain() {
        struct Chain([AtomicU64; 3]); // the head, then the next of 1 and of 2
        impl Head for Chain {
            fn first(&self) -> u64 {
                self.0[0].load(Acquire)
            }
            fn swap(&self, from: u64, to: u64) -> bool {
                self.0[0].compare_exchange(from, to, SeqCst, SeqCst).is_ok()
            }
        }
        impl Chain {
            fn push(&self, e: u64) {
                push(self, e, |n| self.0[e as usize].store(n, Relaxed));
            }
            fn pop(&self) -> Option<u64> {
                pop(self, 0, |e| self.0[e as usize].load(Relaxed))
            }
        }
        for take_together in [false, true] {
            loom::model(move || {
                let c = Arc::new(Chain(std::array::from_fn(|_| AtomicU64::new(0))));
                let d = c.clone();
                if take_together {
                    c.push(1);
                    c.push(2);
                }
                let j = thread::spawn(move || if take_together { d.pop() } else { d.push(1); None });
                let mine = if take_together { c.pop() } else { c.push(2); None };
                let mut all: Vec<u64> = [mine, j.join().unwrap(), c.pop(), c.pop()].into_iter().flatten().collect();
                all.sort();
                assert_eq!(all, [1, 2]);
            });
        }
    }

    /// Who finds `x` in a slot finds it filled.
    #[test]
    fn what_is_read_was_written() {
        loom::model(|| {
            let t = Task::new();
            let mut maker = t.clone();
            let j = thread::spawn(move || {
                maker.0.slot[1].store(7, Relaxed);
                maker.set(1, 2);
            });
            // (Loom knows no address dependency, as TSan: Acquire.)
            if Cell::load(&t.0.slot[0], Acquire) == 2 {
                assert_eq!(Cell::load(&t.0.slot[1], Relaxed), 7);
            }
            j.join().unwrap();
        });
    }
}
