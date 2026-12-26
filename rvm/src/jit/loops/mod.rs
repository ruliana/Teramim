//! Loops in registers: the JIT's second code generator.
//!
//! A stencil leaves every result in the frame, where the next stencil
//! reads it, so a loop is as slow as its chain of stores and loads. Here
//! a loop whose instructions are all simple (no calls) gets machine code
//! of its own, with its slots in registers for as long as it runs.
//!
//! It stands beside the stencils of the same loop and needs none of
//! their protocols. The back edge of the loop enters it: the entry loads
//! the slots the loop reads. Every way out writes the slots that changed
//! back to the frame and jumps to the stencil of the pc it goes on at.
//! That is all of it, because the ways out are not only the loop's exits:
//! an operand that is not of the common kind, an overflow, an error, a
//! pending safepoint poll all go on at the stencil of the *same*
//! instruction, which has the whole semantics. (Checks come before
//! effects, so an instruction starts again from the beginning.) The
//! stencils then run to the next back edge, and that enters here again.
//!
//! One web (the definitions of a slot that reach a common use) is one
//! value and gets one register, a float register when every definition
//! and use is an unboxed float. Webs that find no register stay in the
//! frame. Collections see nothing new: they happen at polls, objects
//! never move, and allocation never collects.

#[cfg_attr(target_arch = "x86_64", path = "x86_64.rs")]
#[cfg_attr(target_arch = "aarch64", path = "aarch64.rs")]
mod machine;

use super::spec;
use super::stencil::Src;
use crate::code::{Func, bytecode::*};
use crate::interp::thread::Thread;
use crate::object::{self as o, FALSE, NIL, Value, utf8::Entry};
use machine::{FLOATS, FP, FX, INTS, PINS, T, X};
use std::collections::BTreeMap;
use std::mem::offset_of;

/// A register, a float register.
pub type R = u8;
pub type Fr = u8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cc {
    Eq,
    Ne,
    Ult,
    Uge,
    Ule,
    Ugt,
    Slt,
    Sge,
    Sle,
    Sgt,
}
impl Cc {
    fn not(self) -> Cc {
        use Cc::*;
        match self {
            Eq => Ne,
            Ne => Eq,
            Ult => Uge,
            Uge => Ult,
            Ule => Ugt,
            Ugt => Ule,
            Slt => Sge,
            Sge => Slt,
            Sle => Sgt,
            Sgt => Sle,
        }
    }
    fn when(self, want: bool) -> Cc {
        if want { self } else { self.not() }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Mul,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FOp {
    Add,
    Sub,
    Mul,
    Div,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sh {
    Shl,
    Shr,
    Sar,
    Ror,
}

/// A place in the code being made, or (`STENCIL` set) the stencil of a pc.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lab(u32);
const STENCIL: u32 = 1 << 31;

#[derive(Default)]
pub struct Asm {
    code: Vec<u8>,
    labels: Vec<usize>,
    /// (offset of a jump, where it goes).
    fixes: Vec<(usize, Lab)>,
}
impl Asm {
    fn label(&mut self) -> Lab {
        self.labels.push(usize::MAX);
        Lab(self.labels.len() as u32 - 1)
    }
    fn bind(&mut self, l: Lab) {
        self.labels[l.0 as usize] = self.code.len();
    }
    fn fix(&mut self, l: Lab) {
        self.fixes.push((self.code.len(), l));
    }
}

/// The machine code of a function's loops, to be placed anywhere.
#[derive(Default)]
pub struct Code {
    asm: Asm,
    /// Loop head pc -> where its back edges enter.
    heads: BTreeMap<usize, Lab>,
}

impl Code {
    pub fn len(&self) -> usize {
        self.asm.code.len()
    }
    /// The entry for back edges to `pc`, as an offset.
    pub fn head(&self, pc: usize) -> Option<usize> {
        self.heads.get(&pc).map(|l| self.asm.labels[l.0 as usize])
    }
    /// The code for address `at`; `stencil` gives the address of a pc's.
    pub fn place(&self, at: usize, stencil: impl Fn(usize) -> usize) -> Result<Vec<u8>, String> {
        let mut code = self.asm.code.clone();
        for &(off, l) in &self.asm.fixes {
            let to = if l.0 & STENCIL != 0 { stencil((l.0 & !STENCIL) as usize) } else { at + self.asm.labels[l.0 as usize] };
            machine::link(&mut code[off..off + 4], (at + off) as i64, to as i64)?;
        }
        Ok(code)
    }
}

/// Functions larger than this keep their loops in stencils.
const MAX_CODE: usize = 4000;

/// The register code for the loops of `f`, whose code is `src`; `pins`
/// are the slots its stencils keep in registers.
pub fn compile(f: &Func, src: &Src, pins: &[S]) -> Code {
    let mut out = Code::default();
    if src.code.len() > MAX_CODE || !src.code.iter().any(|i| matches!(i, I::Loop(_))) {
        return out;
    }
    let found = find(f, src);
    if found.is_empty() {
        return out;
    }
    let live = liveness(f, src);
    let outside = Facts::of(f, src.code);
    for pcs in found {
        Gen::new(f, src, pins, &live, &outside, pcs, &mut out).run();
    }
    out
}

/// The successors of the instruction at `pc` that this code generator
/// handles.
fn succs(code: &[I], pc: usize, s: &mut Vec<usize>) {
    s.clear();
    let ins = &code[pc];
    s.extend(spec::target(ins));
    if !spec::ends(ins) {
        s.push(pc + 1);
    }
}

/// All the successors of the instruction at `pc`.
fn all_succs(f: &Func, src: &Src, pc: usize, s: &mut Vec<usize>) {
    succs(src.code, pc, s);
    match src.code[pc] {
        I::Switch { table, .. } => s.extend(f.tables[table as usize].iter().map(|&t| src.at(t as usize))),
        I::Prompt { handler, .. } => s.push(src.at(handler as usize)),
        _ => {}
    }
}

/// The loops to compile: the outermost ones whose every instruction is
/// supported, each as its pcs in order.
fn find(f: &Func, src: &Src) -> Vec<Vec<usize>> {
    let code = src.code;
    let mut preds = vec![Vec::new(); code.len() + 1];
    let mut edges: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut s = Vec::new();
    for (pc, ins) in code.iter().enumerate() {
        all_succs(f, src, pc, &mut s);
        for &t in &s {
            preds[t].push(pc);
        }
        if let I::Loop(t) = *ins {
            edges.entry(t as usize).or_default().push(pc);
        }
    }
    let mut loops: Vec<Vec<usize>> = Vec::new();
    for (head, mut todo) in edges {
        let mut set = std::collections::BTreeSet::from([head]);
        let mut ok = true;
        while let Some(pc) = todo.pop() {
            ok &= pc >= head;
            if set.insert(pc) {
                todo.extend(&preds[pc]);
            }
        }
        // The rest of what leads to a back edge is never run.
        let mut pcs = std::collections::BTreeSet::new();
        let mut todo = vec![head];
        while let Some(pc) = todo.pop() {
            if set.contains(&pc) && pcs.insert(pc) {
                all_succs(f, src, pc, &mut s);
                todo.extend(&s);
            }
        }
        let ok = ok && preds[head].iter().any(|pc| *pc >= head && pcs.contains(pc));
        if ok && pcs.iter().all(|&pc| supported(&code[pc])) {
            loops.push(pcs.into_iter().collect());
        }
    }
    loops.sort_by_key(|l| std::cmp::Reverse(l.len()));
    let mut out: Vec<Vec<usize>> = Vec::new();
    for l in loops {
        if out.iter().all(|m| m.binary_search(&l[0]).is_err()) {
            out.push(l);
        }
    }
    out
}

fn supported(ins: &I) -> bool {
    match *ins {
        I::Mov(..) | I::Const(..) | I::Raw(..) | I::Jmp(_) | I::Loop(_) => true,
        I::Add { .. } | I::Sub { .. } | I::BrLt { .. } | I::BrNumEq { .. } | I::BrEq { .. } | I::BrConst { .. } => true,
        I::BrFalse { .. } | I::BrImm { .. } => true,
        I::AddImm { imm, .. } | I::SubImm { imm, .. } => tagged(imm).is_some(),
        I::BrCmpI { imm, .. } => tagged(imm as i64).is_some(),
        I::Br1 { op, .. } => matches!(
            op,
            B1::Pair | B1::Fixnum | B1::HeapObject | B1::Null | B1::Nil | B1::Undefined | B1::Char | B1::Never | B1::Flonum
                | B1::ExactInteger | B1::Integer | B1::Number | B1::HeapNumber
        ) || heap_type(op).is_some(),
        I::Br2 { .. } => true,
        I::Op1 { op, .. } => matches!(
            op,
            O1::Identity
                | O1::Car
                | O1::Cdr
                | O1::UntagFixnum
                | O1::TagFixnum
                | O1::UntagChar
                | O1::TagChar
                | O1::CharToInteger
                | O1::IntegerToChar
                | O1::ScmToS64
                | O1::ScmToU64
                | O1::ScmToU64Truncate
                | O1::ScmToF64
                | O1::F64ToScm
                | O1::S64ToScm
                | O1::U64ToScm
                | O1::S64ToF64
                | O1::FSqrt
                | O1::FAbs
                | O1::VectorLength
                | O1::StringLength
                | O1::BvLength
                | O1::BvPointer
                | O1::VarRef
                | O1::VarRefChecked
                | O1::StructVtable
        ),
        I::Op2 { op, .. } => bv_ref(op).is_some() || !matches!(op, O2::MakeVector | O2::FAtan2),
        I::OpI { op, imm, .. } => match op {
            OI::MulImm => i32::try_from(imm).is_ok(),
            OI::VectorRefImm | OI::StructRefImm | OI::FreeRef => imm < 500,
            OI::LshImm => (0..62).contains(&imm),
            OI::MakeVectorImm | OI::AllocStruct => false,
            OI::UAddImm | OI::SAddImm | OI::USubImm | OI::SSubImm | OI::UMulImm | OI::SMulImm => i32::try_from(imm).is_ok() && imm != i32::MIN as i64,
            _ => true,
        },
        I::Set2 { op, .. } => matches!(op, O2Set::SetCar | O2Set::SetCdr | O2Set::VarSet),
        I::Set3 { .. } => true,
        I::SetI { op, imm, .. } => matches!(op, OISet::VectorSetImm | OISet::StructSetImm) && imm < 500,
        _ => false,
    }
}

/// The fixnum word of `imm`, untagged, when it fits an immediate.
fn tagged(imm: i64) -> Option<i32> {
    imm.checked_mul(4).and_then(|k| i32::try_from(k).ok()).filter(|&k| k < i32::MAX - 1)
}

/// The heap type a test is for.
pub fn heap_type(op: B1) -> Option<u16> {
    Some(match op {
        B1::Vector => o::T_VECTOR,
        B1::Struct => o::T_STRUCT,
        B1::Variable => o::T_VARIABLE,
        B1::String => o::T_STRING,
        B1::Symbol => o::T_SYMBOL,
        B1::Bignum => o::T_BIGNUM,
        B1::Bytevector => crate::runtime::bytevectors::ty(),
        _ => return None,
    })
}

/// Width, signedness and floatness of a bytevector access.
fn bv_ref(op: O2) -> Option<(u8, bool, bool)> {
    Some(match op {
        O2::BvU8Ref => (8, false, false),
        O2::BvS8Ref => (8, true, false),
        O2::BvU16Ref => (16, false, false),
        O2::BvS16Ref => (16, true, false),
        O2::BvU32Ref => (32, false, false),
        O2::BvS32Ref => (32, true, false),
        O2::BvU64Ref | O2::BvS64Ref => (64, false, false),
        O2::BvF32Ref => (32, false, true),
        O2::BvF64Ref => (64, false, true),
        _ => return None,
    })
}
fn bv_set(op: O3Set) -> Option<(u8, bool)> {
    Some(match op {
        O3Set::BvU8Set | O3Set::BvS8Set => (8, false),
        O3Set::BvU16Set | O3Set::BvS16Set => (16, false),
        O3Set::BvU32Set | O3Set::BvS32Set => (32, false),
        O3Set::BvU64Set | O3Set::BvS64Set => (64, false),
        O3Set::BvF32Set => (32, true),
        O3Set::BvF64Set => (64, true),
        _ => return None,
    })
}

/// Slots as a bit set per pc: the ones live before each instruction.
struct Live {
    words: usize,
    bits: Vec<u64>,
}
impl Live {
    fn has(&self, pc: usize, s: S) -> bool {
        self.bits[pc * self.words + s as usize / 64] >> (s % 64) & 1 != 0
    }
}

fn liveness(f: &Func, src: &Src) -> Live {
    let code = src.code;
    let mut top = 0;
    let mut wr: Vec<Vec<S>> = Vec::with_capacity(code.len());
    let mut rd: Vec<Vec<S>> = Vec::with_capacity(code.len());
    for ins in code {
        let (mut w, mut r) = (Vec::new(), Vec::new());
        spec::writes(ins, f, &mut |s| w.push(s));
        spec::reads(ins, f, &mut |s| r.push(s));
        top = w.iter().chain(&r).fold(top, |m, &s| m.max(s as usize));
        wr.push(w);
        rd.push(r);
    }
    let words = top / 64 + 1;
    // An error in inlined code goes on in the function's own code, or in
    // frames made from the slots (`spec::bail`): it may read any slot.
    let all = |pc: usize| src.origin(pc) & spec::FLAGS != 0;
    let mut bits = vec![0u64; (code.len() + 1) * words];
    let mut s = Vec::new();
    let mut acc = vec![0u64; words];
    loop {
        let mut changed = false;
        for pc in (0..code.len()).rev() {
            acc.fill(0);
            all_succs(f, src, pc, &mut s);
            for &t in &s {
                for (a, b) in acc.iter_mut().zip(&bits[t * words..]) {
                    *a |= b;
                }
            }
            for &w in &wr[pc] {
                acc[w as usize / 64] &= !(1 << (w % 64));
            }
            for &r in &rd[pc] {
                acc[r as usize / 64] |= 1 << (r % 64);
            }
            if all(pc) {
                acc.fill(!0);
            }
            let old = &mut bits[pc * words..(pc + 1) * words];
            if old != acc.as_slice() {
                old.copy_from_slice(&acc);
                changed = true;
            }
        }
        if !changed {
            return Live { words, bits };
        }
    }
}

/// How a slot is used by an instruction.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Class {
    /// Only moved, or a raw constant.
    Any,
    Float,
    Int,
    /// A flonum, kept as its double and made a value again on the way
    /// out (`know`; every one here is an immediate: `encode` checked).
    Flonum,
}

/// What a value is known to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fact {
    /// No definition seen yet.
    Unset,
    Fix,
    Flo,
    Unknown,
}
impl Fact {
    fn meet(self, b: Fact) -> Fact {
        match (self, b) {
            (Fact::Unset, x) | (x, Fact::Unset) => x,
            (x, y) if x == y => x,
            _ => Fact::Unknown,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Loc {
    Int(R),
    Float(Fr),
    Frame,
}

/// Facts over some of a function's code.
struct Facts {
    pcs: Vec<usize>,
    slots: Vec<S>,
    /// Per place in `pcs` and slot: before the instruction.
    before: Vec<Fact>,
    /// What each instruction's result is.
    made: Vec<Fact>,
}

impl Facts {
    fn new(pcs: Vec<usize>, slots: Vec<S>) -> Facts {
        Facts { before: vec![Fact::Unset; pcs.len() * slots.len()], made: vec![Fact::Unknown; pcs.len()], pcs, slots }
    }
    /// Over the whole function, for `know`: nothing is known on entry.
    fn of(f: &Func, code: &[I]) -> Facts {
        let mut slots = Vec::new();
        for ins in code {
            spec::writes(ins, f, &mut |s| slots.push(s));
            spec::reads(ins, f, &mut |s| slots.push(s));
        }
        slots.sort_unstable();
        slots.dedup();
        let mut facts = Facts::new((0..code.len()).collect(), slots);
        let n = facts.slots.len();
        facts.before[..n].fill(Fact::Unknown);
        facts.flow(f, code);
        facts
    }
    /// Slot `s` after `ins`, the instruction at `pc` (of the whole function).
    fn after(&self, f: &Func, ins: &I, pc: usize, s: S) -> Fact {
        let mut written = false;
        spec::writes(ins, f, &mut |d| written |= d == s);
        if written { self.made[pc] } else { self.before[pc * self.slots.len() + self.slots.binary_search(&s).expect("named")] }
    }

    /// From the facts there are to a fixed point.
    fn flow(&mut self, f: &Func, code: &[I]) {
        use Fact::*;
        let (n, ns) = (self.pcs.len(), self.slots.len());
        let mut su = Vec::new();
        loop {
            let mut changed = false;
            for i in 0..n {
                let ins = &code[self.pcs[i]];
                let mut st = self.before[i * ns..(i + 1) * ns].to_vec();
                let get = |s: S| self.slots.binary_search(&s).map_or(Unknown, |s| st[s]);
                let made = match *ins {
                    I::Mov(_, a) => get(a),
                    I::Const(_, v) if v.is_fix() => Fix,
                    I::Const(_, v) if v.is_imm_flonum() => Flo,
                    I::Op1 { op: O1::TagFixnum | O1::S64ToScm | O1::U64ToScm | O1::VectorLength | O1::StringLength | O1::CharToInteger, .. } => Fix,
                    I::Op1 { op: O1::F64ToScm, .. } => Flo,
                    I::Op2 { op: O2::Quo | O2::Rem | O2::Mod | O2::Logand | O2::Logior | O2::Logxor | O2::Logsub | O2::Rsh | O2::Lsh, .. } => Fix,
                    I::OpI { op: OI::RshImm | OI::LshImm | OI::MulImm, .. } => Fix,
                    I::AddImm { .. } | I::SubImm { .. } => Fix,
                    I::Op2 { op: O2::Div, .. } => Flo,
                    I::Add { a, b, .. } | I::Sub { a, b, .. } | I::Op2 { op: O2::Mul, a, b, .. } => match (get(a), get(b)) {
                        (Flo, _) | (_, Flo) => Flo,
                        (Fix, Fix) => Fix,
                        (Unset, _) | (_, Unset) => Unset,
                        _ => Unknown,
                    },
                    _ => Unknown,
                };
                self.made[i] = made;
                spec::writes(ins, f, &mut |d| {
                    if let Ok(d) = self.slots.binary_search(&d) {
                        st[d] = made;
                    }
                });
                succs(code, self.pcs[i], &mut su);
                for &t in &su {
                    let Ok(j) = self.pcs.binary_search(&t) else { continue };
                    for s in 0..ns {
                        let k = &mut self.before[j * ns + s];
                        let m = k.meet(st[s]);
                        if m != *k {
                            *k = m;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
}

struct Web {
    slot: S,
    class: Class,
    loc: Loc,
    /// Written in the loop (else the frame has it too).
    dirty: bool,
}

/// An object the loop indexes and never replaces: checked once, at the
/// entry, with what an access needs in registers.
struct Held {
    web: u32,
    ty: u16,
    /// Some access writes it.
    set: bool,
    /// A bytevector's data, a string's characters (`plain`), else the object.
    data: R,
    /// Its elements (a bytevector's bytes, at least 8; a structure's
    /// fields).
    len: R,
}

const NONE: u32 = u32::MAX;

struct Gen<'a> {
    f: &'a Func,
    src: &'a Src,
    pins: &'a [S],
    live: &'a Live,
    /// The loop's pcs, in order.
    pcs: Vec<usize>,
    /// The slots it names; `slot index` below is a place in this list.
    slots: Vec<S>,
    /// Per pc (by place in `pcs`) and slot index: the web in the slot
    /// before the instruction, and what is known of it.
    state: Vec<u32>,
    facts: Facts,
    /// The whole function's.
    outside: &'a Facts,
    /// The web each instruction defines.
    def: Vec<u32>,
    webs: Vec<Web>,
    held: Vec<Held>,
    out: &'a mut Code,
    /// Label of each instruction.
    at: Vec<Lab>,
    /// Ways out to be written: label, place whose state holds there,
    /// whether after the instruction's own definition, stencil pc.
    exits: Vec<(Lab, usize, usize)>,
    /// Code for the less common case, after the loop.
    late: Vec<Late>,
}

/// The less common case of an instruction: one on two flonums, or on
/// a string whose characters are not found by their index alone.
struct Late {
    from: Lab,
    back: Lab,
    i: usize,
    kind: LateKind,
}
enum LateKind {
    Flonums(Flonums),
    StringLength(S),
    StringRef(S, S),
    StringSet(S, S, S),
}

/// A generic operation on two flonums.
enum Flonums {
    Arith(FOp, S, S),
    Cmp(Cc, S, S, bool, usize),
}

fn find_root(p: &mut [u32], mut x: u32) -> u32 {
    while p[x as usize] != x {
        p[x as usize] = p[p[x as usize] as usize];
        x = p[x as usize];
    }
    x
}

impl<'a> Gen<'a> {
    fn new(f: &'a Func, src: &'a Src, pins: &'a [S], live: &'a Live, outside: &'a Facts, pcs: Vec<usize>, out: &'a mut Code) -> Self {
        Gen {
            f,
            src,
            pins,
            live,
            pcs,
            slots: Vec::new(),
            state: Vec::new(),
            facts: Facts::new(Vec::new(), Vec::new()),
            outside,
            def: Vec::new(),
            webs: Vec::new(),
            held: Vec::new(),
            out,
            at: Vec::new(),
            exits: Vec::new(),
            late: Vec::new(),
        }
    }

    fn place(&self, pc: usize) -> Option<usize> {
        self.pcs.binary_search(&pc).ok()
    }
    fn six(&self, s: S) -> usize {
        self.slots.binary_search(&s).expect("a slot of the loop")
    }
    fn heads(&self) -> Vec<usize> {
        let mut h: Vec<usize> = self.pcs.iter().filter_map(|&pc| if let I::Loop(t) = self.src.code[pc] { Some(t as usize) } else { None }).collect();
        h.sort_unstable();
        h.dedup();
        h
    }

    fn run(mut self) {
        self.webs();
        self.know();
        self.allocate();
        self.emit();
    }

    /// Webs: definitions that reach the same instruction are one.
    fn webs(&mut self) {
        let code = self.src.code;
        for &pc in &self.pcs {
            let ins = &code[pc];
            // (Neither names a list: these instructions have fixed operands.)
            let slots = &mut self.slots;
            operands(ins, &mut |s, _, _| slots.push(s));
        }
        self.slots.sort_unstable();
        self.slots.dedup();
        let ns = self.slots.len();
        let n = self.pcs.len();
        // Nodes: the value of each slot on entry, then one per instruction.
        let mut up: Vec<u32> = (0..(ns + n) as u32).collect();
        self.state = vec![NONE; n * ns];
        let mut todo = Vec::new();
        for h in self.heads() {
            let i = self.place(h).expect("a head is in its loop");
            for s in 0..ns {
                self.state[i * ns + s] = s as u32;
            }
            todo.push(i);
        }
        let mut seen = vec![false; n];
        let mut su = Vec::new();
        while let Some(i) = todo.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            let mut st = self.state[i * ns..(i + 1) * ns].to_vec();
            if let Some(d) = defines(&code[self.pcs[i]]) {
                st[self.six(d)] = (ns + i) as u32;
            }
            succs(code, self.pcs[i], &mut su);
            for &t in &su {
                let Some(j) = self.place(t) else { continue };
                for s in 0..ns {
                    let c = &mut self.state[j * ns + s];
                    if *c == NONE {
                        *c = st[s];
                    } else if self.live.has(t, self.slots[s]) {
                        let (a, b) = (find_root(&mut up, *c), find_root(&mut up, st[s]));
                        // The entry's node stays the root: it says "not written here".
                        up[a.max(b) as usize] = a.min(b);
                    }
                }
                todo.push(j);
            }
        }
        // Number the webs that some instruction names.
        let mut id = vec![NONE; ns + n];
        let mut webs = Vec::new();
        let mut web = |up: &mut Vec<u32>, node: u32, slot: S| {
            let r = find_root(up, node) as usize;
            if id[r] == NONE {
                id[r] = webs.len() as u32;
                webs.push(Web { slot, class: Class::Any, loc: Loc::Frame, dirty: false });
            }
            id[r]
        };
        for i in 0..n {
            for s in 0..ns {
                let c = &mut self.state[i * ns + s];
                if *c != NONE {
                    *c = web(&mut up, *c, self.slots[s]);
                }
            }
        }
        self.def = (0..n)
            .map(|i| match defines(&code[self.pcs[i]]) {
                Some(d) => web(&mut up, (ns + i) as u32, d),
                None => NONE,
            })
            .collect();
        for &d in self.def.iter().filter(|&&d| d != NONE) {
            webs[d as usize].dirty = true;
        }
        self.webs = webs;
        // Classes: what the operations say, then along the moves.
        let mut moves = Vec::new();
        for i in 0..n {
            let ins = &code[self.pcs[i]];
            if let I::Mov(_, a) | I::Op1 { op: O1::Identity, a, .. } = *ins {
                moves.push((self.def[i], self.web(i, a)));
                continue;
            }
            let mut v = Vec::new();
            operands(ins, &mut |s, w, c| v.push((s, w, c)));
            for (s, w, c) in v {
                let x = if w { self.def[i] } else { self.web(i, s) };
                let k = &mut self.webs[x as usize].class;
                *k = (*k).max(c);
            }
        }
        loop {
            let mut changed = false;
            for &(d, a) in &moves {
                let (cd, ca) = (self.webs[d as usize].class, self.webs[a as usize].class);
                // What a move brings decides; where it goes only when
                // nothing else says.
                let nd = cd.max(ca);
                let na = if ca == Class::Any { cd } else { ca };
                if (nd, na) != (cd, ca) {
                    self.webs[d as usize].class = nd;
                    self.webs[a as usize].class = na;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn web(&self, i: usize, s: S) -> u32 {
        self.state[i * self.slots.len() + self.six(s)]
    }
    fn fact(&self, i: usize, s: S) -> Fact {
        self.facts.before[i * self.slots.len() + self.six(s)]
    }

    /// What each slot is known to be. A slot that comes in from outside
    /// is taken to be what the loop's own definitions make it, or, when
    /// they make it whatever it was, what the code before the loop
    /// makes it; the entry checks that (`entry`).
    fn know(&mut self) {
        let ns = self.slots.len();
        let mut facts = Facts::new(self.pcs.clone(), self.slots.clone());
        facts.flow(self.f, self.src.code);
        let (head, mut su) = (self.pcs[0], Vec::new());
        for s in 0..ns {
            if facts.before[s] != Fact::Unset {
                continue;
            }
            for pc in (0..self.src.code.len()).filter(|&pc| self.place(pc).is_none()) {
                succs(self.src.code, pc, &mut su);
                if su.contains(&head) {
                    facts.before[s] = facts.before[s].meet(self.outside.after(self.f, &self.src.code[pc], pc, self.slots[s]));
                }
            }
            if facts.before[s] == Fact::Unset {
                facts.before[s] = Fact::Unknown;
            }
        }
        facts.flow(self.f, self.src.code);
        self.facts = facts;
        self.doubles();
    }

    /// A web that only ever holds flonums is a double.
    fn doubles(&mut self) {
        let (n, ns) = (self.pcs.len(), self.slots.len());
        let mut flo = vec![false; self.webs.len()];
        let mut other = vec![false; self.webs.len()];
        for i in 0..n {
            for s in 0..ns {
                let w = self.state[i * ns + s];
                if w != NONE && self.live.has(self.pcs[i], self.slots[s]) {
                    other[w as usize] |= self.facts.before[i * ns + s] != Fact::Flo;
                }
            }
            if self.def[i] != NONE {
                flo[self.def[i] as usize] = true;
                other[self.def[i] as usize] |= self.facts.made[i] != Fact::Flo;
            }
        }
        for (w, web) in self.webs.iter_mut().enumerate() {
            if flo[w] && !other[w] {
                web.class = Class::Flonum;
            }
        }
    }

    /// The objects to check once: the ones indexed most, a few.
    fn hold(&mut self) {
        let mut v: Vec<(usize, u32, u16, bool)> = Vec::new();
        for i in 0..self.pcs.len() {
            let Some((a, ty, set)) = indexes(&self.src.code[self.pcs[i]]) else { continue };
            let w = self.web(i, a);
            if self.webs[w as usize].dirty {
                continue;
            }
            match v.iter_mut().find(|h| h.1 == w && h.2 == ty) {
                Some(h) => {
                    h.0 += 1;
                    h.3 |= set;
                }
                None => v.push((1, w, ty, set)),
            }
        }
        v.sort_by_key(|h| std::cmp::Reverse(h.0));
        v.dedup_by_key(|h| h.1);
        self.held = v
            .iter()
            .take((INTS.len() - 4) / 2)
            .enumerate()
            .map(|(k, &(_, web, ty, set))| Held { web, ty, set, data: INTS[2 * k], len: INTS[2 * k + 1] })
            .collect();
    }
    /// The registers of the object in slot `a`, if it is held as a `ty`.
    fn holds(&self, i: usize, a: S, ty: u16) -> Option<(R, R)> {
        let w = self.web(i, a);
        self.held.iter().find(|h| h.web == w && h.ty == ty).map(|h| (h.data, h.len))
    }

    /// Registers: the webs in order of use, inner loops first, each the
    /// first register no other web needs while it is live (one a move
    /// ties it to, if possible, and the move is no instruction).
    fn allocate(&mut self) {
        let (n, ns) = (self.pcs.len(), self.slots.len());
        let code = self.src.code;
        self.hold();
        let nw = self.webs.len();
        // Two points per instruction: before it and after it.
        let words = (2 * n).div_ceil(64);
        let mut points = vec![0u64; nw * words];
        let mut score = vec![0u64; nw];
        let mut tied: Vec<Vec<u32>> = vec![Vec::new(); nw];
        let mut depth = vec![0u32; n];
        for (i, &pc) in self.pcs.iter().enumerate() {
            if let I::Loop(t) = code[pc] {
                let h = self.place(t as usize).expect("inside");
                depth[h..=i].iter_mut().for_each(|d| *d += 1);
            }
        }
        let mut mark = |w: u32, p: usize| points[w as usize * words + p / 64] |= 1 << (p % 64);
        let mut su = Vec::new();
        for i in 0..n {
            let pc = self.pcs[i];
            let d = defines(&code[pc]);
            succs(code, pc, &mut su);
            for s in 0..ns {
                let w = self.state[i * ns + s];
                let slot = self.slots[s];
                if w == NONE {
                    continue;
                }
                if self.live.has(pc, slot) {
                    mark(w, 2 * i);
                }
                if d != Some(slot) && su.iter().any(|&t| self.live.has(t, slot)) {
                    mark(w, 2 * i + 1);
                }
            }
            if self.def[i] != NONE {
                mark(self.def[i], 2 * i + 1);
            }
            let weight = 8u64.pow(depth[i].min(6));
            let held = indexes(&code[pc]).filter(|&(a, ..)| self.held.iter().any(|h| h.web == self.web(i, a)));
            operands(&code[pc], &mut |s, w, _| {
                if held.is_some_and(|(a, ..)| a == s) && !w {
                    return;
                }
                let x = if w { self.def[i] } else { self.state[i * ns + self.six(s)] };
                score[x as usize] += weight;
            });
            if let I::Mov(_, a) | I::Op1 { op: O1::Identity, a, .. } = code[pc] {
                let (a, d) = (self.web(i, a), self.def[i]);
                tied[a as usize].push(d);
                tied[d as usize].push(a);
            }
        }
        let mut order: Vec<usize> = (0..nw).filter(|&w| score[w] > 0).collect();
        order.sort_by_key(|&w| std::cmp::Reverse(score[w]));
        let mut busy = [vec![0u64; 32 * words], vec![0u64; 32 * words]];
        for (k, h) in self.held.iter().enumerate() {
            for r in [h.data, h.len] {
                debug_assert!(r == INTS[2 * k] || r == INTS[2 * k + 1]);
                busy[0][r as usize * words..][..words].fill(!0);
            }
        }
        for w in order {
            let float = matches!(self.webs[w].class, Class::Float | Class::Flonum);
            let mine = &points[w * words..(w + 1) * words];
            let busy = &mut busy[float as usize];
            let free = |r: u8| mine.iter().zip(&busy[r as usize * words..]).all(|(a, b)| a & b == 0);
            let near = tied[w].iter().filter_map(|&x| match (self.webs[x as usize].loc, float) {
                (Loc::Int(r), false) | (Loc::Float(r), true) => Some(r),
                _ => None,
            });
            let Some(r) = near.chain(if float { FLOATS } else { INTS }.iter().copied()).find(|&r| free(r)) else { continue };
            for (b, a) in busy[r as usize * words..].iter_mut().zip(mine) {
                *b |= a;
            }
            self.webs[w].loc = if float { Loc::Float(r) } else { Loc::Int(r) };
        }
    }

    // ---- code ------------------------------------------------------------

    fn a(&mut self) -> &mut Asm {
        &mut self.out.asm
    }

    fn emit(&mut self) {
        let n = self.pcs.len();
        let heads = self.heads();
        self.at = (0..n).map(|_| self.out.asm.label()).collect();
        self.a().align();
        for i in 0..n {
            let l = self.at[i];
            self.a().bind(l);
            let pc = self.pcs[i];
            let ins = self.src.code[pc];
            self.ins(i, &ins);
            if !spec::ends(&ins) && self.pcs.get(i + 1) != Some(&(pc + 1)) {
                let l = self.leave(i, pc + 1);
                self.a().jmp(l);
            }
        }
        for l in std::mem::take(&mut self.late) {
            self.late(l);
        }
        for h in heads {
            self.entry(h);
        }
        for (l, i, pc) in std::mem::take(&mut self.exits) {
            self.exit(l, i, pc);
        }
    }

    /// The entry of the back edges to `h`: loads the live slots, and
    /// checks what the loop takes for granted about them.
    fn entry(&mut self, h: usize) {
        let i = self.place(h).expect("inside");
        let (l, no) = (self.out.asm.label(), self.out.asm.label());
        self.out.asm.bind(l);
        self.out.heads.insert(h, l);
        for s in 0..self.slots.len() {
            let slot = self.slots[s];
            if !self.live.has(h, slot) {
                continue;
            }
            let w = &self.webs[self.state[i * self.slots.len() + s] as usize];
            let (loc, boxed, off) = (w.loc, w.class == Class::Flonum, 8 * slot as i32);
            match self.facts.before[i * self.slots.len() + s] {
                Fact::Fix => {
                    self.a().ld(X[0], FP, off);
                    self.unless_fix(X[0], no);
                }
                Fact::Flo => {
                    self.a().ld(X[0], FP, off);
                    self.unless_flo(X[0], no);
                }
                _ => {}
            }
            match loc {
                Loc::Int(r) => self.a().ld(r, FP, off),
                Loc::Float(r) if boxed => self.decode(r, X[0]),
                Loc::Float(r) => self.a().fld(r, FP, off),
                Loc::Frame => {}
            }
        }
        for (web, ty, set, data, len) in self.held.iter().map(|h| (h.web, h.ty, h.set, h.data, h.len)).collect::<Vec<_>>() {
            let off = 8 * self.webs[web as usize].slot as i32;
            self.a().ld(X[0], FP, off);
            let mask = if set && ty != o::T_STRUCT { 0x1ffff } else { 0xffff };
            match ty {
                o::T_STRING => {
                    self.header(X[0], mask, ty, no);
                    self.plain(data, len);
                }
                o::T_VECTOR | o::T_STRUCT => {
                    self.header(X[0], mask, ty, no);
                    self.a().ld32(len, X[0], 4);
                    if ty == o::T_STRUCT {
                        // (The vtable is counted.)
                        self.a().alui(Op::Sub, len, len, 1);
                    }
                    self.a().mov(data, X[0]);
                }
                _ => {
                    self.header(X[0], mask, ty, no);
                    self.data(data, X[0], no);
                    self.a().ld(len, X[0], 8);
                    self.a().cmpi(len, 8);
                    self.a().jcc(Cc::Slt, no);
                }
            }
        }
        let l = self.at[i];
        self.a().jmp(l);
        self.a().bind(no);
        self.to_stencil(h);
    }

    /// On to the stencil of `pc`, with the pins it expects.
    fn to_stencil(&mut self, pc: usize) {
        for (k, &s) in self.pins.iter().enumerate() {
            self.a().ld(PINS[k], FP, 8 * s as i32);
        }
        self.a().jmp(Lab(STENCIL | pc as u32));
    }

    /// A label that leaves for the stencil at `pc` after instruction `i`
    /// (before it when `pc` is its own).
    fn leave(&mut self, i: usize, pc: usize) -> Lab {
        if let Some(e) = self.exits.iter().rev().take_while(|e| e.1 == i).find(|e| e.2 == pc) {
            return e.0;
        }
        let l = self.out.asm.label();
        self.exits.push((l, i, pc));
        l
    }
    /// The way out for what the fast path of `i` does not cover.
    fn slow(&mut self, i: usize) -> Lab {
        self.leave(i, self.pcs[i])
    }

    fn exit(&mut self, l: Lab, i: usize, pc: usize) {
        self.a().bind(l);
        let own = pc == self.pcs[i];
        let ns = self.slots.len();
        for s in 0..ns {
            let slot = self.slots[s];
            let mut w = self.state[i * ns + s];
            if !own && defines(&self.src.code[self.pcs[i]]) == Some(slot) {
                w = self.def[i];
            }
            if w == NONE || !self.live.has(pc, slot) || !self.webs[w as usize].dirty {
                continue;
            }
            let off = 8 * slot as i32;
            let web = &self.webs[w as usize];
            match (web.loc, web.class) {
                (Loc::Int(r), _) => self.a().st(r, FP, off),
                (Loc::Float(r), Class::Flonum) => {
                    self.a().from_f(X[0], r);
                    self.value(X[0]);
                    self.a().st(X[0], FP, off);
                }
                (Loc::Float(r), _) => self.a().fst(r, FP, off),
                (Loc::Frame, _) => {}
            }
        }
        self.to_stencil(pc);
    }

    /// Where branch `i` goes for bytecode target `t`.
    fn to(&mut self, i: usize, t: usize) -> Lab {
        match self.place(t) {
            Some(j) => self.at[j],
            None => self.leave(i, t),
        }
    }

    /// The register that holds slot `s` before instruction `i`; `x` if it
    /// has to be loaded or moved there.
    fn get(&mut self, i: usize, s: S, x: R) -> R {
        match self.webs[self.web(i, s) as usize].loc {
            Loc::Int(r) => r,
            Loc::Float(r) => {
                self.a().from_f(x, r);
                if self.webs[self.web(i, s) as usize].class == Class::Flonum {
                    self.value(x);
                }
                x
            }
            Loc::Frame => {
                self.a().ld(x, FP, 8 * s as i32);
                x
            }
        }
    }
    fn fget(&mut self, i: usize, s: S, x: Fr) -> Fr {
        match self.webs[self.web(i, s) as usize].loc {
            Loc::Float(r) => r,
            Loc::Int(r) => {
                self.a().to_f(x, r);
                x
            }
            Loc::Frame => {
                self.a().fld(x, FP, 8 * s as i32);
                x
            }
        }
    }
    /// The register to compute the result of `i` in: its own, or `x`.
    fn dst(&self, i: usize, x: R) -> R {
        if let Loc::Int(r) = self.webs[self.def[i] as usize].loc { r } else { x }
    }
    fn fdst(&self, i: usize, x: Fr) -> Fr {
        if let Loc::Float(r) = self.webs[self.def[i] as usize].loc { r } else { x }
    }
    /// The result of `i` is in `r`.
    fn put(&mut self, i: usize, r: R) {
        let w = &self.webs[self.def[i] as usize];
        let (loc, slot, boxed) = (w.loc, w.slot, w.class == Class::Flonum);
        match loc {
            Loc::Int(d) => self.a().mov(d, r),
            Loc::Float(d) if boxed => self.decode(d, r),
            Loc::Float(d) => self.a().to_f(d, r),
            Loc::Frame => self.a().st(r, FP, 8 * slot as i32),
        }
    }
    fn fput(&mut self, i: usize, r: Fr) {
        let w = &self.webs[self.def[i] as usize];
        let (loc, slot) = (w.loc, w.slot);
        match loc {
            Loc::Int(d) => self.a().from_f(d, r),
            Loc::Float(d) => self.a().fmov(d, r),
            Loc::Frame => self.a().fst(r, FP, 8 * slot as i32),
        }
    }

    // ---- checks (value encoding: object/value.rs) ------------------------

    fn unless_fix(&mut self, r: R, l: Lab) {
        let a = self.a();
        a.alui(Op::Sub, X[3], r, 1);
        a.tsti(X[3], 3);
        a.jcc(Cc::Ne, l);
    }
    fn unless_flo(&mut self, r: R, l: Lab) {
        let a = self.a();
        a.alui(Op::Xor, X[3], r, 6);
        a.tsti(X[3], 6);
        a.jcc(Cc::Ne, l);
    }
    /// Slot `s`, in `r`, is a fixnum or `i` leaves.
    fn fix(&mut self, i: usize, s: S, r: R) {
        if self.fact(i, s) != Fact::Fix {
            let l = self.slow(i);
            self.unless_fix(r, l);
        }
    }
    fn pair(&mut self, r: R, l: Lab) {
        let a = self.a();
        a.alui(Op::Sub, X[3], r, 3);
        a.tsti(X[3], 7);
        a.jcc(Cc::Ne, l);
    }
    /// `r` is a heap object whose header, under `mask`, is `ty`.
    fn header(&mut self, r: R, mask: i32, ty: u16, l: Lab) {
        let a = self.a();
        a.tsti(r, 7);
        a.jcc(Cc::Ne, l);
        a.cmpi(r, 0);
        a.jcc(Cc::Eq, l);
        a.ld32(X[3], r, 0);
        a.alui(Op::And, X[3], X[3], mask);
        a.cmpi(X[3], ty as i32);
        a.jcc(Cc::Ne, l);
    }
    /// The double of the flonum in `r`.
    fn decode(&mut self, d: Fr, r: R) {
        let a = self.a();
        a.alui(Op::Sub, X[3], r, 7);
        a.shi(Sh::Ror, X[3], X[3], 5);
        a.to_f(d, X[3]);
    }
    /// The bits of a double in `r` made the flonum they stand for.
    fn value(&mut self, r: R) {
        let a = self.a();
        a.shi(Sh::Ror, r, r, 59);
        a.alui(Op::Add, r, r, 7);
    }
    /// The result of `i` is the flonum of the double in `f`; one that has
    /// no immediate goes to `l`.
    fn encode(&mut self, i: usize, f: Fr, l: Lab) {
        self.a().jnan(f, l);
        self.a().from_f(X[0], f);
        self.value(X[0]);
        self.unless_flo(X[0], l);
        let w = &self.webs[self.def[i] as usize];
        match (w.loc, w.class) {
            (Loc::Float(d), Class::Flonum) => self.a().fmov(d, f),
            _ => self.put(i, X[0]),
        }
    }
    /// The number in slot `s` as a double in `f` (or the register it says),
    /// when it is an immediate. An exact 0 is not one: it is no 0.0 in a
    /// product, a quotient or a difference.
    fn double(&mut self, i: usize, s: S, f: Fr, exact: bool) -> Fr {
        let w = &self.webs[self.web(i, s) as usize];
        if let (Loc::Float(r), Class::Flonum) = (w.loc, w.class) {
            return r;
        }
        let l = self.slow(i);
        let r = self.get(i, s, X[0]);
        let fact = self.fact(i, s);
        let (int, done) = (self.out.asm.label(), self.out.asm.label());
        if fact != Fact::Fix {
            if fact != Fact::Flo {
                self.unless_flo(r, int);
            }
            self.decode(f, r);
            if fact == Fact::Flo {
                return f;
            }
            self.a().jmp(done);
        }
        self.a().bind(int);
        if fact != Fact::Fix {
            self.unless_fix(r, l);
        }
        self.a().cmpi(r, 1);
        self.a().jcc(Cc::Eq, l);
        self.a().shi(Sh::Sar, X[2], r, 2);
        if exact {
            // Beyond 2^53 a double is not the same number.
            self.a().shi(Sh::Shl, X[3], X[2], 10);
            self.a().shi(Sh::Sar, X[3], X[3], 10);
            self.a().cmp(X[3], X[2]);
            self.a().jcc(Cc::Ne, l);
        }
        self.a().int_to_f(f, X[2]);
        self.a().bind(done);
        f
    }

    fn jump_if(&mut self, i: usize, c: Cc, neg: bool, t: u32) {
        let l = self.to(i, t as usize);
        self.a().jcc(c.when(!neg), l);
    }

    fn ins(&mut self, i: usize, ins: &I) {
        let slow = |g: &mut Self| g.slow(i);
        match *ins {
            I::Mov(_, a) | I::Op1 { op: O1::Identity, a, .. } => self.copy(i, a),
            I::Const(_, v) => self.constant(i, v.0),
            I::Raw(_, v) => self.constant(i, v),
            I::Jmp(t) => {
                let l = self.to(i, t as usize);
                if self.pcs.get(i + 1) != Some(&(t as usize)) {
                    self.a().jmp(l);
                }
            }
            I::Loop(t) => {
                let l = slow(self);
                self.a().ld32(X[0], T, offset_of!(Thread, poll) as i32);
                self.a().cmpi(X[0], 0);
                self.a().jcc(Cc::Ne, l);
                let l = self.to(i, t as usize);
                self.a().jmp(l);
            }

            // ---- branches ----
            I::BrCmpI { op, neg, a, t, imm } => {
                let r = self.get(i, a, X[0]);
                self.fix(i, a, r);
                self.a().cmpi(r, tagged(imm as i64).unwrap() + 1);
                let c = match op {
                    CmpI::Lt => Cc::Slt,
                    CmpI::Gt => Cc::Sgt,
                    CmpI::Le => Cc::Sle,
                    CmpI::Ge => Cc::Sge,
                    CmpI::Eq => Cc::Eq,
                };
                self.jump_if(i, c, neg, t);
            }
            I::BrLt { neg, a, b, t } => self.compare(i, Cc::Slt, a, b, neg, t),
            I::BrNumEq { neg, a, b, t } => self.compare(i, Cc::Eq, a, b, neg, t),
            I::Br2 { op: B2::Le, neg, a, b, t } => self.compare(i, Cc::Sle, a, b, neg, t),
            I::Br2 { op: B2::Eqv, neg, a, b, t } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.a().cmp(x, y);
                let yes = if neg { None } else { Some(self.to(i, t as usize)) };
                let over = self.out.asm.label();
                self.a().jcc(Cc::Eq, yes.unwrap_or(over));
                // Two heap objects may still be the same number.
                self.a().alu(Op::Or, X[2], x, y);
                self.a().tsti(X[2], 7);
                let l = slow(self);
                self.a().jcc(Cc::Eq, l);
                if neg {
                    let l = self.to(i, t as usize);
                    self.a().jmp(l);
                }
                self.a().bind(over);
            }
            I::Br2 { op: op @ (B2::F64Lt | B2::F64Le | B2::F64Eq), neg, a, b, t } => {
                let (x, y) = (self.fget(i, a, FX[0]), self.fget(i, b, FX[1]));
                let c = match op {
                    B2::F64Lt => Cc::Slt,
                    B2::F64Le => Cc::Sle,
                    _ => Cc::Eq,
                };
                let l = self.to(i, t as usize);
                self.a().fjump(c, x, y, !neg, l);
            }
            I::Br2 { op: B2::Logtest, neg, a, b, t } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.fix(i, a, x);
                self.fix(i, b, y);
                self.a().alu(Op::And, X[2], x, y);
                self.a().cmpi(X[2], 1);
                self.jump_if(i, Cc::Ne, neg, t);
            }
            I::Br2 { op, neg, a, b, t } => {
                let c = match op {
                    B2::U64Lt => Cc::Ult,
                    B2::S64Lt => Cc::Slt,
                    _ => Cc::Eq,
                };
                self.cmp2(i, a, b);
                self.jump_if(i, c, neg, t);
            }
            I::BrEq { neg, a, b, t } => {
                self.cmp2(i, a, b);
                self.jump_if(i, Cc::Eq, neg, t);
            }
            I::BrConst { neg, a, t, c } => self.is_const(i, a, c.0, neg, t),
            I::BrFalse { neg, a, t } => self.is_masked(i, a, o::FALSE_MASK, FALSE, neg, t),
            I::BrImm { op, neg, a, t, imm } => {
                let r = self.get(i, a, X[0]);
                self.a().cmpi(r, imm);
                let c = match op {
                    BImm::U64Lt => Cc::Ult,
                    BImm::ImmU64Lt => Cc::Ugt,
                    BImm::U64Eq | BImm::S64Eq => Cc::Eq,
                    BImm::S64Lt => Cc::Slt,
                    BImm::ImmS64Lt => Cc::Sgt,
                };
                self.jump_if(i, c, neg, t);
            }
            I::Br1 { op, neg, a, t } => match op {
                B1::Null => self.is_masked(i, a, o::NULL_MASK, NIL, neg, t),
                B1::Nil => self.is_masked(i, a, o::LISP_FALSE_MASK, NIL, neg, t),
                B1::Undefined => self.is_const(i, a, o::UNDEFINED.0, neg, t),
                B1::Never => {
                    if neg {
                        let l = self.to(i, t as usize);
                        self.a().jmp(l);
                    }
                }
                _ => {
                    // Not of the kind: to `no`; of it: to the other side.
                    let r = self.get(i, a, X[0]);
                    let over = self.out.asm.label();
                    let to = self.to(i, t as usize);
                    let no = if neg { to } else { over };
                    match op {
                        B1::Fixnum => self.unless_fix(r, no),
                        B1::Pair => self.pair(r, no),
                        B1::Char => {
                            self.a().alui(Op::Xor, X[3], r, 4);
                            self.a().tsti(X[3], 7);
                            self.a().jcc(Cc::Ne, no);
                        }
                        B1::Flonum => {
                            // A boxed one: the stencil looks at the header.
                            let l = slow(self);
                            let yes = self.out.asm.label();
                            self.a().alui(Op::Xor, X[3], r, 6);
                            self.a().tsti(X[3], 6);
                            self.a().jcc(Cc::Eq, yes);
                            self.a().tsti(r, 7);
                            self.a().jcc(Cc::Eq, l);
                            self.a().jmp(no);
                            self.a().bind(yes);
                        }
                        B1::ExactInteger | B1::Integer | B1::Number | B1::HeapNumber => {
                            // In the heap, or a flonum that may be an
                            // integer: the stencil looks.
                            let l = slow(self);
                            let yes = self.out.asm.label();
                            self.a().tsti(r, 7);
                            self.a().jcc(Cc::Eq, l);
                            self.a().alui(Op::Xor, X[3], r, 6);
                            self.a().tsti(X[3], 6);
                            match op {
                                B1::Integer => self.a().jcc(Cc::Eq, l),
                                B1::Number => self.a().jcc(Cc::Eq, yes),
                                _ => {}
                            }
                            if op == B1::HeapNumber { self.a().jmp(no) } else { self.unless_fix(r, no) }
                            self.a().bind(yes);
                        }
                        B1::HeapObject => {
                            // Tag 0 (and not 0) or a pair's.
                            let yes = self.out.asm.label();
                            self.a().alui(Op::Sub, X[3], r, 3);
                            self.a().tsti(X[3], 7);
                            self.a().jcc(Cc::Eq, yes);
                            self.a().tsti(r, 7);
                            self.a().jcc(Cc::Ne, no);
                            self.a().cmpi(r, 0);
                            self.a().jcc(Cc::Eq, no);
                            self.a().bind(yes);
                        }
                        _ => self.header(r, 0xffff, heap_type(op).unwrap(), no),
                    }
                    if !neg {
                        self.a().jmp(to);
                    }
                    self.a().bind(over);
                }
            },

            // ---- generic arithmetic ----
            I::Add { a, b, .. } => self.arith(i, Op::Add, FOp::Add, a, b),
            I::Sub { a, b, .. } => self.arith(i, Op::Sub, FOp::Sub, a, b),
            I::Op2 { op: O2::Mul, a, b, .. } => self.arith(i, Op::Mul, FOp::Mul, a, b),
            I::Op2 { op: O2::Div, a, b, .. } => {
                // (Two fixnums make a fraction, or a fixnum.)
                if self.fact(i, a) == Fact::Fix && self.fact(i, b) == Fact::Fix {
                    let l = slow(self);
                    self.a().jmp(l);
                } else {
                    self.flonums(i, Flonums::Arith(FOp::Div, a, b));
                }
            }
            I::AddImm { a, imm, .. } | I::SubImm { a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                self.fix(i, a, r);
                let l = slow(self);
                let op = if matches!(ins, I::AddImm { .. }) { Op::Add } else { Op::Sub };
                self.a().alui_v(op, X[1], r, tagged(imm).unwrap(), l);
                self.put(i, X[1]);
            }
            I::OpI { op: OI::MulImm, a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                self.fix(i, a, r);
                let l = slow(self);
                self.a().alui(Op::Sub, X[1], r, 1);
                self.a().alui_v(Op::Mul, X[1], X[1], imm as i32, l);
                self.a().alui(Op::Or, X[1], X[1], 1);
                self.put(i, X[1]);
            }
            I::Op2 { op: op @ (O2::Quo | O2::Rem | O2::Mod), a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.fix(i, a, x);
                self.fix(i, b, y);
                let l = slow(self);
                self.a().shi(Sh::Sar, X[1], y, 2);
                // 0 raises, -1 may leave the fixnums.
                self.a().alui(Op::Add, X[3], X[1], 1);
                self.a().cmpi(X[3], 2);
                self.a().jcc(Cc::Ult, l);
                self.a().shi(Sh::Sar, X[0], x, 2);
                let (q, r) = self.a().div(X[0], X[1]);
                let v = if op == O2::Quo { q } else { r };
                if op == O2::Mod {
                    // A remainder with the wrong sign: one divisor more.
                    let over = self.out.asm.label();
                    self.a().cmpi(v, 0);
                    self.a().jcc(Cc::Eq, over);
                    self.a().alu(Op::Xor, X[3], v, X[1]);
                    self.a().cmpi(X[3], 0);
                    self.a().jcc(Cc::Sge, over);
                    self.a().alu(Op::Add, v, v, X[1]);
                    self.a().bind(over);
                }
                self.tag(v, 2, 1);
                self.put(i, v);
            }
            I::Op2 { op: op @ (O2::Logand | O2::Logior | O2::Logxor | O2::Logsub), a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.fix(i, a, x);
                self.fix(i, b, y);
                let g = self.a();
                match op {
                    O2::Logand => g.alu(Op::And, X[2], x, y),
                    O2::Logior => g.alu(Op::Or, X[2], x, y),
                    O2::Logxor => g.alu(Op::Xor, X[2], x, y),
                    _ => {
                        g.alui(Op::Xor, X[3], y, -1);
                        g.alu(Op::And, X[2], x, X[3]);
                    }
                }
                g.alui(Op::Or, X[2], X[2], 1);
                self.put(i, X[2]);
            }
            I::OpI { op: OI::RshImm, a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                self.fix(i, a, r);
                self.a().shi(Sh::Sar, X[2], r, imm.min(63) as u8);
                self.a().alui(Op::And, X[2], X[2], -4);
                self.a().alui(Op::Or, X[2], X[2], 1);
                self.put(i, X[2]);
            }
            I::OpI { op: OI::LshImm, a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                self.fix(i, a, r);
                let l = slow(self);
                self.a().alui(Op::Sub, X[1], r, 1);
                self.a().shi(Sh::Shl, X[2], X[1], imm as u8);
                self.a().shi(Sh::Sar, X[3], X[2], imm as u8);
                self.a().cmp(X[3], X[1]);
                self.a().jcc(Cc::Ne, l);
                self.a().alui(Op::Or, X[2], X[2], 1);
                self.put(i, X[2]);
            }
            I::Op2 { op: O2::Lsh, a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.fix(i, a, x);
                self.shift_count(i, y);
                let l = slow(self);
                self.a().alui(Op::Sub, X[0], x, 1);
                self.a().shift(Sh::Shl, X[2], X[0], y);
                self.a().shift(Sh::Sar, X[3], X[2], y);
                self.a().cmp(X[3], X[0]);
                self.a().jcc(Cc::Ne, l);
                self.a().alui(Op::Or, X[2], X[2], 1);
                self.put(i, X[2]);
            }
            I::Op2 { op: O2::Rsh, a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.fix(i, a, x);
                self.shift_count(i, y);
                self.a().shift(Sh::Sar, X[2], x, y);
                self.a().alui(Op::And, X[2], X[2], -4);
                self.a().alui(Op::Or, X[2], X[2], 1);
                self.put(i, X[2]);
            }

            // ---- raw words ----
            I::Op2 { op: op @ (O2::UAdd | O2::SAdd | O2::USub | O2::SSub | O2::UMul | O2::SMul | O2::ULogand | O2::ULogior | O2::ULogxor), a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                let d = self.dst(i, X[0]);
                let op = match op {
                    O2::UAdd | O2::SAdd => Op::Add,
                    O2::USub | O2::SSub => Op::Sub,
                    O2::UMul | O2::SMul => Op::Mul,
                    O2::ULogand => Op::And,
                    O2::ULogior => Op::Or,
                    _ => Op::Xor,
                };
                self.a().alu(op, d, x, y);
                self.put(i, d);
            }
            I::Op2 { op: O2::ULogsub, a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.a().alui(Op::Xor, X[3], y, -1);
                self.a().alu(Op::And, X[0], x, X[3]);
                self.put(i, X[0]);
            }
            I::Op2 { op: op @ (O2::URsh | O2::ULsh | O2::SRsh), a, b, .. } => {
                let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
                self.shift_count(i, y);
                let op = match op {
                    O2::URsh => Sh::Shr,
                    O2::ULsh => Sh::Shl,
                    _ => Sh::Sar,
                };
                self.a().shift(op, X[2], x, y);
                self.put(i, X[2]);
            }
            I::OpI { op: op @ (OI::UAddImm | OI::SAddImm | OI::USubImm | OI::SSubImm | OI::UMulImm | OI::SMulImm), a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                let d = self.dst(i, X[0]);
                let (op, imm) = match op {
                    OI::UAddImm | OI::SAddImm => (Op::Add, imm),
                    OI::USubImm | OI::SSubImm => (Op::Add, -imm),
                    _ => (Op::Mul, imm),
                };
                self.a().alui(op, d, r, imm as i32);
                self.put(i, d);
            }
            I::OpI { op: op @ (OI::URshImm | OI::ULshImm | OI::SRshImm), a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                let d = self.dst(i, X[0]);
                let op = match op {
                    OI::URshImm => Sh::Shr,
                    OI::ULshImm => Sh::Shl,
                    _ => Sh::Sar,
                };
                self.a().shi(op, d, r, imm as u8 & 63);
                self.put(i, d);
            }

            // ---- floats ----
            I::Op2 { op: op @ (O2::FAdd | O2::FSub | O2::FMul | O2::FDiv), a, b, .. } => {
                let (x, y) = (self.fget(i, a, FX[0]), self.fget(i, b, FX[1]));
                let d = self.fdst(i, FX[0]);
                let op = match op {
                    O2::FAdd => FOp::Add,
                    O2::FSub => FOp::Sub,
                    O2::FMul => FOp::Mul,
                    _ => FOp::Div,
                };
                self.a().fop(op, d, x, y);
                self.fput(i, d);
            }
            I::Op1 { op: O1::FSqrt, a, .. } => {
                let x = self.fget(i, a, FX[0]);
                let d = self.fdst(i, FX[0]);
                self.a().fsqrt(d, x);
                self.fput(i, d);
            }
            I::Op1 { op: O1::FAbs, a, .. } => {
                let r = self.get(i, a, X[0]);
                self.a().shi(Sh::Shl, X[0], r, 1);
                self.a().shi(Sh::Shr, X[0], X[0], 1);
                self.put(i, X[0]);
            }

            // ---- conversions ----
            I::Op1 { op: O1::S64ToF64, a, .. } => {
                let r = self.get(i, a, X[0]);
                let d = self.fdst(i, FX[0]);
                self.a().int_to_f(d, r);
                self.fput(i, d);
            }
            I::Op1 { op: O1::ScmToF64, a, .. } if matches!((self.webs[self.web(i, a) as usize].loc, self.webs[self.web(i, a) as usize].class), (Loc::Float(_), Class::Flonum)) => {
                let x = self.double(i, a, FX[0], false);
                self.fput(i, x);
            }
            I::Op1 { op: O1::ScmToF64, a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                if self.fact(i, a) == Fact::Fix {
                    self.a().shi(Sh::Sar, X[0], r, 2);
                    self.a().int_to_f(FX[0], X[0]);
                } else {
                    if self.fact(i, a) != Fact::Flo {
                        self.unless_flo(r, l);
                    }
                    self.decode(FX[0], r);
                }
                self.fput(i, FX[0]);
            }
            I::Op1 { op: O1::F64ToScm, a, .. } => {
                let x = self.fget(i, a, FX[0]);
                let l = slow(self);
                self.encode(i, x, l);
            }
            I::Op1 { op: op @ (O1::UntagFixnum | O1::ScmToS64 | O1::ScmToU64Truncate | O1::ScmToU64), a, .. } => {
                let r = self.get(i, a, X[0]);
                if op != O1::UntagFixnum {
                    self.fix(i, a, r);
                }
                if op == O1::ScmToU64 {
                    let l = slow(self);
                    self.a().cmpi(r, 0);
                    self.a().jcc(Cc::Slt, l);
                }
                let d = self.dst(i, X[0]);
                self.a().shi(Sh::Sar, d, r, 2);
                self.put(i, d);
            }
            I::Op1 { op: O1::TagFixnum, a, .. } => self.retag(i, a, 2, 1),
            I::Op1 { op: O1::TagChar, a, .. } => self.retag(i, a, 3, 4),
            I::Op1 { op: O1::S64ToScm, a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.a().shi(Sh::Shl, X[1], r, 2);
                self.a().shi(Sh::Sar, X[2], X[1], 2);
                self.a().cmp(X[2], r);
                self.a().jcc(Cc::Ne, l);
                self.a().alui(Op::Or, X[1], X[1], 1);
                self.put(i, X[1]);
            }
            I::Op1 { op: O1::U64ToScm, a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.a().shi(Sh::Shr, X[1], r, 61);
                self.a().cmpi(X[1], 0);
                self.a().jcc(Cc::Ne, l);
                self.retag(i, a, 2, 1);
            }
            I::Op1 { op: O1::UntagChar, a, .. } => {
                let r = self.get(i, a, X[0]);
                let d = self.dst(i, X[0]);
                self.a().shi(Sh::Shr, d, r, 3);
                self.put(i, d);
            }
            I::Op1 { op: O1::CharToInteger, a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.a().alui(Op::Xor, X[3], r, 4);
                self.a().tsti(X[3], 7);
                self.a().jcc(Cc::Ne, l);
                // (c << 3 | 4) to (c << 2 | 1).
                self.a().shi(Sh::Shr, X[0], r, 1);
                self.a().alui(Op::Xor, X[0], X[0], 3);
                self.put(i, X[0]);
            }
            I::Op1 { op: O1::IntegerToChar, a, .. } => {
                let r = self.get(i, a, X[0]);
                self.fix(i, a, r);
                let l = slow(self);
                self.a().cmpi(r, 0xd800 << 2);
                self.a().jcc(Cc::Uge, l);
                self.a().shi(Sh::Shl, X[0], r, 1);
                self.a().alui(Op::Add, X[0], X[0], 2);
                self.put(i, X[0]);
            }

            // ---- objects ----
            I::Op1 { op: op @ (O1::Car | O1::Cdr), a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.pair(r, l);
                let d = self.dst(i, X[0]);
                self.a().ld(d, r, if op == O1::Car { -3 } else { 5 });
                self.put(i, d);
            }
            I::Op1 { op: op @ (O1::VarRef | O1::VarRefChecked), a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.header(r, 0xffff, o::T_VARIABLE, l);
                self.a().ld(X[0], r, 8);
                if op == O1::VarRefChecked {
                    self.a().cmpi(X[0], o::UNDEFINED.0 as i32);
                    self.a().jcc(Cc::Eq, l);
                }
                self.put(i, X[0]);
            }
            I::Op1 { op: O1::StructVtable, a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.header(r, 0xffff, o::T_STRUCT, l);
                self.a().ld(X[0], r, 8);
                self.put(i, X[0]);
            }
            I::Op1 { op: O1::VectorLength, a, .. } if self.holds(i, a, o::T_VECTOR).is_some() => {
                let (_, len) = self.holds(i, a, o::T_VECTOR).unwrap();
                self.a().mov(X[0], len);
                self.tag(X[0], 2, 1);
                self.put(i, X[0]);
            }
            I::Op1 { op: O1::VectorLength, a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.header(r, 0xffff, o::T_VECTOR, l);
                self.a().ld32(X[0], r, 4);
                self.tag(X[0], 2, 1);
                self.put(i, X[0]);
            }
            I::Op1 { op: O1::StringLength, a, .. } => {
                let Some((_, len)) = self.holds(i, a, o::T_STRING) else { return self.string_length(i, a) };
                let (from, back) = self.otherwise(i, LateKind::StringLength(a));
                self.a().cmpi(len, 0);
                self.a().jcc(Cc::Eq, from);
                self.a().mov(X[0], len);
                self.tag(X[0], 2, 1);
                self.put(i, X[0]);
                self.a().bind(back);
            }
            I::Op1 { op: op @ (O1::BvLength | O1::BvPointer), a, .. } => {
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                self.header(r, 0xffff, crate::runtime::bytevectors::ty(), l);
                if op == O1::BvLength {
                    self.a().ld(X[0], r, 8);
                    self.put(i, X[0]);
                } else {
                    self.data(X[2], r, l);
                    self.put(i, X[2]);
                }
            }
            I::Op2 { op, a, b, .. } if bv_ref(op).is_some() => {
                let (bits, signed, float) = bv_ref(op).unwrap();
                let ix = self.get(i, b, X[1]);
                let p = self.element(i, a, ix, bits, 0xffff);
                if float {
                    let d = self.fdst(i, FX[0]);
                    self.a().fldx(d, p, ix, bits);
                    self.fput(i, d);
                } else {
                    let d = self.dst(i, X[0]);
                    self.a().ldx(d, p, ix, bits, signed);
                    self.put(i, d);
                }
            }
            I::Set3 { op, a, b, c } if bv_set(op).is_some() => {
                let (bits, float) = bv_set(op).unwrap();
                let ix = self.get(i, b, X[1]);
                let p = self.element(i, a, ix, bits, 0x1ffff);
                if float {
                    let v = self.fget(i, c, FX[0]);
                    self.a().fstx(v, p, ix, bits);
                } else {
                    let v = self.get(i, c, X[3]);
                    self.a().stx(v, p, ix, bits);
                }
            }
            I::Op2 { op: op @ (O2::VectorRef | O2::StructRef), a, b, .. } => {
                let ix = self.get(i, b, X[1]);
                let (r, off) = self.indexed(i, a, b, ix, op == O2::StructRef, 0xffff);
                let d = self.dst(i, X[0]);
                self.a().ld8x(d, r, X[2], off);
                self.put(i, d);
            }
            I::Set3 { op: op @ (O3Set::VectorSet | O3Set::StructSet), a, b, c } => {
                self.no_barrier(i, a, c);
                let ix = self.get(i, b, X[1]);
                let st = op == O3Set::StructSet;
                let (r, off) = self.indexed(i, a, b, ix, st, if st { 0xffff } else { 0x1ffff });
                let v = self.get(i, c, X[3]);
                self.a().st8x(v, r, X[2], off);
            }
            I::Op2 { op: O2::StringRef, a, b, .. } => {
                let Some((data, len)) = self.holds(i, a, o::T_STRING) else { return self.string_ref(i, a, b) };
                let (from, back) = self.otherwise(i, LateKind::StringRef(a, b));
                self.index(i, b);
                self.a().cmp(X[1], len);
                self.a().jcc(Cc::Uge, from);
                self.a().ldx(X[0], data, X[1], 8, false);
                self.tag(X[0], 3, 4);
                self.put(i, X[0]);
                self.a().bind(back);
            }
            I::Set3 { op: _, a, b, c } => {
                // StringSet.
                let Some((data, len)) = self.holds(i, a, o::T_STRING) else { return self.string_set(i, a, b, c) };
                let (from, back) = self.otherwise(i, LateKind::StringSet(a, b, c));
                self.index(i, b);
                self.a().cmp(X[1], len);
                self.a().jcc(Cc::Uge, from);
                self.ascii_char(i, c);
                self.a().stx(X[3], data, X[1], 8);
                self.a().bind(back);
            }
            I::OpI { op: OI::FreeRef, a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                let d = self.dst(i, X[0]);
                self.a().ld(d, r, 8 * (2 + imm as i32));
                self.put(i, d);
            }
            I::OpI { op: OI::PairRef, a, imm, .. } => {
                let r = self.get(i, a, X[0]);
                let d = self.dst(i, X[0]);
                self.a().ld(d, r, 8 * imm as i32 - 3);
                self.put(i, d);
            }
            I::OpI { op: op @ (OI::VectorRefImm | OI::StructRefImm), a, imm, .. } => {
                let (r, off) = self.field(i, a, op == OI::StructRefImm, imm as i32, 0xffff);
                let d = self.dst(i, X[0]);
                self.a().ld(d, r, off);
                self.put(i, d);
            }
            I::SetI { op, a, b, imm } => {
                self.no_barrier(i, a, b);
                let st = op == OISet::StructSetImm;
                let (r, off) = self.field(i, a, st, imm as i32, if st { 0xffff } else { 0x1ffff });
                let v = self.get(i, b, X[1]);
                self.a().publish(v, r, off);
            }
            I::Set2 { op, a, b } => {
                self.no_barrier(i, a, b);
                let r = self.get(i, a, X[0]);
                let l = slow(self);
                let off = match op {
                    O2Set::VarSet => {
                        self.header(r, 0xffff, o::T_VARIABLE, l);
                        8
                    }
                    _ => {
                        self.pair(r, l);
                        if op == O2Set::SetCar { -3 } else { 5 }
                    }
                };
                let v = self.get(i, b, X[1]);
                self.a().publish(v, r, off);
            }
            I::Op2 { op: O2::Cons, a, b, .. } => {
                let alloc = (offset_of!(Thread, mutator) + offset_of!(crate::heap::Mutator, local)) as i32;
                let l = slow(self);
                self.a().ld(X[0], T, alloc);
                self.a().ld(X[1], T, alloc + 8);
                self.a().alui(Op::Add, X[2], X[0], 16);
                self.a().cmp(X[2], X[1]);
                self.a().jcc(Cc::Ugt, l);
                self.a().st(X[2], T, alloc);
                let v = self.get(i, a, X[1]);
                self.a().st(v, X[0], 0);
                let v = self.get(i, b, X[1]);
                self.a().st(v, X[0], 8);
                self.a().alui(Op::Add, X[0], X[0], 3);
                self.put(i, X[0]);
            }
            _ => unreachable!("`supported` let {:?} in", ins),
        }
    }

    fn copy(&mut self, i: usize, a: S) {
        let (w, d) = (&self.webs[self.web(i, a) as usize], &self.webs[self.def[i] as usize]);
        // Doubles stay doubles when both sides mean the same by them.
        let doubles = |c: Class| w.class == c && d.class == c;
        if matches!(w.loc, Loc::Float(_)) && (doubles(Class::Float) || doubles(Class::Flonum) && d.loc != Loc::Frame) {
            let r = self.fget(i, a, FX[0]);
            self.fput(i, r);
        } else {
            let d = self.dst(i, X[0]);
            let r = self.get(i, a, d);
            self.put(i, r);
        }
    }
    fn constant(&mut self, i: usize, v: u64) {
        let d = self.dst(i, X[0]);
        self.a().movi(d, v as i64);
        self.put(i, d);
    }
    /// r = r << n | tag.
    fn tag(&mut self, r: R, n: u8, tag: i32) {
        self.a().shi(Sh::Shl, r, r, n);
        self.a().alui(Op::Add, r, r, tag);
    }
    fn retag(&mut self, i: usize, a: S, n: u8, tag: i32) {
        let r = self.get(i, a, X[0]);
        let d = self.dst(i, X[0]);
        self.a().shi(Sh::Shl, d, r, n);
        self.a().alui(Op::Add, d, d, tag);
        self.put(i, d);
    }
    fn cmp2(&mut self, i: usize, a: S, b: S) {
        let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
        self.a().cmp(x, y);
    }
    fn is_const(&mut self, i: usize, a: S, v: u64, neg: bool, t: u32) {
        let r = self.get(i, a, X[0]);
        match i32::try_from(v as i64) {
            Ok(k) => self.a().cmpi(r, k),
            Err(_) => {
                self.a().movi(X[1], v as i64);
                self.a().cmp(r, X[1]);
            }
        }
        self.jump_if(i, Cc::Eq, neg, t);
    }
    fn is_masked(&mut self, i: usize, a: S, mask: u64, v: Value, neg: bool, t: u32) {
        let r = self.get(i, a, X[0]);
        self.a().alui(Op::Or, X[1], r, mask as i32);
        self.a().cmpi(X[1], (v.0 | mask) as i32);
        self.jump_if(i, Cc::Eq, neg, t);
    }
    /// Shift counts past the word go to the stencil.
    fn shift_count(&mut self, i: usize, r: R) {
        let l = self.slow(i);
        self.a().cmpi(r, 64);
        self.a().jcc(Cc::Uge, l);
    }

    /// Whether one of the two is known to be a flonum.
    fn flonum(&self, i: usize, a: S, b: S) -> bool {
        self.fact(i, a) == Fact::Flo || self.fact(i, b) == Fact::Flo
    }
    /// Slots `a` and `b` in registers, when both are fixnums; else to `other`.
    fn fixnums(&mut self, i: usize, a: S, b: S, other: Lab) -> (R, R) {
        let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
        match (self.fact(i, a), self.fact(i, b)) {
            (Fact::Fix, Fact::Fix) => {}
            (Fact::Fix, _) => self.unless_fix(y, other),
            (_, Fact::Fix) => self.unless_fix(x, other),
            _ => {
                // Both tags at once: 01 in both.
                self.a().alui(Op::Sub, X[2], x, 1);
                self.a().alui(Op::Sub, X[3], y, 1);
                self.a().alu(Op::Or, X[3], X[2], X[3]);
                self.a().tsti(X[3], 3);
                self.a().jcc(Cc::Ne, other);
            }
        }
        (x, y)
    }

    fn arith(&mut self, i: usize, op: Op, fop: FOp, a: S, b: S) {
        let kind = Flonums::Arith(fop, a, b);
        if self.flonum(i, a, b) {
            self.flonums(i, kind);
        } else {
            let (from, back) = self.otherwise(i, LateKind::Flonums(kind));
            let (x, y) = self.fixnums(i, a, b, from);
            let l = self.slow(i);
            if op == Op::Mul {
                self.a().alui(Op::Sub, X[2], x, 1);
                self.a().shi(Sh::Sar, X[3], y, 2);
                self.a().alu_v(Op::Mul, X[1], X[2], X[3], l);
                self.a().alui(Op::Or, X[2], X[1], 1);
            } else {
                self.a().alui(Op::Sub, X[3], y, 1);
                self.a().alu_v(op, X[2], x, X[3], l);
            }
            self.put(i, X[2]);
            self.a().bind(back);
        }
    }

    fn compare(&mut self, i: usize, c: Cc, a: S, b: S, neg: bool, t: u32) {
        let kind = Flonums::Cmp(c, a, b, neg, t as usize);
        if self.flonum(i, a, b) {
            self.flonums(i, kind);
        } else {
            let (from, back) = self.otherwise(i, LateKind::Flonums(kind));
            let (x, y) = self.fixnums(i, a, b, from);
            self.a().cmp(x, y);
            self.jump_if(i, c, neg, t);
            self.a().bind(back);
        }
    }

    fn late(&mut self, l: Late) {
        self.a().bind(l.from);
        match l.kind {
            LateKind::Flonums(op) => self.flonums(l.i, op),
            LateKind::StringLength(a) => self.string_length(l.i, a),
            LateKind::StringRef(a, b) => self.string_ref(l.i, a, b),
            LateKind::StringSet(a, b, c) => self.string_set(l.i, a, b, c),
        }
        self.a().jmp(l.back);
    }
    /// Labels of the late case `kind` of `i`: its code, and where that
    /// goes on.
    fn otherwise(&mut self, i: usize, kind: LateKind) -> (Lab, Lab) {
        let (from, back) = (self.out.asm.label(), self.out.asm.label());
        self.late.push(Late { from, back, i, kind });
        (from, back)
    }

    /// A generic operation when both operands are immediate flonums.
    fn flonums(&mut self, i: usize, kind: Flonums) {
        let (Flonums::Arith(_, a, b) | Flonums::Cmp(_, a, b, ..)) = kind;
        let l = self.slow(i);
        let go = self.out.asm.label();
        if !self.flonum(i, a, b) {
            // Most often both are flonums: one test for the two.
            let (x, y) = (self.get(i, a, X[0]), self.get(i, b, X[1]));
            let mixed = self.out.asm.label();
            self.a().alu(Op::And, X[2], x, y);
            self.unless_flo(X[2], mixed);
            self.decode(FX[0], x);
            if a != b {
                self.decode(FX[1], y);
            }
            self.a().jmp(go);
            // Else one is (or this is no operation on doubles).
            self.a().bind(mixed);
            self.a().alu(Op::Or, X[2], x, y);
            self.a().tsti(X[2], 2);
            self.a().jcc(Cc::Eq, l);
        }
        let exact = matches!(kind, Flonums::Cmp(..));
        let x = self.double(i, a, FX[0], exact);
        let y = if a == b { x } else { self.double(i, b, FX[1], exact) };
        self.a().bind(go);
        match kind {
            Flonums::Arith(op, ..) => {
                self.a().fop(op, FX[0], x, y);
                self.encode(i, FX[0], l);
            }
            Flonums::Cmp(c, _, _, neg, t) => {
                let l = self.to(i, t);
                self.a().fjump(c, x, y, !neg, l);
            }
        }
    }

    /// The object in slot `a` is a vector or structure, `ix` (slot `b`) an
    /// index in it: its address, and the offset of element 0; the index
    /// is in X[2].
    fn indexed(&mut self, i: usize, a: S, b: S, ix: R, st: bool, mask: i32) -> (R, i32) {
        self.fix(i, b, ix);
        let l = self.slow(i);
        let (r, len) = self.object(i, a, st, mask);
        let g = self.a();
        g.shi(Sh::Sar, X[2], ix, 2);
        g.cmp(X[2], len);
        g.jcc(Cc::Uge, l);
        (r, if st { 16 } else { 8 })
    }
    /// The same for a constant index: the offset is the element's.
    fn field(&mut self, i: usize, a: S, st: bool, k: i32, mask: i32) -> (R, i32) {
        let l = self.slow(i);
        let (r, len) = self.object(i, a, st, mask);
        self.a().cmpi(len, k);
        self.a().jcc(Cc::Ule, l);
        (r, 8 * (1 + k + st as i32))
    }
    /// The vector or structure in slot `a` and how many elements it has.
    fn object(&mut self, i: usize, a: S, st: bool, mask: i32) -> (R, R) {
        let ty = if st { o::T_STRUCT } else { o::T_VECTOR };
        if let Some(h) = self.holds(i, a, ty) {
            return h;
        }
        let l = self.slow(i);
        let r = self.get(i, a, X[0]);
        self.header(r, mask, ty, l);
        self.a().ld32(X[3], r, 4);
        if st {
            // The vtable is counted.
            self.a().alui(Op::Sub, X[3], X[3], 1);
        }
        (r, X[3])
    }
    /// The bytevector in slot `a` holds a `bits` wide element at byte
    /// `ix`: where its data is.
    fn element(&mut self, i: usize, a: S, ix: R, bits: u8, mask: i32) -> R {
        let l = self.slow(i);
        let size = bits as i32 / 8;
        // 0 <= ix <= length - size.
        if let Some((data, len)) = self.holds(i, a, crate::runtime::bytevectors::ty()) {
            let g = self.a();
            g.alui(Op::Sub, X[3], len, size);
            g.cmp(ix, X[3]);
            g.jcc(Cc::Ugt, l);
            return data;
        }
        let r = self.get(i, a, X[0]);
        self.header(r, mask, crate::runtime::bytevectors::ty(), l);
        self.data(X[2], r, l);
        let g = self.a();
        g.ld(X[3], r, 8);
        g.alui(Op::Sub, X[3], X[3], size);
        g.cmpi(X[3], 0);
        g.jcc(Cc::Slt, l);
        g.cmp(ix, X[3]);
        g.jcc(Cc::Ugt, l);
        X[2]
    }
    /// The data address of the bytevector in `r` (runtime/bytevectors.rs).
    fn data(&mut self, d: R, r: R, l: Lab) {
        let g = self.a();
        g.ld(X[3], r, 32);
        g.cmpi(X[3], 1);
        g.jcc(Cc::Ne, l);
        let out = g.label();
        g.ld(d, r, 24);
        g.cmpi(d, 0);
        g.jcc(Cc::Ne, out);
        g.alui(Op::Add, d, r, 40);
        g.bind(out);
    }
    /// What to hold of the string in X[0]. Characters at their index (an
    /// ASCII string, whole or shared): where character 0 is, and how many.
    /// Otherwise the length is 0, and the first word is the buffer of a
    /// whole string with an index table, or 0 (`locate` finds the rest).
    fn plain(&mut self, data: R, len: R) {
        let (whole, go, ascii, done) = (self.a().label(), self.a().label(), self.a().label(), self.a().label());
        self.flag(X[0], o::F_SHARED, whole, Cc::Eq);
        let g = self.a();
        g.ld(len, X[0], 8);
        g.ld(data, X[0], 24);
        g.ld(X[0], X[0], 16);
        g.ld(X[0], X[0], 8);
        g.movi(X[1], 0);
        g.jmp(go);
        g.bind(whole);
        g.movi(data, 0);
        g.ld(X[0], X[0], 8);
        g.ld32(len, X[0], 12);
        g.mov(X[1], X[0]);
        g.bind(go);
        // Word 1: byte length | character count << 32, equal for ASCII.
        g.ld32(X[2], X[0], 8);
        g.ld32(X[3], X[0], 12);
        g.cmp(X[2], X[3]);
        g.jcc(Cc::Eq, ascii);
        g.movi(len, 0);
        g.mov(data, X[1]);
        self.flag(X[0], o::F_WIDE, done, Cc::Eq);
        let g = self.a();
        g.movi(data, 0);
        g.jmp(done);
        g.bind(ascii);
        g.alu(Op::Add, data, data, X[0]);
        g.alui(Op::Add, data, data, 16);
        g.cmpi(len, 0);
        g.jcc(Cc::Ne, done);
        g.movi(data, 0);
        g.bind(done);
    }
    /// To `l` when the object in `r` has header flag `f` (`c`: Ne) or not (Eq).
    fn flag(&mut self, r: R, f: u64, l: Lab, c: Cc) {
        let g = self.a();
        g.ld32(X[3], r, 0);
        g.shi(Sh::Shr, X[3], X[3], f.trailing_zeros() as u8);
        g.tsti(X[3], 1);
        g.jcc(c, l);
    }
    fn string_length(&mut self, i: usize, a: S) {
        let l = self.slow(i);
        let r = self.get(i, a, X[0]);
        self.a().mov(X[0], r);
        self.header(X[0], 0xffff, o::T_STRING, l);
        let (whole, go) = (self.a().label(), self.a().label());
        self.flag(X[0], o::F_SHARED, whole, Cc::Eq);
        let g = self.a();
        g.ld(X[0], X[0], 8);
        g.jmp(go);
        g.bind(whole);
        g.ld(X[0], X[0], 8);
        g.ld32(X[0], X[0], 12);
        g.bind(go);
        self.tag(X[0], 2, 1);
        self.put(i, X[0]);
    }
    /// Character X[1] of the string in slot `a`, whatever its form:
    /// 16 bytes before the character is X[0]. In a wide string it is a
    /// 32-bit word, and the code goes to `wide`. (`object::View::locate`.)
    fn locate(&mut self, i: usize, a: S, mask: i32, wide: Lab) {
        let l = self.slow(i);
        let (whole, ascii, any, table) = (self.a().label(), self.a().label(), self.a().label(), self.a().label());
        if let Some((data, len)) = self.holds(i, a, o::T_STRING) {
            let g = self.a();
            // An index past the end of an ASCII string.
            g.cmpi(len, 0);
            g.jcc(Cc::Ne, l);
            g.cmpi(data, 0);
            g.jcc(Cc::Eq, any);
            g.mov(X[0], data);
            g.ld32(X[2], X[0], 8);
            g.ld32(X[3], X[0], 12);
            g.cmp(X[1], X[3]);
            g.jcc(Cc::Ult, table);
            g.jmp(l);
        }
        self.a().bind(any);
        let r = self.get(i, a, X[0]);
        self.a().mov(X[0], r);
        self.header(X[0], mask, o::T_STRING, l);
        self.flag(X[0], o::F_SHARED, whole, Cc::Eq);
        let g = self.a();
        g.ld(X[3], X[0], 8);
        g.cmp(X[1], X[3]);
        g.jcc(Cc::Uge, l);
        g.ld(X[3], X[0], 24);
        g.alu(Op::Add, X[1], X[1], X[3]);
        g.ld(X[0], X[0], 16);
        g.bind(whole);
        g.ld(X[0], X[0], 8);
        g.ld32(X[2], X[0], 8);
        g.ld32(X[3], X[0], 12);
        g.cmp(X[1], X[3]);
        g.jcc(Cc::Uge, l);
        g.cmp(X[2], X[3]);
        g.jcc(Cc::Eq, ascii);
        self.flag(X[0], o::F_WIDE, wide, Cc::Ne);
        // The table entry of the character's block (`utf8::locate`).
        let g = self.a();
        g.bind(table);
        g.alui(Op::Add, X[2], X[2], 7);
        g.alui(Op::And, X[2], X[2], -8);
        g.alu(Op::Add, X[2], X[2], X[0]);
        g.shi(Sh::Shr, X[3], X[1], 6);
        g.alui(Op::Mul, X[3], X[3], size_of::<Entry>() as i32);
        g.alu(Op::Add, X[2], X[2], X[3]);
        let at = |field: usize| 16 + field as i32;
        g.ld32(X[3], X[2], at(offset_of!(Entry, extra)));
        g.alu(Op::Add, X[0], X[0], X[3]);
        g.ld(X[3], X[2], at(offset_of!(Entry, hi)));
        g.shift(Sh::Shr, X[3], X[3], X[1]);
        g.popcnt(X[3]);
        g.shi(Sh::Shl, X[3], X[3], 1);
        g.alu(Op::Sub, X[0], X[0], X[3]);
        g.ld(X[2], X[2], at(offset_of!(Entry, lo)));
        g.shift(Sh::Shr, X[2], X[2], X[1]);
        g.popcnt(X[2]);
        g.alu(Op::Sub, X[0], X[0], X[2]);
        g.bind(ascii);
        g.alu(Op::Add, X[0], X[0], X[1]);
    }
    /// The address of character X[1] of the wide buffer X[0], less 16.
    fn wide(&mut self) {
        self.a().shi(Sh::Shl, X[1], X[1], 2);
        self.a().alu(Op::Add, X[0], X[0], X[1]);
    }
    /// `string-ref` of any string (`utf8::decode`).
    fn string_ref(&mut self, i: usize, a: S, b: S) {
        let l = self.slow(i);
        let (wide, two, three, check, done) = (self.a().label(), self.a().label(), self.a().label(), self.a().label(), self.a().label());
        self.index(i, b);
        self.locate(i, a, 0xffff, wide);
        // The bits of the first byte, then six of each of the others.
        let more = |g: &mut Asm, bits: i32, n: i32| {
            g.alui(Op::And, X[3], X[3], bits);
            for k in 1..=n {
                g.shi(Sh::Shl, X[3], X[3], 6);
                g.ld8(X[2], X[0], 16 + k);
                g.alui(Op::And, X[2], X[2], 0x3f);
                g.alu(Op::Or, X[3], X[3], X[2]);
            }
        };
        let g = self.a();
        g.ld8(X[3], X[0], 16);
        g.cmpi(X[3], 0x80);
        g.jcc(Cc::Ult, done);
        g.cmpi(X[3], 0xe0);
        g.jcc(Cc::Ult, two);
        g.cmpi(X[3], 0xf0);
        g.jcc(Cc::Ult, three);
        more(g, 0x07, 3);
        g.cmpi(X[3], 0x110000);
        g.jcc(Cc::Uge, l);
        g.jmp(check);
        g.bind(three);
        more(g, 0x0f, 2);
        // A reader that races a writer can see bytes that are no character.
        g.bind(check);
        g.alui(Op::Sub, X[2], X[3], 0xd800);
        g.cmpi(X[2], 0x800);
        g.jcc(Cc::Ult, l);
        g.jmp(done);
        g.bind(two);
        more(g, 0x1f, 1);
        g.jmp(done);
        g.bind(wide);
        self.wide();
        self.a().ld32(X[3], X[0], 16);
        self.a().bind(done);
        self.tag(X[3], 3, 4);
        self.put(i, X[3]);
    }
    /// `string-set!` of any string, when the width of the character stays:
    /// ASCII for ASCII, or anything in a wide string.
    fn string_set(&mut self, i: usize, a: S, b: S, c: S) {
        let l = self.slow(i);
        let (wide, done) = (self.a().label(), self.a().label());
        self.index(i, b);
        self.locate(i, a, 0x1ffff, wide);
        let g = self.a();
        g.ld8(X[3], X[0], 16);
        g.cmpi(X[3], 0x80);
        g.jcc(Cc::Uge, l);
        g.mov(X[2], X[0]);
        g.movi(X[1], 16);
        self.ascii_char(i, c);
        self.a().stx(X[3], X[2], X[1], 8);
        self.a().jmp(done);
        self.a().bind(wide);
        self.wide();
        self.a().mov(X[2], X[0]);
        self.a().movi(X[1], 16);
        self.char(i, c);
        self.a().shi(Sh::Shr, X[3], X[3], 3);
        self.a().stx(X[3], X[2], X[1], 32);
        self.a().bind(done);
    }
    /// The index in slot `b`, as a number, to X[1].
    fn index(&mut self, i: usize, b: S) {
        let ix = self.get(i, b, X[1]);
        self.fix(i, b, ix);
        self.a().shi(Sh::Sar, X[1], ix, 2);
    }
    /// The character in slot `c`, as a value, to X[3]. (Changes X[0].)
    fn char(&mut self, i: usize, c: S) {
        let l = self.slow(i);
        let v = self.get(i, c, X[3]);
        let g = self.a();
        g.mov(X[3], v);
        g.alui(Op::Xor, X[0], X[3], 4);
        g.tsti(X[0], 7);
        g.jcc(Cc::Ne, l);
    }
    /// The ASCII character in slot `c`, as a byte, to X[3].
    fn ascii_char(&mut self, i: usize, c: S) {
        let l = self.slow(i);
        self.char(i, c);
        self.a().cmpi(X[3], 0x80 << 3);
        self.a().jcc(Cc::Uge, l);
        self.a().shi(Sh::Shr, X[3], X[3], 3);
    }
    /// The write barrier (`heap::barrier_gate`): the stencil makes a store
    /// of heap object `x` into an object `a` behind the gate.
    fn no_barrier(&mut self, i: usize, a: S, x: S) {
        let l = self.slow(i);
        let done = self.a().label();
        let object = self.a().label();
        let gate = |g: &mut Self, word: i32| {
            g.a().movi(X[3], crate::heap::barrier_gate() as i64);
            g.a().ld(X[3], X[3], 8 * word);
        };
        let r = self.get(i, a, X[0]);
        gate(self, 0);
        self.a().alu(Op::Sub, X[2], r, X[3]);
        gate(self, 1);
        self.a().cmp(X[2], X[3]);
        self.a().jcc(Cc::Uge, done);
        let v = self.get(i, x, X[1]);
        self.a().tsti(v, 7);
        self.a().jcc(Cc::Eq, object);
        self.a().alui(Op::Xor, X[0], v, 3);
        self.a().tsti(X[0], 7);
        self.a().jcc(Cc::Ne, done);
        self.a().bind(object);
        gate(self, 2);
        self.a().cmp(X[2], X[3]);
        self.a().jcc(Cc::Uge, l);
        gate(self, 3);
        self.a().shi(Sh::Shr, X[2], X[2], 4);
        self.a().ldx(X[3], X[3], X[2], 8, false);
        self.a().cmpi(X[3], 0);
        self.a().jcc(Cc::Eq, l);
        self.a().bind(done);
    }
}

/// The object an instruction indexes: its slot, its type, whether the
/// element is written.
fn indexes(ins: &I) -> Option<(S, u16, bool)> {
    let bv = crate::runtime::bytevectors::ty();
    Some(match *ins {
        I::Op1 { op: O1::VectorLength, a, .. } | I::Op2 { op: O2::VectorRef, a, .. } | I::OpI { op: OI::VectorRefImm, a, .. } => (a, o::T_VECTOR, false),
        I::Set3 { op: O3Set::VectorSet, a, .. } | I::SetI { op: OISet::VectorSetImm, a, .. } => (a, o::T_VECTOR, true),
        I::Op2 { op: O2::StructRef, a, .. } | I::OpI { op: OI::StructRefImm, a, .. } => (a, o::T_STRUCT, false),
        I::Set3 { op: O3Set::StructSet, a, .. } | I::SetI { op: OISet::StructSetImm, a, .. } => (a, o::T_STRUCT, true),
        I::Op1 { op: O1::StringLength, a, .. } | I::Op2 { op: O2::StringRef, a, .. } => (a, o::T_STRING, false),
        I::Set3 { op: O3Set::StringSet, a, .. } => (a, o::T_STRING, true),
        I::Op2 { op, a, .. } if bv_ref(op).is_some() => (a, bv, false),
        I::Set3 { op, a, .. } if bv_set(op).is_some() => (a, bv, true),
        _ => return None,
    })
}

/// The slot an instruction of a loop writes.
fn defines(ins: &I) -> Option<S> {
    let mut d = None;
    operands(ins, &mut |s, w, _| {
        if w {
            d = Some(s);
        }
    });
    d
}

/// The slots of a loop's instruction: slot, whether it is the result,
/// and how it is used.
fn operands(ins: &I, f: &mut dyn FnMut(S, bool, Class)) {
    use Class::*;
    match *ins {
        I::Mov(d, a) | I::Op1 { op: O1::Identity, d, a } => {
            f(a, false, Any);
            f(d, true, Any);
        }
        I::Raw(d, _) => f(d, true, Any),
        I::Const(d, _) => f(d, true, Int),
        I::Br1 { a, .. } | I::BrFalse { a, .. } | I::BrConst { a, .. } | I::BrImm { a, .. } | I::BrCmpI { a, .. } => f(a, false, Int),
        I::Br2 { op, a, b, .. } => {
            let c = if matches!(op, B2::F64Lt | B2::F64Le | B2::F64Eq) { Float } else { Int };
            f(a, false, c);
            f(b, false, c);
        }
        I::BrEq { a, b, .. } | I::BrLt { a, b, .. } | I::BrNumEq { a, b, .. } => {
            f(a, false, Int);
            f(b, false, Int);
        }
        I::Add { d, a, b } | I::Sub { d, a, b } => {
            f(a, false, Int);
            f(b, false, Int);
            f(d, true, Int);
        }
        I::AddImm { d, a, .. } | I::SubImm { d, a, .. } | I::OpI { d, a, .. } => {
            f(a, false, Int);
            f(d, true, Int);
        }
        I::Op1 { op, d, a } => {
            f(a, false, if matches!(op, O1::FSqrt | O1::F64ToScm) { Float } else { Int });
            f(d, true, if matches!(op, O1::FSqrt | O1::S64ToF64 | O1::ScmToF64) { Float } else { Int });
        }
        I::Op2 { op, d, a, b } => {
            let c = if matches!(op, O2::FAdd | O2::FSub | O2::FMul | O2::FDiv) { Float } else { Int };
            f(a, false, c);
            f(b, false, c);
            f(d, true, if bv_ref(op).is_some_and(|x| x.2) { Float } else { c });
        }
        I::Set2 { a, b, .. } | I::SetI { a, b, .. } => {
            f(a, false, Int);
            f(b, false, Int);
        }
        I::Set3 { op, a, b, c } => {
            f(a, false, Int);
            f(b, false, Int);
            f(c, false, if bv_set(op).is_some_and(|x| x.1) { Float } else { Int });
        }
        _ => {}
    }
}
