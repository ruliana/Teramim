//! Register bytecode. Operands are frame-slot indices relative to the
//! frame pointer (`S`) or code offsets (`u32`).
//!
//! Calling convention: a function's frame has `nslots` slots. Slot 0 holds
//! the procedure itself, slots 1..=n its arguments. For an outgoing call the
//! caller writes the procedure and arguments at slots `f`, `f+1`, ... where
//! `f == nslots`; that becomes the callee's frame. Return values are left at
//! the start of the callee frame, so the caller finds them at slot `f`.

use crate::value::Value;

pub type S = u32;
pub const NO_ALT: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
pub enum B1 {
    Null,
    Pair,
    False,
    Nil,
    HeapObject,
    Fixnum,
    Flonum,
    HeapNumber,
    Number,
    Integer,
    Vector,
    String,
    Symbol,
    Keyword,
    Char,
    Procedure,
    Variable,
    Undefined,
    Zero,
    Bignum,
    Never,
}

#[derive(Debug, Clone, Copy)]
pub enum B2 {
    Eq,
    Eqv,
    Equal,
    Lt,
    Le,
    NumEq,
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
#[derive(Debug, Clone, Copy)]
pub enum BImm {
    U64Lt,    // a < imm
    ImmU64Lt, // imm < a
    U64Eq,
    S64Lt,
    ImmS64Lt,
    S64Eq,
}

/// One-input operations producing a value.
#[derive(Debug, Clone, Copy)]
pub enum O1 {
    Car,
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
    FFloor,
    FCeiling,
    S64ToF64,
    Lognot,
    Identity,
    AllocVector, // raw length -> vector of UNSPECIFIED
    Define,      // symbol -> variable (created if needed)
    Lookup,      // symbol -> variable (created if needed)
    LookupBound, // symbol -> variable, must be bound
}

#[derive(Debug, Clone, Copy)]
pub enum O2 {
    Cons,
    Add,
    Sub,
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
    Eq,
}

/// Two-input operations with no result.
#[derive(Debug, Clone, Copy)]
pub enum O2Set {
    SetCar,
    SetCdr,
    VarSet,
}

#[derive(Debug, Clone, Copy)]
pub enum O3Set {
    VectorSet,
    StringSet,
}

/// Value op with an immediate integer parameter.
#[derive(Debug, Clone, Copy)]
pub enum OI {
    AddImm,
    SubImm,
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
    MakeVectorImm, // imm = length, a = fill
    FreeRef,       // closure free variable imm
    PairRef,       // imm 0 = car, 1 = cdr (well-known closure env)
}

#[derive(Debug, Clone, Copy)]
pub enum OISet {
    VectorSetImm, // a[imm] = b
    FreeSet,
    PairSet,
}

#[derive(Debug, Clone)]
pub enum I {
    Mov(S, S),
    Const(S, Value),
    Raw(S, u64),
    Jmp(u32),
    Br1 {
        op: B1,
        a: S,
        t: u32,
    },
    Br2 {
        op: B2,
        a: S,
        b: S,
        t: u32,
    },
    BrConst {
        a: S,
        c: Value,
        t: u32,
    },
    BrImm {
        op: BImm,
        a: S,
        imm: i64,
        t: u32,
    },
    Switch {
        a: S,
        ts: Box<[u32]>,
        default: u32,
    },

    Arity {
        req: u32,
        opt: u32,
        rest: bool,
        alt: u32,
    },
    Call {
        f: S,
        nargs: u32,
    },
    CallK {
        f: S,
        func: u32,
        nargs: u32,
    },
    TailCall {
        f: S,
        nargs: u32,
    },
    TailCallK {
        f: S,
        func: u32,
        nargs: u32,
    },
    Recv1 {
        f: S,
        d: S,
    },
    Recv {
        f: S,
        ds: Box<[S]>,
        rest: Option<S>,
    },
    Ret1(S),
    Ret(Box<[S]>),

    // Hot arithmetic with fixnum fast paths.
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
    BrLt {
        a: S,
        b: S,
        t: u32,
    },
    BrNumEq {
        a: S,
        b: S,
        t: u32,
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
        imm: i64,
        b: S,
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
    /// Resolve a top-level variable by name at run time; `bound` checks it.
    Throw {
        op: Value,
        param: Value,
        args: Box<[S]>,
    },
    Unreachable,
}

pub struct Func {
    pub name: Value,
    pub code: Vec<I>,
    /// Slots used by the function body; outgoing calls start here.
    pub nslots: u32,
    /// Slots needed including the largest outgoing call.
    pub frame_len: u32,
}
