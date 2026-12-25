//! UTF-8 text with an index: character index to byte offset in constant
//! time, without a look at the text.
//!
//! The table has one 20-byte entry per 64 characters. It holds the width
//! of each character less one (its continuation bytes) as two bit planes,
//! and how many continuation bytes there are up to the end of the block.
//! The offset of character `i` is `i` plus the continuation bytes before
//! it: those up to the end of its block, less those of the characters
//! from `i` on, which two shifts and two bit counts give. There is no
//! branch and no scan, so machine code does the same in a few
//! instructions (jit/loops). Compared with other layouts in
//! docs/utf8-strings.md.

/// (Compiled code reads it: `Gen::locate` in jit/loops.)
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
pub struct Entry {
    /// Continuation bytes in this block and the ones before it.
    pub extra: u32,
    /// Bit k: bits 0 and 1 of the continuation bytes of character k.
    pub lo: u64,
    pub hi: u64,
}

/// Entries for a text of `chars` characters. (One more than it fills
/// when it fills the last: the end of the text has an offset too.)
pub fn entries(chars: usize) -> usize {
    chars / 64 + 1
}

/// A byte that starts a character.
#[inline(always)]
fn is_lead(b: u8) -> bool {
    (b as i8) >= -0x40
}

/// Bytes of the character whose first byte is `lead`.
#[inline(always)]
pub fn width(lead: u8) -> usize {
    if lead < 0xC0 {
        1
    } else if lead < 0xE0 {
        2
    } else if lead < 0xF0 {
        3
    } else {
        4
    }
}

pub fn build(bytes: &[u8], table: &mut [Entry]) {
    // The characters so far, and the block of the last one.
    let (mut n, mut k) = (0usize, 0usize);
    let mut e = Entry::default();
    // Character `n - 1` starts: the blocks before its own are complete.
    let mut start = |e: &mut Entry, n: usize| {
        while k < (n - 1) / 64 {
            table[k] = *e;
            *e = Entry { extra: e.extra, lo: 0, hi: 0 };
            k += 1;
        }
    };
    for w in bytes.chunks(8) {
        if w.iter().fold(0, |a, b| a | b) < 0x80 {
            n += w.len();
            start(&mut e, n);
            continue;
        }
        for &b in w {
            if is_lead(b) {
                n += 1;
                start(&mut e, n);
            } else if n > 0 {
                let (bit, lo) = (1 << ((n - 1) & 63), e.lo);
                e.hi ^= lo & bit;
                e.lo = lo ^ bit;
                e.extra += 1;
            }
        }
    }
    table[k] = e;
    table[k + 1..].fill(Entry { extra: e.extra, lo: 0, hi: 0 });
}

/// Byte offset of character `i`, or of the end of the text when `i` is
/// the character count.
#[inline(always)]
pub fn locate(table: &[Entry], i: usize) -> usize {
    let Entry { extra, lo, hi } = table[i / 64];
    let r = i % 64;
    i + extra as usize - (lo >> r).count_ones() as usize - 2 * (hi >> r).count_ones() as usize
}

/// Characters that start before byte offset `p`: the index of the
/// character at `p`.
pub fn rank(bytes: &[u8], table: &[Entry], p: usize) -> usize {
    // The blocks that end at or before `p`; block k ends where character
    // 64 * (k + 1) starts.
    let (mut k, mut end) = (0, table.len() - 1);
    while k < end {
        let mid = (k + end) / 2;
        if 64 * (mid + 1) + table[mid].extra as usize <= p { k = mid + 1 } else { end = mid }
    }
    let from = if k == 0 { 0 } else { 64 * k + table[k - 1].extra as usize };
    64 * k + bytes[from..p].iter().filter(|&&b| is_lead(b)).count()
}

/// The character at byte offset `p` and its width. Total: bytes that
/// are not a character (a reader racing a writer can see them) give
/// U+FFFD and width 1.
#[inline(always)]
pub fn decode(bytes: &[u8], p: usize) -> (char, usize) {
    const BAD: (char, usize) = ('\u{fffd}', 1);
    let Some(&b) = bytes.get(p) else { return BAD };
    if b < 0x80 {
        return (b as char, 1);
    }
    let n = width(b);
    if b < 0xC0 || p + n > bytes.len() {
        return BAD;
    }
    let mut c = (b as u32) & (0x7F >> n);
    for k in 1..n {
        let x = bytes[p + k];
        if x & 0xC0 != 0x80 {
            return BAD;
        }
        c = c << 6 | (x & 0x3F) as u32;
    }
    match char::from_u32(c) {
        Some(c) => (c, n),
        None => BAD,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// Every lookup agrees with a scan from the start, for texts of
    /// every mix of widths and lengths around the block sizes.
    #[test]
    fn locate_agrees_with_scan() {
        let mut r = Rng(0x9E3779B97F4A7C15);
        let ranges: [&[(u32, usize)]; 6] = [
            &[(0x20, 95)],
            &[(0x61, 26), (0x61, 26), (0xE0, 30)],
            &[(0x391, 50), (0x20, 1)],
            &[(0x4E00, 20000)],
            &[(0x1F600, 80)],
            &[(0x41, 26), (0x3B1, 24), (0x4E00, 5000), (0x1F600, 80)],
        ];
        for round in 0..4000 {
            let kinds = ranges[round % 6];
            let n = 1 + r.below(if round % 7 == 0 { 3000 } else { 200 });
            let cs: Vec<char> = (0..n)
                .map(|_| {
                    let (lo, span) = kinds[r.below(kinds.len())];
                    char::from_u32(lo + r.below(span) as u32).unwrap()
                })
                .collect();
            let s: String = cs.iter().collect();
            let b = s.as_bytes();
            let mut t = vec![Entry::default(); entries(n)];
            build(b, &mut t);
            let offs: Vec<usize> = s.char_indices().map(|(p, _)| p).collect();
            for _ in 0..50 {
                let i = r.below(n);
                assert_eq!(locate(&t, i), offs[i], "locate {i} of {n}");
                assert_eq!(decode(b, offs[i]), (cs[i], cs[i].len_utf8()));
            }
            assert_eq!(locate(&t, n), b.len());
            for _ in 0..50 {
                let i = r.below(n);
                assert_eq!(rank(b, &t, offs[i]), i, "rank {i} of {n}");
            }
            assert_eq!(rank(b, &t, b.len()), n);
        }
    }

    #[test]
    fn decode_is_total() {
        let mut r = Rng(7);
        for _ in 0..200000 {
            let n = 1 + r.below(6);
            let b: Vec<u8> = (0..n).map(|_| r.below(256) as u8).collect();
            let p = r.below(n + 1);
            let (c, w) = decode(&b, p);
            assert!(w >= 1 && (c == '\u{fffd}' || p + w <= n));
        }
    }
}
