//! Code table (kernel): the shared, append-only function table with
//! bytecode, constants, stack maps, and each function's entry-point slot
//! and tier-up counter (J3).

pub mod bytecode;
pub mod cache;
pub mod debug;

use crate::object::Value;
use crate::passes::solver::BitSet;
use bytecode::*;
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};

/// Which frame slots hold values at one program point: a set of slots.
#[derive(Clone, Copy)]
pub struct Map(&'static [u8]);

impl Map {
    pub fn slots(self) -> impl Iterator<Item = usize> {
        (0..self.0.len() / 8).flat_map(move |i| {
            let mut x = word(self.0, i);
            std::iter::from_fn(move || {
                if x == 0 {
                    return None;
                }
                let b = x.trailing_zeros() as usize;
                x &= x - 1;
                Some(i * 64 + b)
            })
        })
    }
}

fn word(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap())
}

/// The maps of a function, as written to the code cache and read there in
/// place: only a stack scan and a compile to machine code need them. Words
/// of 64 bits: the numbers of call, poll and label entries and of words
/// per map; the entries (pc, then where the map starts, 32 bits each),
/// each kind sorted by pc; the maps, each once.
#[derive(Default, Clone, Copy)]
pub struct StackMaps(&'static [u8]);

impl StackMaps {
    const HEAD: usize = 4;

    /// `kinds`: the maps at calls (by return pc), at polls and at labels,
    /// sorted by pc, for a frame of `nslots` slots.
    pub fn new(kinds: [&[(u32, BitSet)]; 3], nslots: usize) -> StackMaps {
        let per = nslots.div_ceil(64).max(1);
        let mut entries: Vec<u64> = kinds.iter().map(|k| k.len() as u64).chain([per as u64]).collect();
        let mut maps: Vec<u64> = Vec::new();
        let mut seen: FxHashMap<Vec<u64>, u32> = FxHashMap::default();
        for (pc, set) in kinds.into_iter().flatten() {
            let mut words = vec![0u64; per];
            for s in set.iter() {
                words[s / 64] |= 1 << (s % 64);
            }
            let at = *seen.entry(words).or_insert_with_key(|w| {
                maps.extend(w);
                (maps.len() - per) as u32
            });
            entries.push(*pc as u64 | (at as u64) << 32);
        }
        entries.extend(maps);
        StackMaps(Box::leak(entries.iter().flat_map(|w| w.to_le_bytes()).collect()))
    }

    /// Those of a function read from the cache; None if they are not maps.
    pub fn from_bytes(b: &'static [u8]) -> Option<StackMaps> {
        let m = StackMaps(b);
        let words = b.len() / 8;
        if b.len() % 8 != 0 || words < Self::HEAD || (0..4).any(|i| word(b, i) > words as u64) {
            return None;
        }
        let first = Self::HEAD + (0..3).map(|k| m.count(k)).sum::<usize>();
        let fits = |i| m.start(first, i) + m.per() <= words;
        (first <= words && (Self::HEAD..first).all(fits)).then_some(m)
    }
    pub fn bytes(self) -> &'static [u8] {
        self.0
    }

    fn count(self, kind: usize) -> usize {
        if self.0.is_empty() { 0 } else { word(self.0, kind) as usize }
    }
    fn per(self) -> usize {
        word(self.0, 3) as usize
    }
    /// The first word of the map of entry `i`; maps begin at word `first`.
    fn start(self, first: usize, i: usize) -> usize {
        first + (word(self.0, i) >> 32) as usize
    }
    /// The entry of `kind` for the last pc that is not after `pc`.
    fn find(self, kind: usize, pc: u32) -> Option<(u32, Map)> {
        let at = Self::HEAD + (0..kind).map(|k| self.count(k)).sum::<usize>();
        let pc_of = |i: usize| word(self.0, at + i) as u32;
        let (mut lo, mut hi) = (0, self.count(kind));
        while lo < hi {
            let mid = (lo + hi) / 2;
            if pc_of(mid) <= pc { lo = mid + 1 } else { hi = mid }
        }
        let i = lo.checked_sub(1)?;
        let s = 8 * self.start(Self::HEAD + (0..3).map(|k| self.count(k)).sum::<usize>(), at + i);
        Some((pc_of(i), Map(&self.0[s..s + 8 * self.per()])))
    }
    /// Where a stopped frame's variables are known: labels, and the polls
    /// (`true`) at which a clause has its arguments.
    pub fn places(self) -> impl Iterator<Item = (u32, bool)> {
        [(2, false), (1, true)].into_iter().flat_map(move |(kind, poll)| {
            let at = Self::HEAD + (0..kind).map(|k| self.count(k)).sum::<usize>();
            (0..self.count(kind)).map(move |i| (word(self.0, at + i) as u32, poll))
        })
    }
    fn exact(self, kind: usize, pc: u32) -> Option<Map> {
        self.find(kind, pc).filter(|e| e.0 == pc).map(|e| e.1)
    }

    /// Map for a frame suspended in a call that returns to `ret_pc`.
    pub fn at_call(self, ret_pc: u32) -> Option<Map> {
        self.exact(0, ret_pc)
    }
    /// Map for the top frame stopped at the poll (`Enter`, `Loop`) at `pc`.
    pub fn at_poll(self, pc: u32) -> Option<Map> {
        self.exact(1, pc)
    }
    /// Map for a frame stopped before the first instruction of the
    /// CPS label that starts at `pc`.
    pub fn at_label(self, pc: u32) -> Option<Map> {
        self.exact(2, pc)
    }
    /// Map for a frame that raised at `pc` (label granularity).
    pub fn at_pc(self, pc: u32) -> Option<Map> {
        self.find(2, pc).map(|e| e.1)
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
    pub dbg: &'static [u8],
    /// Stack maps: `Func::maps`, once a scan met a frame of the function.
    pub live: crate::sync::OnceLock<StackMaps>,
    /// The same in the mapped cache file.
    pub maps: StackMaps,
    /// Native entry point, null until the JIT compiles the function (J3).
    pub native: AtomicPtr<u8>,
    /// The same code with the JIT's internal (tail) calling convention,
    /// for calls between native functions.
    pub native_body: AtomicPtr<u8>,
    /// Tier-up counter: calls plus loop back-edges.
    pub counter: AtomicU32,
    /// The same in plain machine code, until tier 2 (`jit::poll_counted`).
    pub warm: AtomicU32,
    /// Whether a call takes no time worth measuring (`runtime::loops`).
    pub quick: std::sync::atomic::AtomicU8,
    pub calm: AtomicU32,
    /// Where a breakpoint of the batch debugger stops.
    pub stops: Stops,
    /// Pcs where native code may be entered: 0 and loop heads (for OSR).
    pub entries: Box<[u32]>,
    /// What it does besides computing: `Func::eff`, once asked for.
    pub effects: crate::sync::OnceLock<Box<EffInfo>>,
    /// The same as written to the code cache.
    pub summary: &'static [u8],
    /// The part of the cache file it came from (empty: compiled here).
    pub unit: &'static [u8],
}

/// The pcs of a function's breakpoints, sorted. The debug engine looks at
/// every instruction, so asking whether there is one takes no lock.
#[derive(Default)]
pub struct Stops(AtomicPtr<Vec<u32>>);

/// Whether any breakpoint was set: a new thread then starts in the debug
/// engine.
pub static STOPS_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Stops {
    /// Each change leaks the list: another thread may be reading it.
    pub fn add(&self, pc: u32) {
        let mut v = self.get().to_vec();
        if let Err(i) = v.binary_search(&pc) {
            v.insert(i, pc);
            self.0.store(Box::into_raw(Box::new(v)), std::sync::atomic::Ordering::Release);
        }
        STOPS_SET.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn get(&self) -> &'static [u32] {
        let p = self.0.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a list that `add` leaked.
        unsafe { p.as_ref() }.map_or(&[], |v| v)
    }
    pub fn at(&self, pc: u32) -> bool {
        self.get().binary_search(&pc).is_ok()
    }
}

/// A function's effects (`passes::effects::Summary`), with functions as
/// code ids and top-level references as cache cells.
#[derive(Default)]
pub struct EffInfo {
    pub clauses: Box<[crate::passes::effects::Clause]>,
    pub tops: Box<[TopRef]>,
    pub captures: Box<[(u32, crate::passes::captures::Capture)]>,
}

pub struct TopRef {
    /// Holds the variable once the reference ran.
    pub cell: Value,
    pub scope: ScopeRef,
    pub name: Box<str>,
}

pub enum ScopeRef {
    Cell(Value),
    Named(Vec<String>, bool),
}

/// `cell` finds the unit's cache cell of a key.
pub fn top_refs(tops: Vec<crate::passes::effects::Top>, cell: &mut dyn FnMut(&str) -> Value) -> Box<[TopRef]> {
    use crate::passes::effects::Scope;
    tops.into_iter()
        .map(|t| TopRef {
            cell: cell(&t.key),
            scope: match t.scope {
                Scope::Cell(k) => ScopeRef::Cell(cell(&k)),
                Scope::Named(m, public) => ScopeRef::Named(m, public),
            },
            name: t.name.into(),
        })
        .collect()
}

impl EffInfo {
    pub fn new(s: crate::passes::effects::Summary, cell: &mut dyn FnMut(&str) -> Value) -> EffInfo {
        EffInfo { clauses: s.clauses.into(), tops: top_refs(s.tops, cell), captures: s.captures.into() }
    }
}

impl Func {
    /// Outgoing call area of this function.
    #[inline(always)]
    pub fn out(&self) -> u32 {
        self.nslots + 2
    }
    /// Its stack maps. Few functions are ever on a stack that a collection
    /// scans; a copy of theirs lets the pages of the file go.
    pub fn maps(&self) -> StackMaps {
        *self.live.get_or_init(|| {
            if self.unit.is_empty() {
                return self.maps;
            }
            cache::note_read(self.unit);
            StackMaps(Box::leak(self.maps.0.into()))
        })
    }
    /// What it does besides computing (`passes::effects`). Few functions
    /// are asked, so one from the code cache is read there then.
    pub fn eff(&self) -> &EffInfo {
        self.effects.get_or_init(|| Box::new(cache::effects(self)))
    }
}

const MAX_FUNCS: usize = 1 << 20;

/// Append-only, lock-free for readers. Function ids are never reused.
pub struct CodeTable {
    slots: &'static [AtomicPtr<Func>],
    len: AtomicUsize,
    append: crate::sync::Mutex<()>,
}

static TABLE: crate::sync::OnceLock<CodeTable> = crate::sync::OnceLock::new();

pub fn table() -> &'static CodeTable {
    TABLE.get_or_init(|| CodeTable {
        // Zero pages from the kernel (null pointers), resident only once
        // an id in them is installed; never unmapped.
        slots: unsafe {
            let p = crate::runtime::sys::map_zeroed(MAX_FUNCS * 8).expect("the code table");
            std::slice::from_raw_parts(p as *const AtomicPtr<Func>, MAX_FUNCS)
        },
        len: AtomicUsize::new(0),
        append: crate::sync::Mutex::new(()),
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
    static P: crate::sync::OnceLock<&'static Func> = crate::sync::OnceLock::new();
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
    static P: crate::sync::OnceLock<&'static Func> = crate::sync::OnceLock::new();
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
        dbg: &[],
        live: Default::default(),
        maps: StackMaps::default(),
        native: AtomicPtr::new(std::ptr::null_mut()),
        native_body: AtomicPtr::new(std::ptr::null_mut()),
        counter: AtomicU32::new(0),
        warm: AtomicU32::new(0),
        quick: Default::default(),
        calm: Default::default(),
        stops: Default::default(),
        entries: Box::new([]),
        effects: Default::default(),
        summary: &[],
        unit: &[],
    }))
}
