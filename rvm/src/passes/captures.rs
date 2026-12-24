//! What closures hold in place of a variable's value (section 10.6).
//!
//! The compiler puts a captured variable in a box if something assigns it,
//! and several of them in a pair or vector if functions share them. A box
//! is also how it ties a knot: `(define-record-type <p> ...)` refers to
//! its constructor, and that to `<p>`, so `<p>` is a box that is filled in
//! once. `effects::effect_of` must tell these from objects that change:
//! this analysis finds the boxes, pairs and vectors that are written only
//! while they are being set up, and that nothing but closures' code sees.
//!
//! It computes which of a program's boxes, pairs, vectors and closures
//! each variable may hold (`Captures::flow`), then crosses out those that
//! some use of a variable shows to others or writes to (`Captures::check`).

use crate::ir::cps::*;
use crate::ir::sexp::Sexp;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

/// What a slot of a closure holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Capture {
    /// The value of a variable.
    Value,
    /// A box that gets its value once.
    Box,
    /// A pair or vector of these.
    Parts(Vec<Capture>),
}

/// The keyword in the box of a definition that others before it refer to
/// (language/tree-il/fix-letrec.scm).
pub const UNSET: &str = "%letrec-variable-not-set-yet";

/// How deep `Parts` nest before they are a `Value`.
const MAX_DEPTH: usize = 6;

/// An object that is not one of the program's: a parameter, what a call
/// returns.
const OTHER: Var = Var::MAX;

/// A variable, or a place in an object.
type Node = u32;

pub struct Captures<'a> {
    prog: &'a Program,
    owners: Vec<Label>,
    /// The objects, each named by the variable it is made in: where, how,
    /// and of what.
    objects: HashMap<Var, (Label, &'a str, Vec<Option<Var>>)>,
    /// What each node may hold.
    holds: Vec<HashSet<Var>>,
    places: HashMap<(Var, u32), Node>,
    /// The stores into each object: the place and the value.
    stores: HashMap<Var, Vec<(u32, Var)>>,
    /// The closures of each function: its slots, and the variables they
    /// are made in.
    closures: HashMap<Label, (u32, Vec<Var>)>,
    /// The constants that stand for a value that is stored later: in a box
    /// the unspecified value or `UNSET` (true), elsewhere #f.
    fillers: HashSet<(Var, bool)>,
    /// The objects that others see, or that change.
    seen: HashSet<Var>,
    /// By `find_loops`.
    loops: Vec<bool>,
    /// What each object is; `Value` while that is being found out.
    known: HashMap<Var, Capture>,
}

/// A primcall that reads (`false`) or writes (`true`) a place in its first
/// argument.
fn access(name: &str, param: &Sexp) -> Option<(bool, u32)> {
    let index = || param.int().map(|i| i as u32);
    Some(match name {
        "box-ref" | "car" => (false, 0),
        "cdr" => (false, 1),
        "vector-ref/immediate" => (false, index()?),
        "closure-ref" => (false, param.pair()?.0.int()? as u32),
        "box-set!" | "set-car!" => (true, 0),
        "set-cdr!" => (true, 1),
        "vector-init!" | "vector-set!/immediate" => (true, index()?),
        "closure-set!" => (true, param.pair()?.0.int()? as u32),
        _ => return None,
    })
}

impl<'a> Captures<'a> {
    pub fn new(prog: &'a Program) -> Captures<'a> {
        let mut c = Captures {
            prog,
            owners: prog.owners(),
            objects: HashMap::default(),
            holds: Vec::new(),
            places: HashMap::default(),
            stores: HashMap::default(),
            closures: HashMap::default(),
            fillers: HashSet::default(),
            seen: HashSet::default(),
            loops: Vec::new(),
            known: HashMap::default(),
        };
        c.find_loops();
        c.flow();
        c.check();
        c
    }

    fn terms(&self) -> impl Iterator<Item = (Label, &'a Term)> + use<'a> {
        self.prog.conts.iter().enumerate().filter_map(|(l, c)| match c {
            Cont::Kargs { term, .. } => Some((l as Label, term)),
            _ => None,
        })
    }

    fn bound(&self, k: Label) -> &'a [Var] {
        match &self.prog.conts[k as usize] {
            Cont::Kargs { vars, .. } => vars,
            _ => &[],
        }
    }

    /// Find what every variable may hold: the least sets that agree with
    /// all the definitions.
    fn flow(&mut self) {
        let mut nodes = 0;
        let mut code: HashMap<Var, Label> = HashMap::default();
        let mut selves: HashMap<Label, Var> = HashMap::default();
        for (l, cont) in self.prog.conts.iter().enumerate() {
            match cont {
                Cont::Kargs { vars, term, .. } => {
                    nodes = vars.iter().fold(nodes, |n, v| n.max(v + 1));
                    if let Term::Continue { k, exp: Exp::Code(f) } = term {
                        self.bound(*k).iter().for_each(|v| _ = code.insert(*v, *f));
                    }
                }
                Cont::Kfun { self_var: Some(v), .. } => {
                    nodes = nodes.max(v + 1);
                    selves.insert(l as Label, *v);
                }
                _ => {}
            }
        }
        // A node, and an object it holds.
        let mut todo: Vec<(Node, Var)> = Vec::new();
        let mut copies: HashMap<Node, Vec<Node>> = HashMap::default();
        // Reads and writes of a place in what a variable holds.
        let mut uses: HashMap<Var, Vec<(bool, u32, Var)>> = HashMap::default();
        for cont in &self.prog.conts {
            match cont {
                Cont::Kfun { kentry: Some(k), .. } | Cont::Kclause { kbody: k, .. } | Cont::Kreceive { k, .. } => {
                    todo.extend(self.bound(*k).iter().map(|v| (*v, OTHER)));
                }
                _ => {}
            }
        }
        for (l, term) in self.terms() {
            let Term::Continue { k, exp } = term else {
                let mut next = Vec::new();
                self.prog.conts[l as usize].succs(&mut next);
                todo.extend(next.iter().flat_map(|k| self.bound(*k)).map(|v| (*v, OTHER)));
                continue;
            };
            let vars = self.bound(*k);
            match exp {
                Exp::Values(vs) if vs.len() == vars.len() => {
                    vs.iter().zip(vars).for_each(|(v, x)| copies.entry(*v).or_default().push(*x));
                    continue;
                }
                Exp::Unspecified => self.fillers.extend(vars.iter().map(|v| (*v, true))),
                Exp::Const(Sexp::Keyword(n)) if **n == *UNSET => self.fillers.extend(vars.iter().map(|v| (*v, true))),
                Exp::Const(c) if c.is_false() => self.fillers.extend(vars.iter().map(|v| (*v, false))),
                Exp::CallK { k, proc: Some(p), .. } => {
                    if let Some(me) = selves.get(k) {
                        copies.entry(*p).or_default().push(*me);
                    }
                }
                Exp::Primcall { name, param, args } => {
                    if let Some((write, i)) = access(name, param) {
                        let x = if write { args.get(1) } else { vars.first() };
                        uses.entry(args[0]).or_default().extend(x.map(|x| (write, i, *x)));
                        continue;
                    }
                    let n = param.int().map_or(0, |n| n as usize);
                    let made = match name.as_str() {
                        "box" | "cons" => args.iter().map(|x| Some(*x)).collect(),
                        "allocate-vector" | "allocate-vector/immediate" if args.is_empty() => vec![None; n],
                        "make-closure" if code.contains_key(&args[0]) => {
                            let f = code[&args[0]];
                            self.closures.entry(f).or_insert((n as u32, Vec::new())).1.extend(vars);
                            todo.extend(selves.get(&f).into_iter().flat_map(|me| vars.iter().map(|v| (*me, *v))));
                            vec![None; n]
                        }
                        _ => {
                            todo.extend(vars.iter().map(|v| (*v, OTHER)));
                            continue;
                        }
                    };
                    for v in vars {
                        self.objects.insert(*v, (l, name, made.clone()));
                        todo.push((*v, *v));
                    }
                    continue;
                }
                _ => {}
            }
            todo.extend(vars.iter().map(|v| (*v, OTHER)));
        }
        self.holds.resize(nodes as usize, HashSet::default());
        let made: Vec<(Var, u32, Var)> = (self.objects.iter())
            .flat_map(|(v, (.., init))| init.iter().enumerate().filter_map(|(i, x)| Some((*v, i as u32, (*x)?))))
            .collect();
        for (v, i, x) in made {
            copies.entry(x).or_default().push(self.place(v, i));
        }
        while let Some((n, o)) = todo.pop() {
            if !self.holds[n as usize].insert(o) {
                continue;
            }
            todo.extend(copies.get(&n).into_iter().flatten().map(|m| (*m, o)));
            for &(write, i, x) in uses.get(&n).into_iter().flatten() {
                if o == OTHER {
                    todo.extend((!write).then_some((x, OTHER)));
                    continue;
                }
                let (from, to) = if write { (x, self.place(o, i)) } else { (self.place(o, i), x) };
                copies.entry(from).or_default().push(to);
                todo.extend(self.holds[from as usize].iter().map(|o| (to, *o)));
            }
        }
    }

    fn place(&mut self, o: Var, i: u32) -> Node {
        *self.places.entry((o, i)).or_insert_with(|| {
            self.holds.push(HashSet::default());
            self.holds.len() as Node - 1
        })
    }

    /// Cross out the objects that some use of a variable shows to anything
    /// but the compiler's own code, or writes to where they may be in use
    /// already.
    fn check(&mut self) {
        // The slots that code reads of closures that `flow` did not find:
        // which closures these may be, and the slot.
        let mut lost: HashSet<(Var, u32)> = HashSet::default();
        let closures: Vec<(Label, (u32, Vec<Var>))> = self.closures.clone().into_iter().collect();
        let made_of: HashMap<Var, Label> = closures.iter().flat_map(|(f, (_, all))| all.iter().map(|v| (*v, *f))).collect();
        for (l, term) in self.terms() {
            let mut shown: Vec<Var> = Vec::new();
            match term {
                // (A test of what it is.)
                Term::Branch { .. } => {}
                Term::Continue { k, exp: Exp::Values(vs) } if self.bound(*k).len() == vs.len() => {}
                Term::Continue { exp: Exp::CallK { args, .. }, .. } => shown.extend(args),
                Term::Continue { exp: Exp::Primcall { name, param, args }, .. } => match (access(name, param), &args[..]) {
                    (Some((false, _)), [x]) => {
                        if name == "closure-ref"
                            && self.holds[*x as usize].contains(&OTHER)
                            && let Some((i, n)) = param.pair()
                        {
                            // Code that reads slots is made for the closures
                            // of one function: one found tells which.
                            let found = &self.holds[*x as usize];
                            let f = found.iter().find_map(|o| made_of.get(o));
                            let like = |c: &&(Label, (u32, Vec<Var>))| f.map_or(Some(c.1.0 as i64) == n.int(), |f| *f == c.0);
                            let all = closures.iter().filter(like).flat_map(|c| &c.1.1);
                            lost.extend(all.filter(|v| !found.contains(v)).map(|v| (*v, i.int().unwrap() as u32)));
                        }
                    }
                    (Some((true, i)), [t, x]) => {
                        // Only the code that makes an object fills it in,
                        // through the variable it is made in.
                        let own = |o: &Var| {
                            let (at, ..) = self.objects[o];
                            o == t && self.owners[at as usize] == self.owners[l as usize] && !self.again(l, at)
                        };
                        let others: Vec<Var> =
                            self.holds[*t as usize].iter().filter(|o| **o != OTHER && !own(o)).copied().collect();
                        self.seen.extend(others);
                        if self.holds[*t as usize].contains(&OTHER) {
                            shown.push(*x);
                        }
                        self.stores.entry(*t).or_default().push((i, *x));
                    }
                    _ if matches!(name.as_str(), "box" | "cons" | "make-closure") => {}
                    _ => shown.extend(args),
                },
                _ => term.uses(&mut shown),
            }
            for x in shown {
                self.seen.extend(&self.holds[x as usize]);
            }
        }
        for place in lost {
            self.seen.extend(self.places.get(&place).into_iter().flat_map(|p| &self.holds[*p as usize]));
        }
        // What such an object holds is shown with it. (Not a closure's
        // slots: only its code reads them.)
        let mut todo: Vec<Var> = self.seen.iter().copied().collect();
        while let Some(o) = todo.pop() {
            let Some((_, name, init)) = self.objects.get(&o) else { continue };
            if *name == "make-closure" {
                continue;
            }
            for i in 0..init.len() as u32 {
                let held = self.places.get(&(o, i)).map(|p| &self.holds[*p as usize]);
                todo.extend(held.into_iter().flatten().filter(|x| self.seen.insert(**x)));
            }
        }
    }

    /// Whether the store at `l` may run twice for one object made at `made`.
    fn again(&self, l: Label, made: Label) -> bool {
        if !self.loops[l as usize] {
            return false;
        }
        let mut seen: HashSet<Label> = HashSet::from_iter([made]);
        let mut todo = Vec::new();
        self.prog.conts[l as usize].succs(&mut todo);
        while let Some(k) = todo.pop() {
            if k == l {
                return true;
            }
            if seen.insert(k) {
                self.prog.conts[k as usize].succs(&mut todo);
            }
        }
        false
    }

    /// The continuations that may run twice in a call, and some more.
    fn find_loops(&mut self) {
        let n = self.prog.conts.len();
        self.loops = vec![true; n];
        let mut next: Vec<Vec<Label>> = vec![Vec::new(); n];
        let mut before: Vec<Vec<Label>> = vec![Vec::new(); n];
        for (l, c) in self.prog.conts.iter().enumerate() {
            c.succs(&mut next[l]);
            next[l].iter().for_each(|k| before[*k as usize].push(l as Label));
        }
        // Take off the ones that nothing left leads to, then the ones that
        // lead to nothing left.
        for (from, to) in [(&before, &next), (&next, &before)] {
            let mut left: Vec<usize> = from.iter().map(|f| f.iter().filter(|k| self.loops[**k as usize]).count()).collect();
            let mut todo: Vec<Label> = (0..n).filter(|l| self.loops[*l] && left[*l] == 0).map(|l| l as Label).collect();
            while let Some(l) = todo.pop() {
                self.loops[l as usize] = false;
                for k in to[l as usize].iter().filter(|k| self.loops[**k as usize]) {
                    left[*k as usize] -= 1;
                    if left[*k as usize] == 0 {
                        todo.push(*k);
                    }
                }
            }
        }
    }

    /// The slots of the closures made of function `f` that hold no plain
    /// values.
    pub fn of(&mut self, f: Label) -> Vec<(u32, Capture)> {
        let Some((n, closures)) = self.closures.get(&f).cloned() else { return Vec::new() };
        let mut found = Vec::new();
        for i in 0..n {
            let mut all: Vec<Capture> = closures.iter().map(|v| self.part(*v, i, 0)).collect();
            all.dedup();
            if let [c] = &all[..]
                && *c != Capture::Value
            {
                found.push((i, c.clone()));
            }
        }
        found
    }

    /// The one value that place `i` of object `o` ever gets.
    fn only(&self, o: Var, i: u32) -> Option<Var> {
        let (_, name, init) = &self.objects[&o];
        let mut all: Vec<Var> = self.stores.get(&o).into_iter().flatten().filter(|s| s.0 == i).map(|s| s.1).collect();
        let filled = !all.is_empty();
        all.extend(init[i as usize].filter(|x| !(filled && self.fillers.contains(&(*x, *name == "box")))));
        if let [x] = all[..] { Some(x) } else { None }
    }

    /// What place `i` of object `o` holds.
    fn part(&mut self, o: Var, i: u32, depth: usize) -> Capture {
        let Some(x) = self.only(o, i) else { return Capture::Value };
        let mut held = self.holds[x as usize].iter().copied();
        let (Some(o), None) = (held.next(), held.next()) else { return Capture::Value };
        if o == OTHER || depth > MAX_DEPTH || self.seen.contains(&o) { Capture::Value } else { self.object(o, depth + 1) }
    }

    fn object(&mut self, o: Var, depth: usize) -> Capture {
        if let Some(c) = self.known.get(&o) {
            return c.clone();
        }
        self.known.insert(o, Capture::Value);
        let (_, name, ref init) = self.objects[&o];
        let n = init.len() as u32;
        let c = match name {
            "make-closure" => Capture::Value,
            _ if (0..n).any(|i| self.only(o, i).is_none()) => Capture::Value,
            // (One around another of these: not the compiler's.)
            "box" if self.part(o, 0, depth) == Capture::Value => Capture::Box,
            "box" => Capture::Value,
            _ => Capture::Parts((0..n).map(|i| self.part(o, i, depth)).collect()),
        };
        self.known.insert(o, c.clone());
        c
    }
}
