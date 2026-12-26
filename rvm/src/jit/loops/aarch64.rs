//! AArch64 instructions for `jit::loops`.

use super::{Asm, Cc, FOp, Fr, Lab, Op, R, Sh};

/// The thread and the frame (rvm/stencils/stencils.rs).
pub const T: R = 20;
pub const FP: R = 21;
pub const X: [R; 4] = [9, 10, 11, 12];
pub const FX: [Fr; 2] = [0, 1];
/// Registers for values: not x16 and x17 (scratch in here), x18 (the system's),
/// x19 and x29 (clang's callers keep them), T and FP.
pub const INTS: &[R] = &[1, 2, 3, 4, 5, 6, 7, 8, 13, 14, 15, 22, 23, 24, 25, 26, 27, 28];
pub const FLOATS: &[Fr] = &[2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31];
/// Where the stencils keep pinned slot k.
pub const PINS: &[R] = &[22, 23, 24, 25, 26, 27];

/// Holds what an instruction cannot name, for that instruction only.
const TMP: R = 16;
const ZR: R = 31;

fn cc(c: Cc) -> u32 {
    match c {
        Cc::Eq => 0,
        Cc::Ne => 1,
        Cc::Uge => 2,
        Cc::Ult => 3,
        Cc::Ugt => 8,
        Cc::Ule => 9,
        Cc::Sge => 10,
        Cc::Slt => 11,
        Cc::Sgt => 12,
        Cc::Sle => 13,
    }
}
const VS: u32 = 6;

/// The branch at `at` (b or b.cond) made to reach `to`.
pub fn link(word: &mut [u8], at: i64, to: i64) -> Result<(), String> {
    let w = u32::from_le_bytes(word.try_into().unwrap());
    let d = (to - at) >> 2;
    let (bits, shift) = if w >> 26 == 0b000101 { (26, 0) } else { (19, 5) };
    if d < -(1 << (bits - 1)) || d >= 1 << (bits - 1) {
        return Err("loop jump out of reach".into());
    }
    word.copy_from_slice(&(w | (d as u32 & ((1 << bits) - 1)) << shift).to_le_bytes());
    Ok(())
}

/// The immediate field (N, immr, imms) of `v` in a logical instruction:
/// one run of ones, rotated, in a 64-bit element. (No mask here repeats.)
fn mask(v: u64) -> Option<u32> {
    if v == 0 || v == !0 {
        return None;
    }
    let ones = v.count_ones();
    // Rotated right until the run starts at bit 0.
    let r = if v & 1 == 0 { v.trailing_zeros() } else { (64 - v.leading_ones()) % 64 };
    (v.rotate_right(r) == (1 << ones) - 1).then(|| 1 << 12 | ((64 - r) % 64) << 6 | (ones - 1))
}

impl Asm {
    fn w(&mut self, w: u32) {
        self.code.extend(w.to_le_bytes());
    }
    /// Fields d (bit 0), n (5), m (16).
    fn dnm(&mut self, w: u32, d: u8, n: u8, m: u8) {
        self.w(w | d as u32 | (n as u32) << 5 | (m as u32) << 16);
    }
    fn jump(&mut self, w: u32, l: Lab) {
        self.fix(l);
        self.w(w);
    }

    pub fn align(&mut self) {
        while self.code.len() & 31 != 0 {
            self.w(0xd503_201f);
        }
    }
    pub fn mov(&mut self, d: R, a: R) {
        if d != a {
            self.dnm(0xaa00_0000, d, ZR, a);
        }
    }
    pub fn movi(&mut self, d: R, v: i64) {
        let half = |u: i64, k: u32| (u >> (16 * k)) as u32 & 0xffff;
        let count = |u: i64| (0..4).filter(|&k| half(u, k) != 0).count();
        // From zeros or from ones, whichever leaves less to fill in.
        let not = count(!v) < count(v);
        let u = if not { !v } else { v };
        let first = (0..4).find(|&k| half(u, k) != 0).unwrap_or(0);
        self.w(if not { 0x9280_0000 } else { 0xd280_0000 } | first << 21 | half(u, first) << 5 | d as u32);
        for k in first + 1..4 {
            if half(u, k) != 0 {
                self.w(0xf280_0000 | k << 21 | half(v, k) << 5 | d as u32);
            }
        }
    }
    pub fn fmov(&mut self, d: Fr, a: Fr) {
        if d != a {
            self.dnm(0x1e60_4000, d, a, 0);
        }
    }
    pub fn to_f(&mut self, d: Fr, a: R) {
        self.dnm(0x9e67_0000, d, a, 0);
    }
    pub fn from_f(&mut self, d: R, a: Fr) {
        self.dnm(0x9e66_0000, d, a, 0);
    }
    /// A load or store at base + off: `scaled` is the form with an
    /// unsigned offset in units of 2^`size`, `near` the one in bytes.
    fn mem(&mut self, scaled: u32, near: u32, size: u8, r: u8, base: R, off: i32) {
        if off >= 0 && off & ((1 << size) - 1) == 0 && off >> size < 4096 {
            self.dnm(scaled | (off as u32 >> size) << 10, r, base, 0);
        } else if (-256..256).contains(&off) {
            self.dnm(near | (off as u32 & 0x1ff) << 12, r, base, 0);
        } else {
            self.movi(TMP, off as i64);
            self.dnm(0x8b00_0000, TMP, base, TMP);
            self.dnm(scaled, r, TMP, 0);
        }
    }
    pub fn ld(&mut self, d: R, base: R, off: i32) {
        self.mem(0xf940_0000, 0xf840_0000, 3, d, base, off);
    }
    pub fn st(&mut self, a: R, base: R, off: i32) {
        self.mem(0xf900_0000, 0xf800_0000, 3, a, base, off);
    }
    pub fn ld32(&mut self, d: R, base: R, off: i32) {
        self.mem(0xb940_0000, 0xb840_0000, 2, d, base, off);
    }
    pub fn ld8(&mut self, d: R, base: R, off: i32) {
        self.mem(0x3940_0000, 0x3840_0000, 0, d, base, off);
    }
    /// Stores that make an object visible to other threads: release
    /// order, so that its contents are visible first.
    pub fn publish(&mut self, a: R, base: R, off: i32) {
        self.alui(Op::Add, TMP, base, off);
        self.dnm(0xc89f_fc00, a, TMP, 0);
    }
    pub fn fld(&mut self, d: Fr, base: R, off: i32) {
        self.mem(0xfd40_0000, 0xfc40_0000, 3, d, base, off);
    }
    pub fn fst(&mut self, a: Fr, base: R, off: i32) {
        self.mem(0xfd00_0000, 0xfc00_0000, 3, a, base, off);
    }
    /// The `bits` wide word at base + index, zero- or sign-extended.
    pub fn ldx(&mut self, d: R, base: R, index: R, bits: u8, signed: bool) {
        let size = bits.trailing_zeros() - 3;
        let opc = if signed && bits != 64 { 2 } else { 1 };
        self.dnm(0x3820_6800 | size << 30 | opc << 22, d, base, index);
    }
    pub fn stx(&mut self, a: R, base: R, index: R, bits: u8) {
        self.dnm(0x3820_6800 | (bits.trailing_zeros() - 3) << 30, a, base, index);
    }
    pub fn fldx(&mut self, d: Fr, base: R, index: R, bits: u8) {
        if bits == 32 {
            self.dnm(0xbc60_6800, d, base, index);
            self.dnm(0x1e22_c000, d, d, 0);
        } else {
            self.dnm(0xfc60_6800, d, base, index);
        }
    }
    /// (`bits` 32: through scratch `FX[1]`.)
    pub fn fstx(&mut self, a: Fr, base: R, index: R, bits: u8) {
        if bits == 32 {
            self.dnm(0x1e62_4000, FX[1], a, 0);
            self.dnm(0xbc20_6800, FX[1], base, index);
        } else {
            self.dnm(0xfc20_6800, a, base, index);
        }
    }
    /// The word at base + 8 * index + off.
    pub fn ld8x(&mut self, d: R, base: R, index: R, off: i32) {
        self.dnm(0x8b00_0c00, TMP, base, index);
        self.ld(d, TMP, off);
    }
    /// (Publishes, as `publish`.)
    pub fn st8x(&mut self, a: R, base: R, index: R, off: i32) {
        self.dnm(0x8b00_0c00, TMP, base, index);
        self.publish(a, TMP, off);
    }
    /// d = a op b.
    pub fn alu(&mut self, op: Op, d: R, a: R, b: R) {
        let w = match op {
            Op::Add => 0x8b00_0000,
            Op::Sub => 0xcb00_0000,
            Op::And => 0x8a00_0000,
            Op::Or => 0xaa00_0000,
            Op::Xor => 0xca00_0000,
            Op::Mul => 0x9b00_7c00,
        };
        self.dnm(w, d, a, b);
    }
    /// a + imm to d (or to the flags alone, d = `ZR`), with flags if `s`.
    fn add(&mut self, s: bool, d: R, a: R, imm: i32) {
        let s = (s as u32) << 29;
        let (sub, n) = ((imm < 0) as u32, imm.unsigned_abs());
        if n < 4096 {
            self.dnm(0x9100_0000 | s | sub << 30 | n << 10, d, a, 0);
        } else if n & 0xfff == 0 && n < 1 << 24 {
            self.dnm(0x9140_0000 | s | sub << 30 | (n >> 12) << 10, d, a, 0);
        } else {
            self.movi(TMP, imm as i64);
            self.dnm(0x8b00_0000 | s, d, a, TMP);
        }
    }
    /// d = a op imm; changes the flags or not (use `alu_v` for overflow).
    pub fn alui(&mut self, op: Op, d: R, a: R, imm: i32) {
        let w = match op {
            Op::Add => return self.add(false, d, a, imm),
            Op::Sub => return self.add(false, d, a, -imm),
            Op::And => 0x9200_0000,
            Op::Or => 0xb200_0000,
            // mvn
            Op::Xor if imm == -1 => return self.dnm(0xaa20_0000, d, ZR, a),
            Op::Xor => 0xd200_0000,
            Op::Mul => 0,
        };
        match mask(imm as i64 as u64) {
            Some(m) if op != Op::Mul => self.dnm(w | m << 10, d, a, 0),
            _ => {
                self.movi(TMP, imm as i64);
                self.alu(op, d, a, TMP);
            }
        }
    }
    /// d = a op b, a signed overflow going to `l`. d is neither a nor b.
    pub fn alu_v(&mut self, op: Op, d: R, a: R, b: R, l: Lab) {
        if op == Op::Mul {
            // The high word is the low one's sign, or it did not fit.
            self.alu(op, d, a, b);
            self.dnm(0x9b40_7c00, TMP, a, b);
            // cmp TMP, d, asr 63
            self.dnm(0xeb80_fc00, ZR, TMP, d);
            self.jcc(Cc::Ne, l);
        } else {
            self.dnm(if op == Op::Add { 0xab00_0000 } else { 0xeb00_0000 }, d, a, b);
            self.jump(0x5400_0000 | VS, l);
        }
    }
    pub fn alui_v(&mut self, op: Op, d: R, a: R, imm: i32, l: Lab) {
        if op == Op::Mul {
            // (x17: `alu_v` needs TMP, and d may be a.)
            self.movi(17, imm as i64);
            self.dnm(0x9b40_7c00, TMP, a, 17);
            self.alu(op, d, a, 17);
            self.dnm(0xeb80_fc00, ZR, TMP, d);
            self.jcc(Cc::Ne, l);
        } else {
            self.add(true, d, a, if op == Op::Add { imm } else { -imm });
            self.jump(0x5400_0000 | VS, l);
        }
    }
    pub fn shi(&mut self, op: Sh, d: R, a: R, n: u8) {
        let k = n as u32;
        match op {
            _ if n == 0 => self.mov(d, a),
            Sh::Shl => self.dnm(0xd340_0000 | (64 - k) << 16 | (63 - k) << 10, d, a, 0),
            Sh::Shr => self.dnm(0xd340_fc00 | k << 16, d, a, 0),
            Sh::Sar => self.dnm(0x9340_fc00 | k << 16, d, a, 0),
            Sh::Ror => self.dnm(0x93c0_0000 | k << 10, d, a, a),
        }
    }
    /// d = a shifted by b (taken modulo 64).
    pub fn shift(&mut self, op: Sh, d: R, a: R, b: R) {
        let k = match op {
            Sh::Shl => 0,
            Sh::Shr => 1,
            Sh::Sar => 2,
            Sh::Ror => 3,
        };
        self.dnm(0x9ac0_2000 | k << 10, d, a, b);
    }
    /// How many bits of r are set (through scratch `FX[0]`).
    pub fn popcnt(&mut self, r: R) {
        self.to_f(FX[0], r);
        // cnt v.8b, v.8b; addv b, v.8b
        self.dnm(0x0e20_5800, FX[0], FX[0], 0);
        self.dnm(0x0e31_b800, FX[0], FX[0], 0);
        self.from_f(r, FX[0]);
    }
    /// q = a / b truncated, r = the remainder (`X[0]`, `X[2]`; b is
    /// neither).
    pub fn div(&mut self, a: R, b: R) -> (R, R) {
        self.dnm(0x9ac0_0c00, TMP, a, b);
        // msub: a - q * b
        self.dnm(0x9b00_8000 | (a as u32) << 10, X[2], TMP, b);
        self.mov(X[0], TMP);
        (X[0], X[2])
    }
    pub fn cmp(&mut self, a: R, b: R) {
        self.dnm(0xeb00_0000, ZR, a, b);
    }
    pub fn cmpi(&mut self, a: R, imm: i32) {
        // (Never cmn for 0 and the least: its carry would be wrong.)
        if imm.unsigned_abs() < 4096 || imm & 0xfff == 0 && (0..1 << 24).contains(&imm) {
            let (sub, n) = ((imm >= 0) as u32, imm.unsigned_abs());
            let (sh, n) = if n < 4096 { (0, n) } else { (1, n >> 12) };
            self.dnm(0xb100_0000 | sub << 30 | sh << 22 | n << 10, ZR, a, 0);
        } else {
            self.movi(TMP, imm as i64);
            self.cmp(a, TMP);
        }
    }
    /// Flags of a & mask.
    pub fn tsti(&mut self, a: R, m: u8) {
        let m = mask(m as u64).expect("one run of ones");
        self.dnm(0xf200_0000 | m << 10, ZR, a, 0);
    }
    pub fn jcc(&mut self, c: Cc, l: Lab) {
        self.jump(0x5400_0000 | cc(c), l);
    }
    pub fn jmp(&mut self, l: Lab) {
        self.jump(0x1400_0000, l);
    }
    pub fn fop(&mut self, op: FOp, d: Fr, a: Fr, b: Fr) {
        let w = match op {
            FOp::Mul => 0x1e60_0800,
            FOp::Div => 0x1e60_1800,
            FOp::Add => 0x1e60_2800,
            FOp::Sub => 0x1e60_3800,
        };
        self.dnm(w, d, a, b);
    }
    fn fcmp(&mut self, a: Fr, b: Fr) {
        self.dnm(0x1e60_2000, 0, a, b);
    }
    /// To `l` when `a` is a NaN.
    pub fn jnan(&mut self, a: Fr, l: Lab) {
        self.fcmp(a, a);
        self.jump(0x5400_0000 | VS, l);
    }
    pub fn fsqrt(&mut self, d: Fr, a: Fr) {
        self.dnm(0x1e61_c000, d, a, 0);
    }
    pub fn int_to_f(&mut self, d: Fr, a: R) {
        self.dnm(0x9e62_0000, d, a, 0);
    }
    /// Jump to `l` when `a c b` is `want` (c: Eq, Slt or Sle); a NaN
    /// makes every comparison false.
    pub fn fjump(&mut self, c: Cc, a: Fr, b: Fr, want: bool, l: Lab) {
        self.fcmp(a, b);
        // Conditions that are false when unordered: eq, mi, ls.
        let c = match c {
            Cc::Eq => 0,
            Cc::Slt => 4,
            _ => 9,
        };
        self.jump(0x5400_0000 | c ^ !want as u32, l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checked against the encodings `aarch64-linux-gnu-as` gives.
    #[test]
    fn encodings() {
        let mut a = Asm::default();
        let mut want: Vec<u32> = Vec::new();
        macro_rules! is { ($e:expr, $($w:expr),*) => { $e; want.extend([$($w),*]); } }
        is!(a.alui(Op::And, 1, 2, 0xffff), 0x92403c41);
        is!(a.alui(Op::And, 1, 2, -4), 0x927ef441);
        is!(a.alui(Op::Or, 1, 2, 1), 0xb2400041);
        is!(a.alui(Op::Xor, 1, 2, 6), 0xd27f0441);
        is!(a.alui(Op::Xor, 1, 2, -1), 0xaa2203e1);
        is!(a.shi(Sh::Shl, 1, 2, 5), 0xd37be841);
        is!(a.shi(Sh::Shr, 1, 2, 5), 0xd345fc41);
        is!(a.shi(Sh::Sar, 1, 2, 5), 0x9345fc41);
        is!(a.shi(Sh::Ror, 1, 2, 5), 0x93c21441);
        is!(a.ld(1, 2, -3), 0xf85fd041);
        is!(a.ld(1, 2, 16), 0xf9400841);
        is!(a.ld8x(1, 2, 3, 8), 0x8b030c50, 0xf9400601);
        is!(a.st8x(1, 2, 3, 8), 0x8b030c50, 0x91002210, 0xc89ffe01);
        is!(a.cmpi(1, -5), 0xb100143f);
        is!(a.cmpi(1, 0), 0xf100003f);
        is!(a.movi(1, -2), 0x92800021);
        is!(a.movi(1, 0x1_0000_0003), 0xd2800061, 0xf2c00021);
        let got: Vec<u32> = a.code.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(got.iter().map(|x| format!("{x:08x}")).collect::<Vec<_>>(), want.iter().map(|x| format!("{x:08x}")).collect::<Vec<_>>());
    }
}
