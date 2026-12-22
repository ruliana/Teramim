// Copy-and-patch stencils for Teramim's JIT (docs/architecture.md, section 9).
//
// Each stencil is the machine code of one bytecode instruction (or a
// piece of one). `gen.py` compiles this file with clang, cuts each
// function out of the object file and records its holes: external
// symbols the JIT patches with operands, addresses and constants when it
// copies the stencil (jit/stencil/mod.rs).
//
// Every stencil has the same prototype (`ARGS`), uses the preserve_none
// convention (arguments in registers, no callee-saved registers) and ends
// in a guaranteed tail call to `CONT` (the next stencil) or `TARGET` (a
// branch target). The JIT lays stencils out in bytecode order and drops a
// trailing jump to the stencil that follows.
//
// Hole kinds (by how they are referenced, see gen.py):
//   small: `SM(x)`, a 32-bit immediate or displacement (slot offsets,
//          pcs, Thread field offsets, small constants);
//   big:   `BIG(x)`, a 64-bit immediate (values, pointers);
//   helper: `HFN(H_x)`, a C function;
//   jump:  `CONT`, `TARGET`, `BODY`: rel32 / b to JIT code.
// On AArch64 every value is one literal load and memory at a hole
// offset one ldr/str (see the AArch64 macros below).
//
// Extending: write the stencil here (`PN u32 S_name(ARGS)`, operands read
// with `RD(A)`, written with `WR(D, v)`, slow path through `SLOWPATH` or
// a helper `HFN(H_...)`), map the instruction to `St::name` in
// jit/stencil/mod.rs with the hole values it needs, give any new helper
// hole its address in `common`, then run `python3 rvm/stencils/gen.py`
// (clang 19) and commit stencils_*.bin and tables_*.rs with the change.
// A small hole is zero-extended: a negative immediate needs `SI` (hole
// IS1) or `BIG`. clang assumes a hole's address is never 0: launder a
// hole that can be 0 with `SMV`. AArch64: check that fast paths have no
// x30 save at entry (llvm-objdump the object gen.py builds): see
// EXIT_ST and ALLOC_THEN.

#include <stdint.h>

typedef uint64_t u64;
typedef uint32_t u32;
typedef int64_t i64;

#define PN __attribute__((preserve_none))
#define LIKELY(x) __builtin_expect(!!(x), 1)
#define UNLIKELY(x) __builtin_expect(!!(x), 0)

// The registers every stencil receives and passes on: the thread, the
// frame address, the argument count (only meaningful before `Arity`), a
// scratch word (the entry pc at the start), and the pinned slots c0..
// (copies of frame slots; the frame stays the truth, see PIN below).
// preserve_none passes them in order in x86-64's rdi.. and AArch64's
// x20..x28, x0..: on AArch64 every pin is in a register a C helper keeps
// (x22..x27), so the JIT may permute pins freely (jit/stencil/mod.rs).
// Six pins, not seven: nargs then sits in x28, which a helper keeps too,
// so a slow path needs one spare register (x19) for x; a second would
// be x29, which clang saves at entry, before the fast path (no shrink
// wrapping), costing an stp/ldp pair in every stencil.
// gen.py compiles with PIN_ROT=1 to check that: the pins one register
// over must give the same code with the registers renamed.
#if defined(__x86_64__)
#define ARGS char *t, u64 *fp, u64 nargs, u64 x, u64 c0, u64 c1, u64 c2, u64 c3, u64 c4
#define PASS t, fp, nargs, x, c0, c1, c2, c3, c4
// A call to a body (its pins start empty) and a tail call (they pass on).
#define CALLX(b, nfp, n, xv) (b)(t, nfp, n, xv, 0, 0, 0, 0, 0)
#define TAILB(b) (b)(t, fp, SM(N), 0, c0, c1, c2, c3, c4)
#define NPINREG 5
#elif defined(__aarch64__)
#ifndef PIN_ROT
#define ARGS char *t, u64 *fp, u64 c0, u64 c1, u64 c2, u64 c3, u64 c4, u64 c5, u64 nargs, u64 x
#else
#define ARGS char *t, u64 *fp, u64 c5, u64 c0, u64 c1, u64 c2, u64 c3, u64 c4, u64 nargs, u64 x
#endif
#ifndef PIN_ROT
#define PASS t, fp, c0, c1, c2, c3, c4, c5, nargs, x
#define PINS_ARGS(a0, a1, a2, a3, a4, a5) a0, a1, a2, a3, a4, a5
#else
#define PASS t, fp, c5, c0, c1, c2, c3, c4, nargs, x
#define PINS_ARGS(a0, a1, a2, a3, a4, a5) a5, a0, a1, a2, a3, a4
#endif
#define U_ UNDEF()
#define CALLX(b, nfp, n, xv) (b)(t, nfp, PINS_ARGS(U_, U_, U_, U_, U_, U_), n, xv)
#define TAILB(b) (b)(t, fp, PINS_ARGS(c0, c1, c2, c3, c4, c5), SM(N), 0)
#define NPINREG 6
#endif
#define CALLB(b, nfp, n) CALLX(b, nfp, n, 0)

typedef PN u32 (*body_t)(ARGS);
extern PN u32 CONT(ARGS);
extern PN u32 TARGET(ARGS);
extern PN u32 BODY(ARGS);

#define NEXT() __attribute__((musttail)) return CONT(PASS)
#define JUMP() __attribute__((musttail)) return TARGET(PASS)
#define BRANCH(c) do { if (c) { JUMP(); } NEXT(); } while (0)

#define HOLE(n) extern char n[];
HOLE(A) HOLE(B) HOLE(C) HOLE(D) HOLE(F) HOLE(N) HOLE(I1) HOLE(I2) HOLE(I3)
HOLE(PC) HOLE(FID) HOLE(FLEN) HOLE(PID) HOLE(IS1)
HOLE(T_POLL) HOLE(T_STACK) HOLE(T_FP) HOLE(T_FUNC) HOLE(T_PC) HOLE(T_NRET)
HOLE(T_NARGS) HOLE(T_TAIL_FUNC) HOLE(T_NATIVE_LIMIT) HOLE(T_LIMIT_PTR) HOLE(T_ALLOC)
HOLE(H_SLOW) HOLE(H_POLL) HOLE(H_CALL_SLOW) HOLE(H_ERROR) HOLE(H_ARITY_ERROR) HOLE(H_ARITY_FILL)
HOLE(H_BIND_KW) HOLE(H_ALLOC) HOLE(H_RECV) HOLE(H_RET_LIST) HOLE(H_PRIM_CALL) HOLE(H_THROW) HOLE(H_RESPEC)
HOLE(H_PROMPT) HOLE(H_UNWIND) HOLE(H_WIND) HOLE(H_PUSH_FLUID) HOLE(H_PRIM) HOLE(H_PRIM_OBJECT) HOLE(H_DISPATCH) HOLE(KF) HOLE(SITE)

// Hole forms, per machine:
//   SM(n)     a small value (32 bits, zero-extended), SI(n) signed;
//   SMV(n)    a small value that may be 0 (see the header);
//   BIG(n)    any 64-bit word;
//   HFN(n)    a helper's address, to call;
//   SLOT(n), SLOT_SET(n, v)      the frame slot at byte offset n;
//   TW/TWS, T32/T32S, TWO(n, o)  thread fields (TWO: at offset n + o);
//   ST64O(b, n, o, v)            a word at b + n + o.
#if defined(__x86_64__)
// The address of an extern is the value: an immediate or displacement
// in the instruction (rel32 jumps, abs32 operands).
#define SM(n) ((i64)(intptr_t)(n))
#define SI(n) ((i64)(int32_t)(intptr_t)(n))
#define SMV(n) ({ i64 v_ = SM(n); __asm__("" : "+r"(v_)); v_; })
// A movabs, so the value may be any 64-bit word.
#define BIG(n) ({ u64 v_; __asm__("movabsq $" #n ", %0" : "=r"(v_)); v_; })
#define HFN(n) BIG(n)
#define SLOT(n) (*(u64 *)((char *)fp + SM(n)))
#define SLOT_SET(n, v) (SLOT(n) = (v))
#define TW(n) (*(u64 *)(t + SM(n)))
#define TWS(n, v) (TW(n) = (v))
#define TWO(n, o) (*(u64 *)(t + SM(n) o))
#define T32(n) (*(u32 *)(t + SM(n)))
#define T32S(n, v) (T32(n) = (v))
#define ST64O(b, n, o, v) (*(u64 *)((char *)(b) + SM(n) o) = (v))
#define EXIT_ST(w, n, v) TWS(n, v)
#define EXIT_LD(n) TW(n)
#define GET_SP() ({ u64 sp_; __asm__ volatile("movq %%rsp, %0" : "=r"(sp_)); sp_; })
#elif defined(__aarch64__)
// Every value is one `ldr Xd, =hole` (a literal load) that the JIT turns
// into the single instruction that makes the value (movz, movn, orr) or
// keeps as a load from the function's literal pool. Memory at a hole
// offset is one ldr/str whose 12-bit scaled offset is the hole (the asm
// says which memory it reads or writes: the whole frame or thread).
// Helpers are direct calls (bl), through a veneer when out of reach.
#define VAL_(n) ({ u64 v_; __asm__("ldr %0, " #n : "=r"(v_)); v_; })
#define SM(n) ((i64)VAL_(n))
#define SI(n) ((i64)VAL_(n))
#define SMV(n) ((i64)VAL_(n))
#define BIG(n) VAL_(n)
#define HFN(n) ((void *)(n))
#define MEM_(b) (*(char (*)[32768])(b))
#define LD_(w, b, n) ({ u64 v_; __asm__("ldr %" w "0, [%1, #:lo12:" #n "]" : "=r"(v_) : "r"(b), "m"(MEM_(b))); v_; })
#define ST_(w, b, n, v) __asm__("str %" w "1, [%2, #:lo12:" #n "]" : "+m"(MEM_(b)) : "r"((u64)(v)), "r"(b))
#define SLOT(n) LD_("", fp, n)
#define SLOT_SET(n, v) ST_("", fp, n, v)
#define TW(n) LD_("", t, n)
#define TWS(n, v) ST_("", t, n, v)
#define TWO(n, o) ({ u64 v_; __asm__("ldr %0, [%1, #:lo12:" #n #o "]" : "=r"(v_) : "r"(t), "m"(MEM_(t))); v_; })
#define T32(n) ((u32)LD_("w", t, n))
#define T32S(n, v) ST_("w", t, n, v)
#define ST64O(b, n, o, v) __asm__("str %1, [%2, #:lo12:" #n #o "]" : "+m"(MEM_(b)) : "r"((u64)(v)), "r"(b))
// A store to the thread right before `return`: no memory operand. Any
// asm that says it writes memory, placed after a helper call, stops
// clang from shrink-wrapping: x30 would be saved at entry, on the fast
// path too.
#define EXIT_ST(w, n, v) __asm__ volatile("str %" w "0, [%1, #:lo12:" #n "]" : : "r"((u64)(v)), "r"(t))
#define EXIT_LD(n) ({ u64 v_; __asm__ volatile("ldr %0, [%1, #:lo12:" #n "]" : "=r"(v_) : "r"(t)); v_; })
#define GET_SP() ({ u64 sp_; __asm__ volatile("mov %0, sp" : "=r"(sp_)); sp_; })
#endif

// Statuses (jit/mod.rs).
#define RETURN 0
#define TAILCALL 1
#define ERROR 3
#define NOT_CALLED 0xffffffffu
#define RA_PC_MASK ((1u << 28) - 1)

// Value encoding (object/value.rs).
#define IS_FIX(v) (((v) & 3) == 1)
#define BOTH_FIX(a, b) (((((a) - 1) | ((b) - 1)) & 3) == 0)
#define IS_PAIR(v) (((v) & 7) == 3)
#define IS_HEAP(v) ((((v) & 7) == 0) && (v) != 0)
#define FIX(i) ((u64)((i64)(i) * 4) | 1)

typedef u32 (*h_slow_t)(char *, u64 *, u64);
typedef u32 (*h_poll_t)(char *, u64, u32, u32);
typedef u32 (*h_call_slow_t)(char *, u64 *, u64, u32);
typedef void (*h_error_t)(char *, u32, u64);
typedef void (*h_arity_error_t)(char *, u32, u64);
typedef void (*h_arity_fill_t)(char *, u64, u64, u32, u32, u32);
typedef u32 (*h_bind_kw_t)(char *, u64, u64, u32, u32, u32);
typedef u64 *(*h_alloc_t)(u64);
typedef u32 (*h_recv_t)(char *, u64, u32, u32, u32, u32, u64);
typedef void (*h_ret_list_t)(char *, u64, u32, u32);
typedef u32 (*h_prim_call_t)(char *, u64, u32, u32, u32, u32);
typedef u32 (*h_throw_t)(char *, u64, u32, u32, u32);
typedef void (*h_respec_t)(u32, u64);

static inline u64 fpi(char *t, u64 *fp) { return (u64)(fp - (u64 *)TW(T_STACK)); }

// Leave through the error exit: the error is in the thread (`t.err`).
#define RAISE_AT(fpv, fid, pc) do { \
    EXIT_ST("", T_FP, (u64)((fpv) - (u64 *)EXIT_LD(T_STACK))); EXIT_ST("w", T_FUNC, (u32)(fid)); EXIT_ST("w", T_PC, (u32)(pc)); \
    return ERROR; } while (0)
#define RAISE() RAISE_AT(fp, SM(FID), SM(PC))

// The generic slow path of the instruction at BIG(INS): what the
// interpreter does (`helpers::slow`): 0 ok / false, 1 true, 2 error.
#define SLOW() (((h_slow_t)HFN(H_SLOW))(t, fp, BIG(INS)))

// Pinned slots: after anything that may move objects (a helper call, a
// call), the pinned registers are read again from the frame.
#ifndef NPIN
#define NPIN 0
#endif
// A value nobody reads: no instruction (an uninitialized read is undef).
#pragma clang diagnostic ignored "-Wuninitialized"
#define UNDEF() ({ u64 u_; u_; })
// An unused pin: x86-64 zeroes it (measured faster than leaving it
// undefined); AArch64 leaves it (no instruction).
// RELOAD follows a helper call, RELOAD_CALL a call to a body. On AArch64
// a pin stays live across a helper call (the load reads and writes it):
// clang then never borrows a pin's register (x22..x27, kept by C
// helpers) for a temporary, which keeps the code the same under any
// permutation of the pins. Across a body call nothing survives in a
// register, so there they are plain assignments. The load is volatile
// asm with no memory operand: one that says it reads memory, after a
// helper call, keeps clang from shrink-wrapping (see EXIT_ST).
#if defined(__x86_64__)
#define NOPIN_ 0
#define RL(k) c##k = NPIN > k ? SLOT(P##k) : NOPIN_
#define RELOAD() do { RL(0); RL(1); RL(2); RL(3); RL(4); } while (0)
#define RELOAD_CALL() RELOAD()
#else
#define NOPIN_ UNDEF()
#define RL(k) do { if (NPIN > k) __asm__ volatile("ldr %0, [%1, #:lo12:P" #k "]" : "+r"(c##k) : "r"(fp)); \
                   else c##k = NOPIN_; } while (0)
#define RLC(k) c##k = NPIN > k ? SLOT(P##k) : NOPIN_
#define RELOAD() do { RL(0); RL(1); RL(2); RL(3); RL(4); RL(5); } while (0)
#define RELOAD_CALL() do { RLC(0); RLC(1); RLC(2); RLC(3); RLC(4); RLC(5); } while (0)
#endif
HOLE(P0) HOLE(P1) HOLE(P2) HOLE(P3) HOLE(P4) HOLE(P5)

// Operand locations (gen.py compiles a variant per combination for the
// stencils whose code depends on them): 0 = the frame slot, k = pinned
// register c(k-1). A pinned slot is written through: frame and register
// always agree, so reads may take either.
#ifndef LA
#define LA 0
#endif
#ifndef LB
#define LB 0
#endif
#ifndef LD
#define LD 0
#endif
#define REG_(L) (*((L) == 1 ? &c0 : (L) == 2 ? &c1 : (L) == 3 ? &c2 : &c3))
#define RD(X) (L##X ? REG_(L##X) : SLOT(X))
#define WR(X, v) do { u64 w_ = (v); SLOT_SET(X, w_); if (L##X) REG_(L##X) = w_; } while (0)

// ---- entry -------------------------------------------------------------

// Host entry (System V, the `jit::Entry` signature): frame index to
// address, then the body.
u32 S_host_entry(char *t, u64 fpix, u64 nargs, u32 epc) {
    u64 *fp = (u64 *)TW(T_STACK) + fpix;
    return CALLX(BODY, fp, nargs, epc);
}

// Body start: machine stack check (native recursion).
PN u32 S_prologue(ARGS) {
    RELOAD();
    u64 sp = GET_SP();
    if (UNLIKELY(sp < TW(T_NATIVE_LIMIT))) {
        ((h_error_t)HFN(H_ERROR))(t, 1, 0);
        RAISE_AT(fp, SM(FID), RA_PC_MASK);
    }
    NEXT();
}

// Entry at a loop head (OSR): x is the entry pc.
PN u32 S_entry_cmp(ARGS) { BRANCH(x == (u64)SM(I1)); }

// ---- moves -------------------------------------------------------------

PN u32 S_mov(ARGS) { WR(D, RD(A)); NEXT(); }
PN u32 S_const(ARGS) { WR(D, BIG(K)); NEXT(); }
PN u32 S_jmp(ARGS) { JUMP(); }

// Safepoint poll (Enter, Loop).
PN u32 S_poll(ARGS) {
    if (UNLIKELY(T32(T_POLL))) {
        if (((h_poll_t)HFN(H_POLL))(t, fpi(t, fp), SM(FID), SM(PC))) RAISE();
        RELOAD();
    }
    NEXT();
}

// A tier-2 guard failed (BailCount): count it in the word at K; at I1
// misses the function is compiled again (`spec::respec`).
PN u32 S_bail_count(ARGS) {
    u32 *c = (u32 *)BIG(K);
    u32 n = __atomic_load_n(c, __ATOMIC_RELAXED) + 1;
    __atomic_store_n(c, n, __ATOMIC_RELAXED);
    if (UNLIKELY(n == (u32)SM(I1))) {
        ((h_respec_t)HFN(H_RESPEC))(SM(FID), (u64)c);
        RELOAD();
    }
    NEXT();
}

// ---- arity -------------------------------------------------------------

// req <= nargs <= req + opt (I1 = req, I2 = opt); else the arity error.
PN u32 S_arity(ARGS) {
    if (LIKELY(nargs - (u64)SM(I1) <= (u64)SM(I2))) NEXT();
    ((h_arity_error_t)HFN(H_ARITY_ERROR))(t, SM(FID), fp[0]);
    RAISE_AT(fp, SM(FID), RA_PC_MASK);
}
PN u32 S_arity_rest(ARGS) {
    if (LIKELY(nargs >= (u64)SM(I1))) NEXT();
    ((h_arity_error_t)HFN(H_ARITY_ERROR))(t, SM(FID), fp[0]);
    RAISE_AT(fp, SM(FID), RA_PC_MASK);
}
// With an alternate clause: TARGET is the alternate.
PN u32 S_arity_alt(ARGS) { BRANCH(nargs - (u64)SM(I1) > (u64)SM(I2)); }
PN u32 S_arity_rest_alt(ARGS) { BRANCH(nargs < (u64)SM(I1)); }
// Optional arguments: the slots after the arguments given, up to the last
// one at N, are undefined.
#define FILL_OPT() do { \
    u64 *end = (u64 *)((char *)fp + SM(N)); \
    _Pragma("clang loop vectorize(disable) unroll(disable)") \
    for (u64 *p = fp + 1 + nargs; p <= end; p++) *p = BIG(K); \
} while (0)
PN u32 S_arity_opt(ARGS) {
    FILL_OPT();
    RELOAD_CALL();
    NEXT();
}
// The same with a rest argument: () (K2, at D) unless there are more than
// I2 arguments (I1 required, I3 optional).
PN u32 S_arity_opt_rest(ARGS) {
    if (LIKELY(nargs <= (u64)SM(I2))) {
        FILL_OPT();
        SLOT_SET(D, BIG(K2));
        RELOAD_CALL();
        NEXT();
    }
    ((h_arity_fill_t)HFN(H_ARITY_FILL))(t, fpi(t, fp), nargs, SM(I1), SMV(I3), 1);
    RELOAD();
    NEXT();
}

// Keyword arguments (I1 = req, I2 = keyword table, K = packed counts):
// `bind_kw` answers 0 bound, 1 raised, 2 no match.
PN u32 S_arity_kw(ARGS) {
    if (UNLIKELY(nargs < (u64)SM(I1))) {
        ((h_arity_error_t)HFN(H_ARITY_ERROR))(t, SM(FID), fp[0]);
        RAISE_AT(fp, SM(FID), RA_PC_MASK);
    }
    u32 r = ((h_bind_kw_t)HFN(H_BIND_KW))(t, fpi(t, fp), nargs, SM(FID), SMV(I2), BIG(K));
    if (UNLIKELY(r)) RAISE_AT(fp, SM(FID), RA_PC_MASK);
    RELOAD();
    NEXT();
}
// With an alternate clause (TARGET) for too few arguments or no match.
PN u32 S_arity_kw_alt(ARGS) {
    if (nargs < (u64)SM(I1)) JUMP();
    u32 r = ((h_bind_kw_t)HFN(H_BIND_KW))(t, fpi(t, fp), nargs, SM(FID), SMV(I2), BIG(K));
    if (UNLIKELY(r == 1)) RAISE_AT(fp, SM(FID), RA_PC_MASK);
    RELOAD();
    if (r == 2) JUMP();
    NEXT();
}

// ---- branches ------------------------------------------------------------
// The JIT binds TARGET and CONT so that "test true" goes to TARGET
// (it swaps them for a negated branch).

#define SLOW_TEST() ({ u32 r_ = SLOW(); if (UNLIKELY(r_ == 2)) RAISE(); RELOAD(); r_; })

#define BRCMPI(name, OP) \
PN u32 S_brcmpi_##name(ARGS) { \
    u64 v = RD(A); \
    if (LIKELY(IS_FIX(v))) BRANCH((i64)v OP SI(IS1)); \
    BRANCH(SLOW_TEST()); }
BRCMPI(lt, <) BRCMPI(gt, >) BRCMPI(le, <=) BRCMPI(ge, >=) BRCMPI(eq, ==)

static inline double flo(u64 v) {
    u64 b = v - 7;
    b = (b >> 5) | (b << 59);
    double d; __builtin_memcpy(&d, &b, 8); return d;
}
#define BOTH_FLO(a, b) ((((a) & (b)) & 6) == 6)
static inline u64 bits(double d) { u64 b; __builtin_memcpy(&b, &d, 8); return b; }
static inline double dbl(u64 b) { double d; __builtin_memcpy(&d, &b, 8); return d; }
// Encode d as an immediate flonum; 0 when it has none (NaN, range).
static inline int flo_enc(double d, u64 *r) {
    if (d != d) return 0;
    u64 b = bits(d);
    b = ((b << 5) | (b >> 59)) + 7;
    *r = b;
    return (b & 6) == 6;
}

#define BRCMP(name, OP) \
PN u32 S_br##name(ARGS) { \
    u64 a = RD(A), b = RD(B); \
    if (LIKELY(BOTH_FIX(a, b))) BRANCH((i64)a OP (i64)b); \
    if (BOTH_FLO(a, b)) BRANCH(flo(a) OP flo(b)); \
    BRANCH(SLOW_TEST()); }
BRCMP(lt, <) BRCMP(numeq, ==) BRCMP(le, <=)

PN u32 S_breq(ARGS) { BRANCH(RD(A) == RD(B)); }
PN u32 S_brconst(ARGS) { BRANCH(RD(A) == BIG(K)); }
PN u32 S_brfalse(ARGS) { BRANCH((RD(A) | (u64)SM(I1)) == (u64)SM(I2)); }
PN u32 S_brimm_ult(ARGS) { BRANCH(RD(A) < (u64)SI(IS1)); }
PN u32 S_brimm_ugt(ARGS) { BRANCH(RD(A) > (u64)SI(IS1)); }
PN u32 S_brimm_eq(ARGS) { BRANCH(RD(A) == (u64)SI(IS1)); }
PN u32 S_brimm_slt(ARGS) { BRANCH((i64)RD(A) < SI(IS1)); }
PN u32 S_brimm_sgt(ARGS) { BRANCH((i64)RD(A) > SI(IS1)); }
PN u32 S_br1_pair(ARGS) { BRANCH(IS_PAIR(RD(A))); }
PN u32 S_br1_fix(ARGS) { BRANCH(IS_FIX(RD(A))); }
PN u32 S_br1_heap(ARGS) { u64 v = RD(A); BRANCH(IS_HEAP(v) || IS_PAIR(v)); }
PN u32 S_br1_null(ARGS) { BRANCH((RD(A) | (u64)SM(I1)) == (u64)SM(I2)); }
// A heap object of type I2; a flonum (immediate, or boxed: type I2).
#define T_CLOSURE_ 7
// A closure whose code is function I1 (tier-2 inlining guard, BrCode).
PN u32 S_brcode(ARGS) { u64 v = RD(A); BRANCH(IS_HEAP(v) && *(uint16_t *)v == T_CLOSURE_ && *(u32 *)(v + 8) == (u32)SM(I1)); }
PN u32 S_br1_type(ARGS) { u64 v = RD(A); BRANCH(IS_HEAP(v) && *(uint16_t *)v == (uint16_t)SM(I2)); }
PN u32 S_br1_flonum(ARGS) { u64 v = RD(A); BRANCH((v & 6) == 6 || (IS_HEAP(v) && *(uint16_t *)v == (uint16_t)SM(I2))); }
PN u32 S_br1_char(ARGS) { BRANCH((RD(A) & 7) == 4); }
// Raw unboxed compares (Br2 on u64/s64/f64 slots).
PN u32 S_br2_ult(ARGS) { BRANCH(RD(A) < RD(B)); }
PN u32 S_br2_slt(ARGS) { BRANCH((i64)RD(A) < (i64)RD(B)); }
PN u32 S_br2_flt(ARGS) { BRANCH(dbl(RD(A)) < dbl(RD(B))); }
PN u32 S_br2_fle(ARGS) { BRANCH(dbl(RD(A)) <= dbl(RD(B))); }
PN u32 S_br2_feq(ARGS) { BRANCH(dbl(RD(A)) == dbl(RD(B))); }
// eqv?: identical, or not both boxed (a bignum or flonum pair needs the slow test).
PN u32 S_br2_eqv(ARGS) {
    u64 a = RD(A), b = RD(B);
    if (a == b) BRANCH(1);
    if (!(IS_HEAP(a) && IS_HEAP(b))) BRANCH(0);
    BRANCH(SLOW_TEST()); }
// Any other test: the interpreter's code.
PN u32 S_br_slow(ARGS) { BRANCH(SLOW_TEST()); }

// ---- arithmetic ----------------------------------------------------------

#define ARITH(name, BUILTIN, FOP) \
PN u32 S_##name(ARGS) { \
    u64 a = RD(A), b = RD(B), r; \
    if (LIKELY(BOTH_FIX(a, b))) { \
        if (LIKELY(!BUILTIN((i64)a, (i64)(b - 1), (i64 *)&r))) { WR(D, r); NEXT(); } \
    } else if (BOTH_FLO(a, b) && flo_enc(flo(a) FOP flo(b), &r)) { WR(D, r); NEXT(); } \
    if (SLOW()) RAISE(); \
    RELOAD(); \
    NEXT(); }
ARITH(add, __builtin_add_overflow, +)
ARITH(sub, __builtin_sub_overflow, -)
// IS1 = imm << 2 (the fixnum's payload, untagged).
#define ARITHI(name, BUILTIN) \
PN u32 S_##name(ARGS) { \
    u64 a = RD(A), r; \
    if (LIKELY(IS_FIX(a))) { \
        if (LIKELY(!BUILTIN((i64)a, SI(IS1), (i64 *)&r))) { WR(D, r); NEXT(); } \
    } \
    if (SLOW()) RAISE(); \
    RELOAD(); \
    NEXT(); }
ARITHI(addimm, __builtin_add_overflow)
ARITHI(subimm, __builtin_sub_overflow)

// ---- operations ------------------------------------------------------------

PN u32 S_op_slow(ARGS) {
    if (UNLIKELY(SLOW())) RAISE();
    RELOAD();
    NEXT();
}
PN u32 S_car(ARGS) {
    u64 v = RD(A);
    if (LIKELY(IS_PAIR(v))) { WR(D, *(u64 *)(v - 3)); NEXT(); }
    if (SLOW()) RAISE();
    RELOAD();
    NEXT();
}
PN u32 S_cdr(ARGS) {
    u64 v = RD(A);
    if (LIKELY(IS_PAIR(v))) { WR(D, *(u64 *)(v + 5)); NEXT(); }
    if (SLOW()) RAISE();
    RELOAD();
    NEXT();
}
// Closure free variable I1 (no check: the compiler made the closure).
PN u32 S_freeref(ARGS) { WR(D, *(u64 *)(RD(A) + SM(I1))); NEXT(); }

// Allocate WORDS words to P, then run the rest of the stencil, REST, which
// ends in NEXT. REST is written twice: after the bump and after the
// helper, so the fast path has no call in its way (AArch64: no x30 save
// at entry) and only the helper's path reloads the pins (the collector
// never moves objects; x86-64 reloads what the call clobbered, AArch64's
// pins live in registers the helper keeps).
#if defined(__x86_64__)
#define RELOAD_ALLOC() RELOAD()
#else
#define RELOAD_ALLOC() do {} while (0)
#endif
#define ALLOC_THEN(p, words, REST) do { \
    u64 cur_ = TW(T_ALLOC), nw_ = cur_ + 8 * (words); \
    if (LIKELY(nw_ <= TWO(T_ALLOC, +8))) { TWS(T_ALLOC, nw_); u64 *p = (u64 *)cur_; REST; } \
    u64 *p = ((h_alloc_t)HFN(H_ALLOC))(words); \
    RELOAD_ALLOC(); \
    REST; } while (0)
// A pair: two words, no header. The allocation may collect: the
// operands are read after it.
PN u32 S_cons(ARGS) {
    ALLOC_THEN(p, 2, { p[0] = RD(A); p[1] = RD(B); WR(D, (u64)p | 3); NEXT(); });
}
// A closure with no code and N free variables set to #f (K = header,
// K2 = #f).
PN u32 S_make_closure(ARGS) {
    u64 n = SMV(N);  // may be 0: laundered (see SMV)
    ALLOC_THEN(p, 2 + n, {
        p[0] = BIG(K);
        p[1] = 0xffffffffu;
        u64 f = BIG(K2);
        for (u64 i = 0; i < n; i++) { __asm__ volatile("" ::: "memory"); p[2 + i] = f; }
        WR(D, (u64)p);
        NEXT(); });
}
PN u32 S_set_code(ARGS) { *(u64 *)(SLOT(C) + 8) = RD(D); NEXT(); }

// ---- calls -------------------------------------------------------------

// The frame header of the call to the frame F slots up (I1: F, K: the
// return address word).
#define HEADER() do { ST64O(fp, F, -16, (u64)SM(I1)); ST64O(fp, F, -8, BIG(K)); } while (0)

// After a call: anything but RETURN goes to `helpers::call_slow`, which
// makes a call native code could not and dispatches a tail call; any
// other status passes to our caller.
#define CALL_END(st) do { u32 s_ = (st); \
    if (UNLIKELY(s_ != RETURN)) { \
        s_ = ((h_call_slow_t)HFN(H_CALL_SLOW))(t, fp, BIG(INS), s_); \
        if (s_ != RETURN) return s_; } \
    nargs = 0; x = 0; RELOAD_CALL(); NEXT(); } while (0)

// Known callee: its body if compiled (K2: &Func::native_body), with a
// stack check for its frame (FLEN bytes).
PN u32 S_call_k(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    if (UNLIKELY((u64)nfp + SM(FLEN) > TW(T_LIMIT_PTR))) {
        ((h_error_t)HFN(H_ERROR))(t, 1, 0);
        RAISE_AT(nfp, SM(I2), RA_PC_MASK);
    }
    body_t b = *(body_t *)BIG(K2);
    u32 st = NOT_CALLED;
    if (LIKELY(b != 0)) st = CALLB(b, nfp, SM(N));
    CALL_END(st);
}

// Unknown callee: a compiled closure is called directly (K2: the code
// table's slots), anything else goes to `call_slow`.


// Unknown callee that is a primitive object (`(map car l)`).
typedef u32 (*h_prim_object_t)(char *, u64 *, u64);
typedef u32 (*h_prim_t)(char *, u64 *, u64, u32, u32);
#define T_PRIM 8

// Hinted call sites (the callee read from a top-level binding): while
// the binding holds the procedure seen at compile time (K3), call it
// directly; otherwise the unknown-callee path.
#define F_APPLICABLE_ (1u << 17)
#define T_STRUCT_ 9
// An applicable struct (a GOOPS generic, a procedure with setter): its
// procedure (field 0 after the vtable) takes its place in the callee slot.
// A GOOPS generic (an applicable struct whose procedure is a dispatcher,
// F_DISPATCH, runtime/goops.rs) is looked up in the call site's cache
// first (SITE: `goops::SiteCell`, whose first word is an entry
// #(generic dispatcher m0 c0 m1 c1 m2 c2 m3 c3), #f in rows not used):
// the same generic, still with that dispatcher, and a row whose class is
// the struct vtable of the first argument give that row's method.
// Otherwise the dispatcher's helper returns the method cached for the
// classes of the N arguments at ARGS (or the generic's cache-miss
// procedure) and may refill the site's cache.
#define F_DISPATCH_ (1u << 26)
typedef u64 (*h_dispatch_t)(u64, u64, u64 *, u64, u64);
static inline __attribute__((always_inline)) u64 site_method(u64 p, const u64 *args) {
    const u64 *e = *(const u64 **)BIG(SITE);
    if (p != e[1] || *(u64 *)(p + 16) != e[2]) return 0;
    u64 a = args[0];
    u64 v0 = IS_HEAP(a) && *(uint16_t *)a == T_STRUCT_ ? *(u64 *)(a + 8) : 0;
    if (e[4] == v0) return e[3];
    if (e[6] == v0) return e[5];
    if (e[8] == v0) return e[7];
    if (e[10] == v0) return e[9];
    return 0;
}
// The procedure the struct P stands for, stored in SLOT: an applicable
// struct's procedure, a dispatcher's method (G: the applicable struct
// whose procedure it is, or 0).
static inline __attribute__((always_inline)) u64 unwrap_struct(u64 p, u64 *slot, u64 *args) {
    u64 g = 0;
    for (;;) {
        u32 h = *(u32 *)p;
        if (h & F_APPLICABLE_) { g = p; p = *(u64 *)(p + 16); }
        else if (h & F_DISPATCH_) { p = ((h_dispatch_t)HFN(H_DISPATCH))(g, p, args, SMV(N), BIG(SITE)); g = 0; }
        else { *slot = p; return p; }
        if (!(IS_HEAP(p) && *(uint16_t *)p == T_STRUCT_)) { *slot = p; return p; }
    }
}
#define UNWRAP_APPLICABLE(p, slot, args) \
    if (UNLIKELY(IS_HEAP(p) && *(uint16_t *)(p) == T_STRUCT_)) { \
        u64 m_ = site_method(p, (args)); \
        p = LIKELY(m_ != 0) ? ((slot) = m_) : unwrap_struct(p, &(slot), (args)); }
#define CALL_UNKNOWN(p) do { \
    UNWRAP_APPLICABLE(p, nfp[0], nfp + 1); \
    if (LIKELY(IS_HEAP(p) && *(uint16_t *)p == (uint16_t)SM(I2))) { \
        u32 id = *(u32 *)(p + 8); \
        char *func = ((char **)BIG(K2))[id]; \
        body_t b = *(body_t *)(func + SM(I3)); \
        u64 fl = (u64)*(u32 *)(func + SM(C)) * 8; \
        if (LIKELY(b != 0 && (u64)nfp + fl <= TW(T_LIMIT_PTR))) st = CALLB(b, nfp, SM(N)); \
    } else if (IS_HEAP(p) && *(uint16_t *)p == T_PRIM) { \
        u64 n_ = SMV(N), r_ = 0; \
        if (n_ - 1 < 2) { \
            u64 f_ = ((u64 *)BIG(H_FASTTAB))[2 * *(uint16_t *)(p + 8) + n_ - 1]; \
            if (f_) r_ = ((u64 (*)(u64, u64))f_)(nfp[1], n_ == 2 ? nfp[2] : 0); \
        } \
        if (r_) { nfp[0] = r_; TWS(T_NRET, 1); st = RETURN; } \
        else st = ((h_prim_object_t)HFN(H_PRIM_OBJECT))(t, nfp, SM(N)); \
    } } while (0)

PN u32 S_call(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    u64 p = nfp[0];
    u32 st = NOT_CALLED;
    CALL_UNKNOWN(p);
    CALL_END(st);
}

// Hinted, a compiled function: K4 = &Func::native_body, FLEN its frame.
PN u32 S_call_hk(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    u64 p = nfp[0];
    u32 st = NOT_CALLED;
    if (LIKELY(p == BIG(K3))) {
        body_t b = *(body_t *)BIG(K4);
        if (LIKELY(b != 0 && (u64)nfp + SM(FLEN) <= TW(T_LIMIT_PTR))) st = CALLB(b, nfp, SM(N));
    } else CALL_UNKNOWN(p);
    CALL_END(st);
}
// A call to this function itself: a direct call to its body.
PN u32 S_call_self(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    if (UNLIKELY((u64)nfp + SM(FLEN) > TW(T_LIMIT_PTR))) {
        ((h_error_t)HFN(H_ERROR))(t, 1, 0);
        RAISE_AT(nfp, SM(FID), RA_PC_MASK);
    }
    CALL_END(CALLB(BODY, nfp, SM(N)));
}
// Hinted self call: K3 as below.
PN u32 S_call_hself(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    u64 p = nfp[0];
    u32 st = NOT_CALLED;
    if (LIKELY(p == BIG(K3) && (u64)nfp + SM(FLEN) <= TW(T_LIMIT_PTR))) st = CALLB(BODY, nfp, SM(N));
    else CALL_UNKNOWN(p);
    CALL_END(st);
}
// Hinted, a primitive with a short form (KF: `u64 f(arg0, arg1)`, the
// value, or 0 when the arguments are not the common kind).
typedef u64 (*h_fast_t)(u64, u64);
PN u32 S_call_hpf(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    u64 p = nfp[0];
    u32 st = NOT_CALLED;
    if (LIKELY(p == BIG(K3))) {
        u64 v = ((h_fast_t)HFN(KF))(nfp[1], nfp[2]);
        if (LIKELY(v != 0)) { nfp[0] = v; TWS(T_NRET, 1); st = RETURN; }
        else st = ((h_prim_t)HFN(H_PRIM))(t, nfp, SM(N), SM(PID), 0);
    } else CALL_UNKNOWN(p);
    CALL_END(st);
}
// A primitive's short form (KF) on A (and B): its value to D, or to
// TARGET when it has none for them (tier-2 code, PrimFast).
PN u32 S_prim_fast(ARGS) {
    u64 v = ((h_fast_t)HFN(KF))(RD(A), RD(B));
    if (UNLIKELY(v == 0)) { RELOAD(); JUMP(); }
    WR(D, v);
    RELOAD();
    NEXT();
}
// Hinted, a primitive (I1... FID-free): PID = its id.

PN u32 S_call_hp(ARGS) {
    HEADER();
    u64 *nfp = (u64 *)((char *)fp + SM(F));
    u64 p = nfp[0];
    u32 st = NOT_CALLED;
    if (LIKELY(p == BIG(K3))) st = ((h_prim_t)HFN(H_PRIM))(t, nfp, SM(N), SM(PID), 0);
    else CALL_UNKNOWN(p);
    CALL_END(st);
}

// One value back from the call whose frame is F slots up.
PN u32 S_recv1(ARGS) {
    u64 n = TW(T_NRET);
    if (UNLIKELY(n != 1)) {
        ((h_error_t)HFN(H_ERROR))(t, 2, n | ((u64)1 << 32));
        RAISE();
    }
    WR(D, SLOT(F));
    NEXT();
}
// N values back with no rest list (`_more`: more are allowed); the
// values are moved by the pieces that follow. A wrong count is the
// helper's. (Never test a small hole for zero: clang takes the address
// of an extern for non-null.)
#define RECV_N(name, OK) \
PN u32 S_##name(ARGS) { \
    u64 n = TW(T_NRET); \
    if (LIKELY(OK)) NEXT(); \
    if (((h_recv_t)HFN(H_RECV))(t, fpi(t, fp), SM(FID), SM(F), SM(I1), SM(I2), n)) RAISE(); \
    RELOAD(); \
    NEXT(); }
RECV_N(recv_n, n == (u64)SM(N))
RECV_N(recv_n_more, n >= (u64)SM(N))
PN u32 S_recv(ARGS) {
    u32 r = ((h_recv_t)HFN(H_RECV))(t, fpi(t, fp), SM(FID), SM(F), SM(I1), SM(I2), TW(T_NRET));
    if (UNLIKELY(r)) RAISE();
    RELOAD();
    NEXT();
}

// Tail calls (the arguments are already at the frame base).
PN u32 S_tail_self(ARGS) { nargs = SM(N); JUMP(); }
static inline u32 tail_out(char *t, u32 target, u64 n) {
    TWS(T_NARGS, n);
    T32S(T_TAIL_FUNC, target);
    T32S(T_FUNC, SM(FID));
    return TAILCALL;
}
PN u32 S_tail_k(ARGS) {
    body_t b = *(body_t *)BIG(K2);
    if (LIKELY(b != 0 && (u64)fp + SM(FLEN) <= TW(T_LIMIT_PTR))) {
        __attribute__((musttail)) return TAILB(b);
    }
    return tail_out(t, SM(I2), SM(N));
}
PN u32 S_tail(ARGS) {
    u64 p = fp[0];
    UNWRAP_APPLICABLE(p, fp[0], fp + 1);
    if (LIKELY(IS_HEAP(p) && *(uint16_t *)p == (uint16_t)SM(I2))) {
        u32 id = *(u32 *)(p + 8);
        char *func = ((char **)BIG(K2))[id];
        body_t b = *(body_t *)(func + SM(I3));
        u64 fl = (u64)*(u32 *)(func + SM(C)) * 8;
        if (LIKELY(b != 0 && (u64)fp + fl <= TW(T_LIMIT_PTR))) {
            __attribute__((musttail)) return TAILB(b);
        }
    } else if (IS_HEAP(p) && *(uint16_t *)p == T_PRIM) {
        u64 n_ = SMV(N);
        if (n_ - 1 < 2) {
            u64 f_ = ((u64 *)BIG(H_FASTTAB))[2 * *(uint16_t *)(p + 8) + n_ - 1];
            u64 r_ = f_ ? ((u64 (*)(u64, u64))f_)(fp[1], n_ == 2 ? fp[2] : 0) : 0;
            if (r_) { fp[0] = r_; TWS(T_NRET, 1); return RETURN; }
        }
    }
    return tail_out(t, 0xffffffffu, SM(N));
}

// Hinted tail calls (K3 as for calls).
PN u32 S_tail_hk(ARGS) {
    if (LIKELY(fp[0] == BIG(K3))) {
        body_t b = *(body_t *)BIG(K4);
        if (LIKELY(b != 0 && (u64)fp + SM(FLEN) <= TW(T_LIMIT_PTR))) {
            __attribute__((musttail)) return TAILB(b);
        }
        return tail_out(t, SM(I2), SM(N));
    }
    NEXT();
}
PN u32 S_tail_hself(ARGS) {
    if (LIKELY(fp[0] == BIG(K3))) { nargs = SM(N); JUMP(); }
    NEXT();
}
PN u32 S_tail_hpf(ARGS) {
    if (LIKELY(fp[0] == BIG(K3))) {
        u64 v = ((h_fast_t)HFN(KF))(fp[1], fp[2]);
        if (LIKELY(v != 0)) { fp[0] = v; TWS(T_NRET, 1); return RETURN; }
        T32S(T_FUNC, SM(FID));
        return ((h_prim_t)HFN(H_PRIM))(t, fp, SM(N), SM(PID), 1);
    }
    NEXT();
}
// The primitive's value is this frame's return value.
PN u32 S_tail_hp(ARGS) {
    if (LIKELY(fp[0] == BIG(K3))) {
        T32S(T_FUNC, SM(FID));
        return ((h_prim_t)HFN(H_PRIM))(t, fp, SM(N), SM(PID), 1);
    }
    NEXT();
}

// Returns.
PN u32 S_ret1(ARGS) { fp[0] = RD(A); TWS(T_NRET, 1); return RETURN; }
// N values, already at the start of the frame.
PN u32 S_ret_n(ARGS) { TWS(T_NRET, SM(N)); return RETURN; }
PN u32 S_ret_list(ARGS) {
    ((h_ret_list_t)HFN(H_RET_LIST))(t, fpi(t, fp), SM(FID), SM(I1));
    return RETURN;
}

// Primitive call into D (I1 = id, F, N).
PN u32 S_prim_call(ARGS) {
    u32 r = ((h_prim_call_t)HFN(H_PRIM_CALL))(t, fpi(t, fp), SM(D), SM(I1), SM(F), SM(N));
    if (UNLIKELY(r)) RAISE();
    RELOAD();
    NEXT();
}
PN u32 S_throw(ARGS) {
    ((h_throw_t)HFN(H_THROW))(t, fpi(t, fp), SM(FID), SM(I1), SM(I2));
    RAISE();
}
PN u32 S_unreachable(ARGS) {
    ((h_error_t)HFN(H_ERROR))(t, 3, 0);
    RAISE();
}

// A pair of two #f (K): the environment of a letrec cycle.
PN u32 S_make_pair_env(ARGS) {
    ALLOC_THEN(p, 2, { p[0] = BIG(K); p[1] = BIG(K); WR(D, (u64)p | 3); NEXT(); });
}

// Dynamic stack.
typedef void (*h_prompt_t)(char *, u64, u32, u64, u32, u32);
typedef void (*h_unwind_t)(char *);
typedef void (*h_wind_t)(char *, u64, u64);
typedef u32 (*h_push_fluid_t)(char *, u64, u64);
PN u32 S_prompt(ARGS) {
    ((h_prompt_t)HFN(H_PROMPT))(t, fpi(t, fp), SM(FID), RD(A), SM(I1), SM(I2));
    RELOAD();
    NEXT();
}
PN u32 S_unwind(ARGS) { ((h_unwind_t)HFN(H_UNWIND))(t); RELOAD(); NEXT(); }
PN u32 S_wind(ARGS) { ((h_wind_t)HFN(H_WIND))(t, RD(A), RD(B)); RELOAD(); NEXT(); }
PN u32 S_push_fluid(ARGS) {
    if (UNLIKELY(((h_push_fluid_t)HFN(H_PUSH_FLUID))(t, RD(A), RD(B)))) RAISE();
    RELOAD();
    NEXT();
}

// ---- inline operations (the Cranelift tier's fast paths) -------------------
// Each computes into D, or takes the generic slow path (`goto slow`).

#define T_VECTOR 5
#define T_VARIABLE 6
#define T_STRUCT 9
#define UNDEFINED_V 0x32
#define FALSE_V 0x2
#define HAS_TYPE(v, ty) (IS_HEAP(v) && *(uint16_t *)(v) == (ty))
#define HAS_TYPE_MUT(v, ty) (IS_HEAP(v) && (*(u32 *)(v) & 0x1ffff) == (ty))
#define LEN(v) (*(u32 *)((v) + 4))
#define SLOWPATH slow: if (SLOW()) RAISE(); RELOAD(); NEXT()

#define OP1(name, ...) PN u32 S_##name(ARGS) { u64 a = RD(A), r; __VA_ARGS__; WR(D, r); NEXT(); SLOWPATH; }
#define OP2(name, ...) PN u32 S_##name(ARGS) { u64 a = RD(A), b = RD(B), r; __VA_ARGS__; WR(D, r); NEXT(); SLOWPATH; }
#define GUARD(c) do { if (UNLIKELY(!(c))) goto slow; } while (0)

OP1(varref, GUARD(HAS_TYPE(a, T_VARIABLE)); r = *(u64 *)(a + 8))
OP1(varref_checked, GUARD(HAS_TYPE(a, T_VARIABLE)); r = *(u64 *)(a + 8); GUARD(r != UNDEFINED_V))
OP1(vector_length, GUARD(HAS_TYPE(a, T_VECTOR)); r = FIX(LEN(a)))
OP1(struct_vtable, GUARD(HAS_TYPE(a, T_STRUCT)); r = *(u64 *)(a + 8))
// The GOOPS class of an instance with direct slots: its vtable (I1: the
// flags field's offset, K: mask, K2: the flags wanted).
OP1(class_of, GUARD(HAS_TYPE(a, T_STRUCT)); r = *(u64 *)(a + 8); GUARD((*(u64 *)(r + SM(I1)) & BIG(K)) == BIG(K2)))
OP1(untag_fix, r = (u64)((i64)a >> 2))
OP1(tag_fix, r = (a << 2) | 1)
OP1(untag_char, r = a >> 3)
OP1(tag_char, r = (a << 3) | 4)
OP1(scm_to_s64, GUARD(IS_FIX(a)); r = (u64)((i64)a >> 2))
OP1(scm_to_u64, GUARD((a & (3 | (1ull << 63))) == 1); r = (u64)((i64)a >> 2))
OP1(scm_to_f64,
    if (IS_FIX(a)) r = bits((double)((i64)a >> 2));
    else { GUARD((a & 6) == 6); r = bits(flo(a)); })
OP1(f64_to_scm, r = ((a << 5) | (a >> 59)) + 7; GUARD((r & 6) == 6))
OP1(s64_to_scm, GUARD(((i64)(a << 2) >> 2) == (i64)a); r = (a << 2) | 1)
OP1(u64_to_scm, GUARD((a >> 61) == 0); r = (a << 2) | 1)
OP1(s64_to_f64, r = bits((double)(i64)a))
OP1(char_to_integer, GUARD((a & 7) == 4); r = (a >> 1) ^ 3)
OP1(fsqrt, r = bits(__builtin_sqrt(dbl(a))))
OP1(fabs, r = a & ~(1ull << 63))

OP2(vector_ref, GUARD(HAS_TYPE(a, T_VECTOR) && IS_FIX(b)); u64 i = (u64)((i64)b >> 2); GUARD(i < LEN(a)); r = *(u64 *)(a + 8 + 8 * i))
OP2(struct_ref, GUARD(HAS_TYPE(a, T_STRUCT) && IS_FIX(b)); u64 i = (u64)((i64)b >> 2); GUARD(i < (u64)LEN(a) - 1); r = *(u64 *)(a + 16 + 8 * i))
// A character of an ASCII string that is no shared substring (object/mod.rs:
// the buffer's word 0 is byte length | character count << 32, equal only for
// ASCII); everything else takes the slow path. Buffers are read once, so a
// concurrent `widen` is harmless.
#define T_STRING 12
#define F_SHARED (1u << 24)
#define ASCII_AT(p, i) \
    GUARD(IS_FIX(b)); \
    u64 i = (u64)((i64)b >> 2), p = *(u64 *)(a + 8), w_ = *(u64 *)(p + 8); \
    GUARD((u32)w_ == (w_ >> 32) && i < (w_ >> 32)); \
    p += 16 + i
OP2(string_ref, GUARD(IS_HEAP(a) && (*(u32 *)a & (0xffff | F_SHARED)) == T_STRING); ASCII_AT(p, i);
    r = ((u64)*(uint8_t *)p << 3) | 4)
OP1(string_length, GUARD(HAS_TYPE(a, T_STRING));
    r = FIX((*(u32 *)a & F_SHARED) ? *(u64 *)(a + 8) : *(u64 *)(*(u64 *)(a + 8) + 8) >> 32))
OP1(int_to_char, GUARD(IS_FIX(a) && a < (0xd800u << 2)); r = (a << 1) + 2)
// Bytevectors (runtime/bytevectors.rs): length, element type, data address
// (0: inline from word 4), residency (1: host copy only; a slice has 0). I1:
// the type, made at start-up. B is a raw byte index.
#define BV_AT(p, T) \
    GUARD(*(u64 *)(a + 32) == 1); \
    u64 n_ = *(u64 *)(a + 8); \
    GUARD(b < n_ && n_ - b >= sizeof(T)); \
    char *p = *(char **)(a + 24); \
    if (!p) p = (char *)a + 40; \
    p += b
#define BVREF(name, T) typedef T name##_t __attribute__((aligned(1), may_alias)); \
    OP2(name, GUARD(HAS_TYPE(a, SM(I1))); BV_AT(p, T); r = *(name##_t *)p)
BVREF(bv_ref8, uint8_t)
BVREF(bv_ref16, uint16_t)
BVREF(bv_ref32, uint32_t)
BVREF(bv_ref64, uint64_t)
OP1(bv_length, GUARD(HAS_TYPE(a, SM(I1))); r = *(u64 *)(a + 8))
OP2(uadd, r = a + b)
OP2(usub, r = a - b)
OP2(umul, r = a * b)
OP2(ulogand, r = a & b)
OP2(ulogior, r = a | b)
OP2(ulogxor, r = a ^ b)
OP2(ulogsub, r = a & ~b)
OP2(fadd, r = bits(dbl(a) + dbl(b)))
OP2(fsub, r = bits(dbl(a) - dbl(b)))
OP2(fmul, r = bits(dbl(a) * dbl(b)))
OP2(fdiv, r = bits(dbl(a) / dbl(b)))
OP2(mul,
    if (BOTH_FIX(a, b)) { GUARD(!__builtin_mul_overflow((i64)(a - 1), (i64)b >> 2, (i64 *)&r)); r |= 1; }
    else { GUARD(BOTH_FLO(a, b) && flo_enc(flo(a) * flo(b), &r)); })
OP2(div, GUARD(BOTH_FLO(a, b) && flo_enc(flo(a) / flo(b), &r)))
#define DIVOP(name, EXPR) OP2(name, GUARD(BOTH_FIX(a, b) && b != 1); \
    i64 x_ = (i64)a >> 2, d_ = (i64)b >> 2; GUARD(!(x_ == INT64_MIN && d_ == -1)); i64 q_ = EXPR; \
    GUARD(((q_ << 2) >> 2) == q_); r = ((u64)q_ << 2) | 1)
static inline i64 fmod_i(i64 a, i64 d) { i64 m = a % d; return (m != 0 && ((m ^ d) < 0)) ? m + d : m; }
DIVOP(quo, x_ / d_)
DIVOP(rem, x_ % d_)
DIVOP(mod, fmod_i(x_, d_))
OP2(logand, GUARD(BOTH_FIX(a, b)); r = a & b)
OP2(logior, GUARD(BOTH_FIX(a, b)); r = a | b)
OP2(logxor, GUARD(BOTH_FIX(a, b)); r = (a ^ b) | 1)
OP2(logsub, GUARD(BOTH_FIX(a, b)); r = (a & ~b) | 1)
OP2(rsh, GUARD(IS_FIX(a)); u64 k = b < 63 ? b : 63; r = (((u64)((i64)a >> k)) & ~3ull) | 1)
OP2(ursh, r = b < 64 ? a >> b : 0)
OP2(ulsh, r = b < 64 ? a << b : 0)
OP2(srsh, u64 k = b < 63 ? b : 63; r = (u64)((i64)a >> k))

// Immediates: I1 = imm (or a bound), I2 = a byte offset.
OP1(vector_ref_imm, GUARD(HAS_TYPE(a, T_VECTOR) && LEN(a) > (u64)SM(I1)); r = *(u64 *)(a + SM(I2)))
OP1(struct_ref_imm, GUARD(HAS_TYPE(a, T_STRUCT) && LEN(a) > (u64)SM(I1)); r = *(u64 *)(a + SM(I2)))
OP1(pair_ref, r = *(u64 *)(a + SM(I2)))
OP1(uaddi, r = a + BIG(KI))
OP1(umuli, r = a * BIG(KI))
OP1(urshi, r = a >> SM(I1))
OP1(ulshi, r = a << SM(I1))
OP1(srshi, r = (u64)((i64)a >> SM(I1)))
OP1(rshi, GUARD(IS_FIX(a)); r = (((u64)((i64)a >> SM(I1))) & ~3ull) | 1)

// Stores: done inline only when no barrier is needed (K: the flag's
// address); otherwise the generic path, which runs it.
#define NOBARRIER() (*(volatile unsigned char *)BIG(K) == 0)
// Release order, as `object::set`: another thread that reads the pointer
// sees the object behind it filled in.
#define PUBLISH(at, x) __atomic_store_n((u64 *)(at), x, __ATOMIC_RELEASE)
#define SET(name, ...) PN u32 S_##name(ARGS) { u64 a = RD(A), b = RD(B); GUARD(NOBARRIER()); __VA_ARGS__; NEXT(); SLOWPATH; }
SET(set_car, GUARD(IS_PAIR(a)); PUBLISH(a - 3, b))
SET(set_cdr, GUARD(IS_PAIR(a)); PUBLISH(a + 5, b))
SET(var_set, GUARD(HAS_TYPE(a, T_VARIABLE)); PUBLISH(a + 8, b))
SET(vector_set, u64 c = SLOT(C); GUARD(HAS_TYPE_MUT(a, T_VECTOR) && IS_FIX(b)); u64 i = (u64)((i64)b >> 2); GUARD(i < LEN(a)); PUBLISH(a + 8 + 8 * i, c))
SET(struct_set, u64 c = SLOT(C); GUARD(HAS_TYPE(a, T_STRUCT) && IS_FIX(b)); u64 i = (u64)((i64)b >> 2); GUARD(i < (u64)LEN(a) - 1); PUBLISH(a + 16 + 8 * i, c))
SET(vector_set_imm, GUARD(HAS_TYPE_MUT(a, T_VECTOR) && LEN(a) > (u64)SM(I1)); PUBLISH(a + SM(I2), b))
SET(struct_set_imm, GUARD(HAS_TYPE(a, T_STRUCT) && LEN(a) > (u64)SM(I1)); PUBLISH(a + SM(I2), b))
SET(pair_set, PUBLISH(a + SM(I2), b))
// Stores of plain bytes need no barrier.
#define SETRAW(name, ...) PN u32 S_##name(ARGS) { u64 a = RD(A), b = RD(B); __VA_ARGS__; NEXT(); SLOWPATH; }
#define BVSET(name, T) typedef T name##_t __attribute__((aligned(1), may_alias)); \
    SETRAW(name, GUARD(HAS_TYPE_MUT(a, SM(I1))); BV_AT(p, T); *(name##_t *)p = (T)SLOT(C))
BVSET(bv_set8, uint8_t)
BVSET(bv_set16, uint16_t)
BVSET(bv_set32, uint32_t)
BVSET(bv_set64, uint64_t)
// An ASCII character into an ASCII string: the width stays.
SETRAW(string_set, GUARD(IS_HEAP(a) && (*(u32 *)a & (0x1ffff | F_SHARED)) == T_STRING); ASCII_AT(p, i);
    u64 c = SLOT(C); GUARD((c & 7) == 4 && c < (0x80 << 3)); *(uint8_t *)p = (uint8_t)(c >> 3))
// A closure's free variable: the closure stops being deep unless the
// value is (a deep object that is no closure with free variables).
#define F_DEEP (1ull << 19)

SET(free_set,
    int clear = 0;
    if (IS_PAIR(b)) clear = 1;
    else if (IS_HEAP(b)) {
        u64 hy = *(u64 *)b;
        clear = !((hy & F_DEEP) && ((hy & 0xffff) != T_CLOSURE_ || (hy >> 32) == 1));
    }
    if (clear) *(u64 *)a &= ~F_DEEP;
    PUBLISH(a + SM(I2), b))

// A variable box (K2: its header) holding A.
PN u32 S_box_new(ARGS) {
    ALLOC_THEN(p, 3, { p[0] = BIG(K2); p[1] = RD(A); p[2] = FALSE_V; WR(D, (u64)p); NEXT(); });
}
