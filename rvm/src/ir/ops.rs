//! The operations: what the compiler knows about each primcall that is not
//! a call of a primitive.
//!
//! One row says which instruction an operation is, whether it stores or
//! touches the control state, and which primitive generic takes over what
//! it rejects. What its operands and its result hold (a value, a machine
//! word or a double) follows from the instruction. The backend, liveness,
//! `effects` and `captures` read the rows here; a primcall without one is a
//! primitive of the registry, and what there is to know is there.

use crate::code::bytecode::{B1, B2, BImm, O1, O2, O2Set, O3Set, OI, OISet, Rep};
use crate::ir::sexp::Sexp;
use rustc_hash::FxHashMap;
use crate::sync::LazyLock;

/// The instruction of an operation.
#[derive(Clone, Copy)]
pub enum Code {
    Op1(O1),
    Op2(O2),
    /// The parameter is an immediate (see `index`).
    OpI(OI),
    /// The parameter is the second operand.
    Param(O2),
    Set2(O2Set),
    Set3(O3Set),
    SetI(OISet),
    /// On an element of a bytevector. The second argument, the address of
    /// the bytes, is not used, so a collector that moves the bytevector
    /// between the two loads cannot break it.
    Element(O2),
    SetElement(O3Set),
    /// Several, or one with operands of its own (`emit_primcall`); it makes
    /// this.
    Own(Rep),
}
use Code::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Allocation, reads, arithmetic, and what sets up a new object. (Also
    /// `wind`, `push-fluid` and what ends their extent: once the call is
    /// over they have changed nothing, for compiled code pairs them. The
    /// unwinders that a jump runs are also called where nothing jumps, by
    /// `dynamic-wind`.)
    None,
    /// It writes to its first argument.
    Store,
    /// It changes the dynamic state.
    Control,
}

#[derive(Clone, Copy)]
pub struct Op {
    pub code: Code,
    pub effect: Effect,
    /// The primitive generic that takes over what it rejects: GOOPS methods
    /// can extend that, and then the operation may run user code.
    pub generic: Option<&'static str>,
}

fn op(code: Code) -> Op {
    let generic = match code {
        Op1(o) => o.generic(),
        Op2(o) | Param(o) => o.generic(),
        OpI(o) => o.generic(),
        _ => None,
    };
    let effect = if matches!(code, Set2(_) | Set3(_) | SetI(_) | SetElement(_)) { Effect::Store } else { Effect::None };
    Op { code, effect, generic }
}
/// It stores, but in an object that it sets up, or in a cache.
fn init(code: Code) -> Op {
    Op { effect: Effect::None, ..op(code) }
}
fn control(code: Code) -> Op {
    Op { effect: Effect::Control, ..op(code) }
}
/// Generic arithmetic that has instructions of its own.
fn arith(generic: &'static str) -> Op {
    Op { generic: Some(generic), ..op(Own(Rep::Value)) }
}

impl Op {
    /// What its result holds; `Any`: what its argument does.
    pub fn result(&self) -> Rep {
        match self.code {
            Op1(o) => o.reps().1,
            Op2(o) | Param(o) | Element(o) => o.reps().1,
            OpI(o) => o.reps().1,
            Own(r) => r,
            Set2(_) | Set3(_) | SetI(_) | SetElement(_) => Rep::Value,
        }
    }
    /// What argument `i` must hold; None: this does not say.
    pub fn argument(&self, i: usize) -> Option<Rep> {
        const VALUE: Rep = Rep::Value;
        match (self.code, i) {
            (Op1(o), 0) => Some(o.reps().0),
            (Op2(o), 0 | 1) => Some(o.reps().0[i]),
            (Param(o), 0) => Some(o.reps().0[0]),
            (OpI(o), 0) => Some(o.reps().0),
            (Set2(_) | SetI(_), 0 | 1) | (Set3(_) | Element(_) | SetElement(_), 0) => Some(VALUE),
            (Set3(o), 1 | 2) => Some(o.reps()[i - 1]),
            (Element(_) | SetElement(_), 1) => Some(Rep::Word),
            (Element(o), 2) => Some(o.reps().0[1]),
            (SetElement(o), 2 | 3) => Some(o.reps()[i - 2]),
            _ => None,
        }
    }
}

/// The immediate of an operation: `i`, or `(i . size)` for a slot of a
/// closure.
pub fn index(param: &Sexp) -> Option<i64> {
    match param.pair() {
        Some((i, _)) => i.int(),
        None => param.word().map(|w| w as i64),
    }
}

/// Whether `name` reads (`false`) or writes (`true`) a known place of its
/// first argument, and which.
pub fn place(name: &str, param: &Sexp) -> Option<(bool, u32)> {
    let index = || index(param).map(|i| i as u32);
    Some(match name {
        "box-ref" | "car" => (false, 0),
        "cdr" => (false, 1),
        "vector-ref/immediate" | "closure-ref" => (false, index()?),
        "box-set!" | "set-car!" => (true, 0),
        "set-cdr!" => (true, 1),
        "vector-init!" | "vector-set!/immediate" | "closure-set!" => (true, index()?),
        _ => return None,
    })
}

pub fn find(name: &str) -> Option<&'static Op> {
    OPS.get(name)
}

static OPS: LazyLock<FxHashMap<&'static str, Op>> = LazyLock::new(|| {
    use Rep::{Any, Double, Value, Word};
    FxHashMap::from_iter([
        // The identity on one value.
        ("values", op(Own(Any))),
        // --- constants ---
        ("load-u64", op(Own(Word))),
        ("load-s64", op(Own(Word))),
        ("load-f64", op(Own(Double))),
        ("load-const/unlikely", op(Own(Value))),
        // --- top level (`passes::toplevel` lowers all but the caches) ---
        ("cached-toplevel-box", op(Own(Value))),
        ("cached-module-box", op(Own(Value))),
        ("lookup-bound-public", op(Own(Value))),
        ("lookup-bound-private", op(Own(Value))),
        ("cache-current-module!", op(Own(Value))),
        ("current-module", op(Own(Value))),
        ("cache-ref", op(Own(Value))),
        ("cache-set!", op(Own(Value))),
        // --- closures ---
        ("make-closure", op(Own(Value))),
        ("closure-ref", op(OpI(OI::FreeRef))),
        ("closure-set!", init(SetI(OISet::FreeSet))),
        // --- pairs, boxes, vectors, strings ---
        ("cons", op(Op2(O2::Cons))),
        ("car", op(Op1(O1::Car))),
        ("cdr", op(Op1(O1::Cdr))),
        ("set-car!", op(Set2(O2Set::SetCar))),
        ("set-cdr!", op(Set2(O2Set::SetCdr))),
        ("box", op(Op1(O1::BoxNew))),
        // (The converters of Guile's compiler add the checks.)
        ("box-ref", op(Op1(O1::VarRef))),
        ("box-set!", op(Set2(O2Set::VarSet))),
        ("vector-length", op(Op1(O1::VectorLength))),
        ("vector-ref", op(Op2(O2::VectorRef))),
        ("vector-ref/immediate", op(OpI(OI::VectorRefImm))),
        ("vector-set!", op(Set3(O3Set::VectorSet))),
        ("vector-set!/immediate", op(SetI(OISet::VectorSetImm))),
        ("vector-init!", init(SetI(OISet::VectorSetImm))),
        ("make-vector", op(Op2(O2::MakeVector))),
        ("make-vector/immediate", op(OpI(OI::MakeVectorImm))),
        ("allocate-vector", op(Own(Value))),
        ("allocate-vector/immediate", op(Own(Value))),
        ("string-length", op(Op1(O1::StringLength))),
        ("string-ref", op(Op2(O2::StringRef))),
        ("string-set!", op(Set3(O3Set::StringSet))),
        ("string-utf8-length", op(Own(Word))),
        ("symbol-hash", op(Op1(O1::SymbolHash))),
        ("char->integer", op(Op1(O1::CharToInteger))),
        ("integer->char", op(Op1(O1::IntegerToChar))),
        // --- bytevectors ---
        ("bv-length", op(Op1(O1::BvLength))),
        ("bv-contents", op(Op1(O1::BvPointer))),
        ("u8-ref", op(Element(O2::BvU8Ref))),
        ("s8-ref", op(Element(O2::BvS8Ref))),
        ("u16-ref", op(Element(O2::BvU16Ref))),
        ("s16-ref", op(Element(O2::BvS16Ref))),
        ("u32-ref", op(Element(O2::BvU32Ref))),
        ("s32-ref", op(Element(O2::BvS32Ref))),
        ("u64-ref", op(Element(O2::BvU64Ref))),
        ("s64-ref", op(Element(O2::BvS64Ref))),
        ("f32-ref", op(Element(O2::BvF32Ref))),
        ("f64-ref", op(Element(O2::BvF64Ref))),
        ("u8-set!", op(SetElement(O3Set::BvU8Set))),
        ("s8-set!", op(SetElement(O3Set::BvS8Set))),
        ("u16-set!", op(SetElement(O3Set::BvU16Set))),
        ("s16-set!", op(SetElement(O3Set::BvS16Set))),
        ("u32-set!", op(SetElement(O3Set::BvU32Set))),
        ("s32-set!", op(SetElement(O3Set::BvS32Set))),
        ("u64-set!", op(SetElement(O3Set::BvU64Set))),
        ("s64-set!", op(SetElement(O3Set::BvS64Set))),
        ("f32-set!", op(SetElement(O3Set::BvF32Set))),
        ("f64-set!", op(SetElement(O3Set::BvF64Set))),
        // --- structs, fluids, the dynamic state ---
        ("struct-vtable", op(Op1(O1::StructVtable))),
        ("%class-of", op(Op1(O1::ClassOf))),
        ("allocate-struct", op(OpI(OI::AllocStruct))),
        ("struct-ref", op(Op2(O2::StructRef))),
        ("struct-ref/immediate", op(OpI(OI::StructRefImm))),
        ("struct-set!", op(Set3(O3Set::StructSet))),
        ("struct-set!/immediate", op(SetI(OISet::StructSetImm))),
        ("struct-init!", init(SetI(OISet::StructSetImm))),
        ("fluid-ref", op(Op1(O1::FluidRef))),
        ("fluid-set!", control(Set2(O2Set::FluidSet))),
        ("push-fluid", op(Own(Value))),
        ("pop-fluid", op(Own(Value))),
        ("push-dynamic-state", control(Own(Value))),
        ("pop-dynamic-state", control(Own(Value))),
        ("wind", op(Own(Value))),
        ("unwind", op(Own(Value))),
        // --- generic arithmetic ---
        ("add", arith("+")),
        ("sub", arith("-")),
        ("neg", arith("-")),
        ("add/immediate", arith("+")),
        ("sub/immediate", arith("-")),
        ("mul", op(Op2(O2::Mul))),
        ("mul/immediate", op(OpI(OI::MulImm))),
        ("div", op(Op2(O2::Div))),
        ("quo", op(Op2(O2::Quo))),
        ("rem", op(Op2(O2::Rem))),
        ("mod", op(Op2(O2::Mod))),
        ("sqrt", op(Op1(O1::Sqrt))),
        ("abs", op(Op1(O1::Abs))),
        ("inexact", op(Op1(O1::Inexact))),
        ("logand", op(Op2(O2::Logand))),
        ("logand/immediate", op(Param(O2::Logand))),
        ("logior", op(Op2(O2::Logior))),
        ("logxor", op(Op2(O2::Logxor))),
        ("logsub", op(Op2(O2::Logsub))),
        ("lognot", op(Op1(O1::Lognot))),
        ("lsh", op(Op2(O2::Lsh))),
        ("rsh", op(Op2(O2::Rsh))),
        ("lsh/immediate", op(OpI(OI::LshImm))),
        ("rsh/immediate", op(OpI(OI::RshImm))),
        // --- between values, words and doubles ---
        ("scm->f64", op(Op1(O1::ScmToF64))),
        ("f64->scm", op(Op1(O1::F64ToScm))),
        ("scm->u64", op(Op1(O1::ScmToU64))),
        ("scm->u64/truncate", op(Op1(O1::ScmToU64Truncate))),
        ("scm->s64", op(Op1(O1::ScmToS64))),
        ("u64->scm", op(Op1(O1::U64ToScm))),
        ("u64->scm/unlikely", op(Op1(O1::U64ToScm))),
        ("s64->scm", op(Op1(O1::S64ToScm))),
        ("s64->scm/unlikely", op(Op1(O1::S64ToScm))),
        ("untag-fixnum", op(Op1(O1::UntagFixnum))),
        ("tag-fixnum", op(Op1(O1::TagFixnum))),
        ("tag-fixnum/unlikely", op(Op1(O1::TagFixnum))),
        ("untag-char", op(Op1(O1::UntagChar))),
        ("tag-char", op(Op1(O1::TagChar))),
        ("u64->s64", op(Op1(O1::Identity))),
        ("s64->u64", op(Op1(O1::Identity))),
        ("assume-u64", op(Op1(O1::Identity))),
        ("assume-s64", op(Op1(O1::Identity))),
        ("s64->f64", op(Op1(O1::S64ToF64))),
        ("u64->f64", op(Op1(O1::U64ToF64))),
        // --- doubles ---
        ("fadd", op(Op2(O2::FAdd))),
        ("fsub", op(Op2(O2::FSub))),
        ("fmul", op(Op2(O2::FMul))),
        ("fdiv", op(Op2(O2::FDiv))),
        ("fadd/immediate", op(Param(O2::FAdd))),
        ("fsub/immediate", op(Param(O2::FSub))),
        ("fmul/immediate", op(Param(O2::FMul))),
        ("fsqrt", op(Op1(O1::FSqrt))),
        ("fabs", op(Op1(O1::FAbs))),
        ("fneg", op(Op1(O1::FNeg))),
        ("ffloor", op(Op1(O1::FFloor))),
        ("fceiling", op(Op1(O1::FCeiling))),
        ("fsin", op(Op1(O1::FSin))),
        ("fcos", op(Op1(O1::FCos))),
        ("ftan", op(Op1(O1::FTan))),
        ("fasin", op(Op1(O1::FAsin))),
        ("facos", op(Op1(O1::FAcos))),
        ("fatan", op(Op1(O1::FAtan))),
        ("fatan2", op(Op2(O2::FAtan2))),
        // --- words ---
        ("uadd", op(Op2(O2::UAdd))),
        ("usub", op(Op2(O2::USub))),
        ("umul", op(Op2(O2::UMul))),
        ("sadd", op(Op2(O2::SAdd))),
        ("ssub", op(Op2(O2::SSub))),
        ("smul", op(Op2(O2::SMul))),
        ("uadd/immediate", op(OpI(OI::UAddImm))),
        ("usub/immediate", op(OpI(OI::USubImm))),
        ("umul/immediate", op(OpI(OI::UMulImm))),
        ("sadd/immediate", op(OpI(OI::SAddImm))),
        ("ssub/immediate", op(OpI(OI::SSubImm))),
        ("smul/immediate", op(OpI(OI::SMulImm))),
        ("ulogand", op(Op2(O2::ULogand))),
        ("ulogand/immediate", op(Param(O2::ULogand))),
        ("ulogior", op(Op2(O2::ULogior))),
        ("ulogxor", op(Op2(O2::ULogxor))),
        ("ulogsub", op(Op2(O2::ULogsub))),
        ("ursh", op(Op2(O2::URsh))),
        ("ulsh", op(Op2(O2::ULsh))),
        ("slsh", op(Op2(O2::ULsh))),
        ("srsh", op(Op2(O2::SRsh))),
        ("ursh/immediate", op(OpI(OI::URshImm))),
        ("ulsh/immediate", op(OpI(OI::ULshImm))),
        ("slsh/immediate", op(OpI(OI::ULshImm))),
        ("srsh/immediate", op(OpI(OI::SRshImm))),
    ])
});

/// The instruction that a branch tests with.
#[derive(Clone, Copy)]
pub enum Test {
    One(B1),
    Two(B2),
    /// Of a word with the parameter.
    Imm(BImm),
    /// Those with an instruction of their own, on values.
    False,
    Eq,
    Lt,
    Le,
    NumEq,
    Constant,
    /// None: a predicate of the registry.
    Call,
}

impl Test {
    /// What its arguments must hold.
    pub fn argument(self) -> Rep {
        match self {
            Test::Two(o) => o.rep(),
            Test::Imm(_) => Rep::Word,
            _ => Rep::Value,
        }
    }
}

pub fn test(name: &str) -> Test {
    use Test::*;
    match name {
        "false?" => False,
        "null?" => One(B1::Null),
        "pair?" => One(B1::Pair),
        "nil?" => One(B1::Nil),
        "heap-object?" => One(B1::HeapObject),
        "fixnum?" => One(B1::Fixnum),
        "flonum?" => One(B1::Flonum),
        "heap-number?" => One(B1::HeapNumber),
        "number?" | "complex?" => One(B1::Number),
        "integer?" => One(B1::Integer),
        "exact-integer?" => One(B1::ExactInteger),
        "vector?" | "mutable-vector?" => One(B1::Vector),
        "string?" => One(B1::String),
        "symbol?" => One(B1::Symbol),
        "keyword?" => One(B1::Keyword),
        "char?" => One(B1::Char),
        "procedure?" | "program?" => One(B1::Procedure),
        "variable?" => One(B1::Variable),
        "undefined?" => One(B1::Undefined),
        "zero?" => One(B1::Zero),
        "struct?" => One(B1::Struct),
        "bytevector?" => One(B1::Bytevector),
        "fluid?" => One(B1::Fluid),
        "bignum?" => One(B1::Bignum),
        "fracnum?" => One(B1::Fracnum),
        "compnum?" => One(B1::Compnum),
        "dynamic-state?" | "frame?" | "weak-table?" | "weak-vector?" | "smob?" | "stringbuf?" => One(B1::Never),
        "eq?" => Eq,
        "<" => Lt,
        "<=" => Le,
        "=" => NumEq,
        "eqv?" | "heap-numbers-equal?" => Two(B2::Eqv),
        "logtest" => Two(B2::Logtest),
        "u64-<" => Two(B2::U64Lt),
        "u64-=" => Two(B2::U64Eq),
        "s64-<" => Two(B2::S64Lt),
        "s64-=" => Two(B2::S64Eq),
        "f64-<" => Two(B2::F64Lt),
        "f64-<=" => Two(B2::F64Le),
        "f64-=" => Two(B2::F64Eq),
        "u64-imm-<" => Imm(BImm::U64Lt),
        "imm-u64-<" => Imm(BImm::ImmU64Lt),
        "u64-imm-=" => Imm(BImm::U64Eq),
        "s64-imm-<" => Imm(BImm::S64Lt),
        "imm-s64-<" => Imm(BImm::ImmS64Lt),
        "s64-imm-=" => Imm(BImm::S64Eq),
        "eq-constant?" => Constant,
        _ => Call,
    }
}

#[cfg(test)]
mod tests {
    /// Code that a library ships runs on every later release of the same
    /// `CODE_FORMAT`, so the operations and tests it may name stay.
    /// tests/shipped/names.txt lists them, and the primitives with their
    /// arity, which tests/shipped.sh checks.
    #[test]
    fn shipped_code_finds_its_operations() {
        const NAMES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/shipped/names.txt");
        let names = std::fs::read_to_string(NAMES).unwrap();
        let gone: Vec<&str> = names
            .lines()
            .filter(|l| !l.contains(' ') && super::find(l).is_none() && matches!(super::test(l), super::Test::Call))
            .collect();
        assert!(gone.is_empty(), "code that libraries ship may name {:?}: docs/releasing.md, Compiled code", gone);
    }
}
