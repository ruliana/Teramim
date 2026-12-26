//! Copy-and-patch stencils for Teramim's JIT (docs/architecture.md, section 9).
//!
//! Each stencil is the machine code of one bytecode instruction (or a
//! piece of one). The generator (`src/main.rs`) compiles this file with
//! the pinned nightly rustc, cuts each function out of the object file
//! and records its holes: undefined symbols the JIT patches with
//! operands, addresses and constants when it copies the stencil
//! (jit/stencil/mod.rs).
//!
//! Every stencil has the same prototype (`st!`), uses the
//! rust-preserve-none convention (arguments in registers, no
//! callee-saved registers) and ends in a guaranteed tail call (`become`)
//! to `CONT` (the next stencil, `next!`) or `TARGET` (a branch target,
//! `jump!`). The JIT lays stencils out in bytecode order and drops a
//! trailing jump to the stencil that follows.
//!
//! Hole kinds (by how they are referenced, see the generator):
//!   small: `SM!(x)`, a 32-bit immediate or displacement (slot offsets,
//!          pcs, Thread field offsets, small constants);
//!   big:   `BIG!(x)`, a 64-bit immediate (values, pointers);
//!   helper: `H!(H_x(..) -> r)`, a C-convention function;
//!   jump:  `CONT`, `TARGET`, `BODY`: rel32 / b to JIT code.
//! On AArch64 every value is one literal load and memory at a hole
//! offset one ldr/str (see the AArch64 macros below).
//!
//! Extending: write the stencil here (`st!(S_name, s, { .. })`, operands
//! read with `RD!(s, A)`, written with `WR!(s, v)`, slow path through
//! `SLOWPATH!` or a helper), map the instruction to `St::name` in
//! jit/stencil/mod.rs with the hole values it needs, give any new helper
//! hole its address in `common`, then run `cargo run --release` in
//! rvm/stencils and commit stencils_*.bin and tables_*.rs with the
//! change (CI checks that they match this file).
//! A small hole is zero-extended: a negative immediate needs `SI!` (hole
//! IS1) or `BIG!`. The compiler assumes a hole's address is never 0:
//! launder a hole that can be 0 with `SMV!`. AArch64: fast paths must not
//! save x30 at entry; the generator checks it (see `EXIT_ST!` and
//! `alloc_then!`).
//!
//! Integer arithmetic wraps (compiled without overflow checks), and
//! nothing here may panic: there is nothing to link a panic to.

#![no_std]
#![crate_type = "lib"]
#![feature(explicit_tail_calls, rust_preserve_none_cc, core_intrinsics, stmt_expr_attributes, core_float_math)]
#![allow(internal_features, incomplete_features)]
#![allow(non_snake_case, non_upper_case_globals, unused_macros, unused_assignments, unused_mut, unused_variables, dead_code)]
#![allow(improper_ctypes, unsafe_op_in_unsafe_fn, unreachable_code)]

use core::arch::asm;
use core::intrinsics::{likely, unchecked_div, unchecked_rem, unchecked_shl, unchecked_shr, unlikely};
use core::mem::{MaybeUninit, transmute};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::Release};

// ---- registers and prototype ---------------------------------------------

/// The generator's settings: how many slots are pinned, and where each
/// operand lives (0 = the frame slot, k = pinned register c(k-1)). It
/// compiles a variant per combination for the stencils whose code depends
/// on them.
const fn setting(s: Option<&str>) -> usize {
    match s {
        Some(s) => (s.as_bytes()[0] - b'0') as usize,
        None => 0,
    }
}
const NPIN: usize = setting(option_env!("NPIN"));
const LA: usize = setting(option_env!("LA"));
const LB: usize = setting(option_env!("LB"));
const LD: usize = setting(option_env!("LD"));

/// A thread, a frame (or any array of words), a pinned register (which
/// may hold nothing).
type T = *mut u8;
type W = *mut u64;
type P = MaybeUninit<u64>;

/// The registers every stencil receives and passes on: the thread, the
/// frame address, the argument count (only meaningful before `Arity`), a
/// scratch word (the entry pc at the start), and the pinned slots c[0]..
/// (copies of frame slots; the frame stays the truth, see RELOAD below).
/// preserve-none passes them in order in x86-64's r12.. and AArch64's
/// x20..x28, x0..: on AArch64 every pin is in a register a C helper keeps
/// (x22..x27), so the JIT may permute pins freely (jit/stencil/mod.rs).
/// Six pins, not seven: nargs then sits in x28, which a helper keeps too,
/// so a slow path needs one spare register (x19) for x; a second would
/// be x29, which is saved at entry, before the fast path, costing an
/// stp/ldp pair in every stencil.
#[derive(Clone, Copy)]
struct Cx {
    t: T,
    fp: W,
    nargs: u64,
    x: u64,
    c: [P; NP],
}

#[cfg(target_arch = "x86_64")]
#[macro_use]
mod proto {
    pub const NP: usize = 5;
    /// A stencil (or any compiled body) and a call of one that passes `$s` on.
    pub type Body = unsafe extern "rust-preserve-none" fn(super::T, super::W, u64, u64, super::P, super::P, super::P, super::P, super::P) -> u32;
    macro_rules! st {
        ($n:ident, $s:ident, $b:block) => {
            #[unsafe(no_mangle)]
            pub unsafe extern "rust-preserve-none" fn $n(t: T, fp: W, nargs: u64, x: u64, c0: P, c1: P, c2: P, c3: P, c4: P) -> u32 {
                let mut $s = Cx { t, fp, nargs, x, c: [c0, c1, c2, c3, c4] };
                $b
            }
        };
    }
    macro_rules! go {
        ($f:expr, $s:ident) => {
            become $f($s.t, $s.fp, $s.nargs, $s.x, $s.c[0], $s.c[1], $s.c[2], $s.c[3], $s.c[4])
        };
    }
    macro_rules! jit_code {
        ($($n:ident)*) => { unsafe extern "rust-preserve-none" {
            $(fn $n(t: T, fp: W, nargs: u64, x: u64, c0: P, c1: P, c2: P, c3: P, c4: P) -> u32;)*
        } };
    }
}
#[cfg(target_arch = "aarch64")]
#[macro_use]
mod proto {
    pub const NP: usize = 6;
    pub type Body =
        unsafe extern "rust-preserve-none" fn(super::T, super::W, super::P, super::P, super::P, super::P, super::P, super::P, u64, u64) -> u32;
    /// With `pin_rot` every pin sits one register over. The generator
    /// compiles both ways: the code must be the same but for the names of
    /// the registers, or the JIT could not rename pins.
    pub const ROT: usize = if cfg!(pin_rot) { 1 } else { 0 };
    macro_rules! st {
        ($n:ident, $s:ident, $b:block) => {
            #[unsafe(no_mangle)]
            pub unsafe extern "rust-preserve-none" fn $n(t: T, fp: W, p0: P, p1: P, p2: P, p3: P, p4: P, p5: P, nargs: u64, x: u64) -> u32 {
                let p = [p0, p1, p2, p3, p4, p5, p0];
                let mut $s = Cx { t, fp, nargs, x, c: [p[ROT], p[1 + ROT], p[2 + ROT], p[3 + ROT], p[4 + ROT], p[5 + ROT]] };
                $b
            }
        };
    }
    macro_rules! go {
        ($f:expr, $s:ident) => {
            become $f($s.t, $s.fp, $s.c[(6 - ROT) % 6], $s.c[1 - ROT], $s.c[2 - ROT], $s.c[3 - ROT], $s.c[4 - ROT], $s.c[5 - ROT], $s.nargs, $s.x)
        };
    }
    macro_rules! jit_code {
        ($($n:ident)*) => { unsafe extern "rust-preserve-none" {
            $(fn $n(t: T, fp: W, p0: P, p1: P, p2: P, p3: P, p4: P, p5: P, nargs: u64, x: u64) -> u32;)*
        } };
    }
}
use proto::*;

jit_code! { CONT TARGET BODY SLOW_JOIN CALL_JOIN UNKNOWN UNKNOWN_TAIL }

macro_rules! next {
    ($s:ident) => { go!(CONT, $s) };
}
macro_rules! jump {
    ($s:ident) => { go!(TARGET, $s) };
}
macro_rules! branch {
    ($s:ident, $c:expr) => { { if $c { jump!($s) } next!($s) } };
}
/// A tail call to a body (N arguments); the pins pass on.
macro_rules! tail_body {
    ($s:ident, $b:expr) => { { $s.nargs = SM!(N); $s.x = 0; go!(transmute::<u64, Body>($b), $s) } };
}

/// A call to a body. Its pins start empty: x86-64 zeroes them (measured
/// faster than leaving them undefined), AArch64 leaves them.
#[inline(always)]
unsafe fn callx(b: Body, t: T, fp: W, nargs: u64, x: u64) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        let z = P::new(0);
        b(t, fp, nargs, x, z, z, z, z, z)
    }
    #[cfg(target_arch = "aarch64")]
    {
        let z = P::uninit();
        b(t, fp, z, z, z, z, z, z, nargs, x)
    }
}

// ---- holes ---------------------------------------------------------------

macro_rules! holes {
    ($($n:ident)*) => { unsafe extern "C" { $(static $n: u8;)* } };
}
holes! {
    A B C D F N I1 I2 I3 PC FID FLEN PID IS1 K K2 K3 K4 KI INS SITE KF P0 P1 P2 P3 P4 P5
    T_POLL T_STACK T_FP T_FUNC T_PC T_NRET T_NARGS T_TAIL_FUNC T_NATIVE_LIMIT T_LIMIT_PTR T_ALLOC
    H_SLOW H_POLL H_POLL_COUNTED H_CALL_SLOW H_ERROR H_ARITY_ERROR H_ARITY_FILL H_BIND_KW H_ALLOC H_RET_LIST
    H_PRIM_CALL H_THROW H_RESPEC H_PROMPT H_UNWIND H_WIND H_PUSH_FLUID H_PUSH_STATE H_PRIM H_PRIM_OBJECT H_DISPATCH H_FASTTAB H_STRING_REF H_STRING_SET
}

// Hole forms, per machine:
//   SM(n)     a small value (32 bits, zero-extended), SI(n) signed;
//   SMV(n)    a small value that may be 0 (see the header);
//   BIG(n)    any 64-bit word;
//   HFN(n)    a helper's address, to call;
//   LDX, STX(ty, b, n, o)   the word (or half) at b + n + o;
//   EXIT_ST, EXIT_LD        thread fields on the way out (see below).
#[cfg(target_arch = "x86_64")]
#[macro_use]
mod hole {
    // The address of an extern is the value: an immediate or displacement
    // in the instruction (rel32 jumps, abs32 operands).
    macro_rules! SM {
        ($n:ident) => { (&raw const $n) as u64 };
    }
    macro_rules! SI {
        ($n:ident) => { (&raw const $n) as u64 as i32 as i64 };
    }
    macro_rules! SMV {
        ($n:ident) => { { let mut v = SM!($n); asm!("/* {0} */", inout(reg) v, options(pure, nomem, nostack, preserves_flags)); v } };
    }
    // A movabs, so the value may be any 64-bit word.
    macro_rules! BIG {
        ($n:ident) => { { let v: u64; asm!("movabs {0}, offset {1}", out(reg) v, sym $n, options(pure, nomem, nostack, preserves_flags)); v } };
    }
    macro_rules! HFN {
        ($n:ident) => { BIG!($n) };
    }
    macro_rules! LDX {
        ($ty:ty, $b:expr, $n:ident, $o:literal) => { *(($b as T).wrapping_offset((&raw const $n) as isize + $o) as *mut $ty) };
    }
    macro_rules! STX {
        ($ty:ty, $b:expr, $n:ident, $o:literal, $v:expr) => { { let v: $ty = $v; *(($b as T).wrapping_offset((&raw const $n) as isize + $o) as *mut $ty) = v } };
    }
    macro_rules! EXIT_ST {
        ($ty:ty, $b:expr, $n:ident, $v:expr) => { STX!($ty, $b, $n, 0, $v) };
    }
    macro_rules! EXIT_LD {
        ($b:expr, $n:ident) => { LDX!(u64, $b, $n, 0) };
    }
    // Where the next stencil is.
    macro_rules! CONT_AT {
        () => { { let v: u64; asm!("lea {0}, [rip + CONT]", out(reg) v, options(pure, nomem, nostack, preserves_flags)); v } };
    }
    macro_rules! SP {
        () => { { let v: u64; asm!("mov {0}, rsp", out(reg) v, options(nomem, nostack, preserves_flags)); v } };
    }
}
#[cfg(target_arch = "aarch64")]
#[macro_use]
mod hole {
    // Every value is one `ldr Xd, hole` (a literal load) that the JIT turns
    // into the single instruction that makes the value (movz, movn) or
    // keeps as a load from the function's literal pool. Memory at a hole
    // offset is one ldr/str whose 12-bit scaled offset is the hole.
    // Helpers are direct calls (bl), through a veneer when out of reach.
    //
    // The hole's name goes into the text of the asm (`stringify!`), not
    // through a `sym` operand: LLVM saves x30 at entry in a stencil whose
    // asm has a symbol operand, on the fast path too.
    macro_rules! SM {
        ($n:ident) => { { let v: u64; asm!(concat!("ldr {0}, ", stringify!($n)), out(reg) v, options(pure, nomem, nostack, preserves_flags)); v } };
    }
    macro_rules! SI {
        ($n:ident) => { SM!($n) as i64 };
    }
    macro_rules! SMV {
        ($n:ident) => { SM!($n) };
    }
    macro_rules! BIG {
        ($n:ident) => { SM!($n) };
    }
    macro_rules! HFN {
        ($n:ident) => { (&raw const $n) };
    }
    macro_rules! LDX {
        (u64, $b:expr, $n:ident, $o:literal) => { { let v: u64; asm!(concat!("ldr {0}, [{1}, #:lo12:", stringify!($n), "+", $o, "]"), out(reg) v, in(reg) $b, options(pure, readonly, nostack, preserves_flags)); v } };
        (u32, $b:expr, $n:ident, $o:literal) => { { let v: u32; asm!(concat!("ldr {0:w}, [{1}, #:lo12:", stringify!($n), "+", $o, "]"), out(reg) v, in(reg) $b, options(pure, readonly, nostack, preserves_flags)); v } };
    }
    macro_rules! STX {
        (u64, $b:expr, $n:ident, $o:literal, $v:expr) => { { let v: u64 = $v; asm!(concat!("str {0}, [{1}, #:lo12:", stringify!($n), "+", $o, "]"), in(reg) v, in(reg) $b, options(nostack, preserves_flags)) } };
        (u32, $b:expr, $n:ident, $o:literal, $v:expr) => { { let v: u32 = $v; asm!(concat!("str {0:w}, [{1}, #:lo12:", stringify!($n), "+", $o, "]"), in(reg) v, in(reg) $b, options(nostack, preserves_flags)) } };
    }
    // An access to the thread right before `return`, said to touch no
    // memory. Any asm that says it does, placed after a helper call, stops
    // LLVM from shrink-wrapping: x30 would be saved at entry, on the fast
    // path too.
    macro_rules! EXIT_ST {
        (u64, $b:expr, $n:ident, $v:expr) => { { let v: u64 = $v; asm!(concat!("str {0}, [{1}, #:lo12:", stringify!($n), "]"), in(reg) v, in(reg) $b, options(nomem, nostack, preserves_flags)) } };
        (u32, $b:expr, $n:ident, $v:expr) => { { let v: u32 = $v; asm!(concat!("str {0:w}, [{1}, #:lo12:", stringify!($n), "]"), in(reg) v, in(reg) $b, options(nomem, nostack, preserves_flags)) } };
    }
    macro_rules! EXIT_LD {
        ($b:expr, $n:ident) => { { let v: u64; asm!(concat!("ldr {0}, [{1}, #:lo12:", stringify!($n), "]"), out(reg) v, in(reg) $b, options(nomem, nostack, preserves_flags)); v } };
    }
    macro_rules! CONT_AT {
        () => { { let v: u64; asm!("adrp {0}, CONT", "add {0}, {0}, :lo12:CONT", out(reg) v, options(pure, nomem, nostack, preserves_flags)); v } };
    }
    macro_rules! SP {
        () => { { let v: u64; asm!("mov {0}, sp", out(reg) v, options(nomem, nostack, preserves_flags)); v } };
    }
}

// Thread fields and frame slots.
macro_rules! TW {
    ($s:ident, $n:ident) => { LDX!(u64, $s.t, $n, 0) };
}
macro_rules! TW_SET {
    ($s:ident, $n:ident, $v:expr) => { STX!(u64, $s.t, $n, 0, $v) };
}
macro_rules! SLOT {
    ($s:ident, $n:ident) => { LDX!(u64, $s.fp, $n, 0) };
}
macro_rules! SLOT_SET {
    ($s:ident, $n:ident, $v:expr) => { STX!(u64, $s.fp, $n, 0, $v) };
}

// ---- operands and pinned slots -------------------------------------------

/// Pinned register `l - 1`, or slot `$n` of the frame (l = 0).
macro_rules! located {
    ($s:ident, $l:ident, $n:ident) => { if $l > 0 { $s.c[$l.saturating_sub(1)].assume_init() } else { SLOT!($s, $n) } };
}
macro_rules! RD {
    ($s:ident, A) => { located!($s, LA, A) };
    ($s:ident, B) => { located!($s, LB, B) };
    ($s:ident, D) => { located!($s, LD, D) };
}
/// Writes operand D. A pinned slot is written through: frame and register
/// always agree, so reads may take either.
macro_rules! WR {
    ($s:ident, $v:expr) => { { let w: u64 = $v; SLOT_SET!($s, D, w); if LD > 0 { $s.c[LD.saturating_sub(1)] = P::new(w); } } };
}

// Pinned slots: after anything that may write the frame (a helper call, a
// call), the pinned registers are read again from it. RELOAD follows a
// helper call, RELOAD_CALL a call to a body, RELOAD_ALLOC the allocation
// helper (the collector never moves objects: only what the call clobbered).
#[cfg(target_arch = "x86_64")]
#[macro_use]
mod reload {
    // An unused pin is zeroed (measured faster than leaving it undefined).
    macro_rules! RELOAD {
        ($s:ident) => { {
            $s.c[0] = P::new(if NPIN > 0 { SLOT!($s, P0) } else { 0 });
            $s.c[1] = P::new(if NPIN > 1 { SLOT!($s, P1) } else { 0 });
            $s.c[2] = P::new(if NPIN > 2 { SLOT!($s, P2) } else { 0 });
            $s.c[3] = P::new(if NPIN > 3 { SLOT!($s, P3) } else { 0 });
            $s.c[4] = P::new(if NPIN > 4 { SLOT!($s, P4) } else { 0 });
        } };
    }
    macro_rules! RELOAD_CALL {
        ($s:ident) => { RELOAD!($s) };
    }
    macro_rules! RELOAD_ALLOC {
        ($s:ident) => { RELOAD!($s) };
    }
}
#[cfg(target_arch = "aarch64")]
#[macro_use]
mod reload {
    // A pin stays live across a helper call (the load reads and writes it):
    // LLVM then never borrows a pin's register (x22..x27, kept by C
    // helpers) for a temporary, which keeps the code the same under any
    // permutation of the pins. The load says it touches no memory: see
    // EXIT_ST. Across a body call nothing survives in a register, so there
    // they are plain loads.
    macro_rules! RL {
        ($s:ident $($k:literal $p:ident)*) => { { $(
            if NPIN > $k {
                let mut v = $s.c[$k];
                asm!(concat!("ldr {0}, [{1}, #:lo12:", stringify!($p), "]"), inout(reg) v, in(reg) $s.fp, options(nomem, nostack, preserves_flags));
                $s.c[$k] = v;
            } else {
                $s.c[$k] = P::uninit();
            }
        )* } };
    }
    macro_rules! RLC {
        ($s:ident $($k:literal $p:ident)*) => { { $( $s.c[$k] = if NPIN > $k { P::new(SLOT!($s, $p)) } else { P::uninit() }; )* } };
    }
    macro_rules! RELOAD {
        ($s:ident) => { RL!($s 0 P0 1 P1 2 P2 3 P3 4 P4 5 P5) };
    }
    macro_rules! RELOAD_CALL {
        ($s:ident) => { RLC!($s 0 P0 1 P1 2 P2 3 P3 4 P4 5 P5) };
    }
    // The helper keeps the pins.
    macro_rules! RELOAD_ALLOC {
        ($s:ident) => { {} };
    }
}

// ---- helpers and exits ---------------------------------------------------

/// A helper call: `H!(H_X(arg => type, ..) -> type)`.
macro_rules! H {
    ($n:ident($($a:expr => $t:ty),*) -> $r:ty) => { (transmute::<_, unsafe extern "C" fn($($t),*) -> $r>(HFN!($n)))($($a as $t),*) };
}
/// The frame's index in the stack.
macro_rules! FPI {
    ($s:ident) => { (($s.fp as i64 - TW!($s, T_STACK) as i64) >> 3) as u64 };
}
/// Leave through the error exit: the error is in the thread (`t.err`).
macro_rules! RAISE_AT {
    ($s:ident, $fp:expr, $fid:expr, $pc:expr) => { {
        let f: W = $fp;
        EXIT_ST!(u64, $s.t, T_FP, ((f as i64 - EXIT_LD!($s.t, T_STACK) as i64) >> 3) as u64);
        EXIT_ST!(u32, $s.t, T_FUNC, $fid as u32);
        EXIT_ST!(u32, $s.t, T_PC, $pc as u32);
        return ERROR;
    } };
}
/// `jit::spec::BAIL`: the interpreter goes on at the pc.
const RERUN: u32 = 1 << 31;
macro_rules! RAISE {
    ($s:ident) => { RAISE_AT!($s, $s.fp, SM!(FID), SM!(PC)) };
}
/// Here the generator starts the part of the stencil that goes out of the
/// way (`split` in src/main.rs), when the compiler did not see it.
macro_rules! UNLIKELY {
    () => { asm!("/* UNLIKELY */", options(nostack, preserves_flags)) };
}
/// The generic slow path of the instruction at INS: what the interpreter
/// does (`helpers::slow`). The function has it once, `S_slow_join`, which
/// goes on at the next stencil; here is only what is this instruction's.
macro_rules! SLOWPATH {
    ($s:ident) => { {
        UNLIKELY!();
        STX!(u32, $s.t, T_PC, 0, SM!(PC) as u32);
        $s.nargs = BIG!(INS);
        $s.x = CONT_AT!();
        go!(SLOW_JOIN, $s)
    } };
}
st!(S_slow_join, s, {
    STX!(u32, s.t, T_FUNC, 0, SM!(FID) as u32);
    TW_SET!(s, T_FP, FPI!(s));
    let cont = s.x;
    if unlikely(H!(H_SLOW(s.t => T, s.fp => W, s.nargs => u64) -> u32) != 0) { return ERROR }
    RELOAD!(s);
    s.nargs = 0; s.x = 0;
    go!(transmute::<u64, Body>(cont), s)
});
/// After a helper that did the instruction, or (0) left it to the slow
/// path. (`EXIT_ST`: see there.)
macro_rules! SLOW_UNLESS {
    ($s:ident, $r:expr) => { {
        if $r != 0 { RELOAD!($s); next!($s) }
        EXIT_ST!(u32, $s.t, T_PC, SM!(PC) as u32);
        $s.nargs = BIG!(INS);
        $s.x = CONT_AT!();
        go!(SLOW_JOIN, $s)
    } };
}
/// `SLOWPATH` for a test: 0 false, 1 true, 2 error.
macro_rules! SLOW_TEST {
    ($s:ident) => { { UNLIKELY!(); let r = H!(H_SLOW($s.t => T, $s.fp => W, BIG!(INS) => u64) -> u32); if unlikely(r == 2) { RAISE!($s) } RELOAD!($s); r != 0 } };
}
/// In an inline operation: take the slow path unless `$c`.
macro_rules! guard {
    ($c:expr) => { if unlikely(!$c) { return None } };
}

// Statuses (jit/mod.rs).
const RETURN: u32 = 0;
const TAILCALL: u32 = 1;
const ERROR: u32 = 3;
const NOT_CALLED: u32 = 7;
const RA_PC_MASK: u32 = (1 << 28) - 1;

// Value encoding (object/value.rs).
#[inline(always)]
fn is_fix(v: u64) -> bool { v & 3 == 1 }
#[inline(always)]
fn both_fix(a: u64, b: u64) -> bool { (a.wrapping_sub(1) | b.wrapping_sub(1)) & 3 == 0 }
#[inline(always)]
fn is_pair(v: u64) -> bool { v & 7 == 3 }
#[inline(always)]
fn is_heap(v: u64) -> bool { v & 7 == 0 && v != 0 }
#[inline(always)]
fn fix(i: u64) -> u64 { i.wrapping_mul(4) | 1 }
#[inline(always)]
fn both_flo(a: u64, b: u64) -> bool { a & b & 6 == 6 }
#[inline(always)]
fn flo(v: u64) -> f64 { f64::from_bits(v.wrapping_sub(7).rotate_right(5)) }
#[inline(always)]
fn dbl(v: u64) -> f64 { f64::from_bits(v) }
/// d as an immediate flonum; None when it has none (NaN, range).
#[inline(always)]
fn flo_enc(d: f64) -> Option<u64> {
    if d != d { return None }
    let b = d.to_bits().rotate_left(5).wrapping_add(7);
    if b & 6 == 6 { Some(b) } else { None }
}
// Memory at an address.
#[inline(always)]
unsafe fn r64(p: u64) -> u64 { *(p as *const u64) }
#[inline(always)]
unsafe fn r32(p: u64) -> u32 { *(p as *const u32) }
#[inline(always)]
unsafe fn r16(p: u64) -> u16 { *(p as *const u16) }
#[inline(always)]
unsafe fn w64(p: u64, v: u64) { *(p as *mut u64) = v }

// ---- entry -----------------------------------------------------------------
// Host entry (C convention, the `jit::Entry` signature): frame index to
// address, then the body.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn S_host_entry(t: T, fpix: u64, nargs: u64, epc: u32) -> u32 {
    let fp = (LDX!(u64, t, T_STACK, 0) as W).wrapping_add(fpix as usize);
    callx(BODY, t, fp, nargs, epc as u64)
}
// Body start: machine stack check (native recursion).
st!(S_prologue, s, {
    RELOAD!(s);
    let sp = SP!();
    if unlikely(sp < TW!(s, T_NATIVE_LIMIT)) {
        H!(H_ERROR(s.t => T, 1 => u32, 0 => u64) -> ());
        RAISE_AT!(s, s.fp, SM!(FID), RA_PC_MASK)
    }
    next!(s)
});
// Entry at a loop head (OSR): x is the entry pc.
st!(S_entry_cmp, s, { branch!(s, s.x == SM!(I1)) });

// ---- moves -----------------------------------------------------------------
st!(S_mov, s, { WR!(s, RD!(s, A)); next!(s) });
st!(S_const, s, { WR!(s, BIG!(K)); next!(s) });
st!(S_jmp, s, { jump!(s) });
// Safepoint poll (Enter, Loop).
st!(S_poll, s, {
    if unlikely(LDX!(u32, s.t, T_POLL, 0) != 0) {
        UNLIKELY!();
        if H!(H_POLL(s.t => T, FPI!(s) => u64, SM!(FID) => u32, SM!(PC) => u32) -> u32) != 0 { RAISE!(s) }
        RELOAD!(s);
    }
    next!(s)
});
// The poll of plain code that has calls tier 2 may inline: counted in the
// word at K; from I1 on `helpers::poll_counted` has better code, and the
// interpreter goes on here (RERUN: at this pc, with no error) to enter it.
st!(S_poll_count, s, {
    let c = &*(BIG!(K) as *const AtomicU32);
    let n = c.load(Relaxed).wrapping_add(1);
    c.store(n, Relaxed);
    if unlikely(n >= SM!(I1) as u32 || LDX!(u32, s.t, T_POLL, 0) != 0) {
        UNLIKELY!();
        match H!(H_POLL_COUNTED(s.t => T, FPI!(s) => u64, SM!(FID) => u32, SM!(PC) => u32) -> u32) {
            0 => {}
            1 => RAISE!(s),
            _ => RAISE_AT!(s, s.fp, SM!(FID), SM!(PC) as u32 | RERUN),
        }
        RELOAD!(s);
    }
    next!(s)
});
// A tier-2 guard failed (BailCount): count it in the word at K; at I1
// misses the function is compiled again (`spec::respec`).
st!(S_bail_count, s, {
    let c = &*(BIG!(K) as *const AtomicU32);
    let n = c.load(Relaxed).wrapping_add(1);
    c.store(n, Relaxed);
    if unlikely(n == SM!(I1) as u32) {
        H!(H_RESPEC(SM!(FID) => u32, c as *const AtomicU32 => u64) -> ());
        RELOAD!(s);
    }
    next!(s)
});

// ---- arity -----------------------------------------------------------------
macro_rules! arity_err { ($s:ident) => { {
    H!(H_ARITY_ERROR($s.t => T, SM!(FID) => u32, *$s.fp => u64) -> ());
    RAISE_AT!($s, $s.fp, SM!(FID), RA_PC_MASK) } } }
// req <= nargs <= req + opt (I1 = req, I2 = opt); else the arity error.
st!(S_arity, s, { if likely(s.nargs.wrapping_sub(SM!(I1)) <= SM!(I2)) { next!(s) } arity_err!(s) });
st!(S_arity_rest, s, { if likely(s.nargs >= SM!(I1)) { next!(s) } arity_err!(s) });
// With an alternate clause: TARGET is the alternate.
st!(S_arity_alt, s, { branch!(s, s.nargs.wrapping_sub(SM!(I1)) > SM!(I2)) });
st!(S_arity_rest_alt, s, { branch!(s, s.nargs < SM!(I1)) });
// Optional arguments: the slots after the arguments given, up to the last
// one at N, are undefined. (The empty asm keeps the loop small: no
// vectorizing, no unrolling.)
macro_rules! fill_opt { ($s:ident) => { {
    let end = $s.fp as u64 + SM!(N);
    let mut p = $s.fp.wrapping_add(1).wrapping_add($s.nargs as usize) as u64;
    let v = BIG!(K);
    while p <= end { asm!("", options(nostack, preserves_flags)); w64(p, v); p += 8; }
} } }
st!(S_arity_opt, s, { fill_opt!(s); RELOAD_CALL!(s); next!(s) });
// The same with a rest argument: () (K2, at D) unless there are more than
// I2 arguments (I1 required, I3 optional).
st!(S_arity_opt_rest, s, {
    if likely(s.nargs <= SM!(I2)) {
        fill_opt!(s);
        SLOT_SET!(s, D, BIG!(K2));
        RELOAD_CALL!(s);
        next!(s)
    }
    H!(H_ARITY_FILL(s.t => T, FPI!(s) => u64, s.nargs => u64, SM!(I1) => u32, SMV!(I3) => u32, 1 => u32) -> ());
    RELOAD!(s);
    next!(s)
});
// Keyword arguments (I1 = req, I2 = keyword table, K = packed counts):
// `bind_kw` answers 0 bound, 1 raised, 2 no match.
macro_rules! bind_kw { ($s:ident) => { H!(H_BIND_KW($s.t => T, FPI!($s) => u64, $s.nargs => u64, SM!(FID) => u32, SMV!(I2) => u32, BIG!(K) => u32) -> u32) } }
st!(S_arity_kw, s, {
    if unlikely(s.nargs < SM!(I1)) { arity_err!(s) }
    let r = bind_kw!(s);
    if unlikely(r != 0) { RAISE_AT!(s, s.fp, SM!(FID), RA_PC_MASK) }
    RELOAD!(s);
    next!(s)
});
// With an alternate clause (TARGET) for too few arguments or no match.
st!(S_arity_kw_alt, s, {
    if s.nargs < SM!(I1) { jump!(s) }
    let r = bind_kw!(s);
    if unlikely(r == 1) { RAISE_AT!(s, s.fp, SM!(FID), RA_PC_MASK) }
    RELOAD!(s);
    if r == 2 { jump!(s) }
    next!(s)
});

// ---- branches --------------------------------------------------------------
// The JIT binds TARGET and CONT so that "test true" goes to TARGET
// (it swaps them for a negated branch).
macro_rules! brcmpi { ($($n:ident $op:tt)*) => { $( st!($n, s, {
    let v = RD!(s, A);
    if likely(is_fix(v)) { branch!(s, (v as i64) $op SI!(IS1)) }
    branch!(s, SLOW_TEST!(s))
}); )* } }
brcmpi! { S_brcmpi_lt < S_brcmpi_gt > S_brcmpi_le <= S_brcmpi_ge >= S_brcmpi_eq == }
macro_rules! brcmp { ($($n:ident $op:tt)*) => { $( st!($n, s, {
    let (a, b) = (RD!(s, A), RD!(s, B));
    if likely(both_fix(a, b)) { branch!(s, (a as i64) $op (b as i64)) }
    if both_flo(a, b) { branch!(s, flo(a) $op flo(b)) }
    branch!(s, SLOW_TEST!(s))
}); )* } }
brcmp! { S_brlt < S_brnumeq == S_brle <= }
macro_rules! br { ($($n:ident $s:ident $c:expr;)*) => { $( st!($n, $s, { branch!($s, $c) }); )* } }
br! {
    S_breq s RD!(s, A) == RD!(s, B);
    S_brconst s RD!(s, A) == BIG!(K);
    S_brfalse s (RD!(s, A) | SM!(I1)) == SM!(I2);
    S_brimm_ult s RD!(s, A) < SI!(IS1) as u64;
    S_brimm_ugt s RD!(s, A) > SI!(IS1) as u64;
    S_brimm_eq s RD!(s, A) == SI!(IS1) as u64;
    S_brimm_slt s (RD!(s, A) as i64) < SI!(IS1);
    S_brimm_sgt s (RD!(s, A) as i64) > SI!(IS1);
    S_br1_pair s is_pair(RD!(s, A));
    S_br1_fix s is_fix(RD!(s, A));
    S_br1_heap s { let v = RD!(s, A); is_heap(v) || is_pair(v) };
    S_br1_null s (RD!(s, A) | SM!(I1)) == SM!(I2);
    // A closure whose code is function I1 (tier-2 inlining guard, BrCode).
    S_brcode s { let v = RD!(s, A); is_heap(v) && r16(v) == T_CLOSURE && r32(v + 8) == SM!(I1) as u32 };
    // A heap object of type I2; a flonum (immediate, or boxed: type I2).
    S_br1_type s { let v = RD!(s, A); is_heap(v) && r16(v) == SM!(I2) as u16 };
    S_br1_flonum s { let v = RD!(s, A); v & 6 == 6 || (is_heap(v) && r16(v) == SM!(I2) as u16) };
    S_br1_char s RD!(s, A) & 7 == 4;
    // Raw unboxed compares (Br2 on u64/s64/f64 slots).
    S_br2_ult s RD!(s, A) < RD!(s, B);
    S_br2_slt s (RD!(s, A) as i64) < (RD!(s, B) as i64);
    S_br2_flt s dbl(RD!(s, A)) < dbl(RD!(s, B));
    S_br2_fle s dbl(RD!(s, A)) <= dbl(RD!(s, B));
    S_br2_feq s dbl(RD!(s, A)) == dbl(RD!(s, B));
    // Any other test: the interpreter's code.
    S_br_slow s SLOW_TEST!(s);
}
// eqv?: identical, or not both boxed (a bignum or flonum pair needs the
// slow test).
st!(S_br2_eqv, s, {
    let (a, b) = (RD!(s, A), RD!(s, B));
    if a == b { jump!(s) }
    if !(is_heap(a) && is_heap(b)) { next!(s) }
    branch!(s, SLOW_TEST!(s))
});

// ---- arithmetic ------------------------------------------------------------
macro_rules! arith { ($($n:ident $f:ident $op:tt)*) => { $( st!($n, s, {
    let (a, b) = (RD!(s, A), RD!(s, B));
    if likely(both_fix(a, b)) {
        let (r, o) = (a as i64).$f(b.wrapping_sub(1) as i64);
        if likely(!o) { WR!(s, r as u64); next!(s) }
    } else if both_flo(a, b) {
        if let Some(r) = flo_enc(flo(a) $op flo(b)) { WR!(s, r); next!(s) }
    }
    SLOWPATH!(s)
}); )* } }
arith! { S_add overflowing_add + S_sub overflowing_sub - }
// IS1 = imm << 2 (the fixnum's payload, untagged).
macro_rules! arithi { ($($n:ident $f:ident)*) => { $( st!($n, s, {
    let a = RD!(s, A);
    if likely(is_fix(a)) {
        let (r, o) = (a as i64).$f(SI!(IS1));
        if likely(!o) { WR!(s, r as u64); next!(s) }
    }
    SLOWPATH!(s)
}); )* } }
arithi! { S_addimm overflowing_add S_subimm overflowing_sub }

// ---- operations ------------------------------------------------------------
st!(S_op_slow, s, { SLOWPATH!(s) });
st!(S_car, s, { let v = RD!(s, A); if likely(is_pair(v)) { WR!(s, r64(v - 3)); next!(s) } SLOWPATH!(s) });
st!(S_cdr, s, { let v = RD!(s, A); if likely(is_pair(v)) { WR!(s, r64(v + 5)); next!(s) } SLOWPATH!(s) });
// Closure free variable I1 (no check: the compiler made the closure).
st!(S_freeref, s, { WR!(s, r64(RD!(s, A).wrapping_add(SM!(I1)))); next!(s) });
// Allocate WORDS words to P, then run the rest of the stencil, REST, which
// ends in next!. REST is written twice: after the bump and after the
// helper, so the fast path has no call in its way (AArch64: no x30 save
// at entry) and only the helper's path reloads the pins.
macro_rules! alloc_then { ($s:ident, $p:ident, $words:expr, $rest:block) => { {
    let words: u64 = $words;
    let cur = TW!($s, T_ALLOC);
    let nw = cur.wrapping_add(8 * words);
    if likely(nw <= LDX!(u64, $s.t, T_ALLOC, 8)) { TW_SET!($s, T_ALLOC, nw); let $p = cur as W; $rest }
    let $p = H!(H_ALLOC(words => u64) -> W);
    RELOAD_ALLOC!($s);
    $rest
} } }
// A pair: two words, no header.
st!(S_cons, s, {
    let cur = TW!(s, T_ALLOC);
    let nw = cur.wrapping_add(16);
    if likely(nw <= LDX!(u64, s.t, T_ALLOC, 8)) {
        TW_SET!(s, T_ALLOC, nw);
        let p = cur as W;
        *p = RD!(s, A); *p.add(1) = RD!(s, B); WR!(s, p as u64 | 3);
        next!(s)
    }
    SLOWPATH!(s)
});
// A closure with no code and N free variables set to #f (K = header,
// K2 = #f).
st!(S_make_closure, s, {
    let n = SMV!(N);
    alloc_then!(s, p, 2 + n, {
        *p = BIG!(K);
        *p.add(1) = 0xffffffff;
        let f = BIG!(K2);
        let mut i = 0;
        while i < n { asm!("", options(nostack, preserves_flags)); *p.add(2 + i as usize) = f; i += 1; }
        WR!(s, p as u64);
        next!(s)
    })
});
// N words from P, each V.
macro_rules! fill { ($p:expr, $n:expr, $v:expr) => { {
    let mut i = 0;
    while i < $n { asm!("", options(nostack, preserves_flags)); *$p.add(i as usize) = $v; i += 1; }
} } }
// A vector of N elements A (K = header).
st!(S_make_vector_imm, s, {
    let n = SMV!(N);
    alloc_then!(s, p, 1 + n, { *p = BIG!(K); let v = RD!(s, A); fill!(p.add(1), n, v); WR!(s, p as u64); next!(s) })
});
// An instance of vtable A with N fields #f (K = header, K2 = #f). I1 and
// I2: the offsets of a vtable's flags and raw fields. The slow path takes
// what is no vtable, and vtables of applicable or raw fields.
st!(S_alloc_struct, s, {
    let vt = RD!(s, A);
    if likely(has(vt, T_STRUCT)) {
        let (meta, flags) = (r64(vt + 8), r64(vt.wrapping_add(SM!(I1))));
        if likely(has(meta, T_STRUCT) && r64(meta.wrapping_add(SM!(I1))) & (2 << 2) != 0 && flags & (8 << 2 | 3) == 1 && r64(vt.wrapping_add(SM!(I2))) == 1) {
            let n = SMV!(N);
            alloc_then!(s, p, 2 + n, { *p = BIG!(K); *p.add(1) = RD!(s, A); let f = BIG!(K2); fill!(p.add(2), n, f); WR!(s, p as u64); next!(s) })
        }
    }
    SLOWPATH!(s)
});
st!(S_set_code, s, { w64(SLOT!(s, C).wrapping_add(8), RD!(s, D)); next!(s) });

// ---- calls -----------------------------------------------------------------
// The frame header of the call to the frame F slots up (I1: F, K: the
// return address word).
macro_rules! HEADER { ($s:ident) => { { STX!(u64, $s.fp, F, -16, SM!(I1)); STX!(u64, $s.fp, F, -8, BIG!(K)); } } }
// The callee's frame.
macro_rules! NFP { ($s:ident) => { ($s.fp as u64).wrapping_add(SM!(F)) as W } }
// After a call: anything but RETURN goes to `helpers::call_slow`, which
// makes a call native code could not and dispatches a tail call; any
// other status passes to our caller.
// (The status goes in the low bits of the instruction's address.)
macro_rules! CALL_END { ($s:ident, $st:expr) => { {
    let r: u32 = $st;
    if unlikely(r != RETURN) {
        UNLIKELY!();
        $s.nargs = BIG!(INS) | r as u64;
        $s.x = CONT_AT!();
        go!(CALL_JOIN, $s)
    }
    $s.nargs = 0; $s.x = 0; RELOAD_CALL!($s); next!($s)
} } }
st!(S_call_join, s, {
    let cont = s.x;
    let r = H!(H_CALL_SLOW(s.t => T, s.fp => W, s.nargs => u64) -> u32);
    if unlikely(r != RETURN) { return r }
    RELOAD!(s);
    s.nargs = 0; s.x = 0;
    go!(transmute::<u64, Body>(cont), s)
});
// Known callee: its body if compiled (K2: &Func::native_body), with a
// stack check for its frame (FLEN bytes).
st!(S_call_k, s, {
    HEADER!(s);
    let nfp = NFP!(s);
    let b = r64(BIG!(K2));
    let mut r = NOT_CALLED;
    if likely(b != 0 && (nfp as u64).wrapping_add(SM!(FLEN)) <= TW!(s, T_LIMIT_PTR)) { r = callx(transmute(b), s.t, nfp, SM!(N), 0); }
    CALL_END!(s, r)
});
const T_CLOSURE: u16 = 7;
const T_PRIM: u16 = 8;
const T_STRUCT: u16 = 9;
const F_APPLICABLE: u32 = 1 << 17;
const F_DISPATCH: u32 = 1 << 26;
// An applicable struct (a GOOPS generic, a procedure with setter): its
// procedure (field 0 after the vtable) takes its place in the callee slot.
// A GOOPS generic (an applicable struct whose procedure is a dispatcher,
// F_DISPATCH, runtime/goops.rs) is looked up in the call site's cache
// first (`site`: a `goops::SiteCell`, whose first word is an entry
// #(generic dispatcher m0 c0 m1 c1 m2 c2 m3 c3), #f in rows not used):
// the same generic, still with that dispatcher, and a row whose class is
// the struct vtable of the first argument give that row's method.
// Otherwise the dispatcher's helper returns the method cached for the
// classes of the N arguments at ARGS (or the generic's cache-miss
// procedure) and may refill the site's cache.
#[inline(always)]
unsafe fn site_method(p: u64, args: W, site: u64) -> u64 {
    let e = r64(site) as *const u64;
    if p != *e.add(1) || r64(p + 16) != *e.add(2) { return 0 }
    let a = *args;
    let v0 = if is_heap(a) && r16(a) == T_STRUCT { r64(a + 8) } else { 0 };
    if *e.add(4) == v0 { return *e.add(3) }
    if *e.add(6) == v0 { return *e.add(5) }
    if *e.add(8) == v0 { return *e.add(7) }
    if *e.add(10) == v0 { return *e.add(9) }
    0
}
// The procedure the struct P stands for, stored in SLOT: an applicable
// struct's procedure, a dispatcher's method (`generic`: the applicable
// struct whose procedure it is, or 0).
#[inline(always)]
unsafe fn unwrap_struct(mut p: u64, slot: W, args: W, n: u64, site: u64) -> u64 {
    let mut generic = 0u64;
    loop {
        let h = r32(p);
        if h & F_APPLICABLE != 0 { generic = p; p = r64(p + 16); }
        else if h & F_DISPATCH != 0 { p = H!(H_DISPATCH(generic => u64, p => u64, args => W, n => u64, site => u64) -> u64); generic = 0; }
        else { *slot = p; return p }
        if !(is_heap(p) && r16(p) == T_STRUCT) { *slot = p; return p }
    }
}
#[inline(always)]
unsafe fn unwrap_applicable(p: u64, slot: W, n: u64, site: u64) -> u64 {
    if unlikely(is_heap(p) && r16(p) == T_STRUCT) {
        let m = site_method(p, slot.add(1), site);
        if likely(m != 0) { *slot = m; m } else { unwrap_struct(p, slot, slot.add(1), n, site) }
    } else { p }
}
// The compiled body of closure P, if its frame fits above FP; or 0 (K2:
// the code table's slots).
macro_rules! BODY_OF { ($s:ident, $p:ident, $fp:expr) => { {
    let func = r64(BIG!(K2) + 8 * r32($p + 8) as u64);
    let b = r64(func.wrapping_add(SM!(I3)));
    let fl = r32(func.wrapping_add(SM!(C))) as u64 * 8;
    if likely(b != 0 && ($fp as u64).wrapping_add(fl) <= TW!($s, T_LIMIT_PTR)) { b } else { 0 }
} } }
// Any callee but a compiled closure, once per function, called like a
// body: N arguments in nargs, the site's cache in x, the callee in the
// frame's first slot. An applicable struct's closure goes on in its body,
// a primitive with a short form runs that. What is left ($rest): the
// status NOT_CALLED leaves the call to `call_slow`; a tail call goes out.
macro_rules! unknown { ($n:ident, $s:ident, $prim:expr, $rest:expr) => {
    st!($n, $s, {
        let n = $s.nargs;
        let p = unwrap_applicable(*$s.fp, $s.fp, n, $s.x);
        if is_heap(p) && r16(p) == T_CLOSURE {
            let b = BODY_OF!($s, p, $s.fp);
            if likely(b != 0) { $s.nargs = n; $s.x = 0; go!(transmute::<u64, Body>(b), $s) }
        } else if is_heap(p) && r16(p) == T_PRIM {
            if n.wrapping_sub(1) < 2 {
                let f = r64(BIG!(H_FASTTAB).wrapping_add(8 * (2 * r16(p + 8) as u64 + n - 1)));
                if f != 0 {
                    let v = transmute::<u64, unsafe extern "C" fn(u64, u64) -> u64>(f)(*$s.fp.add(1), if n == 2 { *$s.fp.add(2) } else { 0 });
                    if v != 0 { *$s.fp = v; TW_SET!($s, T_NRET, 1); return RETURN }
                }
            }
            $prim
        }
        $rest
    });
} }
unknown!(S_unknown, s, { return H!(H_PRIM_OBJECT(s.t => T, s.fp => W, s.nargs => u64) -> u32) }, { return NOT_CALLED });
unknown!(S_unknown_tail, s, {}, {
    TW_SET!(s, T_NARGS, s.nargs); STX!(u32, s.t, T_TAIL_FUNC, 0, !0u32); STX!(u32, s.t, T_FUNC, 0, SM!(FID) as u32);
    return TAILCALL
});
macro_rules! CALL_UNKNOWN { ($s:ident, $nfp:ident) => { callx(UNKNOWN, $s.t, $nfp, SM!(N), BIG!(SITE)) } }
macro_rules! PRIM { ($s:ident, $fp:expr, $tail:literal) => { H!(H_PRIM($s.t => T, $fp => W, SM!(N) => u64, SM!(PID) => u32, $tail => u32) -> u32) } }
macro_rules! FAST { ($a:expr, $b:expr) => { H!(KF($a => u64, $b => u64) -> u64) } }
st!(S_call, s, {
    HEADER!(s);
    let nfp = NFP!(s); let p = *nfp; let mut r = NOT_CALLED;
    if likely(is_heap(p) && r16(p) == T_CLOSURE) {
        let b = BODY_OF!(s, p, nfp);
        if likely(b != 0) { r = callx(transmute(b), s.t, nfp, SM!(N), 0); }
    } else { r = CALL_UNKNOWN!(s, nfp); }
    CALL_END!(s, r)
});
// Hinted call sites (the callee read from a top-level binding): while
// the binding holds the procedure seen at compile time (K3), call it
// directly; otherwise the unknown-callee path.
// A compiled function: K4 = &Func::native_body, FLEN its frame.
st!(S_call_hk, s, {
    HEADER!(s);
    let nfp = NFP!(s); let p = *nfp; let mut r = NOT_CALLED;
    if likely(p == BIG!(K3)) {
        let b = r64(BIG!(K4));
        if likely(b != 0 && (nfp as u64).wrapping_add(SM!(FLEN)) <= TW!(s, T_LIMIT_PTR)) { r = callx(transmute(b), s.t, nfp, SM!(N), 0); }
    } else { r = CALL_UNKNOWN!(s, nfp); }
    CALL_END!(s, r)
});
// A call to this function itself: a direct call to its body.
st!(S_call_self, s, {
    HEADER!(s);
    let nfp = NFP!(s);
    let mut r = NOT_CALLED;
    if likely((nfp as u64).wrapping_add(SM!(FLEN)) <= TW!(s, T_LIMIT_PTR)) { r = callx(BODY, s.t, nfp, SM!(N), 0); }
    CALL_END!(s, r)
});
// Hinted self call.
st!(S_call_hself, s, {
    HEADER!(s);
    let nfp = NFP!(s); let p = *nfp; let mut r = NOT_CALLED;
    if likely(p == BIG!(K3) && (nfp as u64).wrapping_add(SM!(FLEN)) <= TW!(s, T_LIMIT_PTR)) { r = callx(BODY, s.t, nfp, SM!(N), 0); }
    else { r = CALL_UNKNOWN!(s, nfp); }
    CALL_END!(s, r)
});
// Hinted, a primitive with a short form (KF: `u64 f(arg0, arg1)`, the
// value, or 0 when the arguments are not the common kind).
st!(S_call_hpf, s, {
    HEADER!(s);
    let nfp = NFP!(s); let p = *nfp; let mut r = NOT_CALLED;
    if likely(p == BIG!(K3)) {
        let v = FAST!(*nfp.add(1), *nfp.add(2));
        if likely(v != 0) { *nfp = v; TW_SET!(s, T_NRET, 1); r = RETURN; }
        else { r = PRIM!(s, nfp, 0); }
    } else { r = CALL_UNKNOWN!(s, nfp); }
    CALL_END!(s, r)
});
// A primitive's short form (KF) on A (and B): its value to D, or to
// TARGET when it has none for them (tier-2 code, PrimFast).
st!(S_prim_fast, s, {
    let v = FAST!(RD!(s, A), RD!(s, B));
    if unlikely(v == 0) { RELOAD!(s); jump!(s) }
    WR!(s, v);
    RELOAD!(s);
    next!(s)
});
// Hinted, a primitive: PID = its id.
st!(S_call_hp, s, {
    HEADER!(s);
    let nfp = NFP!(s); let p = *nfp; let mut r = NOT_CALLED;
    if likely(p == BIG!(K3)) { r = PRIM!(s, nfp, 0); }
    else { r = CALL_UNKNOWN!(s, nfp); }
    CALL_END!(s, r)
});
// One value back from the call whose frame is F slots up.
st!(S_recv1, s, {
    let n = TW!(s, T_NRET);
    if unlikely(n != 1) { H!(H_ERROR(s.t => T, 2 => u32, n | 1 << 32 => u64) -> ()); RAISE!(s) }
    WR!(s, SLOT!(s, F));
    next!(s)
});
// N values back with no rest list (`_more`: more are allowed); the
// values are moved by the pieces that follow. A wrong count is the
// helper's.
st!(S_recv_n, s, { if likely(TW!(s, T_NRET) == SM!(N)) { next!(s) } SLOWPATH!(s) });
st!(S_recv_n_more, s, { if likely(TW!(s, T_NRET) >= SM!(N)) { next!(s) } SLOWPATH!(s) });

// Tail calls (the arguments are already at the frame base).
st!(S_tail_self, s, { s.nargs = SM!(N); jump!(s) });
macro_rules! TAIL_OUT { ($s:ident, $target:expr) => { {
    TW_SET!($s, T_NARGS, SM!(N)); STX!(u32, $s.t, T_TAIL_FUNC, 0, $target as u32); STX!(u32, $s.t, T_FUNC, 0, SM!(FID) as u32);
    return TAILCALL } } }
st!(S_tail_k, s, {
    let b = r64(BIG!(K2));
    if likely(b != 0 && (s.fp as u64).wrapping_add(SM!(FLEN)) <= TW!(s, T_LIMIT_PTR)) { tail_body!(s, b) }
    TAIL_OUT!(s, SM!(I2))
});
st!(S_tail, s, {
    let p = *s.fp;
    if likely(is_heap(p) && r16(p) == T_CLOSURE) {
        let b = BODY_OF!(s, p, s.fp);
        if likely(b != 0) { tail_body!(s, b) }
    }
    UNLIKELY!();
    s.nargs = SM!(N); s.x = BIG!(SITE);
    go!(UNKNOWN_TAIL, s)
});
// Hinted tail calls (K3 as for calls).
st!(S_tail_hk, s, {
    if likely(*s.fp == BIG!(K3)) {
        let b = r64(BIG!(K4));
        if likely(b != 0 && (s.fp as u64).wrapping_add(SM!(FLEN)) <= TW!(s, T_LIMIT_PTR)) { tail_body!(s, b) }
        TAIL_OUT!(s, SM!(I2))
    }
    next!(s)
});
st!(S_tail_hself, s, { if likely(*s.fp == BIG!(K3)) { s.nargs = SM!(N); jump!(s) } next!(s) });
st!(S_tail_hpf, s, {
    if likely(*s.fp == BIG!(K3)) {
        let v = FAST!(*s.fp.add(1), *s.fp.add(2));
        if likely(v != 0) { *s.fp = v; TW_SET!(s, T_NRET, 1); return RETURN }
        STX!(u32, s.t, T_FUNC, 0, SM!(FID) as u32);
        return PRIM!(s, s.fp, 1)
    }
    next!(s)
});
// The primitive's value is this frame's return value.
st!(S_tail_hp, s, {
    if likely(*s.fp == BIG!(K3)) { STX!(u32, s.t, T_FUNC, 0, SM!(FID) as u32); return PRIM!(s, s.fp, 1) }
    next!(s)
});
st!(S_ret1, s, { *s.fp = RD!(s, A); TW_SET!(s, T_NRET, 1); return RETURN });
// N values, already at the start of the frame.
st!(S_ret_n, s, { TW_SET!(s, T_NRET, SM!(N)); return RETURN });
st!(S_ret_list, s, { H!(H_RET_LIST(s.t => T, FPI!(s) => u64, SM!(FID) => u32, SM!(I1) => u32) -> ()); return RETURN });
// Primitive call into D (I1 = id, F, N).
st!(S_prim_call, s, {
    let r = H!(H_PRIM_CALL(s.t => T, FPI!(s) => u64, SM!(D) => u32, SM!(I1) => u32, SM!(F) => u32, SM!(N) => u32) -> u32);
    if unlikely(r != 0) { RAISE!(s) } RELOAD!(s); next!(s)
});
st!(S_throw, s, { H!(H_THROW(s.t => T, FPI!(s) => u64, SM!(FID) => u32, SM!(I1) => u32, SM!(I2) => u32) -> u32); RAISE!(s) });
st!(S_unreachable, s, { H!(H_ERROR(s.t => T, 3 => u32, 0 => u64) -> ()); RAISE!(s) });
// Dynamic stack.
st!(S_prompt, s, { H!(H_PROMPT(s.t => T, FPI!(s) => u64, SM!(FID) => u32, RD!(s, A) => u64, SM!(I1) => u32, SM!(I2) => u32) -> ()); RELOAD!(s); next!(s) });
st!(S_unwind, s, { H!(H_UNWIND(s.t => T) -> ()); RELOAD!(s); next!(s) });
st!(S_wind, s, { H!(H_WIND(s.t => T, FPI!(s) => u64, RD!(s, A) => u64, RD!(s, B) => u64) -> ()); RELOAD!(s); next!(s) });
st!(S_push_fluid, s, { if unlikely(H!(H_PUSH_FLUID(s.t => T, FPI!(s) => u64, RD!(s, A) => u64, RD!(s, B) => u64) -> u32) != 0) { RAISE!(s) } RELOAD!(s); next!(s) });
st!(S_push_state, s, { if unlikely(H!(H_PUSH_STATE(s.t => T, FPI!(s) => u64, RD!(s, A) => u64) -> u32) != 0) { RAISE!(s) } RELOAD!(s); next!(s) });

// ---- inline operations -----------------------------------------------------
const T_VECTOR: u16 = 5;
const T_VARIABLE: u16 = 6;
const T_STRING: u32 = 12;
const F_SHARED: u32 = 1 << 24;
const UNDEFINED_V: u64 = 0x32;
#[inline(always)]
unsafe fn has(v: u64, ty: u16) -> bool { is_heap(v) && r16(v) == ty }
#[inline(always)]
unsafe fn has_mut(v: u64, ty: u32) -> bool { is_heap(v) && r32(v) & 0x1ffff == ty }
#[inline(always)]
unsafe fn len(v: u64) -> u64 { r32(v + 4) as u64 }
#[inline(always)]
fn asr(v: u64, k: u64) -> u64 { unsafe { unchecked_shr(v as i64, k) as u64 } }
#[inline(always)]
fn lsr(v: u64, k: u64) -> u64 { unsafe { unchecked_shr(v, k) } }
#[inline(always)]
fn lsl(v: u64, k: u64) -> u64 { unsafe { unchecked_shl(v, k) } }

// The value, or None for the slow path.
macro_rules! op1 { ($($n:ident $a:ident $e:expr;)*) => { $( st!($n, s, {
    let a = RD!(s, A);
    let r: Option<u64> = (#[inline(always)] |$a: u64| $e)(a);
    if let Some(r) = r { WR!(s, r); next!(s) }
    SLOWPATH!(s)
}); )* } }
macro_rules! op2 { ($($n:ident $a:ident $b:ident $e:expr;)*) => { $( st!($n, s, {
    let (a, b) = (RD!(s, A), RD!(s, B));
    let r: Option<u64> = (#[inline(always)] |$a: u64, $b: u64| $e)(a, b);
    if let Some(r) = r { WR!(s, r); next!(s) }
    SLOWPATH!(s)
}); )* } }
// A fixnum shifted left, if the result is one too.
macro_rules! lsh { ($a:ident, $b:expr) => { {
    let x = $a & !3; let r = lsl(x, $b);
    guard!(asr(r, $b) == x);
    Some(r | 1) } } }
op1! {
    // No check: the compiler only makes one of a variable (`backend`, box-ref).
    S_varref a { Some(r64(a + 8)) };
    S_varref_checked a { guard!(has(a, T_VARIABLE)); let r = r64(a + 8); guard!(r != UNDEFINED_V); Some(r) };
    S_vector_length a { guard!(has(a, T_VECTOR)); Some(fix(len(a))) };
    S_struct_vtable a { guard!(has(a, T_STRUCT)); Some(r64(a + 8)) };
    // The GOOPS class of an instance with direct slots: its vtable (I1: the
    // flags field's offset, K: mask, K2: the flags wanted).
    S_class_of a { guard!(has(a, T_STRUCT)); let r = r64(a + 8); guard!(r64(r.wrapping_add(SM!(I1))) & BIG!(K) == BIG!(K2)); Some(r) };
    S_untag_fix a Some(asr(a, 2));
    S_tag_fix a Some(a << 2 | 1);
    S_untag_char a Some(a >> 3);
    S_tag_char a Some(a << 3 | 4);
    S_scm_to_s64 a { guard!(is_fix(a)); Some(asr(a, 2)) };
    S_scm_to_u64 a { guard!(a & (3 | 1 << 63) == 1); Some(asr(a, 2)) };
    S_scm_to_f64 a { if is_fix(a) { Some((asr(a, 2) as i64 as f64).to_bits()) } else { guard!(a & 6 == 6); Some(flo(a).to_bits()) } };
    S_f64_to_scm a { let r = a.rotate_left(5).wrapping_add(7); guard!(r & 6 == 6); Some(r) };
    S_s64_to_scm a { guard!(asr(a << 2, 2) == a); Some(a << 2 | 1) };
    S_u64_to_scm a { guard!(a >> 61 == 0); Some(a << 2 | 1) };
    S_s64_to_f64 a Some((a as i64 as f64).to_bits());
    S_char_to_integer a { guard!(a & 7 == 4); Some((a >> 1) ^ 3) };
    S_fsqrt a Some(core::f64::math::sqrt(dbl(a)).to_bits());
    S_fabs a Some(a & !(1 << 63));
    S_string_length a { guard!(has(a, T_STRING as u16)); Some(fix(if r32(a) & F_SHARED != 0 { r64(a + 8) } else { r64(r64(a + 8) + 8) >> 32 })) };
    S_int_to_char a { guard!(is_fix(a) && a < 0xd800 << 2); Some((a << 1) + 2) };
    S_bv_length a { guard!(has(a, SM!(I1) as u16)); Some(r64(a + 8)) };
    // Immediates: I1 = imm (or a bound), I2 = a byte offset.
    S_vector_ref_imm a { guard!(has(a, T_VECTOR) && len(a) > SM!(I1)); Some(r64(a.wrapping_add(SM!(I2)))) };
    S_struct_ref_imm a { guard!(has(a, T_STRUCT) && len(a) > SM!(I1)); Some(r64(a.wrapping_add(SM!(I2)))) };
    S_uaddi a Some(a.wrapping_add(BIG!(KI)));
    S_umuli a Some(a.wrapping_mul(BIG!(KI)));
    S_urshi a Some(lsr(a, SM!(I1)));
    S_ulshi a Some(lsl(a, SM!(I1)));
    S_srshi a Some(asr(a, SM!(I1)));
    S_rshi a { guard!(is_fix(a)); Some(asr(a, SM!(I1)) & !3 | 1) };
    S_lshi a { guard!(is_fix(a)); lsh!(a, SM!(I1)) };
}
// The address of a character of an ASCII string that is no shared
// substring (object/mod.rs: the buffer's word 0 is byte length +
// character count << 32, equal only for ASCII); a helper does the others.
// Buffers are read once, so a concurrent `widen` is harmless.
macro_rules! ascii_at { ($a:ident, $b:ident) => { {
    guard!(is_fix($b));
    let i = asr($b, 2); let p = r64($a + 8); let w = r64(p + 8);
    guard!(w as u32 as u64 == w >> 32 && i < w >> 32);
    p + 16 + i } } }
// Bytevectors (runtime/bytevectors.rs): length, element type, data address
// (0: inline from word 4), residency (1: host copy only; a slice has 0). I1:
// the type, made at start-up. B is a raw byte index.
macro_rules! bv_at { ($a:ident, $b:ident, $n:literal) => { {
    guard!(r64($a + 32) == 1);
    let n = r64($a + 8);
    guard!($b < n && n - $b >= $n);
    let mut p = r64($a + 24);
    if p == 0 { p = $a + 40 }
    p.wrapping_add($b) } } }
macro_rules! divop { ($a:ident, $b:ident, $x:ident, $d:ident, $e:expr) => { {
    guard!(both_fix($a, $b) && $b != 1);
    let ($x, $d) = (asr($a, 2) as i64, asr($b, 2) as i64);
    guard!(!($x == i64::MIN && $d == -1));
    let q: i64 = $e;
    guard!(q << 2 >> 2 == q);
    Some((q as u64) << 2 | 1) } } }
op2! {
    S_vector_ref a b { guard!(has(a, T_VECTOR) && is_fix(b)); let i = asr(b, 2); guard!(i < len(a)); Some(r64(a + 8 + 8 * i)) };
    S_struct_ref a b { guard!(has(a, T_STRUCT) && is_fix(b)); let i = asr(b, 2); guard!(i < len(a).wrapping_sub(1)); Some(r64(a + 16 + 8 * i)) };
    S_bv_ref8 a b { guard!(has(a, SM!(I1) as u16)); let p = bv_at!(a, b, 1); Some(*(p as *const u8) as u64) };
    S_bv_ref16 a b { guard!(has(a, SM!(I1) as u16)); let p = bv_at!(a, b, 2); Some((p as *const u16).read_unaligned() as u64) };
    S_bv_ref32 a b { guard!(has(a, SM!(I1) as u16)); let p = bv_at!(a, b, 4); Some((p as *const u32).read_unaligned() as u64) };
    S_bv_ref64 a b { guard!(has(a, SM!(I1) as u16)); let p = bv_at!(a, b, 8); Some((p as *const u64).read_unaligned()) };
    S_uadd a b Some(a.wrapping_add(b));
    S_usub a b Some(a.wrapping_sub(b));
    S_umul a b Some(a.wrapping_mul(b));
    S_ulogand a b Some(a & b);
    S_ulogior a b Some(a | b);
    S_ulogxor a b Some(a ^ b);
    S_ulogsub a b Some(a & !b);
    S_fadd a b Some((dbl(a) + dbl(b)).to_bits());
    S_fsub a b Some((dbl(a) - dbl(b)).to_bits());
    S_fmul a b Some((dbl(a) * dbl(b)).to_bits());
    S_fdiv a b Some((dbl(a) / dbl(b)).to_bits());
    S_mul a b { if both_fix(a, b) { let (r, o) = (a.wrapping_sub(1) as i64).overflowing_mul(asr(b, 2) as i64); guard!(!o); Some(r as u64 | 1) }
        else { guard!(both_flo(a, b)); let r = flo_enc(flo(a) * flo(b)); guard!(r.is_some()); r } };
    S_div a b { guard!(both_flo(a, b)); let r = flo_enc(flo(a) / flo(b)); guard!(r.is_some()); r };
    S_quo a b divop!(a, b, x, d, unchecked_div(x, d));
    S_rem a b divop!(a, b, x, d, unchecked_rem(x, d));
    S_mod a b divop!(a, b, x, d, { let m = unchecked_rem(x, d); if m != 0 && m ^ d < 0 { m + d } else { m } });
    S_logand a b { guard!(both_fix(a, b)); Some(a & b) };
    S_logior a b { guard!(both_fix(a, b)); Some(a | b) };
    S_logxor a b { guard!(both_fix(a, b)); Some((a ^ b) | 1) };
    S_logsub a b { guard!(both_fix(a, b)); Some((a & !b) | 1) };
    S_rsh a b { guard!(is_fix(a)); Some(asr(a, if b < 63 { b } else { 63 }) & !3 | 1) };
    S_lsh a b { guard!(is_fix(a) && b < 62); lsh!(a, b) };
    S_ursh a b Some(if b < 64 { lsr(a, b) } else { 0 });
    S_ulsh a b Some(if b < 64 { lsl(a, b) } else { 0 });
    S_srsh a b Some(asr(a, if b < 63 { b } else { 63 }));
}

st!(S_string_ref, s, {
    let (a, b) = (RD!(s, A), RD!(s, B));
    let r: Option<u64> = (#[inline(always)] || { guard!(is_heap(a) && r32(a) & (0xffff | F_SHARED) == T_STRING); let p = ascii_at!(a, b); Some((*(p as *const u8) as u64) << 3 | 4) })();
    if let Some(r) = r { WR!(s, r); next!(s) }
    UNLIKELY!();
    let r = H!(H_STRING_REF(a => u64, b => u64, (s.fp as u64).wrapping_add(SM!(D)) as W => W) -> u32);
    SLOW_UNLESS!(s, r)
});

// ---- stores ----------------------------------------------------------------
// Done inline only when no barrier is needed (K: the gate's address,
// `heap::barrier_gate`); otherwise the generic path, which runs it.
#[inline(always)]
unsafe fn nobarrier(a: u64, x: u64) -> bool {
    let gate = BIG!(K) as *const u64;
    let word = |i| core::ptr::read_volatile(gate.add(i));
    let at = a.wrapping_sub(word(0));
    at >= word(1) || !(is_heap(x) || is_pair(x)) || at < word(2) && *((word(3) + at / 16) as *const u8) != 0
}
// Release order, as `object::set`: another thread that reads the pointer
// sees the object behind it filled in.
#[inline(always)]
unsafe fn publish(at: u64, v: u64) { (*(at as *const AtomicU64)).store(v, Release) }
macro_rules! stores { ($($n:ident $s:ident $a:ident $b:ident $e:expr;)*) => { $( st!($n, $s, {
    let ($a, $b) = (RD!($s, A), RD!($s, B));
    let r: Option<()> = (#[inline(always)] || $e)();
    if r.is_some() { next!($s) }
    SLOWPATH!($s)
}); )* } }
stores! {
    S_set_car s a b { guard!(nobarrier(a, b)); guard!(is_pair(a)); Some(publish(a - 3, b)) };
    S_set_cdr s a b { guard!(nobarrier(a, b)); guard!(is_pair(a)); Some(publish(a + 5, b)) };
    S_var_set s a b { guard!(nobarrier(a, b)); guard!(has(a, T_VARIABLE)); Some(publish(a + 8, b)) };
    S_vector_set s a b { let c = SLOT!(s, C); guard!(nobarrier(a, c)); guard!(has_mut(a, T_VECTOR as u32) && is_fix(b)); let i = asr(b, 2); guard!(i < len(a)); Some(publish(a + 8 + 8 * i, c)) };
    S_struct_set s a b { let c = SLOT!(s, C); guard!(nobarrier(a, c)); guard!(has(a, T_STRUCT) && is_fix(b)); let i = asr(b, 2); guard!(i < len(a).wrapping_sub(1)); Some(publish(a + 16 + 8 * i, c)) };
    S_vector_set_imm s a b { guard!(nobarrier(a, b)); guard!(has_mut(a, T_VECTOR as u32) && len(a) > SM!(I1)); Some(publish(a.wrapping_add(SM!(I2)), b)) };
    S_struct_set_imm s a b { guard!(nobarrier(a, b)); guard!(has(a, T_STRUCT) && len(a) > SM!(I1)); Some(publish(a.wrapping_add(SM!(I2)), b)) };
    // Stores of plain bytes need no barrier.
    S_bv_set8 s a b { guard!(has_mut(a, SM!(I1) as u32)); let p = bv_at!(a, b, 1); Some(*(p as *mut u8) = SLOT!(s, C) as u8) };
    S_bv_set16 s a b { guard!(has_mut(a, SM!(I1) as u32)); let p = bv_at!(a, b, 2); Some((p as *mut u16).write_unaligned(SLOT!(s, C) as u16)) };
    S_bv_set32 s a b { guard!(has_mut(a, SM!(I1) as u32)); let p = bv_at!(a, b, 4); Some((p as *mut u32).write_unaligned(SLOT!(s, C) as u32)) };
    S_bv_set64 s a b { guard!(has_mut(a, SM!(I1) as u32)); let p = bv_at!(a, b, 8); Some((p as *mut u64).write_unaligned(SLOT!(s, C))) };
    // A closure's free variable: the closure stops being deep unless the
    // value is (a deep object that is no closure with free variables).
    S_free_set s a b { guard!(nobarrier(a, b));
        const DEEP: u64 = 1 << 19;
        let clear = if is_pair(b) { true } else if is_heap(b) { let h = r64(b); !(h & DEEP != 0 && (h & 0xffff != T_CLOSURE as u64 || h >> 32 == 1)) } else { false };
        if clear { w64(a, r64(a) & !DEEP) }
        Some(publish(a.wrapping_add(SM!(I2)), b)) };
}
// An ASCII character into an ASCII string: the width stays.
st!(S_string_set, s, {
    let (a, b, c) = (RD!(s, A), RD!(s, B), SLOT!(s, C));
    let r: Option<()> = (#[inline(always)] || { guard!(is_heap(a) && r32(a) & (0x1ffff | F_SHARED) == T_STRING); let p = ascii_at!(a, b);
        guard!(c & 7 == 4 && c < 0x80 << 3); Some(*(p as *mut u8) = (c >> 3) as u8) })();
    if r.is_some() { next!(s) }
    UNLIKELY!();
    let r = H!(H_STRING_SET(a => u64, b => u64, c => u64) -> u32);
    SLOW_UNLESS!(s, r)
});
// A variable box (K2: its header) holding A.
st!(S_box_new, s, { alloc_then!(s, p, 3, { *p = BIG!(K2); *p.add(1) = RD!(s, A); *p.add(2) = 2; WR!(s, p as u64); next!(s) }) });
