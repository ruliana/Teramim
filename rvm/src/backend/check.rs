//! Property P7 checker: slot allocation and stack maps, checked against
//! liveness independently of how the allocator chose slots. Runs when
//! `RVM_CHECK=1` (the property tests set it).
//!
//! 0. A variable that holds a machine word or a double goes only where one
//!    is expected, and nothing else goes there: the collector would take
//!    the word for a value, or the operation the value for a word.
//! 1. No two variables live at the same point share a slot.
//! 2. Binding a variable never overwrites another variable that is still
//!    live after the binding (even when the bound variable itself is dead).
//! 3. Every map recorded at a call or poll holds exactly the slots of the
//!    live value (non-raw) variables there, and no slot of a live raw one.

use crate::code::bytecode::Rep;
use crate::ir::cps::{Cont, Exp, Label, Program, Term, Var};
use crate::ir::ops;
use crate::passes::liveness::FnInfo;
use crate::passes::solver::BitSet;

type S = crate::code::bytecode::S;

fn pairwise(set: &BitSet, slot: &[S], info: &FnInfo, what: &str, l: Label) -> Result<(), String> {
    let mut owner: rustc_hash::FxHashMap<S, usize> = Default::default();
    for v in set.iter() {
        if let Some(&w) = owner.get(&slot[v]) {
            return Err(format!(
                "P7: vars {} and {} share slot {} {} label {}",
                info.vars[w], info.vars[v], slot[v], what, l
            ));
        }
        owner.insert(slot[v], v);
    }
    Ok(())
}

pub fn check_reps(prog: &Program, info: &FnInfo) -> Result<(), String> {
    for &l in &info.labels {
        let Cont::Kargs { term, .. } = &prog.conts[l as usize] else { continue };
        let check = |what: &str, v: Var, want: Rep| {
            if want == Rep::Any || info.raw[info.vi(v)] == (want != Rep::Value) {
                return Ok(());
            }
            Err(format!("P7: var {} at label {} is {}a value, for {}", v, l, if want == Rep::Value { "not " } else { "" }, what))
        };
        let values = |what: &str, vs: &[Var]| vs.iter().try_for_each(|&v| check(what, v, Rep::Value));
        match term {
            Term::Branch { op, args, .. } => args.iter().try_for_each(|&v| check(op, v, ops::test(op).argument()))?,
            Term::Switch { arg, .. } => check("switch", *arg, Rep::Word)?,
            Term::Prompt { tag, .. } => check("prompt", *tag, Rep::Value)?,
            Term::Throw { args, .. } => values("throw", args)?,
            Term::Continue { k, exp } => match exp {
                Exp::Primcall { name, args, .. } => match ops::find(name) {
                    Some(op) => args.iter().enumerate().try_for_each(|(i, &v)| check(name, v, op.argument(i).unwrap_or(Rep::Any)))?,
                    None => values(name, args)?,
                },
                Exp::Call { proc, args } => values("a call", args).and_then(|_| check("a call", *proc, Rep::Value))?,
                Exp::CallK { args, .. } => values("a known call", args)?,
                Exp::Values(vs) if !matches!(prog.conts[*k as usize], Cont::Kargs { .. }) => values("a return", vs)?,
                _ => {}
            },
        }
    }
    Ok(())
}

pub fn check_slots(prog: &Program, info: &FnInfo, slot: &[S]) -> Result<(), String> {
    for (i, &l) in info.labels.iter().enumerate() {
        let after = info.live_after_binding(i);
        pairwise(&after, slot, info, "live after binding at", l)?;
        pairwise(&info.live_through(i), slot, info, "live on entry to", l)?;
        if let Cont::Kargs { vars, .. } = &prog.conts[l as usize] {
            for d in vars {
                let dj = info.vi(*d);
                for w in after.iter() {
                    if w != dj && slot[w] == slot[dj] {
                        return Err(format!(
                            "P7: binding var {} at label {} overwrites live var {} (slot {})",
                            d, l, info.vars[w], slot[dj]
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Check one recorded map against the live set it was made from.
pub fn check_map(info: &FnInfo, slot: &[S], live: &BitSet, map: &BitSet, at: u32) -> Result<(), String> {
    let mut want = rustc_hash::FxHashSet::default();
    for v in live.iter() {
        let s = slot[v] as usize;
        if info.raw[v] {
            if map.contains(s) {
                return Err(format!("P7: map at pc {} marks raw var {} (slot {})", at, info.vars[v], s));
            }
        } else {
            if !map.contains(s) {
                return Err(format!("P7: map at pc {} misses var {} (slot {})", at, info.vars[v], s));
            }
            want.insert(s);
        }
    }
    for s in map.iter() {
        if !want.contains(&s) {
            return Err(format!("P7: map at pc {} marks dead slot {}", at, s));
        }
    }
    Ok(())
}
