//! Compiled-code cache (M4): the backend's output for a compilation unit,
//! stored on disk so a later run skips parsing, the passes, liveness and
//! the backend.
//!
//! A unit's functions are position independent once three kinds of
//! reference are made symbolic:
//! - function ids (`CallK`, `TailCallK`, `Code`, the effect summaries, the
//!   closures of constant functions) are stored relative to the unit's
//!   base id;
//! - heap constants are stored as recipes: the literal's s-expression, a
//!   primitive or root-module variable by name, a unit-private cache cell
//!   by key, the current-module fluid. Loading runs the recipe, which does
//!   what the compiler did when it made the constant (same allocation,
//!   same interning, same root-module variable);
//! - everything else (slots, pcs, immediates, stack maps) is plain data.
//!
//! Recipes are collected while compiling: every place that makes a heap
//! value for the code calls `note` (a no-op unless a recording is active).
//! A heap value without a recipe makes the unit uncacheable; it is then
//! compiled every run, as before.
//!
//! Loading a unit is lazy: `instantiate` reserves its function ids and
//! nothing else. A function, and the constants it is the first to use,
//! are read from the mapped file when something first needs it
//! (`decode_body`): `hello` needs 208 functions out of 2,361.
//!
//! The file is valid for one build of rvm (instruction layout and
//! primitive indices are build-specific): the key includes the
//! executable's size and modification time.

use super::bytecode::*;
use super::{EffInfo, Func, KwSpec, StackMaps};
use crate::ir::sexp::Sexp;
use crate::object::{self, Value};
use crate::interp::globals::CompileEnv;
use crate::passes::captures::Capture;
use crate::passes::effects::{Abs, Act, Clause, Kind, Place, Scope, Summary, Top, static_name};
use rustc_hash::FxHashMap as HashMap;
use std::sync::Mutex;
use std::cell::RefCell;
use std::sync::atomic::{AtomicPtr, AtomicU32};

/// How to rebuild one heap constant.
#[derive(Clone, Debug)]
pub enum Recipe {
    Lit(Sexp),
    Builtin(String),
    TopVar(String),
    Cell(String),
    TheModule,
    /// Immortal closure of a function of the unit (absolute id while
    /// recording; relative in the file).
    Closure(u32),
}

/// One entry of a unit's literal table. Literals are stored as a DAG:
/// equal atoms and constructor forms of a unit are one entry, so they
/// are one object after loading; a pair, a vector or a string is an
/// entry of its own per occurrence (quoted lists are mutable and distinct, see
/// lower.scm). Children come before parents.
#[derive(Hash, PartialEq, Eq, Clone)]
enum Node {
    /// An atom: its `put_sexp` encoding.
    Atom(Vec<u8>),
    Pair(u32, u32),
    Vector(Vec<u32>),
    /// `(%%rvm:NAME%% args...)`: a plugin literal constructor.
    Ctor(String, Vec<u32>),
}

#[derive(Default)]
struct Lits {
    index: HashMap<Node, u32>,
    nodes: Vec<Node>,
    /// `(%%rvm:shared%% ID ...)` forms seen, by id.
    shared: HashMap<i64, u32>,
}

impl Lits {
    fn add(&mut self, n: Node) -> u32 {
        if let Some(&i) = self.index.get(&n) {
            return i;
        }
        let i = self.fresh(n.clone());
        self.index.insert(n, i);
        i
    }
    fn fresh(&mut self, n: Node) -> u32 {
        self.nodes.push(n);
        self.nodes.len() as u32 - 1
    }
    /// Mirrors `Sexp::to_literal_inner`.
    fn lit(&mut self, s: &Sexp) -> u32 {
        match s {
            Sexp::List(items, None) if matches!(items.first(), Some(Sexp::Sym(m)) if m.starts_with("%%rvm:")) => {
                let Some(Sexp::Sym(m)) = items.first() else { unreachable!() };
                let name = m[6..m.len() - 2].to_string();
                let id = if name == "shared" { items.get(1).and_then(|x| x.int()) } else { None };
                if let Some(&i) = id.and_then(|id| self.shared.get(&id)) {
                    return i;
                }
                let args = items[1..].iter().map(|x| self.lit(x)).collect();
                let i = self.add(Node::Ctor(name, args));
                if let Some(id) = id {
                    self.shared.insert(id, i);
                }
                i
            }
            Sexp::Shared(_, form) => self.lit(&form.0),
            Sexp::List(items, tail) if !items.is_empty() => {
                let mut acc = match tail {
                    Some(t) => self.lit(t),
                    None => self.lit(&crate::ir::sexp::NIL),
                };
                for x in items.iter().rev() {
                    let a = self.lit(x);
                    acc = self.fresh(Node::Pair(a, acc));
                }
                acc
            }
            Sexp::List(_, Some(t)) => self.lit(t),
            Sexp::Vector(items) => {
                let v = items.iter().map(|x| self.lit(x)).collect();
                self.fresh(Node::Vector(v))
            }
            atom => {
                let mut w = W { b: Vec::new() };
                put_sexp(&mut w, atom);
                // A string is an object of its own per occurrence too.
                if matches!(atom, Sexp::Str(_)) { self.fresh(Node::Atom(w.b)) } else { self.add(Node::Atom(w.b)) }
            }
        }
    }
}

thread_local! {
    static RECORD: RefCell<Option<HashMap<u64, Recipe>>> = const { RefCell::new(None) };
}

/// Remember how heap value `v` was made (while recording).
#[inline]
pub fn note(v: Value, r: impl FnOnce() -> Recipe) {
    if !v.is_heap() {
        return;
    }
    RECORD.with(|c| {
        if let Some(m) = c.borrow_mut().as_mut() {
            m.entry(v.0).or_insert_with(r);
        }
    });
}

pub fn start_recording() {
    RECORD.with(|c| *c.borrow_mut() = Some(HashMap::default()));
}

pub fn stop_recording() -> HashMap<u64, Recipe> {
    RECORD.with(|c| c.borrow_mut().take().unwrap_or_default())
}

// ------------------------------------------------------------------ bytes

struct W {
    b: Vec<u8>,
}

impl W {
    fn u8(&mut self, x: u8) {
        self.b.push(x)
    }
    fn uv(&mut self, mut x: u64) {
        loop {
            let byte = (x & 0x7f) as u8;
            x >>= 7;
            if x == 0 {
                self.b.push(byte);
                return;
            }
            self.b.push(byte | 0x80);
        }
    }
    fn u64(&mut self, x: u64) {
        self.b.extend_from_slice(&x.to_le_bytes())
    }
    fn str(&mut self, s: &str) {
        self.uv(s.len() as u64);
        self.b.extend_from_slice(s.as_bytes());
    }
}

pub struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

type R<T> = Result<T, &'static str>;

impl<'a> Rd<'a> {
    fn u8(&mut self) -> R<u8> {
        let x = *self.b.get(self.p).ok_or("truncated")?;
        self.p += 1;
        Ok(x)
    }
    fn uv(&mut self) -> R<u64> {
        let mut x = 0u64;
        let mut sh = 0;
        loop {
            let byte = self.u8()?;
            if sh >= 64 {
                return Err("bad varint");
            }
            x |= ((byte & 0x7f) as u64) << sh;
            if byte & 0x80 == 0 {
                return Ok(x);
            }
            sh += 7;
        }
    }
    fn u32(&mut self) -> R<u32> {
        u32::try_from(self.uv()?).map_err(|_| "bad u32")
    }
    fn len(&mut self) -> R<usize> {
        let n = self.uv()? as usize;
        if n > self.b.len() - self.p.min(self.b.len()) + (1 << 20) {
            return Err("bad length");
        }
        Ok(n)
    }
    fn u64(&mut self) -> R<u64> {
        let s = self.b.get(self.p..self.p + 8).ok_or("truncated")?;
        self.p += 8;
        Ok(u64::from_le_bytes(s.try_into().unwrap()))
    }
    fn bytes(&mut self, n: usize) -> R<&'a [u8]> {
        let s = self.b.get(self.p..self.p + n).ok_or("truncated")?;
        self.p += n;
        Ok(s)
    }
    fn str(&mut self) -> R<String> {
        let n = self.len()?;
        String::from_utf8(self.bytes(n)?.to_vec()).map_err(|_| "bad utf-8")
    }
}

fn put_sexp(w: &mut W, s: &Sexp) {
    match s {
        Sexp::Int(i) => {
            w.u8(0);
            w.u64(*i as u64)
        }
        Sexp::BigInt(t) => {
            w.u8(1);
            w.str(t)
        }
        Sexp::Flo(f) => {
            w.u8(2);
            w.u64(f.to_bits())
        }
        Sexp::Sym(t) => {
            w.u8(3);
            w.str(t)
        }
        Sexp::Str(t) => {
            w.u8(4);
            w.str(t)
        }
        Sexp::Char(c) => {
            w.u8(5);
            w.uv(*c as u64)
        }
        Sexp::Bool(b) => w.u8(if *b { 7 } else { 6 }),
        Sexp::Keyword(t) => {
            w.u8(8);
            w.str(t)
        }
        Sexp::Shared(_, form) => put_sexp(w, &form.0),
        Sexp::List(items, tail) => {
            w.u8(if tail.is_some() { 10 } else { 9 });
            w.uv(items.len() as u64);
            for x in items {
                put_sexp(w, x);
            }
            if let Some(t) = tail {
                put_sexp(w, t);
            }
        }
        Sexp::Vector(items) => {
            w.u8(11);
            w.uv(items.len() as u64);
            for x in items {
                put_sexp(w, x);
            }
        }
        Sexp::Special(v) => {
            w.u8(12);
            w.u64(v.0)
        }
    }
}

fn get_sexp(r: &mut Rd) -> R<Sexp> {
    Ok(match r.u8()? {
        0 => Sexp::Int(r.u64()? as i64),
        1 => Sexp::BigInt(r.str()?),
        2 => Sexp::Flo(f64::from_bits(r.u64()?)),
        3 => Sexp::Sym(r.str()?.into()),
        4 => Sexp::Str(r.str()?.into()),
        5 => Sexp::Char(char::from_u32(r.u32()?).ok_or("bad char")?),
        6 => Sexp::Bool(false),
        7 => Sexp::Bool(true),
        8 => Sexp::Keyword(r.str()?.into()),
        t @ (9 | 10) => {
            let n = r.len()?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(get_sexp(r)?);
            }
            let tail = if t == 10 { Some(Box::new(get_sexp(r)?)) } else { None };
            Sexp::List(items, tail)
        }
        11 => {
            let n = r.len()?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(get_sexp(r)?);
            }
            Sexp::Vector(items)
        }
        12 => {
            let v = Value(r.u64()?);
            if v.is_heap() {
                return Err("heap special");
            }
            Sexp::Special(v)
        }
        _ => return Err("bad sexp tag"),
    })
}

// ----------------------------------------------------------------- writing

const MAGIC: &[u8; 8] = b"rvmcode9";

/// Serializer for the units of one file.
pub struct Writer {
    w: W,
    units: u32,
    /// False once a unit could not be stored: the file is not written.
    pub ok: bool,
}

/// Unit writer state: heap constants by bits -> recipe index.
struct UnitW<'a> {
    recipes: &'a HashMap<u64, Recipe>,
    index: HashMap<u64, u32>,
    order: Vec<Recipe>,
    base: u32,
    nfuns: u32,
}

impl UnitW<'_> {
    /// A value reference: 0 + bits for an immediate, index + 1 for a
    /// heap constant.
    fn val(&mut self, v: Value) -> Option<u64> {
        if !v.is_heap() {
            return Some(0);
        }
        if let Some(&i) = self.index.get(&v.0) {
            return Some(i as u64 + 1);
        }
        let mut r = self.recipes.get(&v.0)?.clone();
        if let Recipe::Closure(id) = &mut r {
            *id = id.checked_sub(self.base).filter(|&x| x < self.nfuns)?;
        }
        let i = self.order.len() as u32;
        self.order.push(r);
        self.index.insert(v.0, i);
        Some(i as u64 + 1)
    }
    fn put_val(&mut self, w: &mut W, v: Value) -> Option<()> {
        let x = self.val(v)?;
        w.uv(x);
        if x == 0 {
            w.u64(v.0);
        }
        Some(())
    }
    fn rel(&self, id: u32) -> Option<u32> {
        id.checked_sub(self.base).filter(|&x| x < self.nfuns)
    }
}

/// Raw bytes of one instruction. `I` is `Copy`, has no pointers and is
/// read back only by the same build of rvm.
fn ins_bytes(i: &I) -> [u8; 16] {
    const _: () = assert!(std::mem::size_of::<I>() == 16);
    let mut out = [0u8; 16];
    // SAFETY: copies the 16 bytes of a plain-data value; padding bytes
    // carry no meaning and are never interpreted on load except as part
    // of the same `I` value.
    unsafe { std::ptr::copy_nonoverlapping(i as *const I as *const u8, out.as_mut_ptr(), 16) };
    out
}

impl Writer {
    pub fn new() -> Writer {
        let mut w = W { b: Vec::with_capacity(1 << 16) };
        w.b.extend_from_slice(MAGIC);
        Writer { w, units: 0, ok: true }
    }

    /// Add one compiled unit: its functions (ids `base..base+n`, in
    /// order), its entry id and the recipes recorded while compiling.
    /// Returns false if some heap constant has no recipe.
    pub fn unit(&mut self, funcs: &[Func], summaries: &[Summary], assigned: &[Top], entry: u32, recipes: &HashMap<u64, Recipe>) -> bool {
        let base = funcs.first().map_or(0, |f| f.id);
        let mut u = UnitW {
            recipes,
            index: HashMap::default(),
            order: Vec::new(),
            base,
            nfuns: funcs.len() as u32,
        };
        // The unit's blob, and where each of its functions, literals and
        // recipes starts in it.
        let mut blob = W { b: Vec::with_capacity(1 << 14) };
        let mut at: Vec<u32> = Vec::new();
        for (k, f) in funcs.iter().enumerate() {
            at.push(blob.b.len() as u32);
            if f.id != base + k as u32 || put_func(&mut u, &mut blob, f).is_none() || put_summary(&u, &mut blob, &summaries[k]).is_none() {
                return false;
            }
        }
        let Some(entry) = u.rel(entry) else { return false };
        let mut lits = Lits::default();
        let lit_ids: Vec<u32> = u
            .order
            .iter()
            .map(|r| match r {
                Recipe::Lit(s) => lits.lit(s),
                _ => 0,
            })
            .collect();
        let w = &mut blob;
        let mut ctors: Vec<&str> = Vec::new();
        for n in &lits.nodes {
            at.push(w.b.len() as u32);
            match n {
                Node::Atom(b) => {
                    w.u8(0);
                    w.b.extend_from_slice(b);
                }
                Node::Pair(a, b) => {
                    w.u8(1);
                    w.uv(*a as u64);
                    w.uv(*b as u64);
                }
                Node::Vector(v) => {
                    w.u8(2);
                    w.uv(v.len() as u64);
                    for &x in v {
                        w.uv(x as u64);
                    }
                }
                Node::Ctor(name, v) => {
                    if !ctors.contains(&name.as_str()) {
                        ctors.push(name);
                    }
                    w.u8(3);
                    w.str(name);
                    w.uv(v.len() as u64);
                    for &x in v {
                        w.uv(x as u64);
                    }
                }
            }
        }
        for (r, &li) in u.order.iter().zip(&lit_ids) {
            at.push(w.b.len() as u32);
            match r {
                Recipe::Lit(_) => {
                    w.u8(0);
                    w.uv(li as u64)
                }
                Recipe::Builtin(n) => {
                    w.u8(1);
                    w.str(n)
                }
                Recipe::TopVar(n) => {
                    w.u8(2);
                    w.str(n)
                }
                Recipe::Cell(k) => {
                    w.u8(3);
                    w.str(k)
                }
                Recipe::TheModule => w.u8(4),
                Recipe::Closure(id) => {
                    w.u8(5);
                    w.uv(*id as u64)
                }
            }
        }
        let w = &mut self.w;
        for n in [funcs.len(), entry as usize, lits.nodes.len(), u.order.len(), blob.b.len()] {
            w.b.extend_from_slice(&(n as u32).to_le_bytes());
        }
        w.uv(ctors.len() as u64);
        for c in ctors {
            w.str(c);
        }
        put_tops(w, assigned);
        for x in at {
            w.b.extend_from_slice(&x.to_le_bytes());
        }
        w.b.extend_from_slice(&blob.b);
        self.units += 1;
        true
    }

    pub fn finish(self) -> Vec<u8> {
        let mut out = self.w.b;
        out.extend_from_slice(&self.units.to_le_bytes());
        out
    }
}

fn put_func(u: &mut UnitW, w: &mut W, f: &Func) -> Option<()> {
    u.put_val(w, f.name)?;
    u.put_val(w, f.props)?;
    w.uv(f.nslots as u64);
    w.uv(f.frame_len as u64);
    w.uv(f.code.len() as u64);
    for ins in f.code.iter() {
        let mut i = *ins;
        match &mut i {
            I::Const(_, v) | I::BrConst { c: v, .. } => {
                let x = u.val(*v)?;
                if x != 0 {
                    // Heap constant: the value field holds the recipe
                    // index + 1, shifted so it cannot look like a heap
                    // pointer (low tag bits 001).
                    *v = Value((x << 3) | 1);
                    w.u8(1);
                } else {
                    w.u8(0);
                }
            }
            I::CallK { func, .. } | I::TailCallK { func, .. } | I::Code(_, func) => {
                *func = u.rel(*func)?;
                w.u8(2);
            }
            _ => w.u8(0),
        }
        w.b.extend_from_slice(&ins_bytes(&i));
    }
    w.uv(f.lists.len() as u64);
    for l in f.lists.iter() {
        w.uv(l.len() as u64);
        for &s in l.iter() {
            w.uv(s as u64);
        }
    }
    w.uv(f.tables.len() as u64);
    for t in f.tables.iter() {
        w.uv(t.len() as u64);
        for &x in t.iter() {
            w.uv(x as u64);
        }
    }
    w.uv(f.kwargs.len() as u64);
    for k in f.kwargs.iter() {
        w.uv(k.keys.len() as u64);
        for &(kv, s) in k.keys.iter() {
            u.put_val(w, kv)?;
            w.uv(s as u64);
        }
        w.u8(k.allow_other as u8);
        w.uv(k.rest_slot as u64);
    }
    w.uv(f.throws.len() as u64);
    for &(a, b) in f.throws.iter() {
        u.put_val(w, a)?;
        u.put_val(w, b)?;
    }
    w.uv(f.consts.len() as u64);
    for &c in f.consts.iter() {
        u.put_val(w, c)?;
    }
    w.uv(f.call_hints.len() as u64);
    for &(pc, c) in f.call_hints.iter() {
        w.uv(pc as u64);
        u.put_val(w, c)?;
    }
    w.uv(f.dbg.len() as u64);
    w.b.extend_from_slice(&f.dbg);
    let m = &f.maps;
    for v in [&m.calls, &m.polls, &m.labels] {
        w.uv(v.len() as u64);
        for &(a, b) in v.iter() {
            w.uv(a as u64);
            w.uv(b as u64);
        }
    }
    w.uv(m.bits.len() as u64);
    for &x in m.bits.iter() {
        w.u64(x);
    }
    w.uv(m.words_per_map as u64);
    w.uv(f.entries.len() as u64);
    for &e in f.entries.iter() {
        w.uv(e as u64);
    }
    Some(())
}

fn put_abs(u: &UnitW, w: &mut W, a: &Abs) -> Option<()> {
    let mut at = |tag: u8, i: u32| {
        w.u8(tag);
        w.uv(i as u64);
    };
    match a {
        Abs::Unknown => w.u8(0),
        Abs::Data => w.u8(1),
        Abs::Fresh => w.u8(2),
        Abs::FreshList => w.u8(3),
        Abs::Myself => w.u8(4),
        Abs::Nil => w.u8(13),
        Abs::Rest | Abs::Unset => return None,
        Abs::Box(i) => at(14, *i),
        Abs::Prim(n) => {
            w.u8(5);
            w.str(n);
        }
        Abs::Code(f) => at(6, u.rel(*f)?),
        Abs::Top(i) => at(7, *i),
        Abs::False => w.u8(8),
        Abs::Int(i) => at(23, *i as u32),
        Abs::Char(c) => at(27, *c as u32),
        Abs::Either(xs) => {
            w.u8(24);
            put_all(u, w, xs)?;
        }
        Abs::Optional(i, default) => {
            at(15, *i);
            put_abs(u, w, default)?;
        }
        Abs::Returned(p, args) => {
            w.u8(16);
            put_abs(u, w, p)?;
            put_all(u, w, args)?;
        }
        Abs::ReturnedK(f, me, args) => {
            at(17, u.rel(*f)?);
            put_abs(u, w, me)?;
            put_all(u, w, args)?;
        }
        Abs::Held(x, p) => {
            match p {
                Place::Car => w.u8(18),
                Place::Cdr => w.u8(19),
                Place::Box => w.u8(20),
                Place::Vector(i) => at(21, *i),
                Place::Struct(i) => at(22, *i),
                Place::Some => w.u8(25),
            }
            put_abs(u, w, x)?;
        }
        Abs::Within(x) => {
            w.u8(26);
            put_abs(u, w, x)?;
        }
        Abs::Param(i) => at(9, *i),
        Abs::Slot(i) => at(10, *i),
        Abs::Made(f, slots) => {
            match f {
                Some(f) => at(11, u.rel(*f)?),
                None => w.u8(12),
            }
            put_all(u, w, slots)?;
        }
    }
    Some(())
}

fn put_all(u: &UnitW, w: &mut W, xs: &[Abs]) -> Option<()> {
    w.uv(xs.len() as u64);
    xs.iter().try_for_each(|x| put_abs(u, w, x))
}

fn put_summary(u: &UnitW, w: &mut W, s: &Summary) -> Option<()> {
    w.uv(s.clauses.len() as u64);
    for c in &s.clauses {
        w.uv(c.req as u64);
        w.uv(c.opt as u64);
        w.u8(c.rest as u8 | (c.kw as u8) << 1 | (c.when.is_some() as u8) << 2 | (c.local.is_some() as u8) << 3);
        if let Some((kind, i)) = c.when {
            w.u8(kind as u8);
            w.uv(i as u64);
        }
        c.local.iter().for_each(|op| w.str(op));
        w.uv(c.generics as u64);
        w.uv((c.generics >> 64) as u64);
        w.uv(c.acts.len() as u64);
        for a in &c.acts {
            match a {
                Act::Write(op, t) => {
                    w.u8(0);
                    w.str(op);
                    put_abs(u, w, t)?;
                }
                Act::SetCdr(t, v) => {
                    w.u8(1);
                    put_abs(u, w, t)?;
                    put_abs(u, w, v)?;
                }
                Act::Call(p, args) => {
                    w.u8(2);
                    put_abs(u, w, p)?;
                    put_all(u, w, args)?;
                }
                Act::CallK(f, me, args) => {
                    w.u8(3);
                    w.uv(u.rel(*f)? as u64);
                    put_abs(u, w, me)?;
                    put_all(u, w, args)?;
                }
            }
        }
        put_all(u, w, &c.returns)?;
    }
    put_tops(w, &s.tops);
    w.uv(s.captures.len() as u64);
    for (i, c) in &s.captures {
        w.uv(*i as u64);
        put_capture(w, c);
    }
    Some(())
}

fn put_capture(w: &mut W, c: &Capture) {
    match c {
        Capture::Value => w.uv(0),
        Capture::Box => w.uv(1),
        Capture::Parts(parts) => {
            w.uv(2 + parts.len() as u64);
            parts.iter().for_each(|c| put_capture(w, c));
        }
    }
}

fn put_tops(w: &mut W, tops: &[Top]) {
    w.uv(tops.len() as u64);
    for t in tops {
        w.str(&t.key);
        w.str(&t.name);
        match &t.scope {
            Scope::Cell(k) => {
                w.u8(0);
                w.str(k);
            }
            Scope::Named(m, public) => {
                w.u8(1 + *public as u8);
                w.uv(m.len() as u64);
                m.iter().for_each(|n| w.str(n));
            }
        }
    }
}

// ----------------------------------------------------------------- reading

/// A unit as `decode` finds it in a file (no heap access: any thread).
pub struct Unit {
    nfuns: u32,
    entry: u32,
    /// Literals and recipes.
    nn: usize,
    nr: usize,
    /// The literal constructors it needs.
    ctors: Vec<String>,
    /// The top-level bindings it assigns.
    assigned: Vec<Top>,
    /// Its offset table and its blob, in the bytes `decode` read.
    at: std::ops::Range<usize>,
    blob: std::ops::Range<usize>,
}

/// Placeholder ids in a decoded function: heap constants and function ids
/// still to resolve.
struct FuncD {
    name: u64,
    props: u64,
    nslots: u32,
    frame_len: u32,
    code: Vec<I>,
    /// (pc, 1 = heap constant, 2 = function id)
    fix: Vec<(u32, u8)>,
    lists: Box<[Box<[S]>]>,
    tables: Box<[Box<[u32]>]>,
    kwargs: Vec<(Vec<(u64, S)>, bool, S)>,
    throws: Vec<(u64, u64)>,
    consts: Vec<u64>,
    hints: Vec<(u32, u64)>,
    dbg: Box<[u8]>,
    maps: StackMaps,
    entries: Box<[u32]>,
    summary: Summary,
}

fn get_abs(r: &mut Rd, nfuns: u32, depth: usize) -> R<Abs> {
    if depth > 16 {
        return Err("effects too deep");
    }
    let inner = |r: &mut Rd| get_abs(r, nfuns, depth + 1).map(Box::new);
    Ok(match r.u8()? {
        0 => Abs::Unknown,
        1 => Abs::Data,
        2 => Abs::Fresh,
        3 => Abs::FreshList,
        4 => Abs::Myself,
        5 => Abs::Prim(static_name(&r.str()?)),
        6 => Abs::Code(get_function(r, nfuns)?),
        7 => Abs::Top(r.u32()?),
        8 => Abs::False,
        24 => Abs::Either(get_all(r, nfuns, depth)?),
        25 => Abs::Held(inner(r)?, Place::Some),
        26 => Abs::Within(inner(r)?),
        23 => Abs::Int(r.u32()? as i32),
        27 => Abs::Char(char::from_u32(r.u32()?).ok_or("bad effects")?),
        9 => Abs::Param(r.u32()?),
        10 => Abs::Slot(r.u32()?),
        11 => Abs::Made(Some(get_function(r, nfuns)?), get_all(r, nfuns, depth)?),
        12 => Abs::Made(None, get_all(r, nfuns, depth)?),
        13 => Abs::Nil,
        14 => Abs::Box(r.u32()?),
        15 => Abs::Optional(r.u32()?, inner(r)?),
        16 => Abs::Returned(inner(r)?, get_all(r, nfuns, depth)?),
        17 => Abs::ReturnedK(get_function(r, nfuns)?, inner(r)?, get_all(r, nfuns, depth)?),
        t @ 18..=22 => {
            let p = match t {
                18 => Place::Car,
                19 => Place::Cdr,
                20 => Place::Box,
                21 => Place::Vector(r.u32()?),
                _ => Place::Struct(r.u32()?),
            };
            Abs::Held(inner(r)?, p)
        }
        _ => return Err("bad effects"),
    })
}

fn get_function(r: &mut Rd, nfuns: u32) -> R<u32> {
    let f = r.u32()?;
    if f < nfuns { Ok(f) } else { Err("bad callee") }
}

fn get_all(r: &mut Rd, nfuns: u32, depth: usize) -> R<Vec<Abs>> {
    (0..r.len()?).map(|_| get_abs(r, nfuns, depth + 1)).collect()
}

fn get_capture(r: &mut Rd, depth: usize) -> R<Capture> {
    Ok(match r.len()? {
        0 => Capture::Value,
        1 => Capture::Box,
        _ if depth > 32 => return Err("bad capture"),
        n => Capture::Parts((2..n).map(|_| get_capture(r, depth + 1)).collect::<R<_>>()?),
    })
}

fn get_tops(r: &mut Rd) -> R<Vec<Top>> {
    let mut tops = Vec::new();
    for _ in 0..r.len()? {
        let (key, name) = (r.str()?, r.str()?);
        let scope = match r.u8()? {
            0 => Scope::Cell(r.str()?),
            t => Scope::Named((0..r.len()?).map(|_| r.str()).collect::<R<_>>()?, t == 2),
        };
        tops.push(Top { key, scope, name });
    }
    Ok(tops)
}

fn get_summary(r: &mut Rd, nfuns: u32) -> R<Summary> {
    let mut clauses = Vec::new();
    for _ in 0..r.len()? {
        let (req, opt, flags) = (r.u32()?, r.u32()?, r.u8()?);
        let when = match flags & 4 {
            0 => None,
            _ => {
                let kinds = [Kind::False, Kind::Procedure, Kind::Object, Kind::Nil, Kind::Given, Kind::Char];
                Some((*kinds.get(r.u8()? as usize).ok_or("bad effects")?, r.u32()?))
            },
        };
        let local = if flags & 8 != 0 { Some(static_name(&r.str()?)) } else { None };
        let generics = r.uv()? as u128 | (r.uv()? as u128) << 64;
        let mut acts = Vec::new();
        for _ in 0..r.len()? {
            acts.push(match r.u8()? {
                0 => Act::Write(static_name(&r.str()?), get_abs(r, nfuns, 0)?),
                1 => Act::SetCdr(get_abs(r, nfuns, 0)?, get_abs(r, nfuns, 0)?),
                2 => Act::Call(get_abs(r, nfuns, 0)?, get_all(r, nfuns, 0)?),
                3 => Act::CallK(get_function(r, nfuns)?, get_abs(r, nfuns, 0)?, get_all(r, nfuns, 0)?),
                _ => return Err("bad effects"),
            });
        }
        let returns = get_all(r, nfuns, 0)?;
        let (rest, kw) = (flags & 1 != 0, flags & 2 != 0);
        clauses.push(Clause { req, opt, rest, kw, when, local, generics, acts, returns });
    }
    let tops = get_tops(r)?;
    let captures = (0..r.len()?).map(|_| Ok((r.u32()?, get_capture(r, 0)?))).collect::<R<_>>()?;
    let known = |a: &Abs| !matches!(a, Abs::Top(i) | Abs::Box(i) if *i as usize >= tops.len());
    let ok = clauses.iter().all(|c| c.acts.iter().all(|a| a.all(&known)) && c.returns.iter().all(|x| x.all(&known)));
    if ok { Ok(Summary { clauses, tops, captures }) } else { Err("bad binding") }
}

/// A decoded value reference: heap recipe index + 1 in the high bits with
/// tag 1, or the immediate's bits.
fn get_val(r: &mut Rd) -> R<u64> {
    let x = r.uv()?;
    if x == 0 {
        let v = r.u64()?;
        if Value(v).is_heap() {
            return Err("heap immediate");
        }
        Ok(v)
    } else {
        Ok((x << 3) | 1)
    }
}

/// Find every unit of a cache file.
pub fn decode(bytes: &[u8]) -> R<Vec<Unit>> {
    if bytes.len() < 12 || &bytes[..8] != MAGIC {
        return Err("bad magic");
    }
    let n = u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap());
    let mut r = Rd { b: &bytes[..bytes.len() - 4], p: 8 };
    let mut units = Vec::new();
    for _ in 0..n {
        let mut word = || -> R<u32> { Ok(u32::from_le_bytes(r.bytes(4)?.try_into().unwrap())) };
        let (nfuns, entry, nn, nr, len) = (word()?, word()?, word()? as usize, word()? as usize, word()? as usize);
        if entry >= nfuns {
            return Err("bad entry");
        }
        let mut ctors = Vec::new();
        for _ in 0..r.len()? {
            ctors.push(r.str()?);
        }
        let assigned = get_tops(&mut r)?;
        let start = r.p;
        r.bytes((nfuns as usize + nn + nr) * 4)?;
        let mid = r.p;
        r.bytes(len)?;
        units.push(Unit { nfuns, entry, nn, nr, ctors, assigned, at: start..mid, blob: mid..r.p });
    }
    if r.p != r.b.len() {
        return Err("trailing bytes");
    }
    Ok(units)
}

fn check_ref(v: u64, nr: usize) -> R<u64> {
    if v & 7 == 1 && (v >> 3) as usize > nr {
        return Err("bad constant index");
    }
    Ok(v)
}

fn get_func(r: &mut Rd, nfuns: u32, nr: usize) -> R<FuncD> {
    let name = check_ref(get_val(r)?, nr)?;
    let props = check_ref(get_val(r)?, nr)?;
    let nslots = r.u32()?;
    let frame_len = r.u32()?;
    let ncode = r.len()?;
    let mut code = Vec::with_capacity(ncode);
    let mut fix = Vec::new();
    for pc in 0..ncode {
        let kind = r.u8()?;
        let raw = r.bytes(16)?;
        let mut tmp = std::mem::MaybeUninit::<I>::uninit();
        // SAFETY: the bytes were written by `ins_bytes` of this build
        // (the cache key includes the executable), so they hold a valid
        // `I`.
        let i = unsafe {
            std::ptr::copy_nonoverlapping(raw.as_ptr(), tmp.as_mut_ptr() as *mut u8, 16);
            tmp.assume_init()
        };
        match (kind, &i) {
            (0, _) => {}
            (1, I::Const(_, v)) | (1, I::BrConst { c: v, .. }) => {
                check_ref(v.0, nr)?;
                if v.0 & 7 != 1 {
                    return Err("bad constant ref");
                }
                fix.push((pc as u32, 1));
            }
            (2, I::CallK { func, .. }) | (2, I::TailCallK { func, .. }) | (2, I::Code(_, func)) => {
                if *func >= nfuns {
                    return Err("bad function id");
                }
                fix.push((pc as u32, 2));
            }
            _ => return Err("bad fixup"),
        }
        code.push(i);
    }
    let mut lists = Vec::new();
    for _ in 0..r.len()? {
        let n = r.len()?;
        let mut l = Vec::with_capacity(n);
        for _ in 0..n {
            l.push(r.uv()? as S);
        }
        lists.push(l.into_boxed_slice());
    }
    let mut tables = Vec::new();
    for _ in 0..r.len()? {
        let n = r.len()?;
        let mut t = Vec::with_capacity(n);
        for _ in 0..n {
            t.push(r.u32()?);
        }
        tables.push(t.into_boxed_slice());
    }
    let mut kwargs = Vec::new();
    for _ in 0..r.len()? {
        let n = r.len()?;
        let mut keys = Vec::with_capacity(n);
        for _ in 0..n {
            keys.push((check_ref(get_val(r)?, nr)?, r.uv()? as S));
        }
        let allow = r.u8()? != 0;
        let rest = r.uv()? as S;
        kwargs.push((keys, allow, rest));
    }
    let mut throws = Vec::new();
    for _ in 0..r.len()? {
        throws.push((check_ref(get_val(r)?, nr)?, check_ref(get_val(r)?, nr)?));
    }
    let mut consts = Vec::new();
    for _ in 0..r.len()? {
        consts.push(check_ref(get_val(r)?, nr)?);
    }
    let mut hints = Vec::new();
    for _ in 0..r.len()? {
        let pc = r.u32()?;
        if pc as usize >= ncode {
            return Err("bad hint pc");
        }
        hints.push((pc, check_ref(get_val(r)?, nr)?));
    }
    let n = r.len()?;
    let dbg: Box<[u8]> = r.bytes(n)?.into();
    let mut pairs = || -> R<Vec<(u32, u32)>> {
        let n = r.len()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push((r.u32()?, r.u32()?));
        }
        Ok(v)
    };
    let calls = pairs()?;
    let polls = pairs()?;
    let labels = pairs()?;
    let nb = r.len()?;
    let mut bits = Vec::with_capacity(nb);
    for _ in 0..nb {
        bits.push(r.u64()?);
    }
    let words_per_map = r.u32()?;
    let wpm = words_per_map as usize;
    for &(_, s) in calls.iter().chain(&polls).chain(&labels) {
        if s as usize + wpm > bits.len() {
            return Err("bad stack map");
        }
    }
    let maps = StackMaps { calls, polls, labels, bits, words_per_map };
    let ne = r.len()?;
    let mut entries = Vec::with_capacity(ne);
    for _ in 0..ne {
        entries.push(r.u32()?);
    }
    let summary = get_summary(r, nfuns)?;
    Ok(FuncD {
        name,
        props,
        nslots,
        frame_len,
        code,
        fix,
        lists: lists.into(),
        tables: tables.into(),
        kwargs,
        throws,
        consts,
        hints,
        dbg,
        maps,
        entries: entries.into(),
        summary,
    })
}

/// Reserve the functions of a unit of the file `src` and return its entry
/// thunk. `src` must outlive the process (a cache file mapped for good),
/// its checksum checked: reading from it cannot fail later. Fails (before
/// any effect) if the unit needs a literal constructor no plugin
/// registered.
pub fn instantiate(u: Unit, src: &'static [u8]) -> Result<Value, String> {
    use crate::backend::Env;
    if let Some(name) = u.ctors.iter().find(|n| object::literal_ctor(n).is_none()) {
        return Err(format!("no literal constructor for {}", name));
    }
    let mut lazy = LAZY.lock().unwrap();
    let base = super::table().reserve(u.nfuns as usize);
    super::table().install_lazy(base, u.nfuns);
    let mut env = CompileEnv::default();
    crate::passes::effects::add_assigned(super::top_refs(u.assigned, &mut |k| env.cache_cell(k)));
    lazy.push(LazyUnit {
        base,
        nfuns: u.nfuns,
        nn: u.nn,
        at: &src[u.at],
        blob: &src[u.blob],
        lits: vec![None; u.nn].into(),
        vals: vec![None; u.nr].into(),
        env,
    });
    Ok(object::immortal_closure(base + u.entry))
}

/// An instantiated unit: its bytes in the mapped file, and the constants
/// made so far.
struct LazyUnit {
    base: u32,
    nfuns: u32,
    nn: usize,
    /// Offsets in `blob` of the functions, then the literals, then the
    /// recipes.
    at: &'static [u8],
    blob: &'static [u8],
    /// Immortal, so they need no root.
    lits: Box<[Option<Value>]>,
    vals: Box<[Option<Value>]>,
    env: CompileEnv,
}

/// The instantiated units, by first function id.
static LAZY: Mutex<Vec<LazyUnit>> = Mutex::new(Vec::new());

const CHECKED: &str = "code cache file with a valid checksum";

impl LazyUnit {
    fn entry(&self, i: usize) -> Rd<'static> {
        let p = u32::from_le_bytes(self.at[i * 4..i * 4 + 4].try_into().unwrap());
        Rd { b: self.blob, p: p as usize }
    }

    /// Literal `i`, made on first use.
    fn lit(&mut self, mut i: usize) -> R<Value> {
        // Down the cdrs of a list without recursion, then back.
        let mut spine: Vec<(usize, usize)> = Vec::new();
        let mut v = loop {
            if let Some(v) = self.lits[i] {
                break v;
            }
            let mut r = self.entry(self.nfuns as usize + i);
            let v = match r.u8()? {
                0 => get_sexp(&mut r)?.to_literal_inner(),
                1 => {
                    spine.push((i, r.u32()? as usize));
                    i = r.u32()? as usize;
                    continue;
                }
                t @ (2 | 3) => {
                    let name = if t == 3 { r.str()? } else { String::new() };
                    let n = r.len()?;
                    let mut xs = Vec::with_capacity(n);
                    for _ in 0..n {
                        let x = r.u32()? as usize;
                        xs.push(self.lit(x)?);
                    }
                    if t == 3 { (object::literal_ctor(&name).ok_or("literal constructor")?)(&xs) } else { object::literal_vector(&xs) }
                }
                _ => return Err("bad literal tag"),
            };
            self.lits[i] = Some(v);
            break v;
        };
        while let Some((i, car)) = spine.pop() {
            let a = self.lit(car)?;
            v = object::literal_pair(a, v);
            self.lits[i] = Some(v);
        }
        Ok(v)
    }

    /// A value reference of the function being read (`get_val`).
    fn val(&mut self, x: u64) -> R<Value> {
        use crate::backend::Env;
        if x & 7 != 1 {
            return Ok(Value(x));
        }
        let i = (x >> 3) as usize - 1;
        if let Some(v) = self.vals[i] {
            return Ok(v);
        }
        let mut r = self.entry(self.nfuns as usize + self.nn + i);
        let v = match r.u8()? {
            0 => {
                let n = r.u32()? as usize;
                self.lit(n)?
            }
            1 => self.env.builtin(&r.str()?).unwrap_or(object::FALSE),
            2 => self.env.toplevel_var(object::intern(&r.str()?)),
            3 => self.env.cache_cell(&r.str()?),
            4 => self.env.the_module(),
            5 => object::immortal_closure(self.base + r.u32()?),
            _ => return Err("bad recipe"),
        };
        self.vals[i] = Some(v);
        Ok(v)
    }

    fn func(&mut self, id: u32) -> R<Func> {
        use crate::backend::Env;
        let (base, nr) = (self.base, self.vals.len());
        let mut r = self.entry((id - base) as usize);
        let f = get_func(&mut r, self.nfuns, nr)?;
        let mut code = f.code;
        for &(pc, kind) in &f.fix {
            match (&mut code[pc as usize], kind) {
                (I::Const(_, v), 1) | (I::BrConst { c: v, .. }, 1) => *v = self.val(v.0)?,
                (I::CallK { func, .. }, 2) | (I::TailCallK { func, .. }, 2) | (I::Code(_, func), 2) => *func += base,
                _ => unreachable!(),
            }
        }
        let mut kwargs = Vec::with_capacity(f.kwargs.len());
        for (keys, allow_other, rest_slot) in f.kwargs {
            let keys = keys.into_iter().map(|(v, s)| Ok((self.val(v)?, s))).collect::<R<_>>()?;
            kwargs.push(KwSpec { keys, allow_other, rest_slot });
        }
        let mut summary = f.summary;
        summary.map_functions(&|c| c + base);
        let eff = EffInfo::new(summary, &mut |k| self.env.cache_cell(k));
        Ok(Func {
            id,
            name: self.val(f.name)?,
            props: self.val(f.props)?,
            code: code.into(),
            nslots: f.nslots,
            frame_len: f.frame_len,
            lists: f.lists,
            tables: f.tables,
            kwargs: kwargs.into(),
            throws: f.throws.into_iter().map(|(a, b)| Ok((self.val(a)?, self.val(b)?))).collect::<R<_>>()?,
            consts: f.consts.into_iter().map(|c| self.val(c)).collect::<R<_>>()?,
            call_hints: f.hints.into_iter().map(|(pc, c)| Ok((pc, self.val(c)?))).collect::<R<_>>()?,
            dbg: f.dbg,
            maps: f.maps,
            native: AtomicPtr::new(std::ptr::null_mut()),
            native_body: AtomicPtr::new(std::ptr::null_mut()),
            counter: AtomicU32::new(0),
            quick: Default::default(),
            calm: Default::default(),
            entries: f.entries,
            cps: None,
            eff,
        })
    }
}

/// Read function `id`, reserved by `instantiate`, and install it. Runs on
/// a mutator thread.
pub fn decode_body(id: u32) -> &'static Func {
    let mut lazy = LAZY.lock().unwrap();
    // Another thread may have been faster.
    if !super::is_lazy(super::get(id)) {
        return super::get(id);
    }
    let i = lazy.partition_point(|u| u.base <= id) - 1;
    let f = lazy[i].func(id).expect(CHECKED);
    super::table().install(f);
    let blob = lazy[i].blob;
    drop(lazy);
    note_read(blob);
    super::get(id)
}

/// Units read since their pages were last dropped, and how many
/// functions were read.
static READ: Mutex<(Vec<&'static [u8]>, u32)> = Mutex::new((Vec::new(), 0));
/// Dropping pages interrupts every other thread of the process and makes
/// the next function fault again, so it is done once for many functions.
const DROP_EVERY: u32 = 24;

fn note_read(blob: &'static [u8]) {
    let mut read = READ.lock().unwrap();
    read.1 += 1;
    if !read.0.iter().any(|s| std::ptr::eq(*s, blob)) {
        read.0.push(blob);
    }
    if read.1 == DROP_EVERY {
        drop_pages(&mut read);
    }
}

/// The pages of a file that were read stay resident until dropped: all
/// of a unit's, since a fault maps the cached pages around it too.
fn drop_pages((units, n): &mut (Vec<&'static [u8]>, u32)) {
    // SAFETY: the pages are a private mapping of a file, never written.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        for src in units.drain(..) {
            let a = src.as_ptr() as usize & !(page - 1);
            libc::madvise(a as *mut libc::c_void, src.as_ptr() as usize + src.len() - a, libc::MADV_DONTNEED);
        }
    }
    *n = 0;
}

/// Drop the pages the boot read.
pub fn finish_boot() {
    drop_pages(&mut READ.lock().unwrap());
}
