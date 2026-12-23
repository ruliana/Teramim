//! Register bytecode (J4: fixed width, explicit operand types).
//!
//! Every instruction is 16 bytes. Operands are frame slots (`S`, relative
//! to the frame pointer), code offsets (`u32`), immediates (`i64`), or
//! indices into the function's side tables (`u32`).
//!
//! Frame layout (section 3, J5). A frame at `fp` has `nslots` slots:
//! slot 0 holds the procedure, slots 1..=n its arguments, then locals.
//! The two words below `fp` are the frame header, written by the caller:
//!
//! ```text
//!   fp-2   fp - caller_fp (0 = return to the host)
//!   fp-1   return address: caller function id << 32 | return pc | flags
//! ```
//!
//! An outgoing call writes the header at `nslots`, `nslots+1` and the
//! procedure and arguments at `f = nslots + 2` onward; that is the callee's
//! frame. Return values are left at the start of the callee frame, so the
//! caller finds them at slot `f`. Every frame stores a bytecode return
//! point, so either tier can resume any frame (J5).

use crate::object::Value;

pub type S = u16;
pub const NO_ALT: u32 = u32::MAX;
pub const NO_REST: S = S::MAX;
/// `Recv` rest marker: extra values are allowed and dropped (Guile's
/// single-value receive binds a rest list that nothing reads).
pub const DROP_REST: S = S::MAX - 1;

/// Return-address flag: the frame raised an exception at this pc and can
/// never be resumed; the GC scans it with the pc's label map.
pub const RA_RAISE: u64 = 1 << 30;
/// With RA_RAISE: the frame stopped at an arithmetic or comparison
/// instruction whose operands a primitive generic (GOOPS) took over; the
/// generic's value completes the instruction (`goops::op_generic`).
/// Without RA_RAISE: the frame was interrupted at a safepoint poll to
/// run asyncs and takes the poll again when they return.
pub const RA_GENERIC: u64 = 1 << 29;
/// With RA_GENERIC: the frame was stopped to run VM hooks (the debug
/// engine); the callee returns the trace level to put back.
pub const RA_HOOKED: u64 = 1 << 28;
pub const RA_PC_MASK: u64 = (1 << 28) - 1;

#[inline(always)]
pub fn ra(func: u32, pc: u32) -> u64 {
    ((func as u64) << 32) | pc as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum B1 {
    Null,
    Pair,
    Nil,
    HeapObject,
    Fixnum,
    Flonum,
    HeapNumber,
    Bignum,
    Fracnum,
    Compnum,
    Number,
    Integer,
    ExactInteger,
    Vector,
    String,
    Symbol,
    Keyword,
    Char,
    Procedure,
    Variable,
    Undefined,
    Zero,
    Struct,
    Bytevector,
    Fluid,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum B2 {
    Eqv,
    Le,
    U64Lt,
    U64Eq,
    S64Lt,
    S64Eq,
    F64Lt,
    F64Le,
    F64Eq,
    Logtest,
}

/// Compare a raw unboxed slot with an immediate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BImm {
    U64Lt,
    ImmU64Lt,
    U64Eq,
    S64Lt,
    ImmS64Lt,
    S64Eq,
}

/// `a OP imm` for `BrCmpI`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CmpI {
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
}

/// One-input operations producing a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum O1 {
    Car,
    /// Raw words: symbol hash, bytevector length and data address.
    SymbolHash,
    BvLength,
    BvPointer,
    Cdr,
    VectorLength,
    StringLength,
    BoxNew,
    VarRefChecked,
    VarRef,
    Sqrt,
    Abs,
    Inexact,
    ScmToF64,
    F64ToScm,
    ScmToU64,
    ScmToU64Truncate,
    ScmToS64,
    U64ToScm,
    S64ToScm,
    UntagFixnum,
    TagFixnum,
    UntagChar,
    TagChar,
    CharToInteger,
    IntegerToChar,
    FSqrt,
    FAbs,
    FNeg,
    FFloor,
    FCeiling,
    S64ToF64,
    U64ToF64,
    Lognot,
    Identity,
    AllocVector,
    FluidRef,
    StructVtable,
    FSin,
    FCos,
    FTan,
    FAsin,
    FAcos,
    FAtan,
    /// GOOPS class of a value, or #f when Scheme must make it.
    ClassOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum O2 {
    Cons,
    /// (bv, raw byte index) -> raw word; native endianness.
    BvU8Ref,
    BvS8Ref,
    BvU16Ref,
    BvS16Ref,
    BvU32Ref,
    BvS32Ref,
    BvU64Ref,
    BvS64Ref,
    BvF32Ref,
    BvF64Ref,
    Mul,
    Div,
    Quo,
    Rem,
    Mod,
    VectorRef,
    StringRef,
    MakeVector,
    FAdd,
    FSub,
    FMul,
    FDiv,
    UAdd,
    USub,
    UMul,
    SAdd,
    SSub,
    SMul,
    ULogand,
    ULogior,
    ULogxor,
    ULogsub,
    URsh,
    ULsh,
    SRsh,
    Logand,
    Logior,
    Logxor,
    Logsub,
    Lsh,
    Rsh,
    StructRef,
    FAtan2,
}

/// Two-input operations with no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum O2Set {
    SetCar,
    SetCdr,
    VarSet,
    FluidSet,
    /// Fill a per-site cache cell (not a program-visible effect).
    CacheSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum O3Set {
    VectorSet,
    /// (bv, raw byte index, raw value).
    BvU8Set,
    BvS8Set,
    BvU16Set,
    BvS16Set,
    BvU32Set,
    BvS32Set,
    BvU64Set,
    BvS64Set,
    BvF32Set,
    BvF64Set,
    StringSet,
    StructSet,
}

/// Value op with an immediate integer parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OI {
    MulImm,
    VectorRefImm,
    UAddImm,
    USubImm,
    UMulImm,
    SAddImm,
    SSubImm,
    SMulImm,
    URshImm,
    ULshImm,
    SRshImm,
    LshImm,
    RshImm,
    MakeVectorImm,
    FreeRef,
    PairRef,
    StructRefImm,
    AllocStruct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OISet {
    VectorSetImm,
    FreeSet,
    PairSet,
    StructSetImm,
}

#[derive(Debug, Clone, Copy)]
pub enum I {
    Mov(S, S),
    Const(S, Value),
    Raw(S, u64),
    /// A function id as a raw word (`Exp::Code`): like `Raw`, but marked
    /// so the compiled-code cache can relocate it.
    Code(S, u32),
    Jmp(u32),
    /// Loop back-edge: safepoint poll, tier-up counter, then jump.
    Loop(u32),
    /// Function or clause entry after argument processing: safepoint poll
    /// and tier-up counter.
    Enter,
    /// The whole code of a function loaded from the code cache and not
    /// yet needed: read it (`code::full`) and start again.
    Decode,
    // Conditional branches jump to `t` when the test differs from `neg`
    // (so the compiler can lay out either successor as the fall-through).
    Br1 {
        op: B1,
        neg: bool,
        a: S,
        t: u32,
    },
    /// Branch if the slot is #f (Guile's `false?`).
    BrFalse {
        neg: bool,
        a: S,
        t: u32,
    },
    Br2 {
        op: B2,
        neg: bool,
        a: S,
        b: S,
        t: u32,
    },
    BrEq {
        neg: bool,
        a: S,
        b: S,
        t: u32,
    },
    BrLt {
        neg: bool,
        a: S,
        b: S,
        t: u32,
    },
    BrNumEq {
        neg: bool,
        a: S,
        b: S,
        t: u32,
    },
    BrConst {
        neg: bool,
        a: S,
        t: u32,
        c: Value,
    },
    /// Branch if the slot holds a closure whose code is function `code`:
    /// the guard of a call the speculative tier inlined (`jit::spec`).
    /// Only tier-2 code has it, and tier-2 code is never cached.
    BrCode {
        neg: bool,
        a: S,
        t: u32,
        code: u32,
    },
    BrImm {
        op: BImm,
        neg: bool,
        a: S,
        t: u32,
        imm: i32,
    },
    /// Generic numeric compare of a slot with a fixnum immediate, with an
    /// inline fixnum case.
    BrCmpI {
        op: CmpI,
        neg: bool,
        a: S,
        t: u32,
        imm: i32,
    },
    /// Jump table: index into `Func::tables`; last entry is the default.
    Switch {
        a: S,
        table: u32,
    },

    Arity {
        req: u16,
        opt: u16,
        rest: bool,
        alt: u32,
    },
    /// Arity check and argument binding for a clause with keyword
    /// parameters: `Func::kwargs[kw]` describes the keywords.
    ArityKw {
        req: u16,
        opt: u16,
        rest: bool,
        alt: u32,
        kw: u32,
    },
    Call {
        f: S,
        nargs: u16,
    },
    CallK {
        f: S,
        nargs: u16,
        func: u32,
    },
    TailCall {
        f: S,
        nargs: u16,
    },
    TailCallK {
        f: S,
        nargs: u16,
        func: u32,
    },
    Recv1 {
        f: S,
        d: S,
    },
    /// Receive into the slots of `Func::lists[list]`, rest list into `rest`.
    Recv {
        f: S,
        rest: S,
        list: u32,
    },
    Ret1(S),
    Ret {
        list: u32,
    },

    Add {
        d: S,
        a: S,
        b: S,
    },
    Sub {
        d: S,
        a: S,
        b: S,
    },
    AddImm {
        d: S,
        a: S,
        imm: i64,
    },
    SubImm {
        d: S,
        a: S,
        imm: i64,
    },

    Op1 {
        op: O1,
        d: S,
        a: S,
    },
    Op2 {
        op: O2,
        d: S,
        a: S,
        b: S,
    },
    OpI {
        op: OI,
        d: S,
        a: S,
        imm: i64,
    },
    Set2 {
        op: O2Set,
        a: S,
        b: S,
    },
    Set3 {
        op: O3Set,
        a: S,
        b: S,
        c: S,
    },
    SetI {
        op: OISet,
        a: S,
        b: S,
        imm: i64,
    },

    MakeClosure {
        d: S,
        nfree: u32,
    },
    SetCode {
        c: S,
        code: S,
    },
    MakePairEnv {
        d: S,
    },
    /// Call registered primitive `id` with the `nargs` arguments at
    /// `f+1..`; result to `d`.
    PrimCall {
        d: S,
        id: u16,
        f: S,
        nargs: u16,
    },
    /// The short form of primitive `id` (`jit::prim_fast`) on argument
    /// `a` (and `b`, with two), result to `d`; when it has none for them,
    /// jump to `t`. Only tier-2 code has it (`jit::spec`).
    PrimFast {
        d: S,
        id: u16,
        a: S,
        b: S,
        two: bool,
        t: u32,
    },
    /// A guard of tier-2 code failed: count it; enough of them and the
    /// function is compiled again from a fresh frame (`jit::spec`). Only
    /// tier-2 code has it.
    BailCount,
    /// Raise from a `throw` term: `Func::throws[idx]` holds key/param, the
    /// arguments are `Func::lists[list]`.
    Throw {
        idx: u32,
        list: u32,
    },

    // Dynamic stack (R2, R3).
    /// Push a prompt with tag in `tag`; aborts resume at `handler`.
    Prompt {
        tag: S,
        escape: bool,
        handler: u32,
    },
    /// Pop the top dynamic-stack entry (prompt or wind).
    Unwind,
    Wind {
        a: S,
        b: S,
    },
    PushFluid {
        a: S,
        b: S,
    },
    /// Make `a`, a dynamic state, the current one (popped as a fluid is).
    PushState {
        a: S,
    },
    PopFluid,
    Unreachable,
}

#[cfg(test)]
mod tests {
    #[test]
    fn instruction_is_16_bytes() {
        assert_eq!(std::mem::size_of::<super::I>(), 16);
    }
}
