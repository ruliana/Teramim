//! One fixpoint solver for the bit-vector dataflow problems over a
//! function's CPS graph (liveness now; escape and type facts later).

/// A set of small integers: the words of its bit vector that are not
/// zero, by position. (A long function has many variables and labels, and
/// few variables live at each label: whole vectors take the square of
/// its length.)
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BitSet {
    w: Vec<(u32, u64)>,
}

impl BitSet {
    fn add(&mut self, at: u32, bits: u64) {
        match self.w.binary_search_by_key(&at, |x| x.0) {
            Ok(k) => self.w[k].1 |= bits,
            Err(k) => self.w.insert(k, (at, bits)),
        }
    }
    pub fn insert(&mut self, i: usize) {
        self.add((i / 64) as u32, 1 << (i % 64));
    }
    pub fn contains(&self, i: usize) -> bool {
        let at = (i / 64) as u32;
        self.w.binary_search_by_key(&at, |x| x.0).is_ok_and(|k| self.w[k].1 & (1 << (i % 64)) != 0)
    }
    /// self |= other.
    pub fn union(&mut self, o: &BitSet) {
        for &(at, bits) in &o.w {
            self.add(at, bits);
        }
    }
    pub fn subtract(&mut self, o: &BitSet) {
        for &(at, bits) in &o.w {
            if let Ok(k) = self.w.binary_search_by_key(&at, |x| x.0) {
                self.w[k].1 &= !bits;
            }
        }
        self.w.retain(|x| x.1 != 0);
    }
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.w.iter().flat_map(|&(at, word)| {
            let mut x = word;
            std::iter::from_fn(move || {
                (x != 0).then(|| {
                    let b = x.trailing_zeros() as usize;
                    x &= x - 1;
                    at as usize * 64 + b
                })
            })
        })
    }
}

/// Backward problem: `in[i] = gen[i] | (out[i] - kill[i])`,
/// `out[i] = union of in[s] for successors s`. Returns (in, out).
pub fn solve_backward(
    succs: &[Vec<usize>],
    gen_: &[BitSet],
    kill: &[BitSet],
) -> (Vec<BitSet>, Vec<BitSet>) {
    let n = succs.len();
    let mut ins = vec![BitSet::default(); n];
    let mut outs = vec![BitSet::default(); n];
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
        let mut out = BitSet::default();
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
