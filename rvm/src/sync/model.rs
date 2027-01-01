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

/// Two threads with a lock each, and a fork: it finds neither inside.
#[test]
fn nobody_is_inside_a_closed_gate() {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.max_branches = 20_000;
    model.check(|| {
        let gate = Arc::new(gate::Gate::<2> {
            closed: atomic::AtomicBool::new(false),
            inside: std::array::from_fn(|_| gate::Part(atomic::AtomicUsize::new(0))),
        });
        let work = Arc::new([Count::new(0), Count::new(0)]);
        let threads: Vec<_> = (0..2)
            .map(|i| {
                let (gate, work) = (gate.clone(), work.clone());
                thread::spawn(move || {
                    gate.enter(i);
                    work[i].store(1, Relaxed);
                    work[i].store(2, Relaxed);
                    gate.leave(i);
                })
            })
            .collect();
        gate.close();
        let seen: Vec<_> = work.iter().map(|w| w.load(Relaxed)).collect();
        assert!(!seen.contains(&1), "half a critical section in the child");
        thread::yield_now();
        let again: Vec<_> = work.iter().map(|w| w.load(Relaxed)).collect();
        assert_eq!(seen, again, "a lock taken through a closed gate");
        gate.open();
        threads.into_iter().for_each(|t| t.join().unwrap());
    });
}
