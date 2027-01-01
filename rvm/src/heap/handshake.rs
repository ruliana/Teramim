//! The safepoint handshake between the collector and mutator threads, as
//! modeled in `spec/Safepoint.tla`. One mutex and one condition variable;
//! every state change happens under the mutex, which is what makes each
//! TLA+ action atomic. Poll flags are set by the caller of `stop_all`.
//!
//! Under `cfg(test)` the primitives come from `shuttle`, so the tests
//! below run this exact code under a randomized deterministic scheduler.

#[cfg(test)]
use shuttle::sync::{Condvar, Mutex, MutexGuard};
#[cfg(not(test))]
use crate::sync::{Condvar, Mutex, MutexGuard};

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Phase {
    Idle,
    /// A pause was asked for; the threads that the last one held run again
    /// first. A thread that asks for one collection after the other would
    /// otherwise find them still parked, every time.
    Asked,
    Stopping,
    Collecting,
}

struct State {
    phase: Phase,
    /// Threads parked: stopped at a poll, blocked for a GC, or in native.
    parked: usize,
    /// Threads held by a pause that do not run again yet.
    held: usize,
    /// A thread has the `Turn`.
    taken: bool,
    /// Threads that wait for it: they come before a collection, which can
    /// wait for its next poll.
    wanted: usize,
}

pub struct Handshake {
    m: Mutex<State>,
    cv: Condvar,
}

impl Default for Handshake {
    fn default() -> Self {
        Self::new()
    }
}

/// The right to stop the other threads, which one thread has at a time. It
/// keeps it while it waits for them, so it is no lock.
pub struct Turn<'a>(&'a Handshake);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.m.lock().unwrap().taken = false;
        self.0.cv.notify_all();
    }
}

/// Every other thread is stopped: `stop_all` gives it, `resume` takes it.
#[must_use]
pub struct Stopped<'a>(Turn<'a>);

impl Handshake {
    pub fn new() -> Handshake {
        Handshake {
            m: Mutex::new(State {
                phase: Phase::Idle,
                parked: 0,
                held: 0,
                taken: false,
                wanted: 0,
            }),
            cv: Condvar::new(),
        }
    }

    /// Wait out a pause under way.
    fn wait_out<'a>(&'a self, mut g: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let holds = |p| matches!(p, Phase::Stopping | Phase::Collecting);
        if holds(g.phase) {
            g.held += 1;
            while holds(g.phase) {
                g = self.cv.wait(g).unwrap();
            }
            g.held -= 1;
            if g.held == 0 {
                self.cv.notify_all();
            }
        }
        g
    }

    /// In the child of a fork made during a pause: the threads that the pause
    /// held are gone.
    pub fn child(&self) {
        let mut g = self.m.lock().unwrap();
        (g.held, g.wanted) = (0, 0);
    }

    /// The turn to stop the others; None if another thread has it.
    pub fn try_turn(&self) -> Option<Turn<'_>> {
        let mut g = self.m.lock().unwrap();
        if g.taken || g.wanted > 0 {
            return None;
        }
        g.taken = true;
        Some(Turn(self))
    }

    /// The same after the one who has it, in a blocking region.
    pub fn turn(&self) -> Turn<'_> {
        let mut g = self.m.lock().unwrap();
        g.wanted += 1;
        while g.taken {
            g = self.cv.wait(g).unwrap();
        }
        g.wanted -= 1;
        g.taken = true;
        Turn(self)
    }

    /// Collector (`Request` then `StartCollect`): once every thread that
    /// the last pause held runs again, ask them all to stop, then wait
    /// until all `n` are parked.
    /// `n` is read under the mutex, so threads registering or exiting
    /// (which also hold it) cannot skew the count.
    pub fn stop_all<'a>(&self, turn: Turn<'a>, n: impl Fn() -> usize, set_polls: impl Fn()) -> Stopped<'a> {
        let mut g = self.m.lock().unwrap();
        g.phase = Phase::Asked;
        while g.held > 0 {
            g = self.cv.wait(g).unwrap();
        }
        g.phase = Phase::Stopping;
        self.cv.notify_all();
        set_polls();
        while g.parked < n() {
            g = self.cv.wait(g).unwrap();
        }
        g.phase = Phase::Collecting;
        Stopped(turn)
    }

    /// `Spawn`: register a new thread, counted as parked ("native") until
    /// it leaves native code. The caller is itself parked (in native) or
    /// the first thread; `add` runs under the mutex once no pause is under
    /// way, so a collection never sees a half-registered thread.
    pub fn register(&self, parked: bool, add: impl FnOnce()) {
        let mut g = self.wait_out(self.m.lock().unwrap());
        if parked {
            g.parked += 1;
        }
        add();
        self.cv.notify_all();
    }

    /// `Exit`: the thread is in native code; deregister once no pause is
    /// under way.
    pub fn unregister(&self, remove: impl FnOnce()) {
        let mut g = self.wait_out(self.m.lock().unwrap());
        g.parked -= 1;
        remove();
        self.cv.notify_all();
    }

    /// Collector (`Finish`): stopped threads resume.
    pub fn resume(&self, Stopped(turn): Stopped) {
        self.m.lock().unwrap().phase = Phase::Idle;
        drop(turn);
    }

    /// Mutator at a poll (`Poll`): park if a pause is under way or about to
    /// start.
    pub fn park_at_poll(&self) {
        let mut g = self.m.lock().unwrap();
        while g.phase == Phase::Asked {
            g = self.cv.wait(g).unwrap();
        }
        if g.phase == Phase::Idle {
            return;
        }
        g.parked += 1;
        self.cv.notify_all();
        g = self.wait_out(g);
        g.parked -= 1;
    }

    /// How many of `n` threads are not parked.
    pub fn running(&self, n: usize) -> usize {
        n.saturating_sub(self.m.lock().unwrap().parked)
    }

    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.m.lock().unwrap().phase
    }

    /// `EnterNative`: the thread will not touch the heap until
    /// `leave_native`.
    pub fn enter_native(&self) {
        let mut g = self.m.lock().unwrap();
        g.parked += 1;
        self.cv.notify_all();
    }

    /// `LeaveNative1` and `LeaveNative2`: wait out a pause under way.
    pub fn leave_native(&self) {
        let mut g = self.wait_out(self.m.lock().unwrap());
        g.parked -= 1;
    }

}

#[cfg(test)]
mod tests {
    //! The safepoint test under a deterministic scheduler (section 7.3):
    //! the properties of `Safepoint.tla`, checked on this code.
    use super::*;
    use shuttle::sync::Arc;
    use shuttle::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use shuttle::thread;

    const MUTATORS: usize = 3;

    fn scenario() {
        let hs = Arc::new(Handshake::new());
        let polls: Arc<Vec<AtomicBool>> = Arc::new((0..MUTATORS).map(|_| AtomicBool::new(false)).collect());
        let collecting = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicUsize::new(0));
        let mut hs_threads = vec![];
        for i in 0..MUTATORS {
            let (hs, polls, collecting, running) = (hs.clone(), polls.clone(), collecting.clone(), running.clone());
            hs_threads.push(thread::spawn(move || {
                for step in 0..4 {
                    // Run Scheme code: never during a collection.
                    running.fetch_add(1, SeqCst);
                    assert!(!collecting.load(SeqCst), "mutator {} ran during a pause", i);
                    running.fetch_sub(1, SeqCst);
                    if (step + i) % 3 == 0 {
                        hs.enter_native();
                        thread::yield_now();
                        hs.leave_native();
                    } else if polls[i].swap(false, SeqCst) {
                        hs.park_at_poll();
                    }
                }
                // A finished thread stays parked (like a thread in native).
                hs.enter_native();
            }));
        }
        let collector = {
            let (hs, polls, collecting, running) = (hs.clone(), polls.clone(), collecting.clone(), running.clone());
            thread::spawn(move || {
                for _ in 0..2 {
                    let stopped = hs.stop_all(hs.turn(), || MUTATORS, || {
                        for p in polls.iter() {
                            p.store(true, SeqCst);
                        }
                    });
                    collecting.store(true, SeqCst);
                    assert_eq!(running.load(SeqCst), 0, "a mutator is running during the pause");
                    thread::yield_now();
                    collecting.store(false, SeqCst);
                    hs.resume(stopped);
                }
            })
        };
        // Liveness: every pause starts and ends, every thread finishes.
        collector.join().unwrap();
        for t in hs_threads {
            t.join().unwrap();
        }
        assert_eq!(hs.phase(), Phase::Idle);
    }

    /// A thread that a pause held runs before the next pause, however
    /// soon that one is asked for.
    fn held_thread_runs() {
        let hs = Arc::new(Handshake::new());
        let ran = Arc::new(AtomicUsize::new(0));
        let mutator = {
            let (hs, ran) = (hs.clone(), ran.clone());
            thread::spawn(move || {
                while ran.fetch_add(1, SeqCst) < 3 {
                    hs.park_at_poll();
                    thread::yield_now();
                }
                hs.enter_native();
            })
        };
        let mut pauses = 0;
        while ran.load(SeqCst) < 3 {
            let stopped = hs.stop_all(hs.turn(), || 1, || ());
            hs.resume(stopped);
            pauses += 1;
        }
        mutator.join().unwrap();
        assert!(pauses <= 4, "{pauses} pauses");
    }

    #[test]
    fn safepoint_held_thread_runs() {
        shuttle::check_random(held_thread_runs, 20_000);
    }

    #[test]
    fn safepoint_random_schedules() {
        shuttle::check_random(scenario, 20_000);
    }

    #[test]
    fn safepoint_pct_schedules() {
        shuttle::check_pct(scenario, 20_000, 3);
    }
}
