//! Fluids and dynamic states.
//!
//! A fluid is [default, flags]. A dynamic state (`Fluids`) holds the
//! fluids that have a value of their own in it, with that value; the
//! others have their default. Nothing is kept for a fluid without one. A
//! thread's states are weak: a fluid that nothing else refers to leaves
//! them at a collection. (Those that wait in an object, as a fiber's or
//! `current-dynamic-state`'s, refer to their fluids.)
//!
//! A thread has two states: the one its code runs in, which fibers, forks
//! and new threads swap or copy, and the values of its thread-local
//! fluids, which stay with it. `with-fluids` saves and restores the
//! thread's raw value (shallow binding per thread), so threads never see
//! each other's bindings.

use super::*;

const FLUID_THREAD_LOCAL: i64 = 1;

/// Values by fluid: an open hash table, probed linearly. A free entry is
/// [0, 0]; fluids do not move, so their address is the key.
#[derive(Default, Clone)]
pub struct Fluids {
    /// Empty, or a power of two, at most three quarters used.
    entries: Vec<[u64; 2]>,
    used: usize,
}

impl Fluids {
    /// Where the search for `fl` starts.
    #[inline(always)]
    fn home(&self, fl: u64) -> usize {
        ((fl >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & (self.entries.len() - 1)
    }

    /// The entry of `fl`, or the free one where it would go.
    #[inline(always)]
    fn find(&self, fl: u64) -> usize {
        let mut i = self.home(fl);
        while self.entries[i][0] != fl && self.entries[i][0] != 0 {
            i = (i + 1) & (self.entries.len() - 1);
        }
        i
    }

    /// The raw value of `fl`: 0 when it has none of its own.
    #[inline(always)]
    pub fn get(&self, fl: Value) -> u64 {
        if self.used == 0 { 0 } else { self.entries[self.find(fl.0)][1] }
    }

    /// Set the raw value of `fl`; 0 takes it out.
    pub fn set(&mut self, fl: Value, raw: u64) {
        if raw == 0 {
            if self.used != 0 {
                self.remove(fl.0);
            }
            return;
        }
        if (self.used + 1) * 4 > self.entries.len() * 3 {
            let n = (self.entries.len() * 2).max(16);
            let old = std::mem::replace(&mut self.entries, vec![[0, 0]; n]);
            for e in old.into_iter().filter(|e| e[0] != 0) {
                let i = self.find(e[0]);
                self.entries[i] = e;
            }
        }
        let i = self.find(fl.0);
        self.used += (self.entries[i][0] == 0) as usize;
        self.entries[i] = [fl.0, raw];
    }

    fn remove(&mut self, fl: u64) {
        let mask = self.entries.len() - 1;
        let mut hole = self.find(fl);
        if self.entries[hole][0] == 0 {
            return;
        }
        self.used -= 1;
        // Later entries of the run move up where the hole would end their
        // search.
        let mut i = hole;
        loop {
            i = (i + 1) & mask;
            let e = self.entries[i];
            if e[0] == 0 {
                break;
            }
            if i.wrapping_sub(self.home(e[0])) & mask >= i.wrapping_sub(hole) & mask {
                self.entries[hole] = e;
                hole = i;
            }
        }
        self.entries[hole] = [0, 0];
    }

    /// The fluids that have a value, with it.
    pub fn iter(&self) -> impl Iterator<Item = [u64; 2]> + '_ {
        self.entries.iter().copied().filter(|e| e[0] != 0)
    }

    /// Every value word, of fluids and values, for the collector.
    pub fn scan(&mut self, f: &mut dyn FnMut(*mut u64)) {
        for e in self.entries.iter_mut().filter(|e| e[0] != 0) {
            f(&mut e[0]);
            f(&mut e[1]);
        }
    }

    /// Every value, for the collector, which then calls `forget`.
    pub fn scan_values(&mut self, f: &mut dyn FnMut(*mut u64)) {
        for e in self.entries.iter_mut().filter(|e| e[0] != 0) {
            f(&mut e[1]);
        }
    }

    /// Take out the fluids that are not `live`.
    pub fn forget(&mut self, live: &dyn Fn(Value) -> bool) {
        let dead: Vec<u64> = self.iter().map(|e| e[0]).filter(|&fl| !live(Value(fl))).collect();
        dead.into_iter().for_each(|fl| self.remove(fl));
    }

    /// Let other threads reach what is in it.
    pub fn publish(&self) {
        for w in self.iter().flatten() {
            crate::heap::publish(Value(w));
        }
    }
}

impl PartialEq for Fluids {
    fn eq(&self, other: &Fluids) -> bool {
        self.used == other.used && self.iter().all(|[fl, v]| other.get(Value(fl)) == v)
    }
}

thread_local! {
    /// The calling OS thread's dynamic state and its thread-local values.
    static DYN: Cell<[*mut Fluids; 2]> = const { Cell::new([std::ptr::null_mut(); 2]) };
}

/// Make `state` and `locals` the calling OS thread's (they must outlive
/// the thread's use of fluids; VM threads own them in `Thread`).
pub fn set_dynamic_state(state: *mut Fluids, locals: *mut Fluids) {
    DYN.with(|d| d.set([state, locals]));
}

/// A copy of the calling thread's dynamic state.
pub fn copy_dynamic_state() -> Fluids {
    let p = DYN.with(|d| d.get()[0]);
    if p.is_null() { Fluids::default() } else { unsafe { (*p).clone() } }
}

pub fn make_fluid(init_val: Value) -> Value {
    new_fluid(new_obj(T_FLUID, 0, 2), init_val, 0)
}

pub fn make_thread_local_fluid(init_val: Value) -> Value {
    new_fluid(new_obj(T_FLUID, 0, 2), init_val, FLUID_THREAD_LOCAL)
}

/// An immortal fluid (code can embed it). Its value slot is not traced by
/// the collector: the caller must keep it in a root cell list
/// (`interp::globals`).
pub fn immortal_fluid(init_val: Value) -> Value {
    new_fluid(new_immortal(T_FLUID, 0, 2), init_val, 0)
}

fn new_fluid(v: Value, init_val: Value, flags: i64) -> Value {
    init(v, 0, init_val);
    init(v, 1, Value::fix(flags));
    v
}

pub fn is_fluid(v: Value) -> bool {
    is(v, T_FLUID)
}

pub fn fluid_is_thread_local(fl: Value) -> bool {
    get(fl, 1).fix_val() & FLUID_THREAD_LOCAL != 0
}

/// The state of the calling thread that `fl` has its value in.
#[inline(always)]
fn state_of(fl: Value) -> *mut Fluids {
    DYN.with(|d| d.get()[fluid_is_thread_local(fl) as usize])
}

/// The calling thread's raw value of `fl`: 0 when it has none of its own.
#[inline]
pub fn fluid_raw(fl: Value) -> u64 {
    let p = state_of(fl);
    if p.is_null() { 0 } else { unsafe { (*p).get(fl) } }
}

/// Set the calling thread's raw value (0 clears it). Without a dynamic
/// state (before the first VM thread exists) this sets the default.
#[inline]
pub fn fluid_set_raw(fl: Value, raw: u64) {
    let p = state_of(fl);
    if !p.is_null() {
        unsafe { (*p).set(fl, raw) }
    } else if raw != 0 {
        set(fl, 0, Value(raw));
    }
}

#[inline]
pub fn fluid_ref(fl: Value) -> Value {
    match fluid_raw(fl) {
        0 => get(fl, 0),
        r => Value(r),
    }
}

#[inline]
pub fn fluid_set(fl: Value, v: Value) {
    fluid_set_raw(fl, v.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against a plain map, with keys that collide.
    #[test]
    fn like_a_map() {
        let (mut a, mut b) = (Fluids::default(), std::collections::BTreeMap::new());
        let mut x = 1u64;
        for _ in 0..200_000 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let (key, val) = (((x >> 40) % 60 + 1) << 4, if x >> 63 == 0 { 0 } else { x | 1 });
            a.set(Value(key), val);
            if val == 0 { b.remove(&key) } else { b.insert(key, val) };
            assert_eq!(a.used, b.len());
            assert_eq!(a.get(Value(key)), val);
        }
        for key in (1..=60).map(|k| k << 4) {
            assert_eq!(a.get(Value(key)), b.get(&key).copied().unwrap_or(0));
        }
    }
}
