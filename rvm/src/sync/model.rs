//! The gate under Loom.

#[path = "gate.rs"]
#[allow(dead_code)]
mod gate;
mod atomic {
    pub use loom::sync::atomic::{AtomicBool, AtomicUsize};
    pub use loom::thread::yield_now as pause;
}
use loom::sync::Arc;
use loom::sync::atomic::{AtomicUsize as Count, Ordering::Relaxed};
use loom::thread;

/// A thread that takes a lock twice, and a fork: it finds no half of it.
#[test]
fn nobody_is_inside_a_closed_gate() {
    loom::model(|| {
        let gate = Arc::new(gate::Gate::<1> {
            closed: atomic::AtomicBool::new(false),
            inside: [gate::Part(atomic::AtomicUsize::new(0))],
        });
        let work = Arc::new(Count::new(0));
        let thread = {
            let (gate, work) = (gate.clone(), work.clone());
            thread::spawn(move || {
                for i in 0..2 {
                    gate.enter(0);
                    work.store(2 * i + 1, Relaxed);
                    work.store(2 * i + 2, Relaxed);
                    gate.leave(0);
                }
            })
        };
        gate.close();
        let seen = work.load(Relaxed);
        assert!(seen % 2 == 0, "half a critical section in the child");
        thread::yield_now();
        assert_eq!(seen, work.load(Relaxed), "a lock taken through a closed gate");
        gate.open();
        thread.join().unwrap();
    });
}
