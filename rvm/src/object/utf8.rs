//! UTF-8 text with a sampled index: character index to byte offset in
//! constant time.
//!
//! The table has one 12-byte entry per 64 characters: the byte offset
//! of character 64k, and for each of its eight groups of 8 characters
//! the offset of the group from there (at most 56 * 4 = 224, a byte).
//! A lookup reads one entry and skips at most 7 characters, which are
//! at most 28 bytes: one 32-byte window. Measured against the layouts
//! of PyPy (an offset every 4 characters, twice the space, not faster)
//! and Swift (one offset per 64, a third of the space, 5 times slower):
//! docs/utf8-strings.md.

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Entry {
    base: u32,
    sub: [u8; 8],
}

/// Entries for a text of `chars` characters.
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
    let mut n = 0usize;
    let mut base = 0usize;
    for (p, &b) in bytes.iter().enumerate() {
        if is_lead(b) {
            if n & 7 == 0 {
                let e = &mut table[n >> 6];
                if n & 63 == 0 {
                    base = p;
                    e.base = p as u32;
                }
                e.sub[(n >> 3) & 7] = (p - base) as u8;
            }
            n += 1;
        }
    }
}

/// Byte offset of character `i` (`i` less than the character count).
#[inline(always)]
pub fn locate(bytes: &[u8], table: &[Entry], i: usize) -> usize {
    let e = &table[i >> 6];
    let p = e.base as usize + e.sub[(i >> 3) & 7] as usize;
    let r = i & 7;
    #[cfg(target_arch = "x86_64")]
    if p + 32 <= bytes.len() {
        return p + unsafe { x86::select(x86::leads32(bytes.as_ptr().add(p)), r) };
    }
    skip(bytes, p, r)
}

/// Characters that start before byte offset `p`: the index of the
/// character at `p`. `chars` is the character count of the text.
pub fn rank(bytes: &[u8], table: &[Entry], chars: usize, p: usize) -> usize {
    let p = p.min(bytes.len());
    // The last block that starts at or before `p`, then its last group.
    // Only blocks that hold a character were written by `build`.
    let blocks = &table[..chars.div_ceil(64).max(1)];
    let k = blocks.partition_point(|e| e.base as usize <= p) - 1;
    let e = &table[k];
    let groups = (chars - 64 * k).div_ceil(8).clamp(1, 8);
    let d = p - e.base as usize;
    let j = e.sub[..groups].partition_point(|&s| s as usize <= d) - 1;
    let from = e.base as usize + e.sub[j] as usize;
    64 * k + 8 * j + count(&bytes[from..p])
}

/// Characters that start in `bytes`.
pub fn count(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| is_lead(b)).count()
}

/// Byte offset of the character `r` characters after the one at `p`
/// (the end of the text when there are fewer).
pub fn skip(bytes: &[u8], mut p: usize, mut r: usize) -> usize {
    #[cfg(target_arch = "x86_64")]
    while p + 32 <= bytes.len() {
        let m = unsafe { x86::leads32(bytes.as_ptr().add(p)) };
        let c = m.count_ones() as usize;
        if r < c {
            return p + unsafe { x86::select(m, r) };
        }
        r -= c;
        p += 32;
    }
    while p < bytes.len() {
        if is_lead(bytes[p]) {
            if r == 0 {
                return p;
            }
            r -= 1;
        }
        p += 1;
    }
    bytes.len()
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

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    /// Bit k is set when byte k of the 32 at `p` starts a character.
    #[inline(always)]
    pub unsafe fn leads32(p: *const u8) -> u32 {
        let t = _mm_set1_epi8(-0x41);
        let a = _mm_cmpgt_epi8(_mm_loadu_si128(p as *const __m128i), t);
        let b = _mm_cmpgt_epi8(_mm_loadu_si128(p.add(16) as *const __m128i), t);
        (_mm_movemask_epi8(a) as u32) | ((_mm_movemask_epi8(b) as u32) << 16)
    }

    /// Index of set bit number `r` (from 0) of `m`.
    #[inline(always)]
    pub unsafe fn select(m: u32, r: usize) -> usize {
        if r < 8 && std::is_x86_feature_detected!("bmi2") {
            return select_pdep(m, r);
        }
        let mut m = m;
        for _ in 0..r {
            m &= m.wrapping_sub(1);
        }
        m.trailing_zeros() as usize
    }
    #[target_feature(enable = "bmi2")]
    #[inline]
    unsafe fn select_pdep(m: u32, r: usize) -> usize {
        _pdep_u32(1 << r, m).trailing_zeros() as usize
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
            let mut t = vec![Entry { base: 0, sub: [0; 8] }; entries(n)];
            build(b, &mut t);
            let offs: Vec<usize> = s.char_indices().map(|(p, _)| p).collect();
            for _ in 0..50 {
                let i = r.below(n);
                assert_eq!(locate(b, &t, i), offs[i], "locate {i} of {n}");
                assert_eq!(skip(b, 0, i), offs[i], "skip {i} of {n}");
                assert_eq!(decode(b, offs[i]), (cs[i], cs[i].len_utf8()));
            }
            assert_eq!(skip(b, 0, n), b.len());
            for _ in 0..50 {
                let i = r.below(n);
                assert_eq!(rank(b, &t, n, offs[i]), i, "rank {i} of {n}");
            }
            assert_eq!(rank(b, &t, n, b.len()), n);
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
