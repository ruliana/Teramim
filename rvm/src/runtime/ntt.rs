//! Products of huge integers, by number-theoretic transforms (runtime/huge.rs
//! decides when).
//!
//! The words of an integer are the coefficients of a polynomial, and a
//! transform evaluates a polynomial at the roots of `x^n = 1`, where a
//! product is one multiplication per point. The arithmetic is modulo primes
//! below 2^49, so that a residue is an exact `f64` and a fused multiply-add
//! gives the part of a product that rounding lost: four products at a time
//! on AVX2, two on NEON, where 64-bit integers have no such instruction. The
//! product modulo three or four primes determines the integer.
//!
//! A residue is any number congruent to it, of either sign. Below, `C` is
//! the bound of the absolute values, in multiples of the prime: `mul` of a
//! value of `C` and a root (at most 0.6) leaves 0.5 + C/9 at most, for the
//! rounded quotient is off by up to |a b / p| 3/2^53. All sums stay below 8,
//! and 8p is an exact double.
// Where every processor is `supported`, no call asks for more than it has.
#![cfg_attr(not(target_arch = "x86_64"), allow(unused_unsafe))]

use std::array::from_fn;

/// Whether the processor multiplies and adds with one rounding.
pub fn supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    return is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    true
}

/// Four residues, handled at once.
type V = [f64; 4];

/// A prime `c * 3 * 2^ORDER + 1` below 2^49, and what the transforms need of it.
struct Prime {
    p: f64,
    /// 1/p
    inv: f64,
    /// Elements of order 4, 8, 16, ..., each a square root of the one before.
    root: [f64; ORDER - 1],
    /// An element of order 3.
    third: f64,
    /// The inverses of the primes before this one in `P`.
    of: [f64; 4],
}

const ORDER: usize = 38;
const P: [u64; 4] = [560750930165761, 559101662724097, 550855325515777, 548381424353281];
/// With an element of each that is neither a square nor a cube.
static PRIMES: [Prime; 4] = [prime(0, 7), prime(1, 5), prime(2, 11), prime(3, 11)];

/// `a^e` modulo `p`.
const fn power(mut a: u64, mut e: u64, p: u64) -> u64 {
    let mut r = 1;
    while e > 0 {
        if e & 1 == 1 {
            r = (r as u128 * a as u128 % p as u128) as u64;
        }
        a = (a as u128 * a as u128 % p as u128) as u64;
        e >>= 1;
    }
    r
}

/// The number congruent to `a` that is nearest to 0.
const fn balanced(a: u64, p: u64) -> f64 {
    if a > p / 2 { a as f64 - p as f64 } else { a as f64 }
}

/// Prime number `i`; `g` is neither a square nor a cube.
const fn prime(i: usize, g: u64) -> Prime {
    let p = P[i];
    let mut root = [0.0; ORDER - 1];
    let mut k = 0;
    while k < root.len() {
        root[k] = balanced(power(g, (p - 1) >> (k + 2), p), p);
        k += 1;
    }
    let mut of = [0.0; 4];
    let mut j = 0;
    while j < i {
        of[j] = balanced(power(P[j] % p, p - 2, p), p);
        j += 1;
    }
    Prime { p: p as f64, inv: 1.0 / p as f64, root, third: balanced(power(g, (p - 1) / 3, p), p), of }
}

#[inline(always)]
fn add(a: V, b: V) -> V {
    from_fn(|i| a[i] + b[i])
}

#[inline(always)]
fn sub(a: V, b: V) -> V {
    from_fn(|i| a[i] - b[i])
}

impl Prime {
    /// The residue `a` as a number of at most 0.5.
    #[inline(always)]
    fn reduce(&self, a: V) -> V {
        from_fn(|i| (a[i] * self.inv).round_ties_even().mul_add(-self.p, a[i]))
    }

    #[inline(always)]
    fn mul1(&self, a: f64, b: f64) -> f64 {
        let h = a * b;
        let q = (h * self.inv).round_ties_even();
        // Both terms are exact, and so is their sum.
        q.mul_add(-self.p, h) + a.mul_add(b, -h)
    }

    #[inline(always)]
    fn mul(&self, a: V, b: V) -> V {
        from_fn(|i| self.mul1(a[i], b[i]))
    }
}

/// The first `n` (a power of two) of the roots `r` with which the transforms
/// split: `x^2s - r[i]^2` is `(x^s - r[i]) (x^s + r[i])`. `r[0]` is 1, and
/// `r[2i]` and `r[2i + 1]` are the square roots of `r[i]` and `-r[i]`, so one
/// table serves every length.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn roots(m: &Prime, n: usize) -> Vec<f64> {
    let mut r = vec![0.0; n];
    r[0] = 1.0;
    let mut len = 1;
    for &w in &m.root {
        if len == n {
            break;
        }
        let (lo, hi) = r[..2 * len].split_at_mut(len);
        for (h, l) in hi.iter_mut().zip(lo) {
            *h = m.mul1(*l, w);
        }
        len *= 2;
    }
    r
}

/// The inverse of `r[i]`.
#[inline(always)]
fn inverse(r: &[f64], i: usize) -> f64 {
    if i == 0 { 1.0 } else { -r[i ^ ((1 << i.ilog2()) - 1)] }
}

/// From a polynomial modulo `x^4s - r[i]^4` (four coefficients `s` apart) to
/// the four modulo `x^s - r[4i + k]`: w1, w2 and w3 are r[i], r[2i] and
/// r[2i + 1]. Takes and leaves values of at most 2 (a[1..] of up to 3).
#[inline(always)]
fn forward4(m: &Prime, a: [V; 4], [w1, w2, w3]: [V; 3]) -> [V; 4] {
    let a0 = m.reduce(a[0]);
    let (b2, b3) = (m.mul(a[2], w1), m.mul(a[3], w1));
    let (c0, c2) = (add(a0, b2), sub(a0, b2));
    let (c1, c3) = (add(a[1], b3), sub(a[1], b3));
    let (d1, d3) = (m.mul(c1, w2), m.mul(c3, w3));
    [add(c0, d1), sub(c0, d1), add(c2, d3), sub(c2, d3)]
}

/// `forward4` undone, times 4; the roots are the inverses. Takes and leaves
/// values of at most 1.7.
#[inline(always)]
fn backward4(m: &Prime, x: [V; 4], [w1, w2, w3]: [V; 3]) -> [V; 4] {
    let (e0, e1) = (add(x[0], x[1]), m.mul(sub(x[0], x[1]), w2));
    let (e2, e3) = (add(x[2], x[3]), m.mul(sub(x[2], x[3]), w3));
    [m.reduce(add(e0, e2)), add(e1, e3), m.mul(sub(e0, e2), w1), m.mul(sub(e1, e3), w1)]
}

#[inline(always)]
fn quarters(x: &mut [f64]) -> impl Iterator<Item = [&mut V; 4]> {
    let (a, b) = x.split_at_mut(x.len() / 2);
    let (a0, a1) = a.split_at_mut(a.len() / 2);
    let (a2, a3) = b.split_at_mut(b.len() / 2);
    let [a0, a1, a2, a3] = [a0, a1, a2, a3].map(|s| s.as_chunks_mut().0.iter_mut());
    a0.zip(a1).zip(a2).zip(a3).map(|(((a, b), c), d)| [a, b, c, d])
}

#[inline(always)]
fn thirds(x: &mut [f64]) -> impl Iterator<Item = [&mut V; 3]> {
    let (a, b) = x.split_at_mut(x.len() / 3);
    let (b, c) = b.split_at_mut(b.len() / 2);
    let [a, b, c] = [a, b, c].map(|s| s.as_chunks_mut().0.iter_mut());
    a.zip(b).zip(c).map(|((a, b), c)| [a, b, c])
}

#[inline(always)]
fn forward_step(m: &Prime, x: &mut [f64], i: usize, r: &[f64]) {
    let w = [r[i], r[2 * i], r[2 * i + 1]].map(|w| [w; 4]);
    for [a, b, c, d] in quarters(x) {
        [*a, *b, *c, *d] = forward4(m, [*a, *b, *c, *d], w);
    }
}

#[inline(always)]
fn backward_step(m: &Prime, x: &mut [f64], i: usize, r: &[f64]) {
    let w = [i, 2 * i, 2 * i + 1].map(|i| [inverse(r, i); 4]);
    for [a, b, c, d] in quarters(x) {
        [*a, *b, *c, *d] = backward4(m, [*a, *b, *c, *d], w);
    }
}

#[inline(always)]
fn transpose(x: [V; 4]) -> [V; 4] {
    from_fn(|i| from_fn(|j| x[j][i]))
}

#[inline(always)]
fn load(x: &[f64; 16]) -> [V; 4] {
    from_fn(|i| from_fn(|j| x[4 * i + j]))
}

#[inline(always)]
fn store(x: &mut [f64; 16], v: [V; 4]) {
    *x = from_fn(|i| v[i / 4][i % 4]);
}

/// The roots for the blocks `4i` to `4i + 3`, one in each place of a `V`.
#[inline(always)]
fn last_roots(r: &[f64], i: usize) -> [V; 3] {
    let (r1, r2) = (&r[4 * i..4 * i + 4], &r[8 * i..8 * i + 8]);
    [from_fn(|k| r1[k]), from_fn(|k| r2[2 * k]), from_fn(|k| r2[2 * k + 1])]
}

#[inline(always)]
fn last_inverses(r: &[f64], i: usize) -> [V; 3] {
    if i == 0 {
        return [from_fn(|k| inverse(r, k)), from_fn(|k| inverse(r, 2 * k)), from_fn(|k| inverse(r, 2 * k + 1))];
    }
    let [w1, w2, w3] = last_roots(r, i ^ ((1 << i.ilog2()) - 1));
    [w1, w3, w2].map(|w| from_fn(|k| -w[3 - k]))
}

/// The most values transformed level by level, which fit in the first-level
/// cache; a longer block is split into four first.
const BLOCK: usize = 4096;

/// The values of the polynomial `x` of length 16 * 4^k, taken modulo
/// `x^len - r[i]^4`, at the roots. Their order is that of the splitting, but
/// for each 16, which are transposed.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn forward(m: &Prime, x: &mut [f64], i: usize, r: &[f64]) {
    if x.len() > BLOCK {
        forward_step(m, x, i, r);
        let quarter = x.len() / 4;
        for (k, x) in x.chunks_exact_mut(quarter).enumerate() {
            forward(m, x, 4 * i + k, r);
        }
        return;
    }
    let (mut len, mut first) = (x.len(), i);
    while len > 16 {
        for (k, x) in x.chunks_exact_mut(len).enumerate() {
            forward_step(m, x, first + k, r);
        }
        len /= 4;
        first *= 4;
    }
    for (k, x) in x.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let i = first + k;
        let v = forward4(m, load(x), [r[i], r[2 * i], r[2 * i + 1]].map(|w| [w; 4]));
        store(x, forward4(m, transpose(v), last_roots(r, i)));
    }
}

/// `forward` undone, times the length.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn backward(m: &Prime, x: &mut [f64], i: usize, r: &[f64]) {
    if x.len() > BLOCK {
        let quarter = x.len() / 4;
        for (k, x) in x.chunks_exact_mut(quarter).enumerate() {
            backward(m, x, 4 * i + k, r);
        }
        backward_step(m, x, i, r);
        return;
    }
    let (mut len, mut first) = (16, i * (x.len() / 16));
    for (k, x) in x.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let i = first + k;
        let v = transpose(backward4(m, load(x), last_inverses(r, i)));
        store(x, backward4(m, v, [i, 2 * i, 2 * i + 1].map(|i| [inverse(r, i); 4])));
    }
    while len < x.len() {
        len *= 4;
        first /= 4;
        for (k, x) in x.chunks_exact_mut(len).enumerate() {
            backward_step(m, x, first + k, r);
        }
    }
}

/// From a polynomial modulo `x^3s - 1` to the three modulo `x^s - w^k`, for
/// `w` of order 3. The inverse, times 3, is the same with `b` and `c`
/// exchanged.
#[inline(always)]
fn split3(m: &Prime, [a, b, c]: [V; 3]) -> [V; 3] {
    let t = m.mul(sub(b, c), [m.third; 4]);
    [add(add(a, b), c), add(sub(a, c), t), sub(sub(a, b), t)]
}

/// A polynomial in `x` modulo `x^s - w^k` is one in `y` modulo `y^s - 1`
/// when `x = u y`, for `u` a power of `w` whose power `s` is `w^k`: the
/// powers of `u` for k = 1 and k = 2, which repeat after three `V`.
#[inline(always)]
fn powers3(m: &Prime, s: usize, inverse: bool) -> [[V; 3]; 2] {
    let w = [1.0, m.third, m.mul1(m.third, m.third)];
    // s is 1 or 2 modulo 3, and its own inverse.
    let u = if inverse { 3 - s % 3 } else { s % 3 };
    from_fn(|k| from_fn(|j| from_fn(|i| w[(k + 1) * u * (j + i) % 3])))
}

/// The values of the integer `a` at the roots of `x^n = 1`, for `n` the
/// length of `x`, which is zeros, and `s` the power of two in it.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn transform(m: &Prime, a: &[u64], x: &mut [f64], s: usize, r: &[f64]) {
    for (x, &a) in x.iter_mut().zip(a) {
        *x = m.mul1((a >> 32) as u32 as f64, 4294967296.0) + a as u32 as f64;
    }
    if s < x.len() {
        let u = powers3(m, s, false);
        for (j, [a, b, c]) in thirds(x).enumerate() {
            let y = split3(m, [*a, *b, *c]);
            [*a, *b, *c] = [y[0], m.mul(y[1], u[0][j % 3]), m.mul(y[2], u[1][j % 3])];
        }
    }
    for x in x.chunks_exact_mut(s) {
        let blocks = halve(x);
        for (k, x) in x.chunks_exact_mut(s / blocks).enumerate() {
            forward(m, x, k, r);
        }
    }
}

/// `transform` undone, times the length.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn transform_back(m: &Prime, x: &mut [f64], s: usize, r: &[f64]) {
    for x in x.chunks_exact_mut(s) {
        let blocks = if s.ilog2() % 2 == 1 { 2 } else { 1 };
        for (k, x) in x.chunks_exact_mut(s / blocks).enumerate() {
            backward(m, x, k, r);
        }
        halve(x);
    }
    if s < x.len() {
        let u = powers3(m, s, true);
        for (j, [a, b, c]) in thirds(x).enumerate() {
            [*a, *b, *c] = split3(m, [*a, m.mul(*c, u[1][j % 3]), m.mul(*b, u[0][j % 3])]);
        }
    }
}

/// The step by two of a length that is not a power of four, which is its
/// own inverse, times 2. Returns the number of blocks that it leaves.
#[inline(always)]
fn halve(x: &mut [f64]) -> usize {
    if x.len().ilog2() % 2 == 0 {
        return 1;
    }
    let (a, b) = x.split_at_mut(x.len() / 2);
    for (a, b) in a.iter_mut().zip(b) {
        (*a, *b) = (*a + *b, *a - *b);
    }
    2
}

#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn multiply(m: &Prime, x: &mut [f64], y: &[f64]) {
    for (x, y) in x.iter_mut().zip(y) {
        *x = m.mul1(*x, *y);
    }
}

/// The integer whose coefficients are `x / n` modulo each of `K` primes.
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2,fma"))]
fn collect<const K: usize>(x: &[f64], n: usize, out: &mut [u64]) {
    // n divides p - 1, so 1/n is -(p - 1)/n.
    let scale: [f64; K] = from_fn(|k| -(((P[k] - 1) / n as u64) as f64));
    let mut carry = [0u64; K];
    for (j, out) in out.chunks_mut(4).enumerate() {
        // Each coefficient as d[0] + P[0] (d[1] + P[1] (d[2] + ...)). The
        // word after the last coefficient is all carry.
        let mut d = [[0u64; 4]; K];
        if 4 * j < n {
            let mut v = [[0.0; 4]; K];
            for (k, m) in PRIMES[..K].iter().enumerate() {
                let x = &x[k * n + 4 * j..][..4];
                let mut t = m.mul(from_fn(|i| x[i]), [scale[k]; 4]);
                for h in 0..k {
                    t = m.mul(sub(t, v[h]), [m.of[h]; 4]);
                }
                v[k] = t.map(|t| if t < 0.0 { t + m.p } else { t });
                d[k] = v[k].map(|t| t as u64);
            }
        }
        for (i, out) in out.iter_mut().enumerate() {
            let mut t = [0u64; K];
            for k in (0..K).rev() {
                let mut c = d[k][i] as u128;
                for t in &mut t {
                    c += *t as u128 * P[k] as u128;
                    *t = c as u64;
                    c >>= 64;
                }
            }
            let mut c = 0;
            for (t, y) in t.iter_mut().zip(carry) {
                c += *t as u128 + y as u128;
                *t = c as u64;
                c >>= 64;
            }
            *out = t[0];
            carry = from_fn(|k| if k + 1 < K { t[k + 1] } else { 0 });
        }
    }
}

/// The least length of a transform for `n` coefficients, a power of two or
/// three times one, and the power of two.
fn length(n: usize) -> (usize, usize) {
    let p = n.next_power_of_two().max(64);
    if n <= p / 4 * 3 { (p / 4 * 3, p / 4) } else { (p, p) }
}

/// An integer transformed, for products with integers of a bounded length.
pub struct Factor {
    words: usize,
    /// The length of the transforms, and the power of two in it.
    n: usize,
    s: usize,
    /// For each prime, the roots and the values.
    parts: Vec<(Vec<f64>, Vec<f64>)>,
}

impl Factor {
    /// For products of `b` with integers of up to `max` words, none of them
    /// empty.
    pub fn new(b: &[u64], max: usize) -> Factor {
        assert!(supported());
        let (n, s) = length(b.len() + max - 1);
        // A coefficient is a sum of min(max, b.len()) products of two words,
        // which has to be below the product of the primes.
        let primes = if max.min(b.len()) <= 500_000 { 3 } else { 4 };
        let part = |m: &Prime| {
            let mut x = vec![0.0; n];
            // SAFETY: the processor is `supported`.
            let r = unsafe { roots(m, s / 2) };
            unsafe { transform(m, b, &mut x, s, &r) };
            (r, x)
        };
        Factor { words: b.len(), n, s, parts: PRIMES[..primes].iter().map(part).collect() }
    }

    pub fn mul(&self, a: &[u64]) -> Vec<u64> {
        assert!(!a.is_empty() && a.len() + self.words - 1 <= self.n);
        let mut x = vec![0.0; self.parts.len() * self.n];
        for ((m, (r, _)), x) in PRIMES.iter().zip(&self.parts).zip(x.chunks_exact_mut(self.n)) {
            // SAFETY: `new` checked `supported`, here and below.
            unsafe { transform(m, a, x, self.s, r) };
        }
        self.product(x, a.len())
    }

    /// The square of the integer, made with room for itself.
    pub fn square(&self) -> Vec<u64> {
        assert!(2 * self.words - 1 <= self.n);
        self.product(self.parts.iter().flat_map(|(_, x)| x).copied().collect(), self.words)
    }

    /// The product with the integer of `len` words whose values are `x`.
    fn product(&self, mut x: Vec<f64>, len: usize) -> Vec<u64> {
        for ((m, (r, y)), x) in PRIMES.iter().zip(&self.parts).zip(x.chunks_exact_mut(self.n)) {
            unsafe {
                multiply(m, x, y);
                transform_back(m, x, self.s, r);
            }
        }
        let mut out = vec![0; len + self.words];
        match self.parts.len() {
            3 => unsafe { collect::<3>(&x, self.n, &mut out) },
            _ => unsafe { collect::<4>(&x, self.n, &mut out) },
        }
        out
    }
}
