//! MMTk binding (the default collector). Plans: Immix (non-moving, the
//! `immix_non_moving` feature) and GenImmix (copying nursery, object-
//! remembering write barrier). `MMTK_PLAN` picks one; the default is set
//! in `init`. Other MMTk options come from `MMTK_*` environment variables.
//!
//! The safepoint protocol is `spec/Safepoint.tla`: the collector sets every
//! thread's poll flag and waits until each thread is parked at a poll (or
//! in native code); `heap::safepoint` is the thread side.

use super::Mutator as VmMutator;
use crate::object::Value;
use mmtk::util::alloc::AllocatorInfo;
use mmtk::util::copy::{CopySemantics, GCWorkerCopyContext};
use mmtk::util::opaque_pointer::{OpaquePointer, VMMutatorThread, VMThread, VMWorkerThread};
use mmtk::util::{Address, ObjectReference};
use mmtk::vm::slot::{Slot, UnimplementedMemorySlice};
use mmtk::vm::*;
use mmtk::scheduler::GCWorker;
use mmtk::{AllocationSemantics, MMTK, MMTKBuilder, Mutator, memory_manager as mm};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

#[derive(Default)]
pub struct Rvm;

impl VMBinding for Rvm {
    type VMObjectModel = Om;
    type VMScanning = Sc;
    type VMCollection = Coll;
    type VMActivePlan = Ap;
    type VMReferenceGlue = Rg;
    type VMSlot = RvmSlot;
    type VMMemorySlice = UnimplementedMemorySlice<RvmSlot>;
    const MIN_ALIGNMENT: usize = 8;
    const MAX_ALIGNMENT: usize = 8;
    const USE_ALLOCATION_OFFSET: bool = false;
}

static MMTK_: OnceLock<Box<MMTK<Rvm>>> = OnceLock::new();

fn mmtk() -> &'static MMTK<Rvm> {
    MMTK_.get().expect("heap not initialized")
}

/// Whether the plan needs the write barrier (generational).
static GENERATIONAL: AtomicBool = AtomicBool::new(false);

pub fn barrier_flag() -> usize {
    &GENERATIONAL as *const AtomicBool as usize
}

pub fn init() {
    let mut b = MMTKBuilder::new_no_env_vars();
    // Heap at 64 GiB..1088 GiB (16 spaces of 64 GiB), below the 2-6 TiB
    // range where mimalloc places its hinted mappings (MMTk's default
    // layout starts at 2 TiB and collides with it).
    b.set_vm_layout(mmtk::util::heap::vm_layout::VMLayout {
        log_address_space: 47,
        heap_start: unsafe { mmtk::util::Address::from_usize(0x10_0000_0000) },
        heap_end: unsafe { mmtk::util::Address::from_usize(0x110_0000_0000) },
        log_space_extent: 36,
        force_use_contiguous_spaces: true,
    });
    // Defaults; MMTK_* environment variables override them.
    b.set_option("plan", "Immix");
    // Our own heap sizing (LiveRatioTrigger) unless MMTK_GC_TRIGGER says
    // otherwise.
    b.set_option("gc_trigger", "Delegated");
    b.options.read_env_var_settings();
    let plan = format!("{:?}", *b.options.plan);
    GENERATIONAL.store(plan.starts_with("Gen") || plan.contains("Sticky"), Relaxed);
    let m = mm::mmtk_init::<Rvm>(&b);
    let _ = MMTK_.set(m);
}

// ---------------------------------------------------------------- mutators

/// Threads with a mutator (pointers to `interp::thread::Thread`).
static THREADS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static COLLECTION_READY: std::sync::Once = std::sync::Once::new();

fn tls_of(tp: *mut u8) -> VMMutatorThread {
    VMMutatorThread(VMThread(OpaquePointer::from_address(Address::from_mut_ptr(tp))))
}

/// The heap mutator inside a VM thread: `heap::Mutator` is at a fixed
/// offset of the thread struct (`interp::thread::Thread`, after the two
/// 32-bit flags).
fn vm_mutator(tp: usize) -> &'static mut VmMutator {
    unsafe { &mut *((tp + 8) as *mut VmMutator) }
}

fn mmtk_mutator(tp: usize) -> &'static mut Mutator<Rvm> {
    unsafe { &mut *(vm_mutator(tp).backend as *mut Mutator<Rvm>) }
}

/// Register thread `tls` (spec/Safepoint.tla `Spawn`). `parked`: the
/// thread starts in native code (a new thread, which calls `leave_native`
/// when it starts running); the first thread starts running. `init` runs
/// under the handshake mutex with no pause under way.
pub fn bind_mutator(m: &mut VmMutator, tls: *mut u8, parked: bool, init: &mut dyn FnMut()) {
    let mutator = Box::leak(mm::bind_mutator(mmtk(), tls_of(tls)));
    m.backend = mutator as *mut Mutator<Rvm> as *mut u8;
    let sel = mm::get_allocator_mapping(mmtk(), AllocationSemantics::Default);
    match AllocatorInfo::new::<Rvm>(sel) {
        AllocatorInfo::BumpPointer { bump_pointer_offset } => {
            m.bp = (m.backend as usize + bump_pointer_offset) as *mut [usize; 2];
        }
        // No bump pointer: the local one stays empty, so every
        // allocation takes the slow path.
        _ => {}
    }
    hs().register(parked, || {
        init();
        THREADS.lock().unwrap().push(tls as usize);
    });
    COLLECTION_READY.call_once(|| mm::initialize_collection(mmtk(), VMThread(tls_of(tls).0.0)));
}

/// Deregister a finished thread (spec `Exit`); it must be in native code.
pub fn unbind_mutator(tls: *mut u8) {
    hs().unregister(|| {
        THREADS.lock().unwrap().retain(|&t| t != tls as usize);
        mm::destroy_mutator(mmtk_mutator(tls as usize));
    });
}

/// Spec `EnterNative`: the thread will not touch the heap until
/// `leave_native`.
pub fn enter_native() {
    hs().enter_native();
}

/// Spec `LeaveNative1/2`: wait out a pause under way.
pub fn leave_native() {
    hs().leave_native();
}

fn max_small() -> usize {
    static M: OnceLock<usize> = OnceLock::new();
    *M.get_or_init(|| mmtk().get_plan().constraints().max_non_los_default_alloc_bytes)
}

pub fn alloc_slow(m: &mut VmMutator, bytes: usize) -> *mut u64 {
    let mutator = unsafe { &mut *(m.backend as *mut Mutator<Rvm>) };
    let sem = if bytes > max_small() {
        AllocationSemantics::Los
    } else {
        AllocationSemantics::Default
    };
    // Never block here: a full heap requests a collection and over-commits;
    // the thread stops at its next safepoint poll (section 4).
    let opts = mmtk::util::alloc::AllocationOptions {
        allow_overcommit: true,
        at_safepoint: false,
        ..Default::default()
    };
    let a = mm::alloc_with_options(mutator, bytes, 8, 0, sem, opts);
    assert!(!a.is_zero(), "out of memory allocating {} bytes", bytes);
    let o = unsafe { ObjectReference::from_raw_address_unchecked(a) };
    // The header is written by the caller; post_alloc only sets metadata.
    mm::post_alloc(mutator, o, bytes, sem);
    m.allocated += bytes as u64;
    a.to_mut_ptr()
}

#[inline(always)]
pub fn write_barrier(obj: Value, i: usize, x: Value) {
    if !GENERATIONAL.load(Relaxed) || !x.is_heap() {
        return;
    }
    barrier_slow(obj, i, x);
}

#[inline(never)]
fn barrier_slow(obj: Value, i: usize, x: Value) {
    super::publish(obj, x);
    let src = match ObjectReference::from_raw_address(unsafe { Address::from_usize(obj.0 as usize) }) {
        Some(o) if mm::is_in_mmtk_spaces(o) => o,
        // Immortal objects (top-level variables) are roots.
        _ => return,
    };
    let m = super::current();
    if m.is_null() {
        return;
    }
    let mutator = unsafe { &mut *((*m).backend as *mut Mutator<Rvm>) };
    let slot = RvmSlot(unsafe { Address::from_usize(obj.0 as usize + 8 * (1 + i)) });
    let target = ObjectReference::from_raw_address(unsafe { Address::from_usize(x.0 as usize) });
    mm::object_reference_write_post(mutator, src, slot, target);
}

// ---------------------------------------------------------------- safepoints

static HS: OnceLock<super::handshake::Handshake> = OnceLock::new();

fn hs() -> &'static super::handshake::Handshake {
    HS.get_or_init(super::handshake::Handshake::new)
}

static COLLECTIONS: AtomicU64 = AtomicU64::new(0);

fn poll_flag(tp: usize) -> &'static std::sync::atomic::AtomicU32 {
    unsafe { &*(tp as *const std::sync::atomic::AtomicU32) }
}

/// Thread side of the protocol (`Poll` in the spec): the thread is at a
/// poll with its top frame published.
pub fn safepoint(tls: *mut u8) {
    // One request per collection: MMTk panics on a request made while a
    // pause is starting (its status moves to InPause before our phase
    // leaves Idle), so later requesters just wait at the poll.
    if hs().take_user_request() && !GC_REQUESTED.swap(true, SeqCst) {
        if FULL_REQUEST.swap(false, Relaxed) {
            if let Some(g) = mmtk().get_plan().generational() {
                g.force_full_heap_collection();
            }
        }
        // Blocks in `block_for_gc` until the collection is done.
        if !mm::handle_user_collection_request(mmtk(), tls_of(tls)) {
            GC_REQUESTED.store(false, SeqCst);
        }
        return;
    }
    hs().park_at_poll();
}

/// A thread has asked MMTk for a collection that has not finished yet.
static GC_REQUESTED: AtomicBool = AtomicBool::new(false);

static FULL_REQUEST: AtomicBool = AtomicBool::new(false);

/// A full-heap collection (Guile's `gc`) at the next poll; generational
/// plans would otherwise collect only the nursery.
pub fn request_full_collection() {
    FULL_REQUEST.store(true, Relaxed);
    request_collection();
}

/// Collect at the calling thread's next poll.
pub fn request_collection() {
    hs().set_user_request();
    for &tp in THREADS.lock().unwrap().iter() {
        poll_flag(tp).store(1, Relaxed);
    }
}

static PAUSE_START: AtomicU64 = AtomicU64::new(0);
static PAUSE_NS: AtomicU64 = AtomicU64::new(0);
static FULL_GCS: AtomicU64 = AtomicU64::new(0);

/// "N collections (F full), P ms paused" (RVM_GC_STATS).
pub fn stats() -> String {
    format!(
        "{} collections ({} full), {} ms paused",
        COLLECTIONS.load(Relaxed),
        FULL_GCS.load(Relaxed),
        PAUSE_NS.load(Relaxed) / 1_000_000
    )
}

pub fn collections() -> u64 {
    COLLECTIONS.load(Relaxed)
}

pub struct Coll;

/// Heap sizing as Guile's collector (BDW) behaves: after a full
/// collection the heap limit is `RVM_HEAP_FACTOR` (default 3) times the
/// live data, between 32 MiB and 8 GiB; nursery collections only grow it.
/// MMTk's MemBalancer kept the limit close to the live size, so a program
/// with a large live set ran full collections back to back (paraffins:
/// 125 full GCs, 47 s of pauses, against Guile's 0.9 s total).
pub struct LiveRatioTrigger {
    min: usize,
    max: usize,
    cur: std::sync::atomic::AtomicUsize,
    pending: std::sync::atomic::AtomicUsize,
    factor: f64,
}

impl LiveRatioTrigger {
    fn new() -> Self {
        let page = 4096;
        let min = 32usize << 20;
        let max = 8usize << 30;
        let factor = std::env::var("RVM_HEAP_FACTOR").ok().and_then(|v| v.parse().ok()).unwrap_or(3.0f64).max(1.1);
        LiveRatioTrigger {
            min: min / page,
            max: max / page,
            cur: std::sync::atomic::AtomicUsize::new(min / page),
            pending: std::sync::atomic::AtomicUsize::new(0),
            factor,
        }
    }
}

impl mmtk::util::heap::GCTriggerPolicy<Rvm> for LiveRatioTrigger {
    fn is_gc_required(
        &self,
        space_full: bool,
        space: Option<mmtk::util::heap::SpaceStats<Rvm>>,
        plan: &dyn mmtk::Plan<VM = Rvm>,
    ) -> bool {
        plan.collection_required(space_full, space)
    }
    fn on_pending_allocation(&self, pages: usize) {
        self.pending.fetch_add(pages, SeqCst);
    }
    fn on_gc_end(&self, mmtk: &'static MMTK<Rvm>) {
        let plan = mmtk.get_plan();
        let full = match plan.generational() {
            Some(g) => !g.is_current_gc_nursery(),
            None => true,
        };
        let live = plan.get_reserved_pages();
        let pending = self.pending.swap(0, SeqCst);
        let want = (live as f64 * self.factor) as usize + pending;
        let cur = self.cur.load(Relaxed);
        // A nursery collection leaves the limit alone: when promotion
        // fills it, the next collection is a full one, which resizes.
        let next = if full { want } else { cur };
        self.cur.store(next.clamp(self.min, self.max).max((live + pending).min(self.max)), Relaxed);
    }
    fn is_heap_full(&self, plan: &dyn mmtk::Plan<VM = Rvm>) -> bool {
        plan.get_reserved_pages() > self.cur.load(Relaxed)
    }
    fn get_current_heap_size_in_pages(&self) -> usize {
        self.cur.load(Relaxed)
    }
    fn get_max_heap_size_in_pages(&self) -> usize {
        self.max
    }
    fn can_heap_size_grow(&self) -> bool {
        true
    }
}

impl Collection<Rvm> for Coll {
    fn stop_all_mutators<F>(_tls: VMWorkerThread, mut visitor: F)
    where
        F: FnMut(&'static mut Mutator<Rvm>),
    {
        PAUSE_START.store(crate::START.get().map_or(0, |t| t.elapsed().as_nanos() as u64), Relaxed);
        hs().stop_all(
            || THREADS.lock().unwrap().len(),
            || {
                for &tp in THREADS.lock().unwrap().iter() {
                    poll_flag(tp).store(1, SeqCst);
                }
            },
        );
        // Registration waits for Idle, so the set is stable now.
        let threads: Vec<usize> = THREADS.lock().unwrap().clone();
        for &tp in &threads {
            visitor(mmtk_mutator(tp));
        }
    }

    fn resume_mutators(_tls: VMWorkerThread) {
        COLLECTIONS.fetch_add(1, Relaxed);
        let now = crate::START.get().map_or(0, |t| t.elapsed().as_nanos() as u64);
        PAUSE_NS.fetch_add(now.saturating_sub(PAUSE_START.load(Relaxed)), Relaxed);
        if mmtk().get_plan().last_collection_was_exhaustive() {
            FULL_GCS.fetch_add(1, Relaxed);
        }
        GC_REQUESTED.store(false, SeqCst);
        hs().resume();
    }

    fn create_gc_trigger() -> Box<dyn mmtk::util::heap::GCTriggerPolicy<Rvm>> {
        Box::new(LiveRatioTrigger::new())
    }

    /// A thread waiting for a collection it requested from a safepoint.
    fn block_for_gc(_tls: VMMutatorThread) {
        hs().block_for_gc();
    }

    fn spawn_gc_thread(_tls: VMThread, ctx: GCThreadContext<Rvm>) {
        match ctx {
            GCThreadContext::Worker(w) => {
                std::thread::Builder::new()
                    .name("gc-worker".into())
                    .spawn(move || {
                        let me = Box::leak(Box::new(0u64)) as *mut u64;
                        let tls = VMWorkerThread(VMThread(OpaquePointer::from_address(
                            Address::from_mut_ptr(me),
                        )));
                        mm::start_worker(mmtk(), tls, w);
                    })
                    .unwrap();
            }
        }
    }
}

// ---------------------------------------------------------------- slots

/// A word that may hold a value. Loads ignore immediates and objects
/// outside MMTk's spaces (immortal literals, symbols, top-level variables).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RvmSlot(pub Address);

impl Slot for RvmSlot {
    #[inline]
    fn load(&self) -> Option<ObjectReference> {
        let w: usize = unsafe { self.0.load() };
        if w & 7 != 0 || w == 0 {
            return None;
        }
        let o = ObjectReference::from_raw_address(unsafe { Address::from_usize(w) })?;
        if mm::is_in_mmtk_spaces(o) { Some(o) } else { None }
    }
    #[inline]
    fn store(&self, o: ObjectReference) {
        unsafe { self.0.store(o.to_raw_address()) }
    }
}

// ---------------------------------------------------------------- objects

pub struct Om;

#[inline]
fn size_of(o: ObjectReference) -> usize {
    let h: u64 = unsafe { o.to_raw_address().load() };
    8 * (1 + (h >> 32) as usize)
}

impl ObjectModel<Rvm> for Om {
    const GLOBAL_LOG_BIT_SPEC: VMGlobalLogBitSpec = VMGlobalLogBitSpec::side_first();
    const LOCAL_FORWARDING_POINTER_SPEC: VMLocalForwardingPointerSpec =
        VMLocalForwardingPointerSpec::in_header(0);
    const LOCAL_FORWARDING_BITS_SPEC: VMLocalForwardingBitsSpec = VMLocalForwardingBitsSpec::side_first();
    const LOCAL_MARK_BIT_SPEC: VMLocalMarkBitSpec =
        VMLocalMarkBitSpec::side_after(Self::LOCAL_FORWARDING_BITS_SPEC.as_spec());
    const LOCAL_LOS_MARK_NURSERY_SPEC: VMLocalLOSMarkNurserySpec =
        VMLocalLOSMarkNurserySpec::side_after(Self::LOCAL_MARK_BIT_SPEC.as_spec());
    const OBJECT_REF_OFFSET_LOWER_BOUND: isize = 0;
    const UNIFIED_OBJECT_REFERENCE_ADDRESS: bool = true;

    fn copy(
        from: ObjectReference,
        semantics: CopySemantics,
        ctx: &mut GCWorkerCopyContext<Rvm>,
    ) -> ObjectReference {
        let bytes = size_of(from);
        let dst = ctx.alloc_copy(from, bytes, 8, 0, semantics);
        unsafe {
            std::ptr::copy_nonoverlapping(
                from.to_raw_address().to_ptr::<u8>(),
                dst.to_mut_ptr::<u8>(),
                bytes,
            );
        }
        let to = unsafe { ObjectReference::from_raw_address_unchecked(dst) };
        ctx.post_copy(to, bytes, semantics);
        to
    }

    fn copy_to(from: ObjectReference, to: ObjectReference, region: Address) -> Address {
        let bytes = size_of(from);
        if from != to {
            unsafe {
                std::ptr::copy(
                    from.to_raw_address().to_ptr::<u8>(),
                    to.to_raw_address().to_mut_ptr::<u8>(),
                    bytes,
                );
            }
        }
        let _ = region;
        to.to_raw_address() + bytes
    }

    fn get_reference_when_copied_to(_from: ObjectReference, to: Address) -> ObjectReference {
        unsafe { ObjectReference::from_raw_address_unchecked(to) }
    }
    fn get_current_size(o: ObjectReference) -> usize {
        size_of(o)
    }
    fn get_size_when_copied(o: ObjectReference) -> usize {
        size_of(o)
    }
    fn get_align_when_copied(_o: ObjectReference) -> usize {
        8
    }
    fn get_align_offset_when_copied(_o: ObjectReference) -> usize {
        0
    }
    fn get_type_descriptor(_o: ObjectReference) -> &'static [i8] {
        &[]
    }
    fn ref_to_object_start(o: ObjectReference) -> Address {
        o.to_raw_address()
    }
    fn ref_to_header(o: ObjectReference) -> Address {
        o.to_raw_address()
    }
    fn dump_object(o: ObjectReference) {
        let h: u64 = unsafe { o.to_raw_address().load() };
        eprintln!("object {:?} header {:#x}", o, h);
    }
}

// ---------------------------------------------------------------- scanning

pub struct Sc;

impl Scanning<Rvm> for Sc {
    fn scan_object<SV: SlotVisitor<RvmSlot>>(_tls: VMWorkerThread, o: ObjectReference, v: &mut SV) {
        let val = Value(o.to_raw_address().as_usize() as u64);
        crate::object::scan_object(val, &mut |p| v.visit_slot(RvmSlot(Address::from_mut_ptr(p))));
    }

    fn notify_initial_thread_scan_complete(_partial: bool, _tls: VMWorkerThread) {}

    fn scan_roots_in_mutator_thread(
        _tls: VMWorkerThread,
        mutator: &'static mut Mutator<Rvm>,
        mut factory: impl RootsWorkFactory<RvmSlot>,
    ) {
        let tp = mutator.mutator_tls.0.0.to_address().to_mut_ptr::<u8>();
        let mut slots = Vec::new();
        (super::hooks().scan_thread)(tp, &mut |p| slots.push(RvmSlot(Address::from_mut_ptr(p))));
        factory.create_process_roots_work(slots);
    }

    fn scan_vm_specific_roots(_tls: VMWorkerThread, mut factory: impl RootsWorkFactory<RvmSlot>) {
        let mut slots = Vec::new();
        (super::hooks().scan_globals)(&mut |p| slots.push(RvmSlot(Address::from_mut_ptr(p))));
        factory.create_process_roots_work(slots);
    }

    fn supports_return_barrier() -> bool {
        false
    }
    fn prepare_for_roots_re_scanning() {}

    fn process_weak_refs(worker: &mut GCWorker<Rvm>, tracer_context: impl ObjectTracerContext<Rvm>) -> bool {
        let mut again = false;
        tracer_context.with_tracer(worker, |t| {
            let mut w = Weak(t);
            again = (super::hooks().process_weak)(&mut w);
        });
        again
    }
}

struct Weak<'a, T: ObjectTracer>(&'a mut T);

#[inline]
fn managed(v: Value) -> Option<ObjectReference> {
    if !v.is_heap() {
        return None;
    }
    let o = ObjectReference::from_raw_address(unsafe { Address::from_usize(v.0 as usize) })?;
    if mm::is_in_mmtk_spaces(o) { Some(o) } else { None }
}

impl<T: ObjectTracer> super::WeakTracer for Weak<'_, T> {
    fn is_live(&self, v: Value) -> bool {
        match managed(v) {
            Some(o) => o.is_reachable(),
            None => true,
        }
    }
    fn trace(&mut self, v: Value) -> Value {
        match managed(v) {
            Some(o) => Value(self.0.trace_object(o).to_raw_address().as_usize() as u64),
            None => v,
        }
    }
}

// ---------------------------------------------------------------- the rest

pub struct Ap;

impl ActivePlan<Rvm> for Ap {
    fn is_mutator(tls: VMThread) -> bool {
        let a = tls.0.to_address().as_usize();
        THREADS.lock().unwrap().contains(&a)
    }
    fn mutator(tls: VMMutatorThread) -> &'static mut Mutator<Rvm> {
        mmtk_mutator(tls.0.0.to_address().as_usize())
    }
    fn mutators<'a>() -> Box<dyn Iterator<Item = &'a mut Mutator<Rvm>> + 'a> {
        let threads: Vec<usize> = THREADS.lock().unwrap().clone();
        Box::new(threads.into_iter().map(|tp| mmtk_mutator(tp) as &mut Mutator<Rvm>))
    }
    fn number_of_mutators() -> usize {
        THREADS.lock().unwrap().len()
    }
}

pub struct Rg;

impl ReferenceGlue<Rvm> for Rg {
    type FinalizableType = ObjectReference;
    fn clear_referent(_r: ObjectReference) {
        unimplemented!("weak references arrive in M3")
    }
    fn get_referent(_r: ObjectReference) -> Option<ObjectReference> {
        unimplemented!("weak references arrive in M3")
    }
    fn set_referent(_r: ObjectReference, _t: ObjectReference) {
        unimplemented!("weak references arrive in M3")
    }
    fn enqueue_references(_refs: &[ObjectReference], _tls: VMWorkerThread) {}
}
