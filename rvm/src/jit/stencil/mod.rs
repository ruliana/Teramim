//! Stencil JIT: copy-and-patch code
//! generation with no IR.
//!
//! Each bytecode instruction becomes one or a few precompiled stencils
//! (`rvm/stencils/stencils.rs`, compiled and cut out ahead of time by the
//! generator beside it into `tables_ARCH.rs`). Compiling a function is: pick
//! the stencils, lay them out, copy their bytes and patch their holes. No
//! IR, no register allocator: memory use is the machine code itself plus
//! one small vector.
//!
//! The code runs on the VM's frames and follows the protocol in
//! `jit/mod.rs`: the host entry has the `Entry`
//! signature; a body takes (thread, frame address, nargs, entry pc) in
//! the preserve_none convention and returns a status; on RETURN the
//! first value is in slot 0 and the count in `Thread::nret`. Slow paths
//! are the same helpers (`jit/helpers.rs`).
//!
//! Pinned slots (`RVM_STENCIL_PINS`, default and most `tables::NPINS`: 4 on x86-64, 6 on AArch64): the hottest body slots of
//! a function are kept in registers c0.. as well as in the frame
//! (write-through), so reads of them need no load. After anything that
//! may move objects they are read again from the frame.

#[cfg_attr(target_arch = "x86_64", path = "tables_x86_64.rs")]
#[cfg_attr(target_arch = "aarch64", path = "tables_aarch64.rs")]
mod tables;

use super::helpers as h;
use crate::code::{self, Func, bytecode::*};
use crate::interp::thread::Thread;
use crate::object::{self as o, FALSE, NIL, UNDEFINED, Value};
use crate::runtime::cost;
use tables::{INDEX, NBASE, NPINS, St, Sym};
use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::mem::offset_of;
use crate::sync::Mutex;
use std::sync::atomic::AtomicU64;

/// How a hole is filled (the generator's KINDS, in order).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    // x86-64
    Abs64,
    Abs32,
    Abs32S,
    Rel32,
    // AArch64: `ldr Xd, literal`, made the one instruction that builds
    // the value or a load from the function's literal pool.
    Lit,
    // The 12-bit unsigned offset of an ldr/str, scaled by 8, 4, 2, 1.
    Ld8,
    Ld4,
    Ld2,
    Ld1,
    // b/bl to JIT code; bl to a helper (direct, or through a veneer);
    // conditional and test-bit branches to JIT code.
    B26,
    Call,
    B19,
    B14,
    // A register field naming a pin, renamed for where the pins live.
    Reg,
    // A conditional or test-bit branch to a local jump to the label:
    // pointed at the label itself when in reach, else left as it is.
    B19o,
    B14o,
    // An address: its page (adrp), and its place in the page (add).
    AdrP,
    AddLo,
}

pub struct Hole {
    pub off: u32,
    pub kind: Kind,
    pub sym: Sym,
    pub addend: i64,
}

#[derive(Clone, Copy)]
pub struct Stencil {
    pub name: &'static str,
    /// The likely path, `hot` bytes, then the rest.
    pub code: &'static [u8],
    pub hot: usize,
    /// Its holes as the blob packs them, 8 bytes each (`Stencil::holes`).
    holes: &'static [u8],
    /// Ends with a jump to CONT (1) or TARGET (2), `tables::TAIL_LEN`
    /// bytes, dropped when that label is the next piece; 0: neither.
    pub tail: u8,
    /// Ends with a branch to one of CONT and TARGET and a jump to the
    /// other: how far before the end the branch is (else 0). See `flip`.
    pub flip: u8,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

impl Stencil {
    /// Its holes, read from the blob in place: nothing is decoded ahead
    /// of use, so the blob's pages stay unread until a stencil is used.
    pub fn holes(&self) -> impl Iterator<Item = Hole> + 'static {
        use Kind::*;
        const KINDS: [Kind; 18] = [Abs64, Abs32, Abs32S, Rel32, Lit, Ld8, Ld4, Ld2, Ld1, B26, Call, B19, B14, Reg, B19o, B14o, AdrP, AddLo];
        self.holes.chunks_exact(8).map(|h| Hole {
            off: u16_at(h, 0) as u32,
            kind: KINDS[h[2] as usize],
            sym: tables::SYMS[h[3] as usize],
            addend: i32::from_le_bytes(h[4..8].try_into().unwrap()) as i64,
        })
    }
}

/// Stencil `k` of the generated blob (`tables::BLOB`, layout in the
/// generator, `rvm/stencils/src/main.rs`): the base ones in `St` order,
/// then the pinned variants.
fn stencil(k: usize) -> Stencil {
    let b = tables::BLOB;
    let (n, nh) = (u32_at(b, 0) as usize, u32_at(b, 4) as usize);
    assert!(k < n, "no stencil {}", k);
    let holes0 = 12 + 20 * n;
    let code0 = holes0 + 8 * nh;
    let r = 12 + 20 * k;
    let (co, ho, cl, hn) = (u32_at(b, r) as usize, u32_at(b, r + 4) as usize, u16_at(b, r + 8) as usize, u16_at(b, r + 10) as usize);
    Stencil {
        name: tables::NAMES[u16_at(b, r + 12) as usize],
        code: &b[code0 + co..code0 + co + cl],
        holes: &b[holes0 + 8 * ho..holes0 + 8 * (ho + hn)],
        tail: b[r + 14],
        flip: b[r + 15],
        hot: u32_at(b, r + 16) as usize,
    }
}

/// Where a continuation goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lbl {
    /// The next piece.
    Next,
    /// The first piece of bytecode pc.
    Pc(usize),
    /// The loop head at bytecode pc, taken by a back edge: its register
    /// code if it has any (`jit::loops`).
    Head(usize),
    /// Unused.
    None,
}

struct Piece {
    st: St,
    pc: usize,
    vals: Vec<(Sym, i64)>,
    cont: Lbl,
    target: Lbl,
}

/// Executable memory: one reserved region, bump-allocated, so every
/// piece of JIT code reaches every other with a direct jump (rel32 on
/// x86-64, 1 GiB; b/bl on AArch64, ±128 MiB).
struct Arena {
    base: usize,
    used: usize,
    size: usize,
    /// AArch64: a veneer per helper out of `bl` reach (target -> veneer).
    #[cfg_attr(target_arch = "x86_64", allow(dead_code))]
    veneers: HashMap<usize, usize>,
}

static ARENA: Mutex<Option<Arena>> = Mutex::new(None);

#[cfg(target_arch = "x86_64")]
const ARENA_SIZE: usize = 1 << 30;
#[cfg(target_arch = "aarch64")]
const ARENA_SIZE: usize = 128 << 20;

/// After how much code the unlikely parts of the pieces so far are placed.
/// A test-bit branch of AArch64 goes 32 KiB.
const RUN: usize = if cfg!(target_arch = "aarch64") { 16 << 10 } else { usize::MAX };

impl Arena {
    fn alloc(&mut self, n: usize) -> Result<usize, String> {
        let off = (self.used + 15) & !15;
        if off + n > self.size {
            return Err("stencil arena full".into());
        }
        self.used = off + n;
        Ok(self.base + off)
    }

    /// A veneer that jumps to `target` (`ldr x16, #8; br x16; .quad
    /// target`), made once per target. Call with the memory writable.
    #[cfg(target_arch = "aarch64")]
    fn veneer(&mut self, target: usize) -> Result<usize, String> {
        if let Some(&v) = self.veneers.get(&target) {
            return Ok(v);
        }
        let v = self.alloc(16)?;
        unsafe {
            let p = v as *mut u32;
            p.write(0x5800_0050);
            p.add(1).write(0xd61f_0200);
            (v as *mut u64).add(1).write_unaligned(target as u64);
        }
        crate::runtime::sys::flush_icache(v as *const u8, 16);
        self.veneers.insert(target, v);
        Ok(v)
    }
}

/// A call out of piece `piece`, by its hole `sym`, that a run under `cost`
/// counts: it goes by the code at `at`, on `to` where it went (none: to a
/// shared piece).
struct Counted {
    piece: usize,
    sym: Sym,
    at: usize,
    to: Option<i64>,
    count: &'static AtomicU64,
}

/// Room for that code, which becomes the value of the hole: for each call of
/// the runtime, and of procedures that are no compiled closures.
fn count_calls(b: &mut Builder) -> Result<Vec<Counted>, String> {
    let _doing = cost::during(cost::Doing::Measuring);
    let mut calls: Vec<Counted> = Vec::new();
    let mut guard = arena()?;
    for piece in 0..b.pieces.len() {
        let first = calls.len();
        let p = &b.pieces[piece];
        for Hole { sym, .. } in pick(b, p).0.holes() {
            let to = p.vals.iter().find(|v| v.0 == sym && sym == Sym::KF).map(|v| v.1).or_else(|| helper(sym));
            let out = to.is_some() || matches!(sym, Sym::UNKNOWN | Sym::UNKNOWN_TAIL);
            if out && !calls[first..].iter().any(|c| c.sym == sym) {
                calls.push(Counted { piece, sym, at: guard.as_mut().unwrap().alloc(COUNTING)?, to, count: cost::counter() });
            }
        }
        // (The first value of a hole counts.)
        b.pieces[piece].vals.splice(0..0, calls[first..].iter().map(|c| (c.sym, c.at as i64)));
    }
    Ok(calls)
}

/// That code: one more in `count`, which the thread keeps as its `site`, and on
/// to `target`. The registers used are free at a call, and the thread is where
/// the stencils' convention has its first argument: they call with it there.
#[cfg(target_arch = "x86_64")]
fn counting(count: &'static AtomicU64, target: i64) -> [u8; COUNTING] {
    let mut code = Vec::with_capacity(COUNTING);
    code.extend([0x49, 0xbb]); // mov r11, count
    code.extend((count as *const AtomicU64 as u64).to_le_bytes());
    code.extend([0x49, 0xff, 0x03, 0x4d, 0x89, 0x9c, 0x24]); // inc qword [r11]; mov [r12 + site], r11
    code.extend((offset_of!(Thread, site) as u32).to_le_bytes());
    code.extend([0x49, 0xbb]); // mov r11, target
    code.extend(target.to_le_bytes());
    code.extend([0x41, 0xff, 0xe3]); // jmp r11
    code.resize(COUNTING, 0xcc);
    code.try_into().unwrap()
}
#[cfg(target_arch = "aarch64")]
fn counting(count: &'static AtomicU64, target: i64) -> [u8; COUNTING] {
    let mut code = Vec::with_capacity(COUNTING);
    let site = (offset_of!(Thread, site) / 8) as u32;
    // ldr x16, count; ldr x17, [x16]; add x17, x17, #1; str x17, [x16];
    // str x16, [x20, site]; ldr x16, target; br x16
    for ins in [0x5800_0110, 0xf940_0211, 0x9100_0631, 0xf900_0211, 0xf900_0290 | site << 10, 0x5800_00b0, 0xd61f_0200, 0] {
        code.extend(u32::to_le_bytes(ins));
    }
    code.extend((count as *const AtomicU64 as u64).to_le_bytes());
    code.extend(target.to_le_bytes());
    code.try_into().unwrap()
}
const COUNTING: usize = 48;

fn arena() -> Result<crate::sync::MutexGuard<'static, Option<Arena>>, String> {
    let mut g = ARENA.lock().unwrap();
    if g.is_none() {
        let p = crate::runtime::sys::map_code(ARENA_SIZE).ok_or("mmap failed")?;
        *g = Some(Arena { base: p as usize, used: 0, size: ARENA_SIZE, veneers: HashMap::new() });
    }
    Ok(g)
}

fn pins() -> usize {
    static N: crate::sync::OnceLock<usize> = crate::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RVM_STENCIL_PINS").ok().and_then(|s| s.parse().ok()).unwrap_or(NPINS).min(NPINS)
    })
}

const T_POLL: i64 = offset_of!(Thread, poll) as i64;
const T_ALLOC: i64 = (offset_of!(Thread, mutator) + offset_of!(crate::heap::Mutator, local)) as i64;
const T_STACK: i64 = offset_of!(Thread, cx.stack) as i64;
const T_FP: i64 = offset_of!(Thread, fp) as i64;
const T_FUNC: i64 = offset_of!(Thread, func) as i64;
const T_PC: i64 = offset_of!(Thread, pc) as i64;
const T_NRET: i64 = offset_of!(Thread, nret) as i64;
const T_NARGS: i64 = offset_of!(Thread, nargs) as i64;
const T_TAIL_FUNC: i64 = offset_of!(Thread, tail_func) as i64;
const T_NATIVE_LIMIT: i64 = offset_of!(Thread, native_limit) as i64;
const T_LIMIT_PTR: i64 = offset_of!(Thread, cx.limit_ptr) as i64;
const OFF_NATIVE_BODY: i64 = offset_of!(Func, native_body) as i64;
const OFF_FRAME_LEN: i64 = offset_of!(Func, frame_len) as i64;

/// Holes every stencil may have, whatever the instruction.
fn common(sym: Sym) -> Option<i64> {
    Some(match sym {
        Sym::T_POLL => T_POLL,
        Sym::T_ALLOC => T_ALLOC,
        Sym::T_STACK => T_STACK,
        Sym::T_FP => T_FP,
        Sym::T_FUNC => T_FUNC,
        Sym::T_PC => T_PC,
        Sym::T_NRET => T_NRET,
        Sym::T_NARGS => T_NARGS,
        Sym::T_TAIL_FUNC => T_TAIL_FUNC,
        Sym::T_NATIVE_LIMIT => T_NATIVE_LIMIT,
        Sym::T_LIMIT_PTR => T_LIMIT_PTR,
        Sym::H_FASTTAB => fast_table().as_ptr() as usize as i64,
        _ => return helper(sym),
    })
}

/// The parts of the runtime that compiled code calls.
fn helper(sym: Sym) -> Option<i64> {
    Some(match sym {
        Sym::H_SLOW => h::slow as usize as i64,
        Sym::H_POLL => h::poll as usize as i64,
        Sym::H_POLL_COUNTED => h::poll_counted as usize as i64,
        Sym::H_CALL_SLOW => h::call_slow as usize as i64,
        Sym::H_ERROR => h::error as usize as i64,
        Sym::H_ARITY_ERROR => h::arity_error as usize as i64,
        Sym::H_ARITY_FILL => h::arity_fill as usize as i64,
        Sym::H_BIND_KW => h::bind_kw as usize as i64,
        Sym::H_ALLOC => h::alloc as usize as i64,
        Sym::H_RET_LIST => h::ret_list as usize as i64,
        Sym::H_PRIM_CALL => h::prim_call as usize as i64,
        Sym::H_RESPEC => super::spec::respec as usize as i64,
        Sym::H_THROW => h::throw as usize as i64,
        Sym::H_PROMPT => h::prompt as usize as i64,
        Sym::H_UNWIND => h::unwind as usize as i64,
        Sym::H_WIND => h::wind as usize as i64,
        Sym::H_PUSH_FLUID => h::push_fluid as usize as i64,
        Sym::H_PUSH_STATE => h::push_state as usize as i64,
        Sym::H_PRIM => h::prim as usize as i64,
        Sym::H_PRIM_OBJECT => h::prim_object as usize as i64,
        Sym::H_STRING_REF => h::string_ref as usize as i64,
        Sym::H_STRING_SET => h::string_set as usize as i64,
        Sym::H_DISPATCH => h::goops_dispatch as usize as i64,
        _ => return None,
    })
}

struct Builder<'a> {
    src: &'a Src,
    pieces: Vec<Piece>,
    /// First piece of each pc.
    start: Vec<usize>,
    pc: usize,
    pins: Vec<S>,
    /// The pieces that others go to by name, by that and by whose they are
    /// (`sharers`).
    shared: FxHashMap<(u8, usize), usize>,
}

impl Builder<'_> {
    fn put(&mut self, st: St, vals: &[(Sym, i64)], cont: Lbl, target: Lbl) {
        self.pieces.push(Piece { st, pc: self.pc, vals: vals.to_vec(), cont, target });
    }
    fn next(&mut self, st: St, vals: &[(Sym, i64)]) {
        self.put(st, vals, Lbl::Next, Lbl::None);
    }
    /// A branch to `t` when the test is true (`neg`: when false).
    fn branch(&mut self, st: St, vals: &[(Sym, i64)], neg: bool, t: u32) {
        let (tt, ff) = (Lbl::Pc(t as usize), Lbl::Pc(self.pc + 1));
        if neg {
            self.put(st, vals, tt, ff);
        } else {
            self.put(st, vals, ff, tt);
        }
    }
    fn ins_ptr(&self) -> i64 {
        &self.src.code[self.pc] as *const I as i64
    }
    /// Where the pieces of `pc` go by the name `sym`.
    fn shared(&self, sym: Sym, pc: usize) -> Option<usize> {
        self.shared.get(&(sym as u8, sharers(pc))).copied()
    }
}

/// Which instructions share one copy of the rare paths with `pc`: all of the
/// function. Under `cost` each has its own: an address there says which one it
/// is.
fn sharers(pc: usize) -> usize {
    if cost::on() { pc } else { 0 }
}

fn fits(v: i64) -> bool {
    i32::try_from(v).is_ok()
}

const _: () = assert!(o::F_APPLICABLE == 1 << 17);
const _: () = assert!(o::T_PRIM == 8 && o::T_CLOSURE == 7 && o::F_DEEP == 1 << 19);
const _: () = assert!(o::T_STRING == 12 && o::F_SHARED == 1 << 24 && o::F_RO == 1 << 16);
const _: () = {
    use crate::runtime::bytevectors as bv;
    assert!(bv::W_PTR == 2 && bv::W_RES == 3 && bv::HEADER_WORDS == 4 && bv::HOST == 1);
};
const _: () = assert!(o::T_VECTOR == 5 && o::T_VARIABLE == 6 && o::T_STRUCT == 9);
const _: () = assert!(o::UNDEFINED.0 == 0x32 && FALSE.0 == 2);

fn op1(op: O1) -> Option<St> {
    Some(match op {
        O1::VarRef => St::varref,
        O1::VarRefChecked => St::varref_checked,
        O1::VectorLength => St::vector_length,
        O1::StringLength => St::string_length,
        O1::BvLength => St::bv_length,
        O1::IntegerToChar => St::int_to_char,
        O1::StructVtable => St::struct_vtable,
        O1::UntagFixnum => St::untag_fix,
        O1::TagFixnum => St::tag_fix,
        O1::UntagChar => St::untag_char,
        O1::TagChar => St::tag_char,
        O1::Identity => St::mov,
        O1::ScmToS64 => St::scm_to_s64,
        O1::ScmToU64 => St::scm_to_u64,
        // (Of a fixnum, the same bits as a signed one.)
        O1::ScmToU64Truncate => St::scm_to_s64,
        O1::ScmToF64 => St::scm_to_f64,
        O1::F64ToScm => St::f64_to_scm,
        O1::S64ToScm => St::s64_to_scm,
        O1::U64ToScm => St::u64_to_scm,
        O1::S64ToF64 => St::s64_to_f64,
        O1::CharToInteger => St::char_to_integer,
        O1::FSqrt => St::fsqrt,
        O1::FAbs => St::fabs,
        O1::BoxNew => St::box_new,
        _ => return None,
    })
}

fn op2(op: O2) -> Option<St> {
    Some(match op {
        O2::VectorRef => St::vector_ref,
        O2::StringRef => St::string_ref,
        O2::StructRef => St::struct_ref,
        O2::UAdd | O2::SAdd => St::uadd,
        O2::USub | O2::SSub => St::usub,
        O2::UMul | O2::SMul => St::umul,
        O2::ULogand => St::ulogand,
        O2::ULogior => St::ulogior,
        O2::ULogxor => St::ulogxor,
        O2::ULogsub => St::ulogsub,
        O2::FAdd => St::fadd,
        O2::FSub => St::fsub,
        O2::FMul => St::fmul,
        O2::FDiv => St::fdiv,
        O2::Mul => St::mul,
        O2::Div => St::div,
        O2::Quo => St::quo,
        O2::Rem => St::rem,
        O2::Mod => St::r#mod,
        O2::Logand => St::logand,
        O2::Logior => St::logior,
        O2::Logxor => St::logxor,
        O2::Logsub => St::logsub,
        O2::Rsh => St::rsh,
        O2::Lsh => St::lsh,
        O2::URsh => St::ursh,
        O2::ULsh => St::ulsh,
        O2::SRsh => St::srsh,
        _ => return None,
    })
}

/// The stencil that reads an element, and the bits to sign-extend from.
fn bv_ref(op: O2) -> Option<(St, i64)> {
    Some(match op {
        O2::BvU8Ref => (St::bv_ref8, 64),
        O2::BvS8Ref => (St::bv_ref8, 8),
        O2::BvU16Ref => (St::bv_ref16, 64),
        O2::BvS16Ref => (St::bv_ref16, 16),
        O2::BvU32Ref => (St::bv_ref32, 64),
        O2::BvS32Ref => (St::bv_ref32, 32),
        O2::BvU64Ref | O2::BvS64Ref | O2::BvF64Ref => (St::bv_ref64, 64),
        _ => return None,
    })
}

/// The longest vector or struct that native code fills itself.
const INLINE_FILL: i64 = 32;

/// (stencil, I1, I2) for an `OpI`.
fn opi(op: OI, imm: i64) -> Option<(St, i64, i64)> {
    let r = match op {
        OI::FreeRef => (St::freeref, 8 * (2 + imm), 0),
        OI::VectorRefImm => (St::vector_ref_imm, imm, 8 * (1 + imm)),
        OI::StructRefImm => (St::struct_ref_imm, imm + 1, 8 * (2 + imm)),
        OI::UAddImm | OI::SAddImm => (St::uaddi, imm, 0),
        OI::USubImm | OI::SSubImm => (St::uaddi, imm.wrapping_neg(), 0),
        OI::UMulImm | OI::SMulImm => (St::umuli, imm, 0),
        OI::URshImm => (St::urshi, imm, 0),
        OI::ULshImm => (St::ulshi, imm, 0),
        OI::SRshImm => (St::srshi, imm, 0),
        OI::RshImm => (St::rshi, imm, 0),
        OI::LshImm if (0..62).contains(&imm) => (St::lshi, imm, 0),
        _ => return None,
    };
    (fits(r.1) && fits(r.2)).then_some(r)
}

/// A new call-site cache, for the `SITE` hole of the unknown-callee path.
fn site() -> i64 {
    crate::runtime::goops::new_site().as_ptr() as i64
}

/// What a hinted call site calls.
enum Callee {
    Func(u32),
    Prim(u16),
}

/// The procedure a hinted call site calls, if it is immortal and takes
/// `nargs` arguments without the dispatcher.
fn hint_target(f: &Func, pc: usize, nargs: u16) -> Option<(Value, Callee)> {
    let hs = &f.call_hints;
    let i = hs.binary_search_by_key(&(pc as u32), |&(p, _)| p).ok()?;
    let hint = hs[i].1;
    let c = if o::is(hint, o::T_PRIM) {
        hint
    } else {
        let var = o::get(hint, 0);
        if !o::is_variable(var) {
            return None;
        }
        o::get(var, 0)
    };
    if !c.is_heap() || o::header(c) & o::F_RO == 0 {
        return None;
    }
    if o::is_closure(c) {
        let id = o::closure_code(c);
        code::try_get(id)?;
        return Some((c, Callee::Func(id)));
    }
    if o::is(c, o::T_PRIM) {
        let id = o::prim_id(c);
        let pd = &crate::runtime::registry().prims[id as usize];
        let n = nargs as usize;
        if pd.flags & crate::runtime::CONTROL == 0 && n >= pd.min && n <= pd.max {
            return Some((c, Callee::Prim(id)));
        }
    }
    None
}

// Short forms of primitives: the value,
// or 0 when the primitive must decide.
const TRUE_W: u64 = o::TRUE.0;
fn bool_w(c: bool) -> u64 {
    if c { TRUE_W } else { FALSE.0 }
}
fn chars(a: u64, b: u64) -> bool {
    let tag = Value::chr('\0').0;
    ((a ^ tag) | (b ^ tag)) & 7 == 0
}
extern "C" fn fp_char_eq(a: u64, b: u64) -> u64 {
    if chars(a, b) { bool_w(a == b) } else { 0 }
}
extern "C" fn fp_char_lt(a: u64, b: u64) -> u64 {
    if chars(a, b) { bool_w(a < b) } else { 0 }
}
extern "C" fn fp_char_gt(a: u64, b: u64) -> u64 {
    if chars(a, b) { bool_w(a > b) } else { 0 }
}
extern "C" fn fp_char_le(a: u64, b: u64) -> u64 {
    if chars(a, b) { bool_w(a <= b) } else { 0 }
}
extern "C" fn fp_char_ge(a: u64, b: u64) -> u64 {
    if chars(a, b) { bool_w(a >= b) } else { 0 }
}
fn fixes(a: u64, b: u64) -> bool {
    ((a ^ 1) | (b ^ 1)) & 3 == 0
}
fn fix_w(i: i64) -> u64 {
    // In fixnum range: the shift round-trips.
    let w = ((i << 2) | 1) as u64;
    if ((w as i64) >> 2) == i { w } else { 0 }
}
extern "C" fn fp_add(a: u64, b: u64) -> u64 {
    if fixes(a, b) { (a as i64).checked_add(b as i64 - 1).map_or(0, |r| r as u64) } else { 0 }
}
extern "C" fn fp_sub(a: u64, b: u64) -> u64 {
    if fixes(a, b) { (a as i64).checked_sub(b as i64 - 1).map_or(0, |r| r as u64) } else { 0 }
}
extern "C" fn fp_mul(a: u64, b: u64) -> u64 {
    if fixes(a, b) { ((a as i64) >> 2).checked_mul(b as i64 - 1).map_or(0, |r| (r | 1) as u64) } else { 0 }
}
extern "C" fn fp_lt(a: u64, b: u64) -> u64 {
    if fixes(a, b) { bool_w((a as i64) < (b as i64)) } else { 0 }
}
extern "C" fn fp_gt(a: u64, b: u64) -> u64 {
    if fixes(a, b) { bool_w((a as i64) > (b as i64)) } else { 0 }
}
extern "C" fn fp_le(a: u64, b: u64) -> u64 {
    if fixes(a, b) { bool_w((a as i64) <= (b as i64)) } else { 0 }
}
extern "C" fn fp_ge(a: u64, b: u64) -> u64 {
    if fixes(a, b) { bool_w((a as i64) >= (b as i64)) } else { 0 }
}
extern "C" fn fp_numeq(a: u64, b: u64) -> u64 {
    if fixes(a, b) { bool_w(a == b) } else { 0 }
}
extern "C" fn fp_max(a: u64, b: u64) -> u64 {
    if fixes(a, b) { (a as i64).max(b as i64) as u64 } else { 0 }
}
extern "C" fn fp_min(a: u64, b: u64) -> u64 {
    if fixes(a, b) { (a as i64).min(b as i64) as u64 } else { 0 }
}
extern "C" fn fp_quo(a: u64, b: u64) -> u64 {
    if fixes(a, b) && b != 1 { fix_w(((a as i64) >> 2).wrapping_div((b as i64) >> 2)) } else { 0 }
}
extern "C" fn fp_rem(a: u64, b: u64) -> u64 {
    if fixes(a, b) && b != 1 { fix_w(((a as i64) >> 2).wrapping_rem((b as i64) >> 2)) } else { 0 }
}
extern "C" fn fp_mod(a: u64, b: u64) -> u64 {
    if fixes(a, b) && b != 1 {
        let (x, y) = ((a as i64) >> 2, (b as i64) >> 2);
        let r = x.wrapping_rem(y);
        fix_w(if r != 0 && (r < 0) != (y < 0) { r + y } else { r })
    } else { 0 }
}
extern "C" fn fp_zero(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { bool_w(a == 1) } else { 0 }
}
extern "C" fn fp_positive(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { bool_w((a as i64) > 1) } else { 0 }
}
extern "C" fn fp_negative(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { bool_w((a as i64) < 0) } else { 0 }
}
extern "C" fn fp_add1(a: u64, _: u64) -> u64 {
    fp_add(a, 5)
}
extern "C" fn fp_sub1(a: u64, _: u64) -> u64 {
    fp_sub(a, 5)
}
extern "C" fn fp_abs(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { fix_w(((a as i64) >> 2).wrapping_abs()) } else { 0 }
}
extern "C" fn fp_not(a: u64, _: u64) -> u64 {
    bool_w(!Value(a).is_true())
}
extern "C" fn fp_null(a: u64, _: u64) -> u64 {
    bool_w(a == o::NIL.0 || a == o::ELISP_NIL.0)
}
extern "C" fn fp_even(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { bool_w(a & 4 == 0) } else { 0 }
}
extern "C" fn fp_odd(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { bool_w(a & 4 != 0) } else { 0 }
}
/// Not a number of any kind (decided without looking at its value).
fn non_number(a: u64) -> bool {
    let v = Value(a);
    if a & 3 == 1 || a & 6 == 6 {
        return false;
    }
    !v.is_heap() || !matches!(o::header(v) as u16, o::T_FLONUM | o::T_BIGNUM | o::T_FRACTION | o::T_COMPLEX)
}
extern "C" fn fp_number(a: u64, _: u64) -> u64 {
    if a & 3 == 1 || a & 6 == 6 {
        TRUE_W
    } else if non_number(a) {
        FALSE.0
    } else {
        0
    }
}
extern "C" fn fp_rational(a: u64, _: u64) -> u64 {
    if a & 3 == 1 {
        TRUE_W
    } else if non_number(a) {
        FALSE.0
    } else {
        0
    }
}
extern "C" fn fp_exact_integer(a: u64, _: u64) -> u64 {
    if a & 3 == 1 {
        TRUE_W
    } else if non_number(a) || a & 6 == 6 {
        FALSE.0
    } else {
        0
    }
}
extern "C" fn fp_exact(a: u64, _: u64) -> u64 {
    if a & 3 == 1 { TRUE_W } else { 0 }
}
extern "C" fn fp_assq(k: u64, l: u64) -> u64 {
    crate::runtime::lists::assq(Value(k), Value(l)).map_or(0, |v| v.0)
}
extern "C" fn fp_memq(k: u64, l: u64) -> u64 {
    crate::runtime::lists::memq(Value(k), Value(l)).map_or(0, |v| v.0)
}
extern "C" fn fp_eq(a: u64, b: u64) -> u64 {
    let heap = |x: u64| x & 7 == 0 || x & 7 == o::PAIR_TAG;
    if a == b {
        TRUE_W
    } else if heap(a) && heap(b) {
        0
    } else {
        FALSE.0
    }
}
extern "C" fn fp_eof(a: u64, _: u64) -> u64 {
    bool_w(a == o::EOF.0)
}
extern "C" fn fp_read_char(a: u64, _: u64) -> u64 {
    h::read_char_fast(a)
}
extern "C" fn fp_peek_char(a: u64, _: u64) -> u64 {
    h::peek_char_fast(a)
}
extern "C" fn fp_char_whitespace(a: u64, _: u64) -> u64 {
    h::char_whitespace_fast(a)
}
extern "C" fn fp_char_alphabetic(a: u64, _: u64) -> u64 {
    h::char_alphabetic_fast(a)
}
extern "C" fn fp_char_numeric(a: u64, _: u64) -> u64 {
    h::char_numeric_fast(a)
}

fn fast_prim(id: u16, nargs: u16) -> Option<usize> {
    let name = crate::runtime::registry().prims[id as usize].name;
    let f: extern "C" fn(u64, u64) -> u64 = match (name, nargs) {
        ("char=?", 2) => fp_char_eq,
        ("char<?", 2) => fp_char_lt,
        ("char>?", 2) => fp_char_gt,
        ("char<=?", 2) => fp_char_le,
        ("char>=?", 2) => fp_char_ge,
        ("read-char", 1) => fp_read_char,
        ("peek-char", 1) => fp_peek_char,
        ("char-whitespace?", 1) => fp_char_whitespace,
        ("char-alphabetic?", 1) => fp_char_alphabetic,
        ("char-numeric?", 1) => fp_char_numeric,
        ("write-char", 2) => h::write_char_fast,
        ("even?", 1) => fp_even,
        ("odd?", 1) => fp_odd,
        ("number?" | "complex?" | "real?", 1) => fp_number,
        ("rational?" | "integer?", 1) => fp_rational,
        ("exact-integer?", 1) => fp_exact_integer,
        ("exact?", 1) => fp_exact,
        ("assq", 2) => fp_assq,
        ("memq", 2) => fp_memq,
        ("eq?", 2) | ("eqv?", 2) | ("equal?", 2) => fp_eq,
        ("eof-object?", 1) => fp_eof,
        ("+", 2) => fp_add,
        ("-", 2) => fp_sub,
        ("*", 2) => fp_mul,
        ("<", 2) => fp_lt,
        (">", 2) => fp_gt,
        ("<=", 2) => fp_le,
        (">=", 2) => fp_ge,
        ("=", 2) => fp_numeq,
        ("max", 2) => fp_max,
        ("min", 2) => fp_min,
        ("quotient", 2) => fp_quo,
        ("remainder", 2) => fp_rem,
        ("modulo", 2) => fp_mod,
        ("zero?", 1) => fp_zero,
        ("positive?", 1) => fp_positive,
        ("negative?", 1) => fp_negative,
        ("1+", 1) => fp_add1,
        ("1-", 1) => fp_sub1,
        ("abs", 1) => fp_abs,
        ("not", 1) => fp_not,
        ("null?", 1) => fp_null,
        ("%loop-clock", 2) => crate::runtime::loops::loop_clock,
        ("%start-clock", 2) => crate::runtime::loops::start_clock,
        ("%list-clock", 2) => crate::runtime::loops::list_clock,
        ("%loop-late", 1) => crate::runtime::loops::loop_late,
        _ => return None,
    };
    Some(f as usize)
}

/// Short forms by primitive id, for a primitive object called as an
/// unknown callee: entry `2 * id + nargs - 1` (1 or 2 arguments), 0 when
/// there is none.
pub fn fast_table() -> &'static [usize] {
    static T: crate::sync::OnceLock<Vec<usize>> = crate::sync::OnceLock::new();
    T.get_or_init(|| {
        let n = crate::runtime::registry().prims.len();
        let mut v = vec![0usize; 2 * n];
        for id in 0..n {
            for k in 1..=2u16 {
                v[2 * id + k as usize - 1] = fast_prim(id as u16, k).unwrap_or(0);
            }
        }
        v
    })
}

fn sl(s: S) -> i64 {
    8 * s as i64
}

/// The code `compile` turns into machine code: a function's own
/// bytecode, or tier-2 code made from it (`spec`), which runs on the
/// same frames and names every program point by the function's own pc.
pub struct Src {
    pub code: &'static [I],
    /// Per pc of `code`, the function's pc it stands for, with the
    /// `spec::BAIL`/`spec::INLINED` flags (empty: the function's own code).
    pub origin: Box<[u32]>,
    /// Per pc of `code`, the function that it comes from and its pc there
    /// (empty: the same).
    pub from: Box<[(u32, u32)]>,
    /// Per pc of the function's own code, its pc in `code` (empty: the same).
    pub at: Box<[u32]>,
    /// The guard-miss counter of tier-2 code (`I::BailCount`).
    pub misses: *const std::sync::atomic::AtomicU32,
    /// Where the code counts its polls, if it does (`helpers::poll_counted`).
    pub count: Option<&'static std::sync::atomic::AtomicU32>,
}

impl Src {
    pub fn own(f: &'static Func) -> Src {
        Src { code: &f.code, origin: Box::new([]), from: Box::new([]), at: Box::new([]), misses: std::ptr::null(), count: None }
    }
    /// The function's pc that `pc` stands for, with its flags.
    pub fn origin(&self, pc: usize) -> u32 {
        self.origin.get(pc).copied().unwrap_or(pc as u32)
    }
    /// The function, of those inlined here, that `pc` comes from, and its pc
    /// there.
    fn place(&self, f: &Func, pc: usize) -> (u32, u32) {
        self.from.get(pc).copied().unwrap_or((f.id, pc as u32))
    }
    fn base(&self, pc: usize) -> usize {
        (self.origin(pc) & !super::spec::FLAGS) as usize
    }
    /// Whether `pc` is the function's own instruction (call hints apply).
    fn own_pc(&self, pc: usize) -> bool {
        self.origin(pc) & super::spec::FLAGS == 0
    }
    pub fn at(&self, base_pc: usize) -> usize {
        self.at.get(base_pc).map_or(base_pc, |&x| x as usize)
    }
}

/// Compile `f` from `src`: (host entry, body).
pub fn compile(f: &'static Func, src: &Src) -> Result<(*const u8, *const u8), String> {
    let npin = pins();
    let code = src.code;
    let n = code.len();
    let mut b = Builder { src, pieces: Vec::with_capacity(2 * n + 4), start: vec![0; n + 1], pc: 0, pins: pin_slots(code, npin), shared: FxHashMap::default() };
    use Sym::*;
    // Body: stack check, then the loop-head entries.
    b.next(St::prologue, &[]);
    for &e in f.entries.iter() {
        if e != 0 {
            b.put(St::entry_cmp, &[(I1, e as i64)], Lbl::Next, Lbl::Head(src.at(e as usize)));
        }
    }
    let fid = f.id;
    for pc in 0..n {
        b.pc = pc;
        b.start[pc] = b.pieces.len();
        let ins = code[pc];
        let insp = b.ins_ptr();
        let bv_type = crate::runtime::bytevectors::ty() as i64;
        // Return address and call hints by the function's own pc.
        let ret = ra(fid, (src.base(pc) + 1) as u32) as i64;
        let hint = |nargs| if src.own_pc(pc) { hint_target(f, src.base(pc), nargs) } else { None };
        let poll = |b: &mut Builder| match src.count {
            Some(c) => b.next(St::poll_count, &[(K, c as *const _ as i64), (I1, super::hot(f) as i64)]),
            None => b.next(St::poll, &[]),
        };
        match ins {
            I::Mov(d, s) => b.next(St::mov, &[(D, sl(d)), (A, sl(s))]),
            I::Const(d, v) => b.next(St::r#const, &[(D, sl(d)), (K, v.0 as i64)]),
            I::Raw(d, v) => b.next(St::r#const, &[(D, sl(d)), (K, v as i64)]),
            I::Code(d, v) => b.next(St::r#const, &[(D, sl(d)), (K, v as i64)]),
            I::Jmp(t) => {
                if t as usize != pc + 1 {
                    b.put(St::jmp, &[], Lbl::None, Lbl::Pc(t as usize));
                }
            }
            I::Loop(t) => {
                poll(&mut b);
                b.put(St::jmp, &[], Lbl::None, Lbl::Head(t as usize));
            }
            I::Enter => poll(&mut b),
            I::Arity { req, opt, rest, alt } => {
                let v = [(I1, req as i64), (I2, opt as i64)];
                match (alt == NO_ALT, rest) {
                    (true, false) => b.next(St::arity, &v),
                    (true, true) => b.next(St::arity_rest, &v),
                    (false, r) => b.put(if r { St::arity_rest_alt } else { St::arity_alt }, &v, Lbl::Next, Lbl::Pc(alt as usize)),
                }
                let n = req + opt;
                let fill = [(N, sl(n as S)), (K, UNDEFINED.0 as i64)];
                if rest {
                    let more = [(I1, req as i64), (I2, n as i64), (I3, opt as i64), (D, sl(n as S + 1)), (K2, NIL.0 as i64)];
                    b.next(St::arity_opt_rest, &[&fill[..], &more[..]].concat());
                } else if opt > 0 {
                    b.next(St::arity_opt, &fill);
                }
            }
            I::BrCmpI { op, neg, a, t, imm } => {
                let st = match op {
                    CmpI::Lt => St::brcmpi_lt,
                    CmpI::Gt => St::brcmpi_gt,
                    CmpI::Le => St::brcmpi_le,
                    CmpI::Ge => St::brcmpi_ge,
                    CmpI::Eq => St::brcmpi_eq,
                };
                let k = Value::fix(imm as i64).0 as i64;
                if fits(k) {
                    b.branch(st, &[(A, sl(a)), (IS1, k), (INS, insp)], neg, t);
                } else {
                    b.branch(St::br_slow, &[(INS, insp)], neg, t);
                }
            }
            I::BrLt { neg, a, b: y, t } => b.branch(St::brlt, &[(A, sl(a)), (B, sl(y)), (INS, insp)], neg, t),
            I::BrNumEq { neg, a, b: y, t } => b.branch(St::brnumeq, &[(A, sl(a)), (B, sl(y)), (INS, insp)], neg, t),
            I::Br2 { op: B2::Le, neg, a, b: y, t } => b.branch(St::brle, &[(A, sl(a)), (B, sl(y)), (INS, insp)], neg, t),
            I::Br2 { op, neg, a, b: y, t } => {
                let st = match op {
                    B2::U64Lt => Some(St::br2_ult),
                    B2::S64Lt => Some(St::br2_slt),
                    B2::U64Eq | B2::S64Eq => Some(St::breq),
                    B2::F64Lt => Some(St::br2_flt),
                    B2::F64Le => Some(St::br2_fle),
                    B2::F64Eq => Some(St::br2_feq),
                    B2::Eqv => Some(St::br2_eqv),
                    _ => None,
                };
                match st {
                    Some(st) => b.branch(st, &[(A, sl(a)), (B, sl(y)), (INS, insp)], neg, t),
                    None => b.branch(St::br_slow, &[(INS, insp)], neg, t),
                }
            }
            I::BrEq { neg, a, b: y, t } => b.branch(St::breq, &[(A, sl(a)), (B, sl(y))], neg, t),
            I::BrConst { neg, a, t, c } => b.branch(St::brconst, &[(A, sl(a)), (K, c.0 as i64)], neg, t),
            I::BrCode { neg, a, t, code } => b.branch(St::brcode, &[(A, sl(a)), (I1, code as i64)], neg, t),
            I::BrFalse { neg, a, t } => {
                let m = o::FALSE_MASK;
                b.branch(St::brfalse, &[(A, sl(a)), (I1, m as i64), (I2, (FALSE.0 | m) as i64)], neg, t)
            }
            I::BrImm { op, neg, a, t, imm } => {
                let st = match op {
                    BImm::U64Lt => St::brimm_ult,
                    BImm::ImmU64Lt => St::brimm_ugt,
                    BImm::U64Eq | BImm::S64Eq => St::brimm_eq,
                    BImm::S64Lt => St::brimm_slt,
                    BImm::ImmS64Lt => St::brimm_sgt,
                };
                b.branch(st, &[(A, sl(a)), (IS1, imm as i64)], neg, t);
            }
            I::Br1 { op, neg, a, t } => match op {
                B1::Pair => b.branch(St::br1_pair, &[(A, sl(a))], neg, t),
                B1::Fixnum => b.branch(St::br1_fix, &[(A, sl(a))], neg, t),
                B1::HeapObject => b.branch(St::br1_heap, &[(A, sl(a))], neg, t),
                B1::Null => {
                    let m = o::NULL_MASK;
                    b.branch(St::br1_null, &[(A, sl(a)), (I1, m as i64), (I2, (NIL.0 | m) as i64)], neg, t)
                }
                B1::Nil => {
                    let m = o::LISP_FALSE_MASK;
                    b.branch(St::br1_null, &[(A, sl(a)), (I1, m as i64), (I2, (NIL.0 | m) as i64)], neg, t)
                }
                B1::Undefined => b.branch(St::brconst, &[(A, sl(a)), (K, o::UNDEFINED.0 as i64)], neg, t),
                B1::Char => b.branch(St::br1_char, &[(A, sl(a))], neg, t),
                B1::Flonum => b.branch(St::br1_flonum, &[(A, sl(a)), (I2, o::T_FLONUM as i64)], neg, t),
                B1::Never if !neg => {}
                B1::Never => b.put(St::jmp, &[], Lbl::None, Lbl::Pc(t as usize)),
                _ => match super::loops::heap_type(op) {
                    Some(ty) => b.branch(St::br1_type, &[(A, sl(a)), (I2, ty as i64)], neg, t),
                    None => b.branch(St::br_slow, &[(INS, insp)], neg, t),
                },
            },
            I::Switch { a, table } => {
                // A compare per entry, then the default.
                let tab = &f.tables[table as usize];
                for (i, &tg) in tab.iter().enumerate().take(tab.len() - 1) {
                    b.put(St::brimm_eq, &[(A, sl(a)), (IS1, i as i64)], Lbl::Next, Lbl::Pc(src.at(tg as usize)));
                }
                b.put(St::jmp, &[], Lbl::None, Lbl::Pc(src.at(*tab.last().unwrap() as usize)));
            }
            I::ArityKw { req, opt, rest, alt, kw } => {
                let packed = (req as u32) | ((opt as u32) << 16) | (((alt != NO_ALT) as u32) << 30) | ((rest as u32) << 31);
                let v = [(I1, req as i64), (I2, kw as i64), (K, packed as i64)];
                if alt == NO_ALT {
                    b.next(St::arity_kw, &v)
                } else {
                    b.put(St::arity_kw_alt, &v, Lbl::Next, Lbl::Pc(alt as usize))
                }
            }
            I::Decode => {
                return Err(format!("{:?} not supported", ins));
            }
            I::Add { d, a, b: y } => b.next(St::add, &[(D, sl(d)), (A, sl(a)), (B, sl(y)), (INS, insp)]),
            I::Sub { d, a, b: y } => b.next(St::sub, &[(D, sl(d)), (A, sl(a)), (B, sl(y)), (INS, insp)]),
            I::AddImm { d, a, imm } | I::SubImm { d, a, imm } => {
                let st = if matches!(ins, I::AddImm { .. }) { St::addimm } else { St::subimm };
                let k = (imm as i64).wrapping_shl(2);
                if fits(k) && (k >> 2) == imm as i64 {
                    b.next(st, &[(D, sl(d)), (A, sl(a)), (IS1, k), (INS, insp)])
                } else {
                    b.next(St::op_slow, &[(INS, insp)])
                }
            }
            I::Op1 { op: O1::Car, d, a } => b.next(St::car, &[(D, sl(d)), (A, sl(a)), (INS, insp)]),
            I::Op1 { op: O1::Cdr, d, a } => b.next(St::cdr, &[(D, sl(d)), (A, sl(a)), (INS, insp)]),
            I::Op2 { op: O2::Cons, d, a, b: y } => b.next(St::cons, &[(D, sl(d)), (A, sl(a)), (B, sl(y))]),
            I::Op1 { op: O1::ClassOf, d, a } => {
                use crate::runtime::goops::{F_GOOPS_CLASS, F_GOOPS_INDIRECT};
                use crate::runtime::structs::I_FLAGS;
                b.next(
                    St::class_of,
                    &[
                        (D, sl(d)),
                        (A, sl(a)),
                        (I1, 8 * (2 + I_FLAGS as i64)),
                        (K, (F_GOOPS_CLASS | F_GOOPS_INDIRECT) << 2),
                        (K2, F_GOOPS_CLASS << 2),
                        (INS, insp),
                    ],
                )
            }
            I::Op1 { op, d, a } => match op1(op) {
                Some(st) => b.next(st, &[(D, sl(d)), (A, sl(a)), (I1, bv_type), (K2, o::make_header(o::T_VARIABLE, 0, 2) as i64), (INS, insp)]),
                None => b.next(St::op_slow, &[(INS, insp)]),
            },
            I::Op2 { op, d, a, b: y } if bv_ref(op).is_some() => {
                let (st, bits) = bv_ref(op).unwrap();
                b.next(st, &[(D, sl(d)), (A, sl(a)), (B, sl(y)), (I1, bv_type), (INS, insp)]);
                if bits < 64 {
                    // Again on the slow path's word, already extended: no change.
                    b.next(St::ulshi, &[(D, sl(d)), (A, sl(d)), (I1, 64 - bits)]);
                    b.next(St::srshi, &[(D, sl(d)), (A, sl(d)), (I1, 64 - bits)]);
                }
            }
            I::Op2 { op, d, a, b: y } => match op2(op) {
                Some(st) => b.next(st, &[(D, sl(d)), (A, sl(a)), (B, sl(y)), (INS, insp)]),
                None => b.next(St::op_slow, &[(INS, insp)]),
            },
            I::OpI { op: OI::MakeVectorImm, d, a, imm } if (0..=INLINE_FILL).contains(&imm) => {
                let hd = o::make_header(o::T_VECTOR, 0, imm as u32);
                b.next(St::make_vector_imm, &[(D, sl(d)), (A, sl(a)), (N, imm), (K, hd as i64)]);
            }
            I::OpI { op: OI::AllocStruct, d, a, imm } if (0..=INLINE_FILL).contains(&imm) => {
                use crate::runtime::structs::{I_FLAGS, I_UNBOXED};
                let hd = o::make_header(o::T_STRUCT, 0, 1 + imm as u32);
                b.next(
                    St::alloc_struct,
                    &[
                        (D, sl(d)),
                        (A, sl(a)),
                        (N, imm),
                        (K, hd as i64),
                        (K2, FALSE.0 as i64),
                        (I1, 8 * (2 + I_FLAGS as i64)),
                        (I2, 8 * (2 + I_UNBOXED as i64)),
                        (INS, insp),
                    ],
                );
            }
            I::OpI { op, d, a, imm } => match opi(op, imm) {
                Some((st, i1, i2)) => b.next(st, &[(D, sl(d)), (A, sl(a)), (I1, i1), (KI, i1), (I2, i2), (INS, insp)]),
                None => b.next(St::op_slow, &[(INS, insp)]),
            },
            I::Set2 { op, a, b: y } => {
                let st = match op {
                    O2Set::SetCar => Some(St::set_car),
                    O2Set::SetCdr => Some(St::set_cdr),
                    O2Set::VarSet => Some(St::var_set),
                    _ => None,
                };
                match st {
                    Some(st) => b.next(st, &[(A, sl(a)), (B, sl(y)), (K, crate::heap::barrier_gate() as i64), (INS, insp)]),
                    None => b.next(St::op_slow, &[(INS, insp)]),
                }
            }
            I::Set3 { op, a, b: y, c } => {
                let st = match op {
                    O3Set::VectorSet => Some(St::vector_set),
                    O3Set::StructSet => Some(St::struct_set),
                    O3Set::StringSet => Some(St::string_set),
                    O3Set::BvU8Set | O3Set::BvS8Set => Some(St::bv_set8),
                    O3Set::BvU16Set | O3Set::BvS16Set => Some(St::bv_set16),
                    O3Set::BvU32Set | O3Set::BvS32Set => Some(St::bv_set32),
                    O3Set::BvU64Set | O3Set::BvS64Set | O3Set::BvF64Set => Some(St::bv_set64),
                    O3Set::BvF32Set => None,
                };
                match st {
                    Some(st) => b.next(st, &[(A, sl(a)), (B, sl(y)), (C, sl(c)), (I1, bv_type), (K, crate::heap::barrier_gate() as i64), (INS, insp)]),
                    None => b.next(St::op_slow, &[(INS, insp)]),
                }
            }
            I::SetI { op, a, b: y, imm } => {
                let st = match op {
                    OISet::VectorSetImm => Some((St::vector_set_imm, imm, 8 * (1 + imm))),
                    OISet::StructSetImm => Some((St::struct_set_imm, imm + 1, 8 * (2 + imm))),
                    OISet::FreeSet => Some((St::free_set, 0, 8 * (2 + imm))),
                };
                match st.filter(|&(_, i1, i2)| fits(i1) && fits(i2)) {
                    Some((st, i1, i2)) => b.next(
                        st,
                        &[(A, sl(a)), (B, sl(y)), (I1, i1), (I2, i2), (K, crate::heap::barrier_gate() as i64), (INS, insp)],
                    ),
                    None => b.next(St::op_slow, &[(INS, insp)]),
                }
            }
            I::MakeClosure { d, nfree } => {
                let hd = o::make_header(o::T_CLOSURE, o::F_DEEP, 1 + nfree);
                b.next(St::make_closure, &[(D, sl(d)), (N, nfree as i64), (K, hd as i64), (K2, FALSE.0 as i64)]);
            }
            I::SetCode { c, code: cs } => b.next(St::set_code, &[(C, sl(c)), (D, sl(cs))]),
            I::Call { f: fs, nargs } => {
                let mut v = vec![
                    (F, sl(fs)),
                    (I1, fs as i64),
                    (K, ret),
                    (N, nargs as i64),
                    (I2, o::T_CLOSURE as i64),
                    (K2, code::slots() as i64),
                    (I3, OFF_NATIVE_BODY),
                    (C, OFF_FRAME_LEN),
                    (INS, insp),
                    (SITE, site()),
                ];
                let st = match hint(nargs) {
                    Some((c, Callee::Func(id))) if id == fid => {
                        v.extend([(K3, c.0 as i64), (FLEN, 8 * f.frame_len as i64)]);
                        St::call_hself
                    }
                    Some((c, Callee::Func(id))) => {
                        let tf = code::full(id);
                        v.extend([(K3, c.0 as i64), (K4, &tf.native_body as *const _ as i64), (FLEN, 8 * tf.frame_len as i64)]);
                        St::call_hk
                    }
                    Some((c, Callee::Prim(id))) => {
                        v.extend([(K3, c.0 as i64), (PID, id as i64)]);
                        match fast_prim(id, nargs) {
                            Some(kf) => {
                                v.push((KF, kf as i64));
                                St::call_hpf
                            }
                            None => St::call_hp,
                        }
                    }
                    None => St::call,
                };
                b.next(st, &v);
            }
            I::CallK { f: fs, nargs, func } if func == fid => b.next(
                St::call_self,
                &[
                    (F, sl(fs)),
                    (I1, fs as i64),
                    (K, ret),
                    (FLEN, 8 * f.frame_len as i64),
                    (N, nargs as i64),
                    (INS, insp),
                ],
            ),
            I::CallK { f: fs, nargs, func } => {
                let tf = code::full(func);
                b.next(
                    St::call_k,
                    &[
                        (F, sl(fs)),
                        (I1, fs as i64),
                        (K, ret),
                        (FLEN, 8 * tf.frame_len as i64),
                        (K2, &tf.native_body as *const _ as i64),
                        (N, nargs as i64),
                        (INS, insp),
                    ],
                );
            }
            I::Recv1 { f: fs, d } => b.next(St::recv1, &[(D, sl(d)), (F, sl(fs))]),
            I::Recv { f: fs, rest, list } if rest >= DROP_REST => {
                let ds = &f.lists[list as usize];
                b.next(
                    if rest == DROP_REST { St::recv_n_more } else { St::recv_n },
                    &[(N, ds.len() as i64), (INS, insp)],
                );
                for (i, &d) in ds.iter().enumerate() {
                    b.next(St::mov, &[(D, sl(d)), (A, sl(fs + i as S))]);
                }
            }
            I::Recv { .. } => b.next(St::op_slow, &[(INS, insp)]),
            I::TailCall { f: fs, nargs } | I::TailCallK { f: fs, nargs, .. } => {
                for i in 0..=nargs {
                    if fs != 0 {
                        b.next(St::mov, &[(D, sl(i)), (A, sl(fs + i))]);
                    }
                }
                match ins {
                    I::TailCallK { func, .. } if func == fid => b.put(St::tail_self, &[(N, nargs as i64)], Lbl::None, Lbl::Pc(src.at(0))),
                    I::TailCallK { func, .. } => {
                        let tf = code::full(func);
                        b.put(
                            St::tail_k,
                            &[(K2, &tf.native_body as *const _ as i64), (FLEN, 8 * tf.frame_len as i64), (N, nargs as i64), (I2, func as i64)],
                            Lbl::None,
                            Lbl::None,
                        );
                    }
                    _ => {
                        match hint(nargs) {
                            Some((c, Callee::Func(id))) if id == fid => {
                                b.put(St::tail_hself, &[(K3, c.0 as i64), (N, nargs as i64)], Lbl::Next, Lbl::Pc(src.at(0)))
                            }
                            Some((c, Callee::Func(id))) => {
                                let tf = code::full(id);
                                b.next(
                                    St::tail_hk,
                                    &[
                                        (K3, c.0 as i64),
                                        (K4, &tf.native_body as *const _ as i64),
                                        (FLEN, 8 * tf.frame_len as i64),
                                        (N, nargs as i64),
                                        (I2, id as i64),
                                    ],
                                )
                            }
                            Some((c, Callee::Prim(id))) => match fast_prim(id, nargs) {
                                Some(kf) => b.next(St::tail_hpf, &[(K3, c.0 as i64), (PID, id as i64), (N, nargs as i64), (KF, kf as i64)]),
                                None => b.next(St::tail_hp, &[(K3, c.0 as i64), (PID, id as i64), (N, nargs as i64)]),
                            },
                            None => {}
                        }
                        b.put(
                        St::tail,
                        &[
                            (N, nargs as i64),
                            (K2, code::slots() as i64),
                            (I3, OFF_NATIVE_BODY),
                            (C, OFF_FRAME_LEN),
                            (SITE, site()),
                        ],
                        Lbl::None,
                        Lbl::None,
                    )
                    }
                }
            }
            I::Ret1(s) => b.put(St::ret1, &[(A, sl(s))], Lbl::None, Lbl::None),
            I::Ret { list } => match in_order(&f.lists[list as usize]) {
                Some(moves) => {
                    for (d, s) in moves {
                        b.next(St::mov, &[(D, sl(d)), (A, sl(s))]);
                    }
                    b.put(St::ret_n, &[(N, f.lists[list as usize].len() as i64)], Lbl::None, Lbl::None)
                }
                None => b.put(St::ret_list, &[(I1, list as i64)], Lbl::None, Lbl::None),
            },
            I::BailCount => b.next(St::bail_count, &[(K, src.misses as i64), (I1, super::spec::MISSES as i64)]),
            I::PrimFast { d, id, a, b: y, two, t } => match fast_prim(id, 1 + two as u16) {
                Some(kf) => b.branch(St::prim_fast, &[(D, sl(d)), (A, sl(a)), (B, sl(y)), (KF, kf as i64)], false, t),
                None => b.put(St::jmp, &[], Lbl::None, Lbl::Pc(t as usize)),
            },
            I::PrimCall { d, id, f: fs, nargs } => b.next(St::prim_call, &[(D, d as i64), (I1, id as i64), (F, fs as i64), (N, nargs as i64)]),
            I::Throw { idx, list } => b.put(St::throw, &[(I1, idx as i64), (I2, list as i64)], Lbl::None, Lbl::None),
            I::Unreachable => b.put(St::unreachable, &[], Lbl::None, Lbl::None),
            I::Prompt { tag, escape, handler } => b.next(St::prompt, &[(A, sl(tag)), (I1, escape as i64), (I2, handler as i64)]),
            I::Unwind | I::PopFluid => b.next(St::unwind, &[]),
            I::Wind { a, b: y } => b.next(St::wind, &[(A, sl(a)), (B, sl(y))]),
            I::PushFluid { a, b: y } => b.next(St::push_fluid, &[(A, sl(a)), (B, sl(y))]),
            I::PushState { a } => b.next(St::push_state, &[(A, sl(a))]),
        }
    }
    b.start[n] = b.pieces.len();
    // Rare paths of many stencils: those that any piece goes to (`sharers`).
    let slots = [(K2, code::slots() as i64), (I3, OFF_NATIVE_BODY), (C, OFF_FRAME_LEN)];
    for (sym, st, vals) in [
        (SLOW_JOIN, St::slow_join, &[][..]),
        (CALL_JOIN, St::call_join, &[]),
        (UNKNOWN, St::unknown, &slots),
        (UNKNOWN_TAIL, St::unknown_tail, &slots),
    ] {
        let goes = b.pieces.iter().filter(|p| stencil(p.st as usize).holes().any(|h| h.sym == sym));
        // (Where all share one copy, the first says that it is needed.)
        let mut whose: Vec<usize> = goes.map(|p| sharers(p.pc)).take(if cost::on() { usize::MAX } else { 1 }).collect();
        whose.dedup();
        for pc in whose {
            b.pc = pc;
            b.shared.insert((sym as u8, pc), b.pieces.len());
            b.put(st, vals, Lbl::None, Lbl::None);
        }
    }
    let loops = super::loops::compile(f, src, &b.pins);
    let calls = if cost::on() { count_calls(&mut b)? } else { Vec::new() };
    emit(f, &b, &loops, &calls)
}

/// The body slots kept in registers (at most `npin`): the most read
/// ones, counted statically, a read inside a loop counting 8.
fn pin_slots(code: &[I], npin: usize) -> Vec<S> {
    if npin == 0 {
        return Vec::new();
    }
    let n = code.len();
    // Loop depth by pc: each back edge `Loop(t)` at pc covers t..=pc.
    let mut depth = vec![0u32; n + 1];
    for (pc, ins) in code.iter().enumerate() {
        if let I::Loop(t) = *ins {
            for d in depth.iter_mut().take(pc + 1).skip(t as usize) {
                *d += 1;
            }
        }
    }
    let mut score: HashMap<S, u64> = HashMap::new();
    for (pc, ins) in code.iter().enumerate() {
        let w = 8u64.pow(depth[pc].min(4));
        ins.clone().operands_mut(&mut |o| {
            if let Operand::Read(s, _) = o {
                *score.entry(*s).or_default() += w;
            }
        });
    }
    let mut v: Vec<(S, u64)> = score.into_iter().filter(|&(_, c)| c >= 2).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter().take(npin).map(|(s, _)| s).collect()
}

/// The moves of `from[i]` to slot `i`, for all i at once, as an order of
/// single moves; None if some of them form a cycle.
fn in_order(from: &[S]) -> Option<Vec<(S, S)>> {
    let mut left: Vec<(S, S)> = from.iter().enumerate().map(|(d, &s)| (d as S, s)).filter(|(d, s)| d != s).collect();
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        // One whose target no other move still reads.
        let i = left.iter().position(|&(d, _)| left.iter().all(|&(_, s)| s != d))?;
        out.push(left.remove(i));
    }
    Some(out)
}

/// Where the pins live in a piece's stencil: canonical pin `j` of the
/// stencil holds the function's pin `sigma[j]`.
type Sigma = [u8; 8];
const IDENTITY: Sigma = [0, 1, 2, 3, 4, 5, 6, 7];

/// The stencil for piece `p`: the pinned variant for where its operands
/// live when the function has pinned slots, and how its pins map to the
/// function's.
fn pick(b: &Builder, p: &Piece) -> (Stencil, Sigma) {
    if b.pins.is_empty() {
        return (stencil(p.st as usize), IDENTITY);
    }
    let (first, mask) = INDEX[p.st as usize];
    let pin_of = |sym: Sym| p.vals.iter().find(|(s, _)| *s == sym).and_then(|&(_, v)| b.pins.iter().position(|&s| sl(s) == v));
    let ops = [Sym::A, Sym::B, Sym::D];
    if tables::PIN_REGS.is_empty() {
        // A variant per location of each located operand (x86-64).
        let mut k = 0;
        let mut stride = 1;
        for (i, &sym) in ops.iter().enumerate() {
            if mask >> i & 1 == 0 {
                continue;
            }
            k += pin_of(sym).map_or(0, |j| j + 1) * stride;
            stride *= NPINS + 1;
        }
        return (stencil(NBASE + first as usize + k), IDENTITY);
    }
    // A variant per alias pattern: pinned operands in canonical pins 0..,
    // one per distinct pin, in order of first use (the generator's `canonical`);
    // the other pins follow in order.
    let mut classes: Vec<u8> = Vec::with_capacity(3);
    let mut pat = [0u8; 3];
    for (i, &sym) in ops.iter().enumerate() {
        if mask >> i & 1 == 1
            && let Some(j) = pin_of(sym)
        {
            let c = classes.iter().position(|&x| x as usize == j).unwrap_or_else(|| {
                classes.push(j as u8);
                classes.len() - 1
            });
            pat[i] = c as u8 + 1;
        }
    }
    let mut k = 0;
    'find: for x in 0..4u8 {
        for y in 0..4u8 {
            for z in 0..4u8 {
                let c = [x, y, z];
                let canonical = c.iter().try_fold(0u8, |top, &v| (v <= top + 1).then_some(top.max(v))).is_some();
                if !canonical || (0..3).any(|i| mask >> i & 1 == 0 && c[i] != 0) {
                    continue;
                }
                if c == pat {
                    break 'find;
                }
                k += 1;
            }
        }
    }
    let mut sigma = IDENTITY;
    let mut rest = (0..NPINS as u8).filter(|j| !classes.contains(j));
    for (j, slot) in sigma.iter_mut().enumerate().take(NPINS) {
        *slot = if j < classes.len() { classes[j] } else { rest.next().unwrap() };
    }
    (stencil(NBASE + first as usize + k), sigma)
}

fn emit(f: &Func, b: &Builder, loops: &super::loops::Code, calls: &[Counted]) -> Result<(*const u8, *const u8), String> {
    let np = b.pieces.len();
    let label = |l: Lbl, i: usize| -> Option<usize> {
        match l {
            Lbl::Next => Some(i + 1),
            // (A head with register code: `resolve` below.)
            Lbl::Pc(pc) | Lbl::Head(pc) => Some(b.start[pc]),
            Lbl::None => None,
        }
    };
    // Sizes: a trailing jump to the piece that follows is dropped. When it
    // is the branch before that jump that goes there, the two change
    // places (`flip`) and the jump is dropped all the same. The unlikely
    // parts follow the likely parts of all pieces, or of a run of them.
    let mut size = Vec::with_capacity(np);
    let mut flipped = vec![false; np];
    let mut runs = Vec::new();
    let mut run = 0;
    for (i, p) in b.pieces.iter().enumerate() {
        let s = pick(b, p).0;
        run += s.code.len();
        let ends = run >= RUN || i + 1 == np;
        if ends {
            runs.push(i + 1);
            run = 0;
        }
        let next = [p.cont, p.target].map(|l| !ends && label(l, i) == Some(i + 1));
        let (last, other) = match s.tail {
            1 => (next[0], next[1]),
            2 => (next[1], next[0]),
            _ => (false, false),
        };
        flipped[i] = !last && other && s.flip > 0;
        size.push(s.hot - if last || flipped[i] { tables::TAIL_LEN } else { 0 });
    }
    let code = b.src.code;
    let ins_ptr = |pc: usize| -> i64 { if pc < code.len() { &code[pc] as *const I as i64 } else { 0 } };
    // The value of every hole that is not a jump.
    let fixed = |p: &Piece, sigma: &Sigma, sym: Sym| -> Option<i64> {
        if let Some(&(_, v)) = p.vals.iter().find(|(k, _)| *k == sym) {
            return Some(v);
        }
        Some(match sym {
            Sym::FID => f.id as i64,
            // An error in inlined code carries spec::BAIL (`spec::bail`).
            Sym::PC => (b.src.origin(p.pc) & !super::spec::INLINED) as i64,
            Sym::INS => ins_ptr(p.pc),
            Sym::P0 | Sym::P1 | Sym::P2 | Sym::P3 | Sym::P4 | Sym::P5 => {
                let k = [Sym::P0, Sym::P1, Sym::P2, Sym::P3, Sym::P4, Sym::P5].iter().position(|&x| x == sym).unwrap();
                // An unused pin: AArch64 drops its load (-1, see `Patch`);
                // x86-64 reloads slot 0 (always there).
                b.pins.get(sigma[k] as usize).map_or(if tables::PIN_REGS.is_empty() { 0 } else { -1 }, |&s| sl(s))
            }
            s => return common(s),
        })
    };
    let entry_st = stencil(St::host_entry as usize);
    let entry_piece = Piece { st: St::host_entry, pc: 0, vals: Vec::new(), cont: Lbl::None, target: Lbl::None };
    // The literal pool: values no single instruction makes (AArch64).
    let mut pool: Vec<i64> = Vec::new();
    let mut slot_of: HashMap<i64, usize> = HashMap::new();
    for ((s, sigma), p, len) in std::iter::once(((entry_st, IDENTITY), &entry_piece, entry_st.code.len()))
        .chain(b.pieces.iter().enumerate().map(|(i, p)| (pick(b, p), p, size[i])))
    {
        for h in s.holes().filter(|h| h.kind == Kind::Lit && !(len..s.hot).contains(&(h.off as usize))) {
            let v = fixed(p, &sigma, h.sym).ok_or_else(|| format!("{}: no value for hole {:?}", s.name, h.sym))?.wrapping_add(h.addend);
            if one_insn(v, 0).is_none() && !slot_of.contains_key(&v) {
                slot_of.insert(v, pool.len());
                pool.push(v);
            }
        }
    }
    // Where the two parts of each piece go, from the start of the body.
    let (mut hot, mut cold, mut body_len) = (Vec::with_capacity(np + 1), Vec::with_capacity(np), 0);
    for &end in &runs {
        for &len in &size[hot.len()..end] {
            hot.push(body_len);
            body_len += len;
        }
        for p in &b.pieces[cold.len()..end] {
            let s = pick(b, p).0;
            cold.push(body_len);
            body_len += s.code.len() - s.hot;
        }
    }
    hot.push(body_len);
    // An `ldr literal` reaches 1 MiB: a longer body gets a second copy
    // of the pool before it.
    let pool_len = 8 * pool.len();
    let pre = body_len + pool_len + 64 > 1 << 20;
    let total = entry_st.code.len() + if pre { 8 + pool_len } else { 0 } + 64 + body_len + 8 + pool_len + 64 + loops.len();
    let mut guard = arena()?;
    let ar = guard.as_mut().unwrap();
    // (A gap of up to 1 KiB: where code lies in the processor's tables. They
    // add up, and all code together takes little more memory.)
    ar.alloc(64 * crate::interp::schedule::luck(16))?;
    let entry = ar.alloc(total)?;
    let pool_pre = pre.then(|| (entry + entry_st.code.len() + 7) & !7);
    // Bodies start on a cache line: a function's speed then does not
    // depend on what was compiled before it (measured: ack 4.3 vs 4.7 s
    // from a 16-byte shift).
    let body = (pool_pre.map_or(entry + entry_st.code.len(), |a| a + pool_len) + 63) & !63;
    let addr: Vec<usize> = hot.iter().map(|o| body + o).collect();
    let pool_at = (body + body_len + 7) & !7;
    // A piece past the end (a fall-through off the last pc) never runs.
    let resolve = |i: usize| -> usize { addr[i.min(np)] };
    let loops_at = (pool_at + pool_len + 63) & !63;
    let goes = |l: Lbl, i: usize| match l {
        // (A conditional branch of AArch64 reaches 1 MiB: from farther the
        // stencils run, up to the next back edge that is near.)
        Lbl::Head(pc) if loops.head(pc).is_some_and(|o| loops_at + o - addr[i] < 1 << 20) => loops.head(pc).map(|o| loops_at + o),
        l => label(l, i).map(resolve),
    };
    crate::runtime::sys::code_writable(true);
    let r = (|| -> Result<(), String> {
        let mut cx = Patch { arena: &mut *ar, pool_at, pool_pre, slot_of: &slot_of, rename: [0; 32] };
        unsafe {
            for (k, &v) in pool.iter().enumerate() {
                (pool_at as *mut i64).add(k).write(v);
                if let Some(a) = pool_pre {
                    (a as *mut i64).add(k).write(v);
                }
            }
            cx.patch(entry_st, entry as *mut u8, (entry as *mut u8).add(entry_st.hot), entry_st.hot, false, |sym| match sym {
                Sym::BODY => Some(body as i64),
                s => fixed(&entry_piece, &IDENTITY, s),
            })?;
            for (i, p) in b.pieces.iter().enumerate() {
                let (s, sigma) = pick(b, p);
                for (r, x) in cx.rename.iter_mut().enumerate() {
                    *x = r as u8;
                }
                for (j, &r) in tables::PIN_REGS.iter().enumerate() {
                    cx.rename[r as usize] = tables::PIN_REGS[sigma[j] as usize];
                }
                let cont = goes(p.cont, i);
                let target = goes(p.target, i);
                cx.patch(s, addr[i] as *mut u8, (body + cold[i]) as *mut u8, size[i], flipped[i], |sym| match sym {
                    Sym::CONT => cont.map(|x| x as i64),
                    Sym::TARGET => target.map(|x| x as i64),
                    Sym::BODY => Some(body as i64),
                    s => fixed(p, &sigma, s).or_else(|| b.shared(s, p.pc).map(|k| addr[k] as i64)),
                })?;
            }
            for c in calls {
                let to = c.to.or_else(|| b.shared(c.sym, b.pieces[c.piece].pc).map(|k| addr[k] as i64));
                let code = counting(c.count, to.ok_or_else(|| format!("no value for hole {:?}", c.sym))?);
                std::ptr::copy_nonoverlapping(code.as_ptr(), c.at as *mut u8, code.len());
            }
            let code = loops.place(loops_at, |pc| resolve(b.start[pc]))?;
            std::ptr::copy_nonoverlapping(code.as_ptr(), loops_at as *mut u8, code.len());
        }
        Ok(())
    })();
    crate::runtime::sys::code_writable(false);
    let start = calls.first().map_or(entry, |c| c.at);
    crate::runtime::sys::flush_icache(start as *const u8, entry + total - start);
    drop(guard);
    r?;
    if cost::on() {
        let _doing = cost::during(cost::Doing::Measuring);
        let of = |i: usize| b.src.place(f, b.pieces[i].pc);
        let hot = addr[..np].iter().enumerate().map(|(i, &a)| (a, i));
        let map = hot.chain(cold.iter().enumerate().map(|(i, &c)| (body + c, i))).map(|(a, i)| (a, of(i).0, of(i).1));
        let map = map.chain(loops.places().map(|(o, pc)| (loops_at + o, b.src.place(f, pc).0, b.src.place(f, pc).1)));
        cost::code(cost::Code {
            at: entry,
            len: total,
            func: f.id,
            tier: if b.src.from.is_empty() { 1 } else { 2 },
            loops: loops_at,
            map: map.collect(),
            calls: calls
                .iter()
                .map(|&Counted { piece, sym, count, .. }| {
                    let prim = b.pieces[piece].vals.iter().find(|v| v.0 == Sym::PID).map(|v| v.1 as u16);
                    let prim = prim.or(match b.src.code.get(b.pieces[piece].pc) {
                        Some(&(I::PrimCall { id, .. } | I::PrimFast { id, .. })) => Some(id),
                        _ => None,
                    });
                    cost::Call { count, at: addr[piece], helper: format!("{sym:?}"), prim }
                })
                .collect(),
        });
    }
    Ok((entry as *const u8, body as *const u8))
}

/// The one AArch64 instruction that puts `v` in register `rd`: movz or
/// movn with one 16-bit chunk. None: it goes in the literal pool.
fn one_insn(v: i64, rd: u32) -> Option<u32> {
    let u = v as u64;
    for hw in 0..4u32 {
        let sh = 16 * hw;
        if u & !(0xffff << sh) == 0 {
            return Some(0xd280_0000 | hw << 21 | ((u >> sh) as u32 & 0xffff) << 5 | rd);
        }
        if !u & !(0xffff << sh) == 0 {
            return Some(0x9280_0000 | hw << 21 | ((!u >> sh) as u32 & 0xffff) << 5 | rd);
        }
    }
    None
}

/// Invert the condition of the conditional branch at `p`.
#[cfg(target_arch = "x86_64")]
unsafe fn invert(p: *mut u8) {
    // 0f 8c rel32: the low bit of the condition c.
    unsafe { *p.add(1) ^= 1 }
}
#[cfg(target_arch = "aarch64")]
unsafe fn invert(p: *mut u8) {
    // b.cond: the low bit of the condition; cbz/cbnz, tbz/tbnz: bit 24.
    let p = p as *mut u32;
    unsafe {
        let ins = p.read();
        p.write(ins ^ if ins >> 24 == 0x54 { 1 } else { 1 << 24 })
    }
}

/// Filling the holes of one function's stencils.
struct Patch<'a> {
    #[cfg_attr(target_arch = "x86_64", allow(dead_code))]
    arena: &'a mut Arena,
    /// Where the literal pool starts (and its copy before a long body),
    /// and each pooled value's slot.
    pool_at: usize,
    pool_pre: Option<usize>,
    slot_of: &'a HashMap<i64, usize>,
    /// Register renaming for `Reg` holes (AArch64 pins).
    rename: [u8; 32],
}

impl Patch<'_> {
    /// Copy stencil `s` (the first `len` bytes of its likely part to `at`,
    /// the unlikely part to `cold`) and fill its holes.
    /// `flipped`: with its last branch inverted, and CONT and TARGET
    /// exchanged from there on.
    unsafe fn patch(&mut self, s: Stencil, at: *mut u8, cold: *mut u8, len: usize, flipped: bool, val: impl Fn(Sym) -> Option<i64>) -> Result<(), String> {
        unsafe {
            std::ptr::copy_nonoverlapping(s.code.as_ptr(), at, len);
            std::ptr::copy_nonoverlapping(s.code.as_ptr().add(s.hot), cold, s.code.len() - s.hot);
        }
        let branch_at = if flipped { s.hot - s.flip as usize } else { usize::MAX };
        if flipped {
            unsafe { invert(at.add(branch_at)) };
        }
        for mut h in s.holes() {
            let off = h.off as usize;
            if (branch_at..s.hot).contains(&off) {
                h.sym = match h.sym {
                    Sym::CONT => Sym::TARGET,
                    Sym::TARGET => Sym::CONT,
                    sym => sym,
                };
            }
            if off < s.hot && off + 4 > len {
                continue; // in the dropped trailing jump
            }
            let p = unsafe { if off < s.hot { at.add(off) } else { cold.add(off - s.hot) } };
            if h.kind == Kind::Reg {
                // A register field (at bit `addend`) that names a pin.
                let word = p as *mut u32;
                let sh = h.addend as u32;
                unsafe {
                    let ins = word.read_unaligned();
                    let r = self.rename[((ins >> sh) & 31) as usize] as u32;
                    word.write_unaligned((ins & !(31 << sh)) | r << sh);
                }
                continue;
            }
            let v = match h.sym {
                Sym::HOT => Some(at as i64),
                Sym::COLD => Some(cold as i64),
                sym => val(sym),
            };
            let v = v.ok_or_else(|| format!("{}: no value for hole {:?}", s.name, h.sym))?;
            let x = v.wrapping_add(h.addend);
            let range = |lo: i64, hi: i64, what: &str| -> Result<(), String> {
                if (lo..=hi).contains(&x) { Ok(()) } else { Err(format!("{}: {:?} = {} does not fit {}", s.name, h.sym, x, what)) }
            };
            // A pc-relative AArch64 branch: the word offset in `bits` bits at bit 0 or 5.
            let branch = |target: i64, bits: u32, shift: u32| -> Result<u32, String> {
                let d = (target - p as i64) >> 2;
                if d >= -(1 << (bits - 1)) && d < 1 << (bits - 1) && (target - p as i64) & 3 == 0 {
                    Ok(((d as u32) & ((1 << bits) - 1)) << shift)
                } else {
                    Err(format!("{}: {:?} out of branch reach", s.name, h.sym))
                }
            };
            let word = p as *mut u32;
            match h.kind {
                Kind::Abs64 => unsafe { (p as *mut i64).write_unaligned(x) },
                Kind::Abs32 | Kind::Abs32S if h.sym == Sym::IS1 => {
                    // Sign-extended by the code: its low 32 bits.
                    range(i32::MIN as i64, i32::MAX as i64, "32 bits signed")?;
                    unsafe { (p as *mut u32).write_unaligned(x as u32) }
                }
                Kind::Abs32 => {
                    range(0, u32::MAX as i64, "32 bits unsigned")?;
                    unsafe { (p as *mut u32).write_unaligned(x as u32) }
                }
                Kind::Abs32S => {
                    range(i32::MIN as i64, i32::MAX as i64, "32 bits signed")?;
                    unsafe { (p as *mut i32).write_unaligned(x as i32) }
                }
                Kind::Rel32 => {
                    let r = x - p as i64;
                    if !(i32::MIN as i64..=i32::MAX as i64).contains(&r) {
                        return Err(format!("{}: {:?} out of rel32 reach", s.name, h.sym));
                    }
                    unsafe { (p as *mut i32).write_unaligned(r as i32) }
                }
                Kind::Lit => unsafe {
                    let ins = word.read_unaligned();
                    let rd = ins & 31;
                    let new = match one_insn(x, rd) {
                        Some(i) => i,
                        None => {
                            let k = 8 * self.slot_of[&x];
                            let near = branch((self.pool_at + k) as i64, 19, 5);
                            (ins & 0xff00_001f) | near.or_else(|e| self.pool_pre.map_or(Err(e), |a| branch((a + k) as i64, 19, 5)))?
                        }
                    };
                    word.write_unaligned(new)
                },
                Kind::Ld8 if x == -1 => {
                    // The load of a pin the function does not use: a nop.
                    unsafe { word.write_unaligned(0xd503_201f) }
                }
                Kind::Ld8 | Kind::Ld4 | Kind::Ld2 | Kind::Ld1 => {
                    let scale = match h.kind {
                        Kind::Ld8 => 3,
                        Kind::Ld4 => 2,
                        Kind::Ld2 => 1,
                        _ => 0,
                    };
                    range(0, 4095 << scale, "a 12-bit scaled offset")?;
                    if x & ((1 << scale) - 1) != 0 {
                        return Err(format!("{}: {:?} = {} is not aligned", s.name, h.sym, x));
                    }
                    unsafe { word.write_unaligned(word.read_unaligned() | ((x >> scale) as u32) << 10) }
                }
                Kind::B26 => unsafe { word.write_unaligned((word.read_unaligned() & 0xfc00_0000) | branch(x, 26, 0)?) },
                Kind::B19 => unsafe { word.write_unaligned((word.read_unaligned() & 0xff00_001f) | branch(x, 19, 5)?) },
                Kind::B14 => unsafe { word.write_unaligned((word.read_unaligned() & 0xfff8_001f) | branch(x, 14, 5)?) },
                Kind::B19o | Kind::B14o => {
                    let (bits, mask) = if h.kind == Kind::B19o { (19, 0xff00_001f) } else { (14, 0xfff8_001f) };
                    if let Ok(f) = branch(x, bits, 5) {
                        unsafe { word.write_unaligned((word.read_unaligned() & mask) | f) }
                    }
                }
                Kind::AdrP => {
                    let d = ((x & !0xfff) - (p as i64 & !0xfff)) >> 12;
                    unsafe { word.write_unaligned((word.read_unaligned() & 0x9f00_001f) | (d as u32 & 3) << 29 | (d as u32 >> 2 & 0x7ffff) << 5) }
                }
                Kind::AddLo => unsafe { word.write_unaligned((word.read_unaligned() & 0xffc0_03ff) | (x as u32 & 0xfff) << 10) },
                Kind::Reg => unreachable!(),
                Kind::Call => {
                    #[cfg(target_arch = "aarch64")]
                    {
                        let target = match branch(x, 26, 0) {
                            Ok(_) => x,
                            Err(_) => self.arena.veneer(x as usize)? as i64,
                        };
                        unsafe { word.write_unaligned((word.read_unaligned() & 0xfc00_0000) | branch(target, 26, 0)?) }
                    }
                    #[cfg(not(target_arch = "aarch64"))]
                    return Err("bl hole on x86-64".into());
                }
            }
        }
        Ok(())
    }
}
