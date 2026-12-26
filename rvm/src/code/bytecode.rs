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

use crate::code::Func;
use crate::object::Value;

pub type S = u16;
pub const NO_ALT: u32 = u32::MAX;
pub const NO_REST: S = S::MAX;
/// `Recv` rest marker: extra values are allowed and dropped (Guile's
/// single-value receive binds a rest list that nothing reads).
pub const DROP_REST: S = S::MAX - 1;

/// What a frame waits for while the frame above it runs, and so how it
/// goes on when that returns. The word below the frame above, the return
/// address, says it: a function in the upper half and a pc in the lower.
/// `Call` is the one that code makes and follows by itself (`ra`): it has
/// no flag. A new way to stop a frame is a case here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waits {
    /// For a call: it goes on at `pc`, after the call.
    Call { func: u32, pc: u32 },
    /// For what interrupted it at the poll at `pc`, asyncs or (`hooked`, in
    /// the debug engine, at a label too) VM hooks: it takes the poll again.
    Poll { func: u32, pc: u32, hooked: bool },
    /// For the primitive generic (GOOPS) that took over the operands of the
    /// instruction at `pc`: the generic's value completes the instruction
    /// (`goops::op_generic`).
    Operation { func: u32, pc: u32 },
    /// For the handler of the error it raised at `pc`; it never goes on.
    /// `NO_PC`: no slot of it is live, for a tail call or the arguments of
    /// its own call have taken their place.
    Raise { func: u32, pc: u32 },
    /// A primitive on its `nargs` arguments: for the handler of the error it
    /// raised or, not `raised`, for Scheme code that C code calls.
    Primitive { nargs: usize, raised: bool },
    /// It has returned, and is its `nret` values: for a return hook.
    Return { nret: usize },
}

/// The pc of a frame none of whose slots are live.
pub const NO_PC: u32 = (1 << 28) - 1;
const RAISED: u64 = 1 << 30;
const STOPPED: u64 = 1 << 29;
const HOOKED: u64 = 1 << 28;
/// In place of the function, for frames of none.
const PRIMITIVE: u32 = u32::MAX - 1;
const RETURNED: u32 = u32::MAX - 2;

#[inline(always)]
pub fn ra(func: u32, pc: u32) -> u64 {
    ((func as u64) << 32) | pc as u64
}

impl Waits {
    pub fn word(self) -> u64 {
        match self {
            Waits::Call { func, pc } => ra(func, pc),
            Waits::Poll { func, pc, hooked } => ra(func, pc) | STOPPED | if hooked { HOOKED } else { 0 },
            Waits::Operation { func, pc } => ra(func, pc) | STOPPED | RAISED,
            Waits::Raise { func, pc } => ra(func, pc) | RAISED,
            Waits::Primitive { nargs, raised } => ra(PRIMITIVE, nargs as u32) | if raised { RAISED } else { 0 },
            Waits::Return { nret } => ra(RETURNED, nret as u32),
        }
    }
    #[inline(always)]
    pub fn of(ra: u64) -> Waits {
        let (func, pc) = ((ra >> 32) as u32, ra as u32 & NO_PC);
        if ra & (RAISED | STOPPED) == 0 && func < RETURNED {
            return Waits::Call { func, pc };
        }
        match (func, ra & RAISED != 0, ra & STOPPED != 0) {
            (PRIMITIVE, raised, _) => Waits::Primitive { nargs: pc as usize, raised },
            (RETURNED, ..) => Waits::Return { nret: pc as usize },
            (_, true, true) => Waits::Operation { func, pc },
            (_, true, false) => Waits::Raise { func, pc },
            (_, false, _) => Waits::Poll { func, pc, hooked: ra & HOOKED != 0 },
        }
    }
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
    StructRefImm,
    AllocStruct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OISet {
    VectorSetImm,
    FreeSet,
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

// ------------------------------------------- what an instruction does
//
// The one description of each instruction for everything that reads code
// without running it (the backend, both parts of the JIT, the debugger). It
// has no catch-all: a new instruction does not compile until it is here.

/// What a slot holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rep {
    /// A Scheme value.
    Value,
    /// A machine word that is none: an integer, an address, code.
    Word,
    /// The bits of a double.
    Double,
    /// Any of them: it is moved, not looked at.
    Any,
}
use Rep::{Double, Word};

/// One operand of an instruction, to look at or to change.
pub enum Operand<'a> {
    Read(&'a mut S, Rep),
    Write(&'a mut S, Rep),
    /// It reads `n` slots in a row, from `skip` after this one on.
    Row { f: &'a mut S, skip: u16, n: u16 },
    /// It reads, or writes, the slots of `Func::lists[list]`.
    ReadList(u32),
    WriteList(u32),
    /// The values that a call left at `f`, as many as `Func::lists[list]` has.
    Returned { f: &'a mut S, list: u32 },
    /// The arguments: it reads slots `0..=n`.
    Arguments(u16),
    /// It binds the parameters `from..to`.
    Bind { from: u16, to: u16 },
    /// It binds the keywords of `Func::kwargs[kw]` and, with `rest`, its
    /// rest list.
    BindKeywords { kw: u32, rest: bool },
}

impl O1 {
    /// What it takes and what it makes.
    pub fn reps(self) -> (Rep, Rep) {
        const VALUE: Rep = Rep::Value;
        match self {
            O1::Identity => (Rep::Any, Rep::Any),
            O1::SymbolHash | O1::BvLength | O1::BvPointer | O1::ScmToU64 | O1::ScmToU64Truncate | O1::ScmToS64 | O1::UntagFixnum
            | O1::UntagChar => (VALUE, Word),
            O1::ScmToF64 => (VALUE, Double),
            O1::F64ToScm => (Double, VALUE),
            O1::U64ToScm | O1::S64ToScm | O1::TagFixnum | O1::TagChar | O1::AllocVector => (Word, VALUE),
            O1::S64ToF64 | O1::U64ToF64 => (Word, Double),
            O1::FSqrt | O1::FAbs | O1::FNeg | O1::FFloor | O1::FCeiling | O1::FSin | O1::FCos | O1::FTan | O1::FAsin | O1::FAcos
            | O1::FAtan => (Double, Double),
            O1::Car | O1::Cdr | O1::VectorLength | O1::StringLength | O1::BoxNew | O1::VarRefChecked | O1::VarRef | O1::Sqrt
            | O1::Abs | O1::Inexact | O1::CharToInteger | O1::IntegerToChar | O1::Lognot | O1::FluidRef | O1::StructVtable
            | O1::ClassOf => (VALUE, VALUE),
        }
    }
    /// The primitive generic that takes over what it rejects.
    pub fn generic(self) -> Option<&'static str> {
        match self {
            O1::Sqrt => Some("sqrt"),
            O1::Abs => Some("abs"),
            O1::Inexact => Some("exact->inexact"),
            _ => None,
        }
    }
}

impl O2 {
    /// What it takes and what it makes.
    pub fn reps(self) -> ([Rep; 2], Rep) {
        const VALUE: Rep = Rep::Value;
        match self {
            O2::BvU8Ref | O2::BvS8Ref | O2::BvU16Ref | O2::BvS16Ref | O2::BvU32Ref | O2::BvS32Ref | O2::BvU64Ref
            | O2::BvS64Ref => ([VALUE, Word], Word),
            O2::BvF32Ref | O2::BvF64Ref => ([VALUE, Word], Double),
            O2::FAdd | O2::FSub | O2::FMul | O2::FDiv | O2::FAtan2 => ([Double; 2], Double),
            O2::UAdd | O2::USub | O2::UMul | O2::SAdd | O2::SSub | O2::SMul | O2::ULogand | O2::ULogior | O2::ULogxor
            | O2::ULogsub | O2::URsh | O2::ULsh | O2::SRsh => ([Word; 2], Word),
            O2::Lsh | O2::Rsh => ([VALUE, Word], VALUE),
            O2::Cons | O2::Mul | O2::Div | O2::Quo | O2::Rem | O2::Mod | O2::VectorRef | O2::StringRef | O2::MakeVector
            | O2::Logand | O2::Logior | O2::Logxor | O2::Logsub | O2::StructRef => ([VALUE; 2], VALUE),
        }
    }
    /// The primitive generic that takes over what it rejects.
    pub fn generic(self) -> Option<&'static str> {
        match self {
            O2::Mul => Some("*"),
            O2::Div => Some("/"),
            O2::Quo => Some("quotient"),
            O2::Rem => Some("remainder"),
            O2::Mod => Some("modulo"),
            _ => None,
        }
    }
}

impl OI {
    /// What it takes and what it makes.
    pub fn reps(self) -> (Rep, Rep) {
        match self {
            OI::UAddImm | OI::USubImm | OI::UMulImm | OI::SAddImm | OI::SSubImm | OI::SMulImm | OI::URshImm | OI::ULshImm
            | OI::SRshImm => (Word, Word),
            OI::MulImm | OI::VectorRefImm | OI::LshImm | OI::RshImm | OI::MakeVectorImm | OI::FreeRef
            | OI::StructRefImm | OI::AllocStruct => (Rep::Value, Rep::Value),
        }
    }
    /// The primitive generic that takes over what it rejects.
    pub fn generic(self) -> Option<&'static str> {
        if self == OI::MulImm { Some("*") } else { None }
    }
}

impl O3Set {
    /// What it takes for the index and the element (first comes the object).
    pub fn reps(self) -> [Rep; 2] {
        match self {
            O3Set::VectorSet | O3Set::StringSet | O3Set::StructSet => [Rep::Value; 2],
            O3Set::BvF32Set | O3Set::BvF64Set => [Word, Double],
            O3Set::BvU8Set | O3Set::BvS8Set | O3Set::BvU16Set | O3Set::BvS16Set | O3Set::BvU32Set | O3Set::BvS32Set
            | O3Set::BvU64Set | O3Set::BvS64Set => [Word; 2],
        }
    }
}

impl B2 {
    /// What it compares.
    pub fn rep(self) -> Rep {
        match self {
            B2::Eqv | B2::Le | B2::Logtest => Rep::Value,
            B2::U64Lt | B2::U64Eq | B2::S64Lt | B2::S64Eq => Word,
            B2::F64Lt | B2::F64Le | B2::F64Eq => Double,
        }
    }
}

impl I {
    /// Visit the operands: what it reads, then what it writes. (A call
    /// also writes the frame of its callee.)
    #[inline(always)]
    pub fn operands_mut(&mut self, f: &mut dyn FnMut(Operand)) {
        use Operand::*;
        const VALUE: Rep = Rep::Value;
        match self {
            I::Mov(d, a) => {
                f(Read(a, Rep::Any));
                f(Write(d, Rep::Any));
            }
            I::Const(d, _) => f(Write(d, VALUE)),
            // (A word or a double.)
            I::Raw(d, _) => f(Write(d, Rep::Any)),
            I::Code(d, _) => f(Write(d, Word)),
            I::Br1 { a, .. } | I::BrFalse { a, .. } | I::BrConst { a, .. } | I::BrCode { a, .. } | I::BrCmpI { a, .. } => f(Read(a, VALUE)),
            I::BrImm { a, .. } | I::Switch { a, .. } => f(Read(a, Word)),
            I::Br2 { op, a, b, .. } => {
                f(Read(a, op.rep()));
                f(Read(b, op.rep()));
            }
            I::BrEq { a, b, .. } | I::BrLt { a, b, .. } | I::BrNumEq { a, b, .. } => {
                f(Read(a, VALUE));
                f(Read(b, VALUE));
            }
            I::Arity { req, opt, rest, .. } => {
                f(Arguments(*req + *opt + *rest as u16));
                f(Bind { from: *req + 1, to: *req + *opt + *rest as u16 + 1 });
            }
            I::ArityKw { req, opt, rest, kw, .. } => {
                f(Arguments(*req + *opt + *rest as u16));
                f(Bind { from: *req + 1, to: *req + *opt + 1 });
                f(BindKeywords { kw: *kw, rest: *rest });
            }
            I::Call { f: at, nargs } | I::CallK { f: at, nargs, .. } | I::TailCall { f: at, nargs } | I::TailCallK { f: at, nargs, .. } => {
                f(Row { f: at, skip: 0, n: *nargs + 1 })
            }
            I::Recv1 { f: at, d } => {
                f(Read(at, VALUE));
                f(Write(d, VALUE));
            }
            I::Recv { f: at, rest, list } => {
                f(Returned { f: at, list: *list });
                f(WriteList(*list));
                if *rest < DROP_REST {
                    f(Write(rest, VALUE));
                }
            }
            I::Ret1(a) => f(Read(a, VALUE)),
            I::Ret { list } | I::Throw { list, .. } => f(ReadList(*list)),
            I::Add { d, a, b } | I::Sub { d, a, b } => {
                f(Read(a, VALUE));
                f(Read(b, VALUE));
                f(Write(d, VALUE));
            }
            I::AddImm { d, a, .. } | I::SubImm { d, a, .. } => {
                f(Read(a, VALUE));
                f(Write(d, VALUE));
            }
            I::Op1 { op, d, a } => {
                f(Read(a, op.reps().0));
                f(Write(d, op.reps().1));
            }
            I::OpI { op, d, a, .. } => {
                f(Read(a, op.reps().0));
                f(Write(d, op.reps().1));
            }
            I::Op2 { op, d, a, b } => {
                let (of, to) = op.reps();
                f(Read(a, of[0]));
                f(Read(b, of[1]));
                f(Write(d, to));
            }
            I::Set2 { a, b, .. } | I::SetI { a, b, .. } | I::Wind { a, b } | I::PushFluid { a, b } => {
                f(Read(a, VALUE));
                f(Read(b, VALUE));
            }
            I::Set3 { op, a, b, c } => {
                f(Read(a, VALUE));
                f(Read(b, op.reps()[0]));
                f(Read(c, op.reps()[1]));
            }
            I::SetCode { c, code } => {
                f(Read(c, VALUE));
                f(Read(code, Word));
            }
            I::MakeClosure { d, .. } => f(Write(d, VALUE)),
            I::PrimCall { d, f: at, nargs, .. } => {
                f(Row { f: at, skip: 1, n: *nargs });
                f(Write(d, VALUE));
            }
            // (`b` is `a` when there is one argument.)
            I::PrimFast { d, a, b, .. } => {
                f(Read(a, VALUE));
                f(Read(b, VALUE));
                f(Write(d, VALUE));
            }
            I::Prompt { tag: a, .. } | I::PushState { a } => f(Read(a, VALUE)),
            I::Jmp(_) | I::Loop(_) | I::Enter | I::Decode | I::BailCount | I::Unwind | I::PopFluid | I::Unreachable => {}
        }
    }

    /// The slots it reads.
    pub fn reads(&self, f: &Func, r: &mut dyn FnMut(S)) {
        let mut i = *self;
        i.operands_mut(&mut |o| match o {
            Operand::Read(s, _) => r(*s),
            Operand::Row { f, skip, n } => (*f + skip..*f + skip + n).for_each(&mut *r),
            Operand::ReadList(list) => f.lists[list as usize].iter().for_each(|&s| r(s)),
            Operand::Returned { f: at, list } => (*at..*at + f.lists[list as usize].len() as S).for_each(&mut *r),
            Operand::Arguments(n) => (0..=n).for_each(&mut *r),
            Operand::Write(..) | Operand::WriteList(_) | Operand::Bind { .. } | Operand::BindKeywords { .. } => {}
        });
    }

    /// The slots it writes (a call's frame aside).
    pub fn writes(&self, f: &Func, w: &mut dyn FnMut(S)) {
        let mut i = *self;
        i.operands_mut(&mut |o| match o {
            Operand::Write(s, _) => w(*s),
            Operand::WriteList(list) => f.lists[list as usize].iter().for_each(|&s| w(s)),
            Operand::Bind { from, to } => (from..to).for_each(&mut *w),
            Operand::BindKeywords { kw, rest } => {
                let k = &f.kwargs[kw as usize];
                k.keys.iter().for_each(|&(_, s)| w(s));
                if rest {
                    w(k.rest_slot);
                }
            }
            Operand::Read(..) | Operand::Row { .. } | Operand::ReadList(_) | Operand::Returned { .. } | Operand::Arguments(_) => {}
        });
    }

    /// It, with each slot `s` renamed to `to(s)`. None when it finds slots
    /// other than by naming them, and they would not be where it looks.
    pub fn renamed(mut self, to: &dyn Fn(S) -> S) -> Option<I> {
        let mut ok = true;
        self.operands_mut(&mut |o| match o {
            Operand::Read(s, _) | Operand::Write(s, _) => *s = to(*s),
            Operand::Row { f, skip, n } => {
                ok &= (skip..skip + n).all(|i| to(*f + i) == to(*f) + i);
                *f = to(*f);
            }
            _ => ok = false,
        });
        ok.then_some(self)
    }

    /// Where it can jump. A `Switch` has a table instead; the handler of a
    /// `Prompt` is where an abort returns to, as a call returns.
    pub fn target_mut(&mut self) -> Option<&mut u32> {
        match self {
            I::Jmp(t)
            | I::Loop(t)
            | I::Br1 { t, .. }
            | I::BrFalse { t, .. }
            | I::Br2 { t, .. }
            | I::BrEq { t, .. }
            | I::BrLt { t, .. }
            | I::BrNumEq { t, .. }
            | I::BrConst { t, .. }
            | I::BrCode { t, .. }
            | I::BrImm { t, .. }
            | I::BrCmpI { t, .. }
            | I::PrimFast { t, .. } => Some(t),
            I::Arity { alt, .. } | I::ArityKw { alt, .. } => (*alt != NO_ALT).then_some(alt),
            I::Mov(..)
            | I::Const(..)
            | I::Raw(..)
            | I::Code(..)
            | I::Enter
            | I::Decode
            | I::Switch { .. }
            | I::Call { .. }
            | I::CallK { .. }
            | I::TailCall { .. }
            | I::TailCallK { .. }
            | I::Recv1 { .. }
            | I::Recv { .. }
            | I::Ret1(_)
            | I::Ret { .. }
            | I::Add { .. }
            | I::Sub { .. }
            | I::AddImm { .. }
            | I::SubImm { .. }
            | I::Op1 { .. }
            | I::Op2 { .. }
            | I::OpI { .. }
            | I::Set2 { .. }
            | I::Set3 { .. }
            | I::SetI { .. }
            | I::MakeClosure { .. }
            | I::SetCode { .. }
            | I::PrimCall { .. }
            | I::BailCount
            | I::Throw { .. }
            | I::Unwind
            | I::Wind { .. }
            | I::PushFluid { .. }
            | I::PushState { .. }
            | I::PopFluid
            | I::Prompt { .. }
            | I::Unreachable => None,
        }
    }

    pub fn target(&self) -> Option<usize> {
        let mut i = *self;
        i.target_mut().map(|t| *t as usize)
    }

    /// Whether nothing follows it by falling through.
    pub fn ends(&self) -> bool {
        matches!(self, I::Jmp(_) | I::Loop(_) | I::Ret1(_) | I::Ret { .. } | I::TailCall { .. } | I::TailCallK { .. } | I::Throw { .. } | I::Unreachable | I::Switch { .. })
    }

    /// Whether it only computes: a value for a slot, or a store.
    pub fn computes(&self) -> bool {
        matches!(self, I::SetCode { .. } | I::Set2 { .. } | I::Set3 { .. } | I::SetI { .. } | I::PrimCall { .. } | I::MakeClosure { .. })
            || self.evaluates()
    }

    /// Whether it only makes a value out of what its operands hold.
    pub fn evaluates(&self) -> bool {
        matches!(self, I::Mov(..) | I::Const(..) | I::Raw(..) | I::Code(..) | I::Op1 { .. } | I::Op2 { .. } | I::OpI { .. } | I::Add { .. } | I::Sub { .. } | I::AddImm { .. } | I::SubImm { .. })
    }

    /// Whether it makes a new object in its result slot.
    pub fn allocates(&self) -> bool {
        matches!(
            self,
            I::Op2 { op: O2::Cons | O2::MakeVector, .. }
                | I::Op1 { op: O1::BoxNew | O1::AllocVector, .. }
                | I::OpI { op: OI::MakeVectorImm | OI::AllocStruct, .. }
                | I::MakeClosure { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn instruction_is_16_bytes() {
        assert_eq!(std::mem::size_of::<super::I>(), 16);
    }
}
