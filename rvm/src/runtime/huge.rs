//! Arithmetic on huge integers: products by transforms (runtime/ntt.rs),
//! and division, square roots, powers, reading and printing by those
//! products. Below a few hundred words, and on a processor without fused
//! multiply-add, dashu does it all.
use super::ntt::{self, Factor};
use crate::runtime::R;
use dashu_base::{BitTest, DivRem, EstimatedLog2, SquareRootRem};
use dashu_int::{IBig, Sign, UBig};

const W: usize = u64::BITS as usize;

/// Whether numbers of `words` words are worth a transform.
fn huge(words: usize) -> bool {
    words >= 250 && ntt::supported()
}

fn len(a: &UBig) -> usize {
    a.as_words().len()
}

/// Is there memory for `products` products of `words` words? A product
/// takes at most 16 times its own: 1.5 residues for a word, modulo four
/// primes, for two factors; the roots; and the product, twice. Asked for
/// what the program calls, and not again for the steps inside.
fn room(words: usize, products: usize) -> R<()> {
    if huge(words) {
        super::room(words, 16 * products * size_of::<u64>())?;
    }
    Ok(())
}

fn words(a: &IBig) -> usize {
    a.as_sign_words().1.len()
}

/// `2^(64 words)`.
fn power(words: usize) -> UBig {
    UBig::ONE << (words * W)
}

/// A factor of many products with numbers of up to `max` words.
struct Multiplier {
    b: UBig,
    max: usize,
    factor: Option<Factor>,
}

impl Multiplier {
    fn new(b: UBig, max: usize) -> Multiplier {
        let factor = huge(len(&b).min(max)).then(|| Factor::new(b.as_words(), max));
        Multiplier { b, max, factor }
    }

    /// The product with a number of any length, in pieces of `max` words.
    fn mul(&self, a: &UBig) -> UBig {
        match &self.factor {
            Some(f) if huge(len(a)) => {
                let mut out = vec![0; len(a) + len(&self.b)];
                for (i, a) in a.as_words().chunks(self.max).enumerate() {
                    add(&mut out[i * self.max..], &f.mul(a));
                }
                UBig::from_words(&out)
            }
            _ => a * &self.b,
        }
    }
}

/// `a += b`, where the sum fits.
fn add(a: &mut [u64], b: &[u64]) {
    let mut carry = false;
    let (low, high) = a.split_at_mut(b.len());
    for (a, b) in low.iter_mut().zip(b) {
        let (s, c) = a.overflowing_add(*b);
        let (s, d) = s.overflowing_add(carry as u64);
        (*a, carry) = (s, c | d);
    }
    for a in high {
        if !carry {
            break;
        }
        (*a, carry) = a.overflowing_add(1);
    }
}

fn times(a: &UBig, b: &UBig) -> UBig {
    let (a, b) = if len(a) < len(b) { (b, a) } else { (a, b) };
    if !huge(len(b)) {
        a * b
    } else if a == b {
        UBig::from_words(&Factor::new(a.as_words(), len(a)).square())
    } else {
        // A longer `a` in pieces, which share the transform of `b`.
        Multiplier::new(b.clone(), len(a).min(3 * len(b))).mul(a)
    }
}

pub fn mul(a: IBig, b: IBig) -> R<IBig> {
    room(words(&a) + words(&b), 1)?;
    Ok(product(a, b))
}

/// `mul`, where the program holds a text of the product's size.
pub fn product(a: IBig, b: IBig) -> IBig {
    let ((s, a), (t, b)) = (a.into_parts(), b.into_parts());
    IBig::from_parts(s * t, times(&a, &b))
}

pub fn pow(b: &IBig, e: usize) -> R<IBig> {
    // (Of 0 the logarithm is minus infinity, and the size 0.)
    let bits = b.log2_bounds().0 as f64 * e as f64;
    room(bits as usize / W, 1)?;
    Ok(raise(b, e))
}

/// `pow`, where the program holds a text of the power's size.
pub fn raise(b: &IBig, e: usize) -> IBig {
    if !huge(b.bit_len().saturating_mul(e) / W) {
        return b.pow(e);
    }
    let half = raise(b, e / 2);
    let square = product(half.clone(), half);
    if e % 2 == 1 { product(square, b.clone()) } else { square }
}

/// `2^(128 n) / d`, a few units off, for `d` of `n` words with its highest
/// bit set.
fn reciprocal(d: &UBig) -> UBig {
    let n = len(d);
    if !huge(n / 2) {
        return power(2 * n) / d;
    }
    // Newton's step v + v (1 - d v), from the reciprocal of the high half.
    // Its error is the square of that one's, less than a unit.
    let h = n / 2 + 2;
    let v = reciprocal(&(d >> ((n - h) * W)));
    let (sign, e) = (IBig::from(power(n + h)) - IBig::from(times(d, &v))).into_parts();
    let step = times(&(e >> ((h - 1) * W)), &v) >> ((h + 1) * W);
    let v = v << ((n - h) * W);
    if sign == Sign::Negative { v - step } else { v + step }
}

/// A divisor of many divisions.
struct Divisor {
    /// Shifted so that the highest bit of its `n` words is set.
    d: Multiplier,
    shift: usize,
    n: usize,
    reciprocal: Multiplier,
}

impl Divisor {
    fn new(d: UBig) -> Divisor {
        let shift = d.bit_len().next_multiple_of(W) - d.bit_len();
        let d = d << shift;
        let n = len(&d);
        let reciprocal = Multiplier::new(reciprocal(&d), n + 1);
        Divisor { d: Multiplier::new(d, n + 1), shift, n, reciprocal }
    }

    fn div_rem(&self, a: &UBig) -> (UBig, UBig) {
        let (mut q, mut r) = (UBig::ZERO, UBig::ZERO);
        for piece in (a << self.shift).as_words().chunks(self.n).rev() {
            let a = (r << (piece.len() * W)) + UBig::from_words(piece);
            let digit;
            (digit, r) = self.step(a);
            q = (q << (piece.len() * W)) + digit;
        }
        (q, r >> self.shift)
    }

    /// For an `a` of up to 2n words.
    fn step(&self, a: UBig) -> (UBig, UBig) {
        if a < self.d.b {
            return (UBig::ZERO, a);
        }
        let q = self.reciprocal.mul(&(&a >> ((self.n - 1) * W))) >> ((self.n + 1) * W);
        let r = IBig::from(a) - IBig::from(self.d.mul(&q));
        adjust(q, r, &self.d.b)
    }
}

/// The quotient and the remainder by `d` from a quotient a few units off
/// and what it leaves.
fn adjust(mut q: UBig, mut r: IBig, d: &UBig) -> (UBig, UBig) {
    while r < IBig::ZERO {
        r += d;
        q -= UBig::ONE;
    }
    let mut r = r.into_parts().1;
    while r >= *d {
        r -= d;
        q += UBig::ONE;
    }
    (q, r)
}

fn divide(a: &UBig, b: &UBig) -> (UBig, UBig) {
    let (m, n) = (len(a), len(b));
    // The quotient has k words, or one more.
    let k = m.saturating_sub(n);
    if !huge(k.min(n) / 4) {
        return a.div_rem(b);
    }
    // The high k + 3 words of the divisor give the quotient, a unit off.
    let low = n.saturating_sub(k + 3) * W;
    let (q, r) = Divisor::new(b >> low).div_rem(&(a >> low));
    if low == 0 {
        return (q, r);
    }
    let r = IBig::from(a.clone()) - IBig::from(times(&q, b));
    adjust(q, r, b)
}

/// The quotient toward zero and its remainder.
pub fn div_rem(a: IBig, b: IBig) -> R<(IBig, IBig)> {
    // (The divisor and its reciprocal stay transformed.)
    room(words(&a), 2)?;
    let ((s, a), (t, b)) = (a.into_parts(), b.into_parts());
    let (q, r) = divide(&a, &b);
    Ok((IBig::from_parts(s * t, q), IBig::from_parts(s, r)))
}

/// The integer square root, and what its square leaves of `a`.
pub fn sqrt_rem(a: &UBig) -> R<(UBig, UBig)> {
    room(len(a), 1)?;
    Ok(root(a))
}

fn root(a: &UBig) -> (UBig, UBig) {
    if !huge(len(a) / 8) {
        return a.sqrt_rem();
    }
    // Zimmermann, "Karatsuba Square Root" (1999): the root of the high half,
    // and the other half of the bits by a division.
    let k = a.bit_len() / 4;
    let (low, high) = a.clone().split_bits(2 * k);
    let (low, middle) = low.split_bits(k);
    let (s, r) = root(&high);
    let (q, u) = divide(&((r << k) + middle), &(&s << 1));
    let mut r = IBig::from((u << k) + low) - IBig::from(times(&q, &q));
    let mut s = (s << k) + q;
    while r < IBig::ZERO {
        r += (&s << 1) - UBig::ONE;
        s -= UBig::ONE;
    }
    (s, r.into_parts().1)
}

/// The integer that `text`, digits alone, writes in `radix`.
pub fn parse(text: &str, radix: u32) -> UBig {
    /// Digits that dashu reads at once. The shifts below are whole words.
    const LEAF: usize = 32 * W;
    let small = |text: &str| UBig::from_str_radix(text, radix).unwrap_or(UBig::ZERO);
    let words = |digits: usize| digits * (radix.ilog2() as usize + 1) / W + 1;
    if radix.is_power_of_two() || !huge(words(text.len()) / 3) {
        return small(text);
    }
    // radix^n is odd^n shifted by n times the twos.
    let twos = radix.trailing_zeros() as usize;
    let mut power = UBig::from(radix >> twos).pow(LEAF);
    let mut powers = Vec::new();
    let mut n = LEAF;
    while n < text.len() {
        let next = if 2 * n < text.len() { times(&power, &power) } else { UBig::ZERO };
        powers.push(Multiplier::new(power, words(n)));
        power = next;
        n *= 2;
    }
    fn go(text: &str, powers: &[Multiplier], twos: usize, small: &dyn Fn(&str) -> UBig) -> UBig {
        let Some((power, rest)) = powers.split_last() else { return small(text) };
        let n = LEAF << rest.len();
        let (high, low) = text.split_at(text.len().saturating_sub(n));
        let low = go(low, rest, twos, small);
        if high.is_empty() { low } else { (power.mul(&go(high, rest, twos, small)) << (n * twos)) + low }
    }
    go(text, &powers, twos, &small)
}

/// The digits of `a` in `radix`.
pub fn digits(a: &UBig, radix: u32) -> String {
    /// Digits that dashu writes at once.
    const LEAF: usize = 16384;
    let small = |a: &UBig| if radix == 10 { a.to_string() } else { a.in_radix(radix).to_string() };
    if radix.is_power_of_two() || !huge(len(a) / 12) {
        return small(a);
    }
    // radix^LEAF, and its squares up to `a`.
    let mut powers = Vec::new();
    let mut power = UBig::from(radix).pow(LEAF);
    while power <= *a {
        let next = if 2 * power.bit_len() - 1 <= a.bit_len() { times(&power, &power) } else { a + UBig::ONE };
        powers.push(Divisor::new(power));
        power = next;
    }
    /// `pad`: with the zeros before the number.
    fn go(a: &UBig, powers: &[Divisor], pad: bool, small: &dyn Fn(&UBig) -> String, out: &mut String) {
        let Some((power, rest)) = powers.split_last() else {
            let text = small(a);
            out.extend(std::iter::repeat_n('0', if pad { LEAF - text.len() } else { 0 }));
            out.push_str(&text);
            return;
        };
        let (q, r) = power.div_rem(a);
        let more = pad || !q.is_zero();
        if more {
            go(&q, rest, pad, small, out);
        }
        go(&r, rest, more, small, out);
    }
    let mut out = String::new();
    go(a, &powers, false, &small, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers of about `words` words: random, all ones, a power of ten and
    /// its neighbours, a few bits.
    fn samples(words: usize, seed: u64) -> Vec<UBig> {
        let mut s = seed;
        let random: Vec<u64> = (0..words)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (s >> 32) | (s << 40)
            })
            .collect();
        let ten = UBig::from(10u8).pow(words * 19);
        vec![
            UBig::from_words(&random),
            power(words) - UBig::ONE,
            &ten - UBig::ONE,
            &ten + UBig::ONE,
            ten,
            power(words - 1) + power(words / 2) + UBig::ONE,
        ]
    }

    #[test]
    fn transforms_multiply() {
        // Every length of a transform up to 3 * 2^10, full and just begun.
        for n in (1..40usize).chain([47, 48, 49, 63, 64, 65, 95, 97, 128, 129, 191, 193, 256, 384, 385, 513, 769, 1025, 1500]) {
            for m in [1, n.div_ceil(2), n] {
                let (a, b) = (samples(n, 1), samples(m, 2));
                for (a, b) in a.iter().zip(&b) {
                    let f = Factor::new(b.as_words(), len(a));
                    assert_eq!(UBig::from_words(&f.mul(a.as_words())), a * b, "{n} by {m} words");
                }
                for a in &a {
                    assert_eq!(UBig::from_words(&Factor::new(a.as_words(), len(a)).square()), a.sqr(), "{n} words");
                }
            }
        }
    }

    #[test]
    fn four_primes() {
        // The largest coefficients there are, past the reach of three
        // primes: (B^n - 1)^2 = B^2n - 2 B^n + 1.
        let n = 510_000;
        let ones = power(n) - UBig::ONE;
        assert_eq!(times(&ones, &ones), power(2 * n) - (power(n) << 1) + UBig::ONE);
        let less = &ones - UBig::ONE;
        assert_eq!(times(&ones, &less), power(2 * n) - power(n) * 3u8 + UBig::from(2u8));
    }

    #[test]
    fn like_dashu() {
        for (n, m) in [(260, 250), (1000, 300), (2500, 260), (2600, 1200), (3000, 1999), (5000, 1100), (9000, 6000)] {
            for a in samples(n, 3) {
                for b in samples(m, 4) {
                    assert_eq!(times(&a, &b), &a * &b, "product of {n} and {m} words");
                    assert_eq!(divide(&a, &b), (&a).div_rem(&b), "{n} words divided by {m}");
                    let exact = &a * &b;
                    assert_eq!(divide(&exact, &b), (a.clone(), UBig::ZERO), "exact, {n} and {m} words");
                    assert_eq!(divide(&(exact - UBig::ONE), &b), (&a - UBig::ONE, &b - UBig::ONE), "one less, {n} and {m} words");
                }
            }
        }
    }

    #[test]
    fn roots() {
        for n in [2000, 2001, 4100, 4500] {
            for a in samples(n, 5) {
                assert_eq!(root(&a), a.sqrt_rem(), "{n} words");
                let square = a.sqr();
                assert_eq!(root(&square), (a.clone(), UBig::ZERO), "square of {n} words");
                assert_eq!(root(&(square - UBig::ONE)), (&a - UBig::ONE, (&a - UBig::ONE) << 1), "less than a square");
            }
        }
    }

    #[test]
    fn text() {
        for n in [740, 1000, 3001, 3500, 7000] {
            for a in samples(n, 6) {
                for radix in [2, 3, 10, 12, 36] {
                    let text = a.in_radix(radix).to_string();
                    assert!(digits(&a, radix) == text, "{n} words written in radix {radix}");
                    assert!(parse(&text, radix) == a, "{n} words read in radix {radix}");
                }
            }
        }
        assert_eq!(parse(&"0".repeat(100_000), 10), UBig::ZERO);
        assert_eq!(parse(&format!("{}7", "0".repeat(100_000)), 10), UBig::from(7u8));
    }

    #[test]
    fn powers() {
        for (b, e) in [(3i64, 100_001), (-7, 33_333), (10, 20_000), (-2, 65_537)] {
            assert_eq!(raise(&IBig::from(b), e), IBig::from(b).pow(e), "{b}^{e}");
        }
    }
}
