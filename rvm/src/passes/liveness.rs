//! Liveness analysis for one function (kernel: stack maps depend on it).

use super::solver::{BitSet, solve_backward};
use crate::ir::cps::*;
use rustc_hash::FxHashMap as HashMap;

/// Primcalls whose result is an unboxed machine word (f64, u64, s64) and
/// so must never appear in a stack map.
pub fn raw_result(name: &str) -> bool {
    matches!(
        name,
        "scm->f64"
            | "load-f64"
            | "fadd"
            | "fsub"
            | "fmul"
            | "fdiv"
            | "fsqrt"
            | "fabs"
            | "fneg"
            | "ffloor"
            | "fceiling"
            | "fsin"
            | "fcos"
            | "ftan"
            | "fasin"
            | "facos"
            | "fatan"
            | "fatan2"
            | "fadd/immediate"
            | "fmul/immediate"
            | "fsub/immediate"
            | "s64->f64"
            | "u64->f64"
            | "scm->u64"
            | "scm->u64/truncate"
            | "scm->s64"
            | "load-u64"
            | "load-s64"
            | "uadd"
            | "usub"
            | "umul"
            | "sadd"
            | "ssub"
            | "smul"
            | "uadd/immediate"
            | "usub/immediate"
            | "umul/immediate"
            | "sadd/immediate"
            | "ssub/immediate"
            | "smul/immediate"
            | "ulogand"
            | "ulogior"
            | "ulogxor"
            | "ulogsub"
            | "ursh"
            | "ulsh"
            | "srsh"
            | "ursh/immediate"
            | "ulsh/immediate"
            | "srsh/immediate"
            | "slsh"
            | "slsh/immediate"
            | "untag-fixnum"
            | "untag-char"
            | "u64->s64"
            | "s64->u64"
            | "assume-u64"
            | "assume-s64"
            | "word-ref/immediate"
            | "symbol-hash"
            | "bv-length"
            | "bv-contents"
            | "string-utf8-length"
            | "ulogand/immediate"
            | "pointer-ref/immediate"
            | "u8-ref"
            | "s8-ref"
            | "u16-ref"
            | "s16-ref"
            | "u32-ref"
            | "s32-ref"
            | "u64-ref"
            | "s64-ref"
            | "f32-ref"
            | "f64-ref"
    )
}

pub struct FnInfo {
    pub kfun: Label,
    /// Labels of the function, sorted (Guile renumbers in reverse post-order).
    pub labels: Vec<Label>,
    pub index: HashMap<Label, usize>,
    pub vars: Vec<Var>,
    pub var_index: HashMap<Var, usize>,
    /// Per label: vars live on entry (before the label binds its own vars).
    pub live_in: Vec<BitSet>,
    pub live_out: Vec<BitSet>,
    /// Per label: vars used by the label's term.
    pub uses: Vec<BitSet>,
    /// Per label: vars kept live because a prompt handler may resume the
    /// frame (prompt bodies), or for a debugger to see (the arguments, in
    /// a program that keeps them).
    pub extra: Vec<BitSet>,
    /// Per var: holds an unboxed word, not a value.
    pub raw: Vec<bool>,
}

impl FnInfo {
    /// Vars live right after label `i` binds its variables: everything the
    /// label's term reads plus everything live after it.
    pub fn live_after_binding(&self, i: usize) -> BitSet {
        let mut s = self.uses[i].clone();
        s.union(&self.live_out[i]);
        s.union(&self.extra[i]);
        s
    }
    /// Vars live when control arrives at label `i` (for receive points).
    pub fn live_through(&self, i: usize) -> BitSet {
        let mut s = self.live_in[i].clone();
        s.union(&self.extra[i]);
        s
    }
    pub fn vi(&self, v: Var) -> usize {
        self.var_index[&v]
    }
}

pub fn reachable_labels(prog: &Program, kfun: Label) -> Vec<Label> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut stack = vec![kfun];
    let mut s = Vec::new();
    while let Some(l) = stack.pop() {
        if !seen.insert(l) {
            continue;
        }
        s.clear();
        prog.conts[l as usize].succs(&mut s);
        stack.extend(s.iter().copied());
    }
    let mut labels: Vec<Label> = seen.into_iter().collect();
    labels.sort();
    labels
}

pub fn analyze(prog: &Program, kfun: Label) -> FnInfo {
    let labels = reachable_labels(prog, kfun);
    let index: HashMap<Label, usize> = labels.iter().enumerate().map(|(i, &l)| (l, i)).collect();
    let cont = |l: Label| &prog.conts[l as usize];

    let mut vars = Vec::new();
    let mut var_index = HashMap::default();
    let mut add_var = |v: Var, vars: &mut Vec<Var>| {
        var_index.entry(v).or_insert_with(|| {
            vars.push(v);
            vars.len() - 1
        });
    };
    if let Cont::Kfun {
        self_var: Some(v), ..
    } = cont(kfun)
    {
        add_var(*v, &mut vars);
    }
    for &l in &labels {
        if let Cont::Kargs { vars: vs, .. } = cont(l) {
            for &v in vs {
                add_var(v, &mut vars);
            }
        }
    }
    let nv = vars.len();
    let n = labels.len();
    let mut succs = vec![Vec::new(); n];
    let mut gen_ = vec![BitSet::default(); n];
    let mut kill = vec![BitSet::default(); n];
    let mut tmp = Vec::new();
    for (i, &l) in labels.iter().enumerate() {
        tmp.clear();
        cont(l).succs(&mut tmp);
        succs[i] = tmp.iter().filter_map(|s| index.get(s).copied()).collect();
        if let Cont::Kargs { vars: vs, term, .. } = cont(l) {
            let mut u = Vec::new();
            term.uses(&mut u);
            for v in u {
                if let Some(&j) = var_index.get(&v) {
                    gen_[i].insert(j);
                }
            }
            for v in vs {
                kill[i].insert(var_index[v]);
            }
        }
    }
    // A label binds its vars before its term uses them, so its own vars
    // are never live on entry: in = (uses | out) - defs. In gen/kill form
    // that is gen = uses - defs.
    let solver_gen: Vec<BitSet> = gen_
        .iter()
        .zip(&kill)
        .map(|(g, k)| {
            let mut g = g.clone();
            g.subtract(k);
            g
        })
        .collect();
    let (live_in, live_out) = solve_backward(&succs, &solver_gen, &kill);

    // Prompt bodies keep the handler's live variables alive.
    let mut extra = vec![BitSet::default(); n];
    for &l in &labels {
        if let Cont::Kargs {
            term: Term::Prompt { k, kh, .. },
            ..
        } = cont(l)
        {
            let h = &live_in[index[kh]];
            for b in prompt_body(prog, *k) {
                if let Some(&bi) = index.get(&b) {
                    extra[bi].union(h);
                }
            }
        }
    }

    if prog.keep_arguments {
        // The procedure itself too: `,retry' calls it again.
        if let Cont::Kfun { self_var: Some(v), .. } = cont(kfun) {
            for (_, e) in labels.iter().zip(&mut extra).filter(|(l, _)| **l != kfun) {
                e.insert(var_index[v]);
            }
        }
        for &l in &labels {
            // (A function called only by its label has no clause.)
            if let Cont::Kclause { kbody, .. } | Cont::Kfun { kentry: Some(kbody), .. } = cont(l) {
                let Cont::Kargs { vars: args, .. } = cont(*kbody) else { continue };
                for i in body_of_clause(prog, kfun, *kbody).iter().filter_map(|b| index.get(b)) {
                    for v in args {
                        extra[*i].insert(var_index[v]);
                    }
                }
            }
        }
    }

    // Unboxed variables.
    let mut raw = vec![false; nv];
    loop {
        let mut changed = false;
        for &l in &labels {
            let Cont::Kargs {
                term: Term::Continue { k, exp },
                ..
            } = cont(l)
            else {
                continue;
            };
            let Cont::Kargs { vars: kvs, .. } = cont(*k) else {
                continue;
            };
            let mark = |j: usize, raw: &mut Vec<bool>, changed: &mut bool| {
                if !raw[j] {
                    raw[j] = true;
                    *changed = true;
                }
            };
            match exp {
                Exp::Primcall { name, .. } if raw_result(name) => {
                    if let Some(v) = kvs.first() {
                        mark(var_index[v], &mut raw, &mut changed);
                    }
                }
                Exp::Code(_) => {
                    if let Some(v) = kvs.first() {
                        mark(var_index[v], &mut raw, &mut changed);
                    }
                }
                Exp::Values(vs) => {
                    for (a, b) in vs.iter().zip(kvs) {
                        if raw[var_index[a]] {
                            mark(var_index[b], &mut raw, &mut changed);
                        }
                    }
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }

    FnInfo {
        kfun,
        labels,
        index,
        vars,
        var_index,
        live_in,
        live_out,
        uses: gen_,
        extra,
        raw,
    }
}

/// Labels that run only after `kbody` bound the arguments of its clause:
/// those another clause reaches too have no arguments to keep.
fn body_of_clause(prog: &Program, kfun: Label, kbody: Label) -> Vec<Label> {
    let reach = |from: Label, stop: Label| {
        let mut seen = rustc_hash::FxHashSet::default();
        let mut stack = vec![from];
        let mut s = Vec::new();
        while let Some(l) = stack.pop() {
            if l != stop && seen.insert(l) {
                s.clear();
                prog.conts[l as usize].succs(&mut s);
                stack.extend(s.iter().copied());
            }
        }
        seen
    };
    let other = reach(kfun, kbody);
    reach(kbody, Label::MAX).into_iter().filter(|l| !other.contains(l)).collect()
}

/// Labels in the body of a prompt whose body starts at `k`: reachable from
/// `k` without passing the `unwind` that pops the prompt.
fn prompt_body(prog: &Program, k: Label) -> Vec<Label> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut out = Vec::new();
    let mut stack = vec![(k, 0u32)];
    let mut s = Vec::new();
    while let Some((l, depth)) = stack.pop() {
        if !seen.insert((l, depth)) {
            continue;
        }
        out.push(l);
        let c = &prog.conts[l as usize];
        if let Cont::Kargs { term, .. } = c {
            match term {
                Term::Continue {
                    k: next,
                    exp: Exp::Primcall { name, .. },
                } if name == "unwind" => {
                    if depth > 0 {
                        stack.push((*next, depth - 1));
                    }
                    continue;
                }
                Term::Continue {
                    k: next,
                    exp: Exp::Primcall { name, .. },
                } if name == "wind" => {
                    // `unwind` also pops wind entries; count them.
                    stack.push((*next, depth + 1));
                    continue;
                }
                Term::Prompt { k: body, kh, .. } => {
                    stack.push((*body, depth + 1));
                    stack.push((*kh, depth));
                    continue;
                }
                _ => {}
            }
        }
        s.clear();
        c.succs(&mut s);
        for &x in &s {
            stack.push((x, depth));
        }
    }
    out.sort();
    out.dedup();
    out
}
