//! One fixpoint solver for the bit-vector dataflow problems over a
//! function's CPS graph (liveness now; escape and type facts later).

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BitSet {
    w: Vec<u64>,
}

impl BitSet {
    pub fn new(n: usize) -> BitSet {
        BitSet {
            w: vec![0; n.div_ceil(64)],
        }
    }
    #[inline]
    pub fn insert(&mut self, i: usize) {
        self.w[i / 64] |= 1 << (i % 64);
    }
    #[inline]
    pub fn remove(&mut self, i: usize) {
        self.w[i / 64] &= !(1 << (i % 64));
    }
    #[inline]
    pub fn contains(&self, i: usize) -> bool {
        self.w[i / 64] & (1 << (i % 64)) != 0
    }
    /// self |= other; returns whether self changed.
    pub fn union(&mut self, o: &BitSet) -> bool {
        let mut changed = false;
        for (a, b) in self.w.iter_mut().zip(&o.w) {
            let n = *a | *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }
    pub fn subtract(&mut self, o: &BitSet) {
        for (a, b) in self.w.iter_mut().zip(&o.w) {
            *a &= !*b;
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.w.iter().enumerate().flat_map(|(i, &word)| {
            let mut x = word;
            std::iter::from_fn(move || {
                if x == 0 {
                    None
                } else {
                    let b = x.trailing_zeros() as usize;
                    x &= x - 1;
                    Some(i * 64 + b)
                }
            })
        })
    }
    pub fn is_empty(&self) -> bool {
        self.w.iter().all(|&x| x == 0)
    }
}

/// Backward problem: `in[i] = gen[i] | (out[i] - kill[i])`,
/// `out[i] = union of in[s] for successors s`. Returns (in, out).
pub fn solve_backward(
    succs: &[Vec<usize>],
    gen_: &[BitSet],
    kill: &[BitSet],
    width: usize,
) -> (Vec<BitSet>, Vec<BitSet>) {
    let n = succs.len();
    let mut ins = vec![BitSet::new(width); n];
    let mut outs = vec![BitSet::new(width); n];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, ss) in succs.iter().enumerate() {
        for &s in ss {
            preds[s].push(i);
        }
    }
    // Labels are in reverse post-order; process them backwards first.
    let mut work: Vec<usize> = (0..n).collect();
    let mut queued = vec![true; n];
    while let Some(i) = work.pop() {
        queued[i] = false;
        let mut out = BitSet::new(width);
        for &s in &succs[i] {
            out.union(&ins[s]);
        }
        let mut inn = out.clone();
        inn.subtract(&kill[i]);
        inn.union(&gen_[i]);
        outs[i] = out;
        if inn != ins[i] {
            ins[i] = inn;
            for &p in &preds[i] {
                if !queued[p] {
                    queued[p] = true;
                    work.push(p);
                }
            }
        }
    }
    (ins, outs)
}
