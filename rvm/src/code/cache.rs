//! Compiled-code cache (M4): the backend's output for a compilation unit,
//! stored on disk so a later run skips parsing, the passes, liveness and
//! the backend.
//!
//! A unit's functions are position independent once three kinds of
//! reference are made symbolic:
//! - function ids (`CallK`, `TailCallK`, `Code`, `EffInfo::callees`, the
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
//! The file is valid for one build of rvm (instruction layout and
//! primitive indices are build-specific): the key includes the
//! executable's size and modification time.

use super::bytecode::*;
use super::{EffInfo, Func, KwSpec, StackMaps};
use crate::ir::sexp::Sexp;
use crate::object::{self, Value};
use rustc_hash::FxHashMap as HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::cell::RefCell;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32};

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
    /// A literal by its index in the unit's literal table (decoded units).
    Node(u32),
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

/// Decoded literal-table entry.
enum DNode {
    Atom(Sexp),
    Pair(u32, u32),
    Vector(Vec<u32>),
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

const MAGIC: &[u8; 8] = b"rvmcode4";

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
    pub fn unit(&mut self, funcs: &[Func], entry: u32, recipes: &HashMap<u64, Recipe>) -> bool {
        let base = funcs.first().map_or(0, |f| f.id);
        let mut u = UnitW {
            recipes,
            index: HashMap::default(),
            order: Vec::new(),
            base,
            nfuns: funcs.len() as u32,
        };
        let mut body = W { b: Vec::with_capacity(1 << 14) };
        for (k, f) in funcs.iter().enumerate() {
            if f.id != base + k as u32 || put_func(&mut u, &mut body, f).is_none() {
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
        let w = &mut self.w;
        w.uv(funcs.len() as u64);
        w.uv(entry as u64);
        w.uv(lits.nodes.len() as u64);
        for n in &lits.nodes {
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
                    w.u8(3);
                    w.str(name);
                    w.uv(v.len() as u64);
                    for &x in v {
                        w.uv(x as u64);
                    }
                }
            }
        }
        w.uv(u.order.len() as u64);
        for (r, &li) in u.order.iter().zip(&lit_ids) {
            match r {
                Recipe::Lit(_) => {
                    w.u8(0);
                    w.uv(li as u64)
                }
                Recipe::Node(_) => unreachable!(),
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
        w.uv(body.b.len() as u64);
        w.b.extend_from_slice(&body.b);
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
    w.u8(f.eff.local);
    w.uv(f.eff.callees.len() as u64);
    for &c in f.eff.callees.iter() {
        w.uv(u.rel(c)? as u64);
    }
    w.uv(f.eff.tops.len() as u64);
    for (cell, name) in f.eff.tops.iter() {
        let Some(Recipe::Cell(key)) = u.recipes.get(&cell.0) else { return None };
        w.str(key);
        w.str(name);
    }
    Some(())
}

// ----------------------------------------------------------------- reading

/// A decoded unit, before its constants exist (no heap access: decoding
/// can run on any thread).
pub struct Unit {
    nfuns: u32,
    entry: u32,
    nodes: Vec<DNode>,
    recipes: Vec<Recipe>,
    funcs: Vec<FuncD>,
    /// The bytes `decode` read, which stay mapped: function bodies are
    /// decoded again from them when first needed (`decode_body`).
    src: &'static [u8],
}

impl Unit {
    /// Give the unit the bytes it was decoded from, which must outlive the
    /// process (a cache file mapped for good).
    pub fn set_source(&mut self, src: &'static [u8]) {
        self.src = src;
    }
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
    local: u8,
    callees: Box<[u32]>,
    tops: Vec<(String, String)>,
    /// Where the function is in the decoded bytes.
    span: (usize, usize),
}

impl FuncD {
    /// Keep what a function is known by before it runs (name, frame size,
    /// constants, effects); `decode_body` reads the rest again. Decoding
    /// all of it kept the code of every boot function resident, 6.6 MB of
    /// which `hello` runs 208 functions out of 2,361.
    fn strip(&mut self) {
        self.code = Vec::new();
        self.fix = Vec::new();
        self.lists = Box::new([]);
        self.tables = Box::new([]);
        self.kwargs = Vec::new();
        self.throws = Vec::new();
        self.hints = Vec::new();
        self.dbg = Box::new([]);
        self.maps = StackMaps::default();
        self.entries = Box::new([]);
    }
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

/// Decode every unit of a cache file.
pub fn decode(bytes: &[u8]) -> R<Vec<Unit>> {
    if bytes.len() < 12 || &bytes[..8] != MAGIC {
        return Err("bad magic");
    }
    let n = u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap());
    let mut r = Rd { b: &bytes[..bytes.len() - 4], p: 8 };
    let mut units = Vec::new();
    for _ in 0..n {
        let nfuns = r.u32()?;
        let entry = r.u32()?;
        if entry >= nfuns {
            return Err("bad entry");
        }
        let nn = r.len()?;
        let mut nodes = Vec::with_capacity(nn);
        for i in 0..nn as u32 {
            let idx = |r: &mut Rd| -> R<u32> {
                let x = r.u32()?;
                if x >= i {
                    return Err("bad literal ref");
                }
                Ok(x)
            };
            nodes.push(match r.u8()? {
                0 => DNode::Atom(get_sexp(&mut r)?),
                1 => DNode::Pair(idx(&mut r)?, idx(&mut r)?),
                t @ (2 | 3) => {
                    let name = if t == 3 { r.str()? } else { String::new() };
                    let n = r.len()?;
                    let mut v = Vec::with_capacity(n);
                    for _ in 0..n {
                        v.push(idx(&mut r)?);
                    }
                    if t == 3 {
                        DNode::Ctor(name, v)
                    } else {
                        DNode::Vector(v)
                    }
                }
                _ => return Err("bad literal tag"),
            });
        }
        let nr = r.len()?;
        let mut recipes = Vec::with_capacity(nr);
        for _ in 0..nr {
            recipes.push(match r.u8()? {
                0 => {
                    let i = r.u32()?;
                    if i as usize >= nn {
                        return Err("bad literal index");
                    }
                    Recipe::Node(i)
                }
                1 => Recipe::Builtin(r.str()?),
                2 => Recipe::TopVar(r.str()?),
                3 => Recipe::Cell(r.str()?),
                4 => Recipe::TheModule,
                5 => {
                    let id = r.u32()?;
                    if id >= nfuns {
                        return Err("bad closure id");
                    }
                    Recipe::Closure(id)
                }
                _ => return Err("bad recipe"),
            });
        }
        let _body_len = r.uv()?;
        let mut funcs = Vec::with_capacity(nfuns as usize);
        for _ in 0..nfuns {
            let start = r.p;
            let mut f = get_func(&mut r, nfuns, nr)?;
            f.span = (start, r.p);
            f.strip();
            funcs.push(f);
        }
        units.push(Unit { nfuns, entry, nodes, recipes, funcs, src: &[] });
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
    let local = r.u8()?;
    let nc = r.len()?;
    let mut callees = Vec::with_capacity(nc);
    for _ in 0..nc {
        let c = r.u32()?;
        if c >= nfuns {
            return Err("bad callee");
        }
        callees.push(c);
    }
    let mut tops = Vec::new();
    for _ in 0..r.len()? {
        tops.push((r.str()?, r.str()?));
    }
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
        local,
        callees: callees.into(),
        tops,
        span: (0, 0),
    })
}

/// Make a decoded unit's constants, install its functions and return its
/// entry thunk. Runs on a mutator thread. Fails (before any effect) if the
/// unit needs a literal constructor no plugin registered.
pub fn instantiate(u: Unit) -> Result<Value, String> {
    use crate::backend::Env;
    for n in &u.nodes {
        if let DNode::Ctor(name, _) = n {
            if object::literal_ctor(name).is_none() {
                return Err(format!("no literal constructor for {}", name));
            }
        }
    }
    let base = super::table().reserve(u.nfuns as usize);
    let mut env = crate::interp::globals::CompileEnv::default();
    let mut lits: Vec<Value> = Vec::with_capacity(u.nodes.len());
    for n in &u.nodes {
        let v = match n {
            DNode::Atom(s) => s.to_literal_inner(),
            DNode::Pair(a, b) => object::literal_pair(lits[*a as usize], lits[*b as usize]),
            DNode::Vector(v) => {
                let xs: Vec<Value> = v.iter().map(|&i| lits[i as usize]).collect();
                object::literal_vector(&xs)
            }
            DNode::Ctor(name, v) => {
                let xs: Vec<Value> = v.iter().map(|&i| lits[i as usize]).collect();
                (object::literal_ctor(name).unwrap())(&xs)
            }
        };
        lits.push(v);
    }
    let vals: Vec<Value> = u
        .recipes
        .iter()
        .map(|r| match r {
            Recipe::Lit(s) => s.to_literal(),
            Recipe::Node(i) => lits[*i as usize],
            Recipe::Builtin(n) => env.builtin(n).unwrap_or(object::FALSE),
            Recipe::TopVar(n) => env.toplevel_var(object::intern(n)),
            Recipe::Cell(k) => env.cache_cell(k),
            Recipe::TheModule => env.the_module(),
            Recipe::Closure(id) => object::immortal_closure(base + id),
        })
        .collect();
    let ctx = Arc::new(UnitCtx { vals, base, nfuns: u.nfuns, nr: u.recipes.len(), src: u.src });
    let mut lazy = LAZY.lock().unwrap();
    for (k, f) in u.funcs.into_iter().enumerate() {
        let id = base + k as u32;
        let tops = f.tops.into_iter().map(|(k, n)| (env.cache_cell(&k), n)).collect();
        lazy.insert(id, (&u.src[f.span.0..f.span.1], ctx.clone()));
        let func = Func {
            id,
            name: ctx.val(f.name),
            props: ctx.val(f.props),
            code: Box::new([I::Decode]),
            nslots: f.nslots,
            frame_len: f.frame_len,
            lists: Box::new([]),
            tables: Box::new([]),
            kwargs: Box::new([]),
            throws: Box::new([]),
            consts: f.consts.into_iter().map(|c| ctx.val(c)).collect(),
            call_hints: Box::new([]),
            dbg: Box::new([]),
            maps: StackMaps::default(),
            native: AtomicPtr::new(std::ptr::null_mut()),
            native_body: AtomicPtr::new(std::ptr::null_mut()),
            counter: AtomicU32::new(0),
            entries: Box::new([]),
            cps: None,
            eff: EffInfo {
                local: f.local,
                callees: f.callees.iter().map(|c| c + base).collect(),
                tops,
            },
            eff_memo: AtomicU8::new(super::NO_EFFECTS_YET),
            observed: AtomicU8::new(0),
        };
        super::table().install(func);
    }
    Ok(object::immortal_closure(base + u.entry))
}

/// What the functions of an instantiated unit need to decode their body.
struct UnitCtx {
    vals: Vec<Value>,
    base: u32,
    nfuns: u32,
    nr: usize,
    /// The unit's bytes in the mapped cache file.
    src: &'static [u8],
}

impl UnitCtx {
    fn val(&self, x: u64) -> Value {
        if x & 7 == 1 { self.vals[(x >> 3) as usize - 1] } else { Value(x) }
    }
}

type Body = (&'static [u8], Arc<UnitCtx>);

/// Functions installed with an `I::Decode` body: their bytes and unit.
static LAZY: Mutex<rustc_hash::FxHashMap<u32, Body>> = Mutex::new(rustc_hash::FxHashMap::with_hasher(rustc_hash::FxBuildHasher));

/// Decode the body of function `id` (installed by `instantiate`) and
/// install the whole function in its place. The header stays what it
/// was (callers may hold it: it is never freed).
pub fn decode_body(id: u32) -> &'static Func {
    let mut lazy = LAZY.lock().unwrap();
    let Some((bytes, ctx)) = lazy.remove(&id) else {
        return super::get(id);
    };
    let h = super::get(id);
    let mut r = Rd { b: bytes, p: 0 };
    // The bytes were checked when the cache file was loaded, and the file
    // stays mapped: it cannot fail now.
    let f = get_func(&mut r, ctx.nfuns, ctx.nr).expect("code cache body");
    let mut code = f.code;
    for &(pc, kind) in &f.fix {
        match (&mut code[pc as usize], kind) {
            (I::Const(_, v), 1) | (I::BrConst { c: v, .. }, 1) => *v = ctx.val(v.0),
            (I::CallK { func, .. }, 2) | (I::TailCallK { func, .. }, 2) | (I::Code(_, func), 2) => *func += ctx.base,
            _ => unreachable!(),
        }
    }
    let func = Func {
        id,
        name: h.name,
        props: h.props,
        code: code.into(),
        nslots: h.nslots,
        frame_len: h.frame_len,
        lists: f.lists,
        tables: f.tables,
        kwargs: f
            .kwargs
            .into_iter()
            .map(|(keys, allow_other, rest_slot)| KwSpec {
                keys: keys.into_iter().map(|(v, s)| (ctx.val(v), s)).collect(),
                allow_other,
                rest_slot,
            })
            .collect(),
        throws: f.throws.into_iter().map(|(a, b)| (ctx.val(a), ctx.val(b))).collect(),
        consts: h.consts.clone(),
        call_hints: f.hints.into_iter().map(|(pc, c)| (pc, ctx.val(c))).collect(),
        dbg: f.dbg,
        maps: f.maps,
        native: AtomicPtr::new(std::ptr::null_mut()),
        native_body: AtomicPtr::new(std::ptr::null_mut()),
        counter: AtomicU32::new(h.counter.load(Relaxed)),
        entries: f.entries,
        cps: None,
        eff: EffInfo { local: h.eff.local, callees: h.eff.callees.clone(), tops: h.eff.tops.clone() },
        eff_memo: AtomicU8::new(h.eff_memo.load(Relaxed)),
        observed: AtomicU8::new(h.observed.load(Relaxed)),
    };
    super::table().install(func);
    // The pages read stay resident as file pages until dropped: all of
    // the unit's, since a fault maps the cached pages around it too.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        let a = ctx.src.as_ptr() as usize & !(page - 1);
        libc::madvise(a as *mut libc::c_void, ctx.src.as_ptr() as usize + ctx.src.len() - a, libc::MADV_DONTNEED);
    }
    drop(lazy);
    super::get(id)
}
