//! Code table (kernel): the shared, append-only function table with
//! bytecode, constants, stack maps, and each function's entry-point slot
//! and tier-up counter (J3).

pub mod bytecode;
pub mod cache;
pub mod debug;

use crate::ir::cps::{Label, Program};
use crate::object::Value;
use bytecode::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Which frame slots hold values at one program point.
#[derive(Default, Clone)]
pub struct StackMaps {
    /// Exact maps at call sites, keyed by return pc, sorted.
    pub calls: Vec<(u32, u32)>,
    /// Exact maps at safepoint polls (`Enter`, `Loop`), keyed by their pc.
    pub polls: Vec<(u32, u32)>,
    /// Label maps: (first pc of a CPS label, map start), sorted by pc. Used
    /// at safepoint polls and for frames that raised mid-label.
    pub labels: Vec<(u32, u32)>,
    /// Map storage: `words_per_map` u64 bit words per map.
    pub bits: Vec<u64>,
    pub words_per_map: u32,
}

impl StackMaps {
    fn get(&self, start: u32) -> &[u64] {
        let s = start as usize;
        &self.bits[s..s + self.words_per_map as usize]
    }
    /// Map for a frame suspended in a call that returns to `ret_pc`.
    pub fn at_call(&self, ret_pc: u32) -> Option<&[u64]> {
        self.calls
            .binary_search_by_key(&ret_pc, |&(p, _)| p)
            .ok()
            .map(|i| self.get(self.calls[i].1))
    }
    /// Map for the top frame stopped at the poll at `pc`.
    pub fn at_poll(&self, pc: u32) -> Option<&[u64]> {
        self.polls
            .binary_search_by_key(&pc, |&(p, _)| p)
            .ok()
            .map(|i| self.get(self.polls[i].1))
    }
    /// Map for a frame stopped before the first instruction of the
    /// label that starts at `pc`.
    pub fn at_label(&self, pc: u32) -> Option<&[u64]> {
        self.labels.binary_search_by_key(&pc, |&(p, _)| p).ok().map(|i| self.get(self.labels[i].1))
    }
    /// Map for a frame that raised at `pc` (label granularity).
    pub fn at_pc(&self, pc: u32) -> Option<&[u64]> {
        let i = match self.labels.binary_search_by_key(&pc, |&(p, _)| p) {
            Ok(i) => i,
            Err(0) => return None,
            Err(i) => i - 1,
        };
        Some(self.get(self.labels[i].1))
    }
    pub fn slots(bits: &[u64]) -> impl Iterator<Item = usize> + '_ {
        bits.iter().enumerate().flat_map(|(i, &w)| {
            let mut x = w;
            std::iter::from_fn(move || {
                if x == 0 {
                    None
                } else {
                    let b = x.trailing_zeros() as usize;
                    x &= x - 1;
                    Some(i * 64 + b)
                }
            })
        })
    }
}

/// Keyword parameters of one clause: each keyword and the slot it binds,
/// and whether unknown keywords are allowed.
pub struct KwSpec {
    pub keys: Box<[(Value, S)]>,
    pub allow_other: bool,
    /// Slot of the rest list (if the clause has one).
    pub rest_slot: S,
}

pub struct Func {
    pub id: u32,
    pub name: Value,
    /// Guile's procedure metadata: an alist (name, documentation, ...).
    pub props: Value,
    pub code: Box<[I]>,
    /// Slots used by the body; the outgoing call header starts here.
    pub nslots: u32,
    /// Slots needed including the header and the largest outgoing call.
    pub frame_len: u32,
    pub lists: Box<[Box<[S]>]>,
    pub tables: Box<[Box<[u32]>]>,
    /// Keyword parameter specs of `ArityKw` instructions.
    pub kwargs: Box<[KwSpec]>,
    /// Key and parameter of each `throw` term.
    pub throws: Box<[(Value, Value)]>,
    /// Heap constants the code embeds (GC roots; they never move).
    pub consts: Box<[Value]>,
    /// Calls whose callee is read from a cached top-level binding: (pc of
    /// the `Call`/`TailCall`, the unit's cache cell). Sorted by pc. The
    /// JIT calls the binding's current procedure directly behind a guard.
    pub call_hints: Box<[(u32, Value)]>,
    /// Debug tables, encoded (`debug::Dbg`).
    pub dbg: Box<[u8]>,
    pub maps: StackMaps,
    /// Native entry point, null until the JIT compiles the function (J3).
    pub native: AtomicPtr<u8>,
    /// The same code with the JIT's internal (tail) calling convention,
    /// for calls between native functions.
    pub native_body: AtomicPtr<u8>,
    /// Tier-up counter: calls plus loop back-edges.
    pub counter: AtomicU32,
    /// Pcs where native code may be entered: 0 and loop heads (for OSR).
    pub entries: Box<[u32]>,
    /// Retained CPS (section 6, item 3): the program and this function's
    /// `kfun` label.
    pub cps: Option<(Arc<Program>, Label)>,
    /// Own effects and callees (G5, `passes::effects`).
    pub eff: EffInfo,
    /// The full effect summary, once known, below the `EPOCH` it is for.
    pub eff_memo: AtomicU64,
    /// Effects seen while running (feature `check`, property P13).
    #[cfg_attr(not(feature = "check"), allow(dead_code))]
    pub observed: AtomicU8,
}

/// A function's own effects and callees, resolved to the code table.
#[derive(Default)]
pub struct EffInfo {
    pub local: u8,
    pub callees: Box<[u32]>,
    /// Callees fetched from top-level bindings: the unit's cache cell
    /// (holds the variable once resolved) and the binding's name.
    pub tops: Box<[(Value, String)]>,
}

/// Counts the times a binding stopped being immutable, from 1. A summary
/// from an earlier epoch may depend on that binding: it no longer counts.
static EPOCH: AtomicU64 = AtomicU64::new(1);

fn memo(f: &Func, epoch: u64) -> Option<u8> {
    let m = f.eff_memo.load(Ordering::Relaxed);
    (m >> 8 == epoch).then_some(m as u8)
}

/// The effect summary of function `id` over its call graph (10.6). A
/// callee through a mutable top-level binding, or one not resolved yet, is
/// unknown (impure). Memoized once no binding is left unresolved, for the
/// epoch that began before it looked at any.
#[allow(dead_code)] // P13 (feature `check`) now, the M5 scheduler later.
pub fn effects(id: u32) -> u8 {
    use crate::passes::effects::*;
    let epoch = EPOCH.load(Ordering::Acquire);
    let f = full(id);
    if let Some(m) = memo(f, epoch) {
        return m;
    }
    let mut seen = rustc_hash::FxHashSet::default();
    let mut stack = vec![id];
    let mut acc = 0u8;
    let mut final_ = true;
    while let Some(x) = stack.pop() {
        if !seen.insert(x) {
            continue;
        }
        let g = full(x);
        if let Some(m) = memo(g, epoch) {
            acc |= m;
            continue;
        }
        acc |= g.eff.local;
        stack.extend(g.eff.callees.iter().copied());
        for (cell, name) in g.eff.tops.iter() {
            let var = crate::object::get(*cell, 0);
            if !crate::object::is_variable(var) {
                acc |= UNKNOWN;
                final_ = false;
                continue;
            }
            if !immutable(name) {
                acc |= UNKNOWN;
                continue;
            }
            let v = crate::object::get(var, 0);
            if crate::object::is_closure(v) {
                stack.push(crate::object::closure_code(v));
            } else if v.is_heap() && crate::object::type_of(v) == crate::object::T_PRIM {
                let reg = crate::runtime::registry();
                acc |= prim_effects(reg.prims[crate::object::prim_id(v) as usize].flags);
            } else {
                acc |= UNKNOWN;
                final_ = false;
            }
        }
        if acc & IMPURE == IMPURE {
            break;
        }
    }
    if final_ {
        f.eff_memo.store(epoch << 8 | acc as u64, Ordering::Relaxed);
    }
    acc
}

/// Drop every memoized effect summary: a binding stopped being immutable.
pub fn invalidate_effects() {
    EPOCH.fetch_add(1, Ordering::Release);
}

impl Func {
    /// Outgoing call area of this function.
    #[inline(always)]
    pub fn out(&self) -> u32 {
        self.nslots + 2
    }
}

const MAX_FUNCS: usize = 1 << 20;

/// Append-only, lock-free for readers. Function ids are never reused.
pub struct CodeTable {
    slots: &'static [AtomicPtr<Func>],
    len: AtomicUsize,
    append: std::sync::Mutex<()>,
}

static TABLE: std::sync::OnceLock<CodeTable> = std::sync::OnceLock::new();

pub fn table() -> &'static CodeTable {
    TABLE.get_or_init(|| CodeTable {
        // Zero pages from the kernel (null pointers), resident only once
        // an id in them is installed; never unmapped.
        slots: unsafe {
            let p = crate::runtime::sys::map_zeroed(MAX_FUNCS * 8, "the code table");
            std::slice::from_raw_parts(p as *const AtomicPtr<Func>, MAX_FUNCS)
        },
        len: AtomicUsize::new(0),
        append: std::sync::Mutex::new(()),
    })
}

impl CodeTable {
    /// Reserve `n` consecutive ids; the caller installs them with `install`.
    pub fn reserve(&self, n: usize) -> u32 {
        let _g = self.append.lock().unwrap();
        let base = self.len.load(Ordering::Relaxed);
        assert!(base + n <= MAX_FUNCS, "code table full");
        self.len.store(base + n, Ordering::Release);
        base as u32
    }
    pub fn install(&self, f: Func) {
        let id = f.id as usize;
        let p = Box::into_raw(Box::new(f));
        self.slots[id].store(p, Ordering::Release);
    }
    /// Functions that `cache::decode_body` installs when first needed.
    pub fn install_lazy(&self, base: u32, n: u32) {
        let p = lazy() as *const Func as *mut Func;
        for s in &self.slots[base as usize..(base + n) as usize] {
            s.store(p, Ordering::Release);
        }
    }
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }
}

/// Function ids below this are the kernel's (`runtime/kernel.scm`): what
/// is C in Guile. VM hooks do not see them, as they see no primitive.
pub static KERNEL_END: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Base of the function table, for loops that look functions up often.
pub fn slots() -> *const AtomicPtr<Func> {
    table().slots.as_ptr()
}

/// `get` through a cached `slots()` base.
#[inline(always)]
pub fn get_in(slots: *const AtomicPtr<Func>, id: u32) -> &'static Func {
    unsafe { &*(*slots.add(id as usize)).load(Ordering::Acquire) }
}

#[inline(always)]
pub fn get(id: u32) -> &'static Func {
    let p = table().slots[id as usize].load(Ordering::Acquire);
    debug_assert!(!p.is_null(), "function {} not installed", id);
    unsafe { &*p }
}

/// Function `id`, read from the code cache if nothing needed it before
/// (see `cache::instantiate`). `get` is for functions that have run.
pub fn full(id: u32) -> &'static Func {
    let f = get(id);
    if is_lazy(f) { cache::decode_body(id) } else { f }
}

/// What the table holds for every function not read yet. Its code makes
/// whoever calls it read the function, by its id, and start again.
fn lazy() -> &'static Func {
    static P: std::sync::OnceLock<&'static Func> = std::sync::OnceLock::new();
    P.get_or_init(|| empty(Box::new([bytecode::I::Decode])))
}

pub fn is_lazy(f: &'static Func) -> bool {
    std::ptr::eq(f, lazy())
}

pub fn try_get(id: u32) -> Option<&'static Func> {
    let p = table().slots.get(id as usize)?.load(Ordering::Acquire);
    if p.is_null() { None } else { Some(unsafe { &*p }) }
}

/// `full`, for an id that may name no function.
pub fn try_full(id: u32) -> Option<&'static Func> {
    try_get(id).map(|_| full(id))
}

/// An empty function, for initializing references before any call.
pub fn placeholder() -> &'static Func {
    static P: std::sync::OnceLock<&'static Func> = std::sync::OnceLock::new();
    P.get_or_init(|| empty(Box::new([])))
}

fn empty(code: Box<[I]>) -> &'static Func {
    Box::leak(Box::new(Func {
        id: u32::MAX,
        name: crate::object::FALSE,
        props: crate::object::NIL,
        code,
        nslots: 0,
        frame_len: 0,
        lists: Box::new([]),
        tables: Box::new([]),
        throws: Box::new([]),
        kwargs: Box::new([]),
        consts: Box::new([]),
        call_hints: Box::new([]),
        dbg: Box::default(),
        maps: StackMaps::default(),
        native: AtomicPtr::new(std::ptr::null_mut()),
        native_body: AtomicPtr::new(std::ptr::null_mut()),
        counter: AtomicU32::new(0),
        entries: Box::new([]),
        cps: None,
        eff: EffInfo::default(),
        eff_memo: AtomicU64::new(0),
        observed: AtomicU8::new(0),
    }))
}
