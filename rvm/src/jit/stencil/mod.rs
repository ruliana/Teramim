//! Stencil JIT: copy-and-patch code
//! generation with no IR.
//!
//! Each bytecode instruction becomes one or a few precompiled stencils
//! (`rvm/stencils/stencils.c`, cut out by `rvm/stencils/gen.py` into
//! `tables.rs`). Compiling a function is: pick the stencils, lay them out,
//! copy their bytes and patch their holes. No IR, no register allocator:
//! memory use is the machine code itself plus one small vector.
//!
//! The code runs on the VM's frames and follows the protocol in
//! `jit/mod.rs`: the host entry has the `Entry`
//! signature; a body takes (thread, frame address, nargs, entry pc) in
//! the preserve_none convention and returns a status; on RETURN the
//! first value is in slot 0 and the count in `Thread::nret`. Slow paths
//! are the same helpers (`jit/helpers.rs`).
//!
//! Pinned slots (`RVM_STENCIL_PINS`, 0 to 4, default 4): the hottest body slots of
//! a function are kept in registers c0..c4 as well as in the frame
//! (write-through), so reads of them need no load. After anything that
//! may move objects they are read again from the frame.

mod tables;

use super::helpers as h;
use crate::code::{self, Func, bytecode::*};
use crate::interp::thread::Thread;
use crate::object::{self as o, FALSE, NIL, Value};
use tables::{INDEX, NBASE, NPINS, St, Sym};
use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Abs64,
    Abs32,
    Abs32S,
    Rel32,
}

pub struct Hole {
    pub off: u32,
    pub kind: Kind,
    pub sym: Sym,
    pub addend: i64,
}

pub struct Stencil {
    pub name: &'static str,
    pub code: &'static [u8],
    pub holes: Vec<Hole>,
    /// Ends with `jmp CONT` (1) or `jmp TARGET` (2), 5 bytes, dropped
    /// when that label is the next piece; 0: neither.
    pub tail: u8,
}

/// Every stencil, decoded once from the generated blob (`tables::BLOB`,
/// layout in gen.py): the base ones in `St` order, then the pinned
/// variants.
fn stencils() -> &'static [Stencil] {
    static ALL: std::sync::OnceLock<Vec<Stencil>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let b = tables::BLOB;
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let (n, nh) = (u32_at(0) as usize, u32_at(4) as usize);
        let holes0 = 12 + 16 * n;
        let code0 = holes0 + 8 * nh;
        let kinds = [Kind::Abs64, Kind::Abs32, Kind::Abs32S, Kind::Rel32];
        (0..n)
            .map(|k| {
                let r = 12 + 16 * k;
                let (co, ho, cl, hn) = (u32_at(r) as usize, u32_at(r + 4) as usize, u16_at(r + 8) as usize, u16_at(r + 10) as usize);
                let holes = (0..hn)
                    .map(|j| {
                        let h = holes0 + 8 * (ho + j);
                        Hole {
                            off: u16_at(h) as u32,
                            kind: kinds[b[h + 2] as usize],
                            sym: tables::SYMS[b[h + 3] as usize],
                            addend: i32::from_le_bytes(b[h + 4..h + 8].try_into().unwrap()) as i64,
                        }
                    })
                    .collect();
                Stencil { name: tables::NAMES[u16_at(r + 12) as usize], code: &b[code0 + co..code0 + co + cl], holes, tail: b[r + 14] }
            })
            .collect()
    })
}

/// Where a continuation goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lbl {
    /// The next piece.
    Next,
    /// The first piece of bytecode pc.
    Pc(usize),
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
/// piece of JIT code is within rel32 reach of every other.
struct Arena {
    base: usize,
    used: usize,
    size: usize,
}

static ARENA: Mutex<Arena> = Mutex::new(Arena { base: 0, used: 0, size: 0 });

/// Bytes of machine code emitted so far.
pub fn code_bytes() -> usize {
    ARENA.lock().unwrap().used
}

fn alloc_code(n: usize) -> Result<*mut u8, String> {
    let mut a = ARENA.lock().unwrap();
    if a.base == 0 {
        let size = 1usize << 30;
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err("mmap failed".into());
        }
        a.base = p as usize;
        a.size = size;
    }
    let off = (a.used + 15) & !15;
    if off + n > a.size {
        return Err("stencil arena full".into());
    }
    a.used = off + n;
    Ok((a.base + off) as *mut u8)
}

fn pins() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RVM_STENCIL_PINS").ok().and_then(|s| s.parse().ok()).unwrap_or(4).min(NPINS)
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
        Sym::H_SLOW => h::slow as usize as i64,
        Sym::H_POLL => h::poll as usize as i64,
        Sym::H_CALL_SLOW => h::call_slow as usize as i64,
        Sym::H_ERROR => h::error as usize as i64,
        Sym::H_ARITY_ERROR => h::arity_error as usize as i64,
        Sym::H_ARITY_FILL => h::arity_fill as usize as i64,
        Sym::H_BIND_KW => h::bind_kw as usize as i64,
        Sym::H_ALLOC => h::alloc as usize as i64,
        Sym::H_RECV => h::recv as usize as i64,
        Sym::H_RET_LIST => h::ret_list as usize as i64,
        Sym::H_PRIM_CALL => h::prim_call as usize as i64,
        Sym::H_THROW => h::throw as usize as i64,
        Sym::H_PROMPT => h::prompt as usize as i64,
        Sym::H_UNWIND => h::unwind as usize as i64,
        Sym::H_WIND => h::wind as usize as i64,
        Sym::H_PUSH_FLUID => h::push_fluid as usize as i64,
        Sym::H_PRIM => h::prim as usize as i64,
        Sym::H_PRIM_OBJECT => h::prim_object as usize as i64,
        Sym::H_FASTTAB => fast_table().as_ptr() as usize as i64,
        _ => return None,
    })
}

struct Builder<'a> {
    f: &'a Func,
    pieces: Vec<Piece>,
    /// First piece of each pc.
    start: Vec<usize>,
    pc: usize,
    pins: Vec<S>,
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
        &self.f.code[self.pc] as *const I as i64
    }
}

fn fits(v: i64) -> bool {
    i32::try_from(v).is_ok()
}

const _: () = assert!(o::F_APPLICABLE == 1 << 17);
const _: () = assert!(o::T_PRIM == 8 && o::T_CLOSURE == 7 && o::F_DEEP == 1 << 19);
const _: () = assert!(o::T_VECTOR == 5 && o::T_VARIABLE == 6 && o::T_STRUCT == 9);
const _: () = assert!(o::UNDEFINED.0 == 0x32 && FALSE.0 == 2);

fn op1(op: O1) -> Option<St> {
    Some(match op {
        O1::VarRef => St::varref,
        O1::VarRefChecked => St::varref_checked,
        O1::VectorLength => St::vector_length,
        O1::StructVtable => St::struct_vtable,
        O1::UntagFixnum => St::untag_fix,
        O1::TagFixnum => St::tag_fix,
        O1::UntagChar => St::untag_char,
        O1::TagChar => St::tag_char,
        O1::Identity => St::mov,
        O1::ScmToS64 => St::scm_to_s64,
        O1::ScmToU64 => St::scm_to_u64,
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
        O2::URsh => St::ursh,
        O2::ULsh => St::ulsh,
        O2::SRsh => St::srsh,
        _ => return None,
    })
}

/// (stencil, I1, I2) for an `OpI`.
fn opi(op: OI, imm: i64) -> Option<(St, i64, i64)> {
    let r = match op {
        OI::FreeRef => (St::freeref, 8 * (2 + imm), 0),
        OI::VectorRefImm => (St::vector_ref_imm, imm, 8 * (1 + imm)),
        OI::StructRefImm => (St::struct_ref_imm, imm + 1, 8 * (2 + imm)),
        OI::PairRef => (St::pair_ref, 0, 8 * imm - o::PAIR_TAG as i64),
        OI::UAddImm | OI::SAddImm => (St::uaddi, imm, 0),
        OI::USubImm | OI::SSubImm => (St::uaddi, imm.wrapping_neg(), 0),
        OI::UMulImm | OI::SMulImm => (St::umuli, imm, 0),
        OI::URshImm => (St::urshi, imm, 0),
        OI::ULshImm => (St::ulshi, imm, 0),
        OI::SRshImm => (St::srshi, imm, 0),
        OI::RshImm => (St::rshi, imm, 0),
        _ => return None,
    };
    (fits(r.1) && fits(r.2)).then_some(r)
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
    bool_w(a == FALSE.0)
}
extern "C" fn fp_null(a: u64, _: u64) -> u64 {
    bool_w(a == o::NIL.0)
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
    let mut l = Value(l);
    loop {
        if l == NIL {
            return FALSE.0;
        }
        let (Some(e), Some(rest)) = (o::car(l), o::cdr(l)) else { return 0 };
        match o::car(e) {
            Some(x) if x.0 == k => return e.0,
            Some(_) => {}
            None => return 0,
        }
        l = rest;
    }
}
extern "C" fn fp_memq(k: u64, l: u64) -> u64 {
    let mut l = Value(l);
    loop {
        if l == NIL {
            return FALSE.0;
        }
        let (Some(x), Some(rest)) = (o::car(l), o::cdr(l)) else { return 0 };
        if x.0 == k {
            return l.0;
        }
        l = rest;
    }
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
        _ => return None,
    };
    Some(f as usize)
}

/// Short forms by primitive id, for a primitive object called as an
/// unknown callee: entry `2 * id + nargs - 1` (1 or 2 arguments), 0 when
/// there is none.
pub fn fast_table() -> &'static [usize] {
    static T: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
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

/// Compile `f`: (host entry, body).
pub fn compile(f: &'static Func) -> Result<(*const u8, *const u8), String> {
    let npin = pins();
    let n = f.code.len();
    let mut b = Builder { f, pieces: Vec::with_capacity(2 * n + 4), start: vec![0; n + 1], pc: 0, pins: pin_slots(f, npin) };
    use Sym::*;
    // Body: stack check, then the loop-head entries.
    b.next(St::prologue, &[]);
    for &e in f.entries.iter() {
        if e != 0 {
            b.put(St::entry_cmp, &[(I1, e as i64)], Lbl::Next, Lbl::Pc(e as usize));
        }
    }
    let fid = f.id;
    for pc in 0..n {
        b.pc = pc;
        b.start[pc] = b.pieces.len();
        let ins = f.code[pc];
        let insp = b.ins_ptr();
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
                b.next(St::poll, &[]);
                b.put(St::jmp, &[], Lbl::None, Lbl::Pc(t as usize));
            }
            I::Enter => b.next(St::poll, &[]),
            I::Arity { req, opt, rest, alt } => {
                let v = [(I1, req as i64), (I2, opt as i64)];
                match (alt == NO_ALT, rest) {
                    (true, false) => b.next(St::arity, &v),
                    (true, true) => b.next(St::arity_rest, &v),
                    (false, r) => b.put(if r { St::arity_rest_alt } else { St::arity_alt }, &v, Lbl::Next, Lbl::Pc(alt as usize)),
                }
                if opt > 0 || rest {
                    b.next(St::arity_fill, &[(I1, req as i64), (I2, opt as i64), (I3, rest as i64)]);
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
                B1::Vector | B1::Struct | B1::Variable | B1::String | B1::Symbol | B1::Bignum => {
                    let ty = match op {
                        B1::Vector => o::T_VECTOR,
                        B1::Struct => o::T_STRUCT,
                        B1::Variable => o::T_VARIABLE,
                        B1::String => o::T_STRING,
                        B1::Symbol => o::T_SYMBOL,
                        _ => o::T_BIGNUM,
                    };
                    b.branch(St::br1_type, &[(A, sl(a)), (I2, ty as i64)], neg, t)
                }
                B1::Flonum => b.branch(St::br1_flonum, &[(A, sl(a)), (I2, o::T_FLONUM as i64)], neg, t),
                B1::Never if !neg => {}
                B1::Never => b.put(St::jmp, &[], Lbl::None, Lbl::Pc(t as usize)),
                _ => b.branch(St::br_slow, &[(INS, insp)], neg, t),
            },
            I::Switch { a, table } => {
                // A compare per entry, then the default.
                let tab = &f.tables[table as usize];
                for (i, &tg) in tab.iter().enumerate().take(tab.len() - 1) {
                    b.put(St::brimm_eq, &[(A, sl(a)), (IS1, i as i64)], Lbl::Next, Lbl::Pc(tg as usize));
                }
                b.put(St::jmp, &[], Lbl::None, Lbl::Pc(*tab.last().unwrap() as usize));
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
                Some(st) => b.next(st, &[(D, sl(d)), (A, sl(a)), (K2, o::make_header(o::T_VARIABLE, 0, 2) as i64), (INS, insp)]),
                None => b.next(St::op_slow, &[(INS, insp)]),
            },
            I::Op2 { op, d, a, b: y } => match op2(op) {
                Some(st) => b.next(st, &[(D, sl(d)), (A, sl(a)), (B, sl(y)), (INS, insp)]),
                None => b.next(St::op_slow, &[(INS, insp)]),
            },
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
                    Some(st) => b.next(st, &[(A, sl(a)), (B, sl(y)), (K, crate::heap::barrier_flag() as i64), (INS, insp)]),
                    None => b.next(St::op_slow, &[(INS, insp)]),
                }
            }
            I::Set3 { op, a, b: y, c } => {
                let st = match op {
                    O3Set::VectorSet => Some(St::vector_set),
                    O3Set::StructSet => Some(St::struct_set),
                    _ => None,
                };
                match st {
                    Some(st) => b.next(st, &[(A, sl(a)), (B, sl(y)), (C, sl(c)), (K, crate::heap::barrier_flag() as i64), (INS, insp)]),
                    None => b.next(St::op_slow, &[(INS, insp)]),
                }
            }
            I::SetI { op, a, b: y, imm } => {
                let st = match op {
                    OISet::VectorSetImm => Some((St::vector_set_imm, imm, 8 * (1 + imm))),
                    OISet::StructSetImm => Some((St::struct_set_imm, imm + 1, 8 * (2 + imm))),
                    OISet::PairSet => Some((St::pair_set, 0, 8 * imm - o::PAIR_TAG as i64)),
                    OISet::FreeSet => Some((St::free_set, 0, 8 * (2 + imm))),
                };
                match st.filter(|&(_, i1, i2)| fits(i1) && fits(i2)) {
                    Some((st, i1, i2)) => b.next(
                        st,
                        &[(A, sl(a)), (B, sl(y)), (I1, i1), (I2, i2), (K, crate::heap::barrier_flag() as i64), (INS, insp)],
                    ),
                    None => b.next(St::op_slow, &[(INS, insp)]),
                }
            }
            I::MakeClosure { d, nfree } => {
                let hd = o::make_header(o::T_CLOSURE, o::F_DEEP, 1 + nfree);
                b.next(St::make_closure, &[(D, sl(d)), (N, nfree as i64), (K, hd as i64), (K2, FALSE.0 as i64)]);
            }
            I::SetCode { c, code: cs } => b.next(St::set_code, &[(C, sl(c)), (D, sl(cs))]),
            I::MakePairEnv { d } => b.next(St::make_pair_env, &[(D, sl(d)), (K, FALSE.0 as i64)]),
            I::Call { f: fs, nargs } => {
                let mut v = vec![
                    (F, sl(fs)),
                    (I1, fs as i64),
                    (K, ra(fid, (pc + 1) as u32) as i64),
                    (N, nargs as i64),
                    (I2, o::T_CLOSURE as i64),
                    (K2, code::slots() as i64),
                    (I3, OFF_NATIVE_BODY),
                    (C, OFF_FRAME_LEN),
                    (INS, insp),
                ];
                let st = match hint_target(f, pc, nargs) {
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
                    (K, ra(fid, (pc + 1) as u32) as i64),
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
                        (K, ra(fid, (pc + 1) as u32) as i64),
                        (FLEN, 8 * tf.frame_len as i64),
                        (K2, &tf.native_body as *const _ as i64),
                        (N, nargs as i64),
                        (I2, func as i64),
                        (INS, insp),
                    ],
                );
            }
            I::Recv1 { f: fs, d } => b.next(St::recv1, &[(D, sl(d)), (F, sl(fs))]),
            I::Recv { f: fs, rest, list } if rest >= DROP_REST => {
                let ds = &f.lists[list as usize];
                b.next(
                    if rest == DROP_REST { St::recv_n_more } else { St::recv_n },
                    &[(F, fs as i64), (I1, rest as i64), (I2, list as i64), (N, ds.len() as i64)],
                );
                for (i, &d) in ds.iter().enumerate() {
                    b.next(St::mov, &[(D, sl(d)), (A, sl(fs + i as S))]);
                }
            }
            I::Recv { f: fs, rest, list } => b.next(St::recv, &[(F, fs as i64), (I1, rest as i64), (I2, list as i64)]),
            I::TailCall { f: fs, nargs } | I::TailCallK { f: fs, nargs, .. } => {
                for i in 0..=nargs {
                    if fs != 0 {
                        b.next(St::mov, &[(D, sl(i)), (A, sl(fs + i))]);
                    }
                }
                match ins {
                    I::TailCallK { func, .. } if func == fid => b.put(St::tail_self, &[(N, nargs as i64)], Lbl::None, Lbl::Pc(0)),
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
                        match hint_target(f, pc, nargs) {
                            Some((c, Callee::Func(id))) if id == fid => {
                                b.put(St::tail_hself, &[(K3, c.0 as i64), (N, nargs as i64)], Lbl::Next, Lbl::Pc(0))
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
                        &[(N, nargs as i64), (I2, o::T_CLOSURE as i64), (K2, code::slots() as i64), (I3, OFF_NATIVE_BODY), (C, OFF_FRAME_LEN)],
                        Lbl::None,
                        Lbl::None,
                    )
                    }
                }
            }
            I::Ret1(s) => b.put(St::ret1, &[(A, sl(s))], Lbl::None, Lbl::None),
            I::Ret { list } => b.put(St::ret_list, &[(I1, list as i64)], Lbl::None, Lbl::None),
            I::PrimCall { d, id, f: fs, nargs } => b.next(St::prim_call, &[(D, d as i64), (I1, id as i64), (F, fs as i64), (N, nargs as i64)]),
            I::Throw { idx, list } => b.put(St::throw, &[(I1, idx as i64), (I2, list as i64)], Lbl::None, Lbl::None),
            I::Unreachable => b.put(St::unreachable, &[], Lbl::None, Lbl::None),
            I::Prompt { tag, escape, handler } => b.next(St::prompt, &[(A, sl(tag)), (I1, escape as i64), (I2, handler as i64)]),
            I::Unwind | I::PopFluid => b.next(St::unwind, &[]),
            I::Wind { a, b: y } => b.next(St::wind, &[(A, sl(a)), (B, sl(y))]),
            I::PushFluid { a, b: y } => b.next(St::push_fluid, &[(A, sl(a)), (B, sl(y))]),
        }
    }
    b.start[n] = b.pieces.len();
    emit(f, &b)
}

/// The body slots kept in registers (at most `npin`): the most read
/// ones, counted statically, a read inside a loop counting 8.
fn pin_slots(f: &Func, npin: usize) -> Vec<S> {
    if npin == 0 {
        return Vec::new();
    }
    let n = f.code.len();
    // Loop depth by pc: each back edge `Loop(t)` at pc covers t..=pc.
    let mut depth = vec![0u32; n + 1];
    for (pc, ins) in f.code.iter().enumerate() {
        if let I::Loop(t) = *ins {
            for d in depth.iter_mut().take(pc + 1).skip(t as usize) {
                *d += 1;
            }
        }
    }
    let mut score: HashMap<S, u64> = HashMap::new();
    for (pc, ins) in f.code.iter().enumerate() {
        let w = 8u64.pow(depth[pc].min(4));
        let mut read = |s: S| *score.entry(s).or_default() += w;
        match *ins {
            I::Mov(_, a)
            | I::Br1 { a, .. }
            | I::BrFalse { a, .. }
            | I::BrConst { a, .. }
            | I::BrImm { a, .. }
            | I::BrCmpI { a, .. }
            | I::Switch { a, .. }
            | I::AddImm { a, .. }
            | I::SubImm { a, .. }
            | I::Op1 { a, .. }
            | I::OpI { a, .. }
            | I::Ret1(a) => read(a),
            I::Br2 { a, b, .. }
            | I::BrEq { a, b, .. }
            | I::BrLt { a, b, .. }
            | I::BrNumEq { a, b, .. }
            | I::Add { a, b, .. }
            | I::Sub { a, b, .. }
            | I::Op2 { a, b, .. }
            | I::Set2 { a, b, .. }
            | I::SetI { a, b, .. } => {
                read(a);
                read(b)
            }
            I::Set3 { a, b, .. } => {
                read(a);
                read(b)
            }
            _ => {}
        }
    }
    let mut v: Vec<(S, u64)> = score.into_iter().filter(|&(_, c)| c >= 2).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter().take(npin).map(|(s, _)| s).collect()
}

/// The stencil for piece `p`: the pinned variant for where its operands
/// live when the function has pinned slots.
fn pick(b: &Builder, p: &Piece) -> &'static Stencil {
    if b.pins.is_empty() {
        return &stencils()[p.st as usize];
    }
    let (first, mask) = INDEX[p.st as usize];
    let mut k = 0;
    let mut stride = 1;
    for (i, sym) in [Sym::A, Sym::B, Sym::D].into_iter().enumerate() {
        if mask >> i & 1 == 0 {
            continue;
        }
        let v = p.vals.iter().find(|(s, _)| *s == sym).map(|&(_, v)| v);
        let loc = v.and_then(|v| b.pins.iter().position(|&s| sl(s) == v)).map_or(0, |j| j + 1);
        k += loc * stride;
        stride *= NPINS + 1;
    }
    &stencils()[NBASE + first as usize + k]
}

fn emit(f: &Func, b: &Builder) -> Result<(*const u8, *const u8), String> {
    let np = b.pieces.len();
    let label = |l: Lbl, i: usize| -> Option<usize> {
        match l {
            Lbl::Next => Some(i + 1),
            Lbl::Pc(pc) => Some(b.start[pc]),
            Lbl::None => None,
        }
    };
    // Sizes: a trailing jump to the piece that follows is dropped.
    let mut size = Vec::with_capacity(np);
    for (i, p) in b.pieces.iter().enumerate() {
        let s = pick(b, p);
        let strip = match s.tail {
            1 => label(p.cont, i) == Some(i + 1),
            2 => label(p.target, i) == Some(i + 1),
            _ => false,
        };
        size.push(s.code.len() - if strip { 5 } else { 0 });
    }
    let entry_st = &stencils()[St::host_entry as usize];
    let body_len: usize = size.iter().sum();
    let total = entry_st.code.len() + 16 + body_len;
    let mem = alloc_code(total)?;
    let entry = mem as usize;
    let body = (entry + entry_st.code.len() + 15) & !15;
    let mut addr = Vec::with_capacity(np + 1);
    let mut a = body;
    for &s in &size {
        addr.push(a);
        a += s;
    }
    addr.push(a);
    // A piece past the end (a fall-through off the last pc) never runs.
    let resolve = |i: usize| -> usize { addr[i.min(np)] };
    let ins_ptr = |pc: usize| -> i64 { if pc < f.code.len() { &f.code[pc] as *const I as i64 } else { 0 } };
    unsafe {
        patch(entry_st, entry as *mut u8, entry_st.code.len(), |sym| match sym {
            Sym::BODY => Some(body as i64),
            s => common(s),
        })?;
        for (i, p) in b.pieces.iter().enumerate() {
            let s = pick(b, p);
            let at = addr[i];
            let pc = p.pc;
            let cont = label(p.cont, i).map(resolve);
            let target = label(p.target, i).map(resolve);
            patch(s, at as *mut u8, size[i], |sym| {
                if let Some(&(_, v)) = p.vals.iter().find(|(k, _)| *k == sym) {
                    return Some(v);
                }
                match sym {
                    Sym::CONT => cont.map(|x| x as i64),
                    Sym::TARGET => target.map(|x| x as i64),
                    Sym::FID => Some(f.id as i64),
                    Sym::BODY => Some(body as i64),
                    Sym::PC => Some(pc as i64),
                    Sym::INS => Some(ins_ptr(pc)),
                    Sym::P0 | Sym::P1 | Sym::P2 | Sym::P3 => {
                        let k = match sym {
                            Sym::P0 => 0,
                            Sym::P1 => 1,
                            Sym::P2 => 2,
                            Sym::P3 => 3,
                            _ => 4,
                        };
                        // An unused pin reloads slot 0 (always there).
                        Some(b.pins.get(k).map_or(0, |&s| sl(s)))
                    }
                    s => common(s),
                }
            })?;
        }
    }
    if std::env::var_os("RVM_PERF_MAP").is_some() {
        use std::io::Write;
        let fname = crate::printer::to_string(f.name, false);
        if let Ok(mut fh) = std::fs::OpenOptions::new().create(true).append(true).open(format!("/tmp/perf-{}.map", std::process::id())) {
            let _ = writeln!(fh, "{:x} {:x} stencil:{}#{}", body, body_len, fname, f.id);
        }
    }
    if let Ok(dir) = std::env::var("RVM_JIT_BIN") {
        let bytes = unsafe { std::slice::from_raw_parts(body as *const u8, body_len) };
        let _ = std::fs::write(format!("{}/s{}-{:x}.bin", dir, f.id, body), bytes);
    }
    Ok((entry as *const u8, body as *const u8))
}

/// Copy stencil `s` (its first `len` bytes) to `at` and fill its holes.
unsafe fn patch(s: &Stencil, at: *mut u8, len: usize, val: impl Fn(Sym) -> Option<i64>) -> Result<(), String> {
    unsafe { std::ptr::copy_nonoverlapping(s.code.as_ptr(), at, len) };
    for h in &s.holes {
        let off = h.off as usize;
        if off + 4 > len {
            continue; // in the dropped trailing jump
        }
        let v = val(h.sym).ok_or_else(|| format!("{}: no value for hole {:?}", s.name, h.sym))?;
        let p = unsafe { at.add(off) };
        let x = v.wrapping_add(h.addend);
        if h.sym == Sym::IS1 && h.kind != Kind::Abs64 && h.kind != Kind::Rel32 {
            // Sign-extended by the code: its low 32 bits.
            if i32::try_from(x).is_err() {
                return Err(format!("{}: {:?} = {} does not fit 32 bits signed", s.name, h.sym, x));
            }
            unsafe { (p as *mut u32).write_unaligned(x as u32) };
            continue;
        }
        match h.kind {
            Kind::Abs64 => unsafe { (p as *mut i64).write_unaligned(x) },
            Kind::Abs32 => {
                if !(0..=u32::MAX as i64).contains(&x) {
                    return Err(format!("{}: {:?} = {} does not fit 32 bits unsigned", s.name, h.sym, x));
                }
                unsafe { (p as *mut u32).write_unaligned(x as u32) }
            }
            Kind::Abs32S => {
                if !(i32::MIN as i64..=i32::MAX as i64).contains(&x) {
                    return Err(format!("{}: {:?} = {} does not fit 32 bits signed", s.name, h.sym, x));
                }
                unsafe { (p as *mut i32).write_unaligned(x as i32) }
            }
            Kind::Rel32 => {
                let r = x - p as i64;
                if !(i32::MIN as i64..=i32::MAX as i64).contains(&r) {
                    return Err(format!("{}: {:?} out of rel32 reach", s.name, h.sym));
                }
                unsafe { (p as *mut i32).write_unaligned(r as i32) }
            }
        }
    }
    Ok(())
}
