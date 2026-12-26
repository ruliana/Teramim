//! x86-64 instructions for `jit::loops`: three-operand forms over the
//! machine's two-operand ones.

use super::{Asm, Cc, FOp, Fr, Lab, Op, R, Sh};

/// The thread and the frame (rvm/stencils/stencils.rs).
pub const T: R = 12;
pub const FP: R = 13;
/// Scratch registers. rax and rdx take part in division, rcx in shifts.
pub const X: [R; 4] = [0, 1, 2, 9];
pub const FX: [Fr; 2] = [0, 1];
/// Registers for values: all but rsp, rbp (kept for clang's callers), T
/// and FP. Pins and the argument count live in some; nothing reads them
/// inside a loop, and every way out loads the pins again.
pub const INTS: &[R] = &[3, 6, 7, 8, 10, 11, 14, 15];
pub const FLOATS: &[Fr] = &[2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// Where the stencils keep pinned slot k.
pub const PINS: &[R] = &[7, 6, 2, 1, 8];

fn cc(c: Cc) -> u8 {
    match c {
        Cc::Eq => 0x4,
        Cc::Ne => 0x5,
        Cc::Ult => 0x2,
        Cc::Uge => 0x3,
        Cc::Ule => 0x6,
        Cc::Ugt => 0x7,
        Cc::Slt => 0xc,
        Cc::Sge => 0xd,
        Cc::Sle => 0xe,
        Cc::Sgt => 0xf,
    }
}

/// The rel32 at `at` made to reach `to` (both offsets or addresses).
pub fn link(word: &mut [u8], at: i64, to: i64) -> Result<(), String> {
    let d = i32::try_from(to - (at + 4)).map_err(|_| "loop jump out of reach")?;
    word.copy_from_slice(&d.to_le_bytes());
    Ok(())
}

impl Asm {
    /// Prefix, REX, opcode bytes, then a register-register ModRM.
    fn rr(&mut self, pre: Option<u8>, w: bool, opc: &[u8], reg: u8, rm: u8) {
        self.code.extend(pre);
        let rex = 0x40 | (w as u8) << 3 | (reg >> 3) << 2 | rm >> 3;
        if rex != 0x40 {
            self.code.push(rex);
        }
        self.code.extend_from_slice(opc);
        self.code.push(0xc0 | (reg & 7) << 3 | (rm & 7));
    }
    /// The same with memory at base + index + off.
    fn rm(&mut self, pre: Option<u8>, w: bool, opc: &[u8], reg: u8, base: R, index: Option<R>, off: i32) {
        self.code.extend(pre);
        let x = index.unwrap_or(0);
        let rex = 0x40 | (w as u8) << 3 | (reg >> 3) << 2 | (x >> 3) << 1 | base >> 3;
        // A byte store of rsi or rdi needs the prefix too.
        if rex != 0x40 || opc == [0x88] {
            self.code.push(rex);
        }
        self.code.extend_from_slice(opc);
        let small = i8::try_from(off).is_ok();
        let md = if small { 0x40 } else { 0x80 } | (reg & 7) << 3;
        if index.is_some() || base & 7 == 4 {
            self.code.extend([md | 4, index.map_or(4, |x| x & 7) << 3 | (base & 7)]);
        } else {
            self.code.push(md | (base & 7));
        }
        if small { self.code.push(off as u8) } else { self.code.extend(off.to_le_bytes()) }
    }
    fn group(&mut self, n: u8, a: R, imm: i32) {
        if let Ok(i) = i8::try_from(imm) {
            self.rr(None, true, &[0x83], n, a);
            self.code.push(i as u8);
        } else {
            self.rr(None, true, &[0x81], n, a);
            self.code.extend(imm.to_le_bytes());
        }
    }
    fn jump(&mut self, opc: &[u8], l: Lab) {
        self.code.extend_from_slice(opc);
        self.fix(l);
        self.code.extend([0; 4]);
    }

    pub fn align(&mut self) {
        while self.code.len() & 31 != 0 {
            self.code.push(0x90);
        }
    }
    pub fn mov(&mut self, d: R, a: R) {
        if d != a {
            self.rr(None, true, &[0x89], a, d);
        }
    }
    pub fn movi(&mut self, d: R, v: i64) {
        if v == 0 {
            // (Changes the flags: never between a compare and its jump.)
            self.rr(None, false, &[0x31], d, d);
        } else if u32::try_from(v).is_ok() {
            if d > 7 {
                self.code.push(0x41);
            }
            self.code.push(0xb8 | (d & 7));
            self.code.extend((v as u32).to_le_bytes());
        } else if let Ok(i) = i32::try_from(v) {
            self.rr(None, true, &[0xc7], 0, d);
            self.code.extend(i.to_le_bytes());
        } else {
            self.code.extend([0x48 | d >> 3, 0xb8 | (d & 7)]);
            self.code.extend(v.to_le_bytes());
        }
    }
    pub fn fmov(&mut self, d: Fr, a: Fr) {
        if d != a {
            self.rr(None, false, &[0x0f, 0x28], d, a);
        }
    }
    pub fn to_f(&mut self, d: Fr, a: R) {
        self.rr(Some(0x66), true, &[0x0f, 0x6e], d, a);
    }
    pub fn from_f(&mut self, d: R, a: Fr) {
        self.rr(Some(0x66), true, &[0x0f, 0x7e], a, d);
    }
    pub fn ld(&mut self, d: R, base: R, off: i32) {
        self.rm(None, true, &[0x8b], d, base, None, off);
    }
    pub fn st(&mut self, a: R, base: R, off: i32) {
        self.rm(None, true, &[0x89], a, base, None, off);
    }
    pub fn ld32(&mut self, d: R, base: R, off: i32) {
        self.rm(None, false, &[0x8b], d, base, None, off);
    }
    pub fn ld8(&mut self, d: R, base: R, off: i32) {
        self.rm(None, false, &[0x0f, 0xb6], d, base, None, off);
    }
    /// Stores that make an object visible to other threads (release
    /// order: every store here).
    pub fn publish(&mut self, a: R, base: R, off: i32) {
        self.st(a, base, off);
    }
    pub fn fld(&mut self, d: Fr, base: R, off: i32) {
        self.rm(Some(0xf2), false, &[0x0f, 0x10], d, base, None, off);
    }
    pub fn fst(&mut self, a: Fr, base: R, off: i32) {
        self.rm(Some(0xf2), false, &[0x0f, 0x11], a, base, None, off);
    }
    /// The `bits` wide word at base + index, zero- or sign-extended.
    pub fn ldx(&mut self, d: R, base: R, index: R, bits: u8, signed: bool) {
        let (w, opc): (bool, &[u8]) = match (bits, signed) {
            (8, false) => (false, &[0x0f, 0xb6]),
            (8, true) => (true, &[0x0f, 0xbe]),
            (16, false) => (false, &[0x0f, 0xb7]),
            (16, true) => (true, &[0x0f, 0xbf]),
            (32, false) => (false, &[0x8b]),
            (32, true) => (true, &[0x63]),
            _ => (true, &[0x8b]),
        };
        self.rm(None, w, opc, d, base, Some(index), 0);
    }
    pub fn stx(&mut self, a: R, base: R, index: R, bits: u8) {
        match bits {
            8 => self.rm(None, false, &[0x88], a, base, Some(index), 0),
            16 => self.rm(Some(0x66), false, &[0x89], a, base, Some(index), 0),
            32 => self.rm(None, false, &[0x89], a, base, Some(index), 0),
            _ => self.rm(None, true, &[0x89], a, base, Some(index), 0),
        }
    }
    pub fn fldx(&mut self, d: Fr, base: R, index: R, bits: u8) {
        if bits == 32 {
            self.rm(Some(0xf3), false, &[0x0f, 0x10], d, base, Some(index), 0);
            self.rr(Some(0xf3), false, &[0x0f, 0x5a], d, d);
        } else {
            self.rm(Some(0xf2), false, &[0x0f, 0x10], d, base, Some(index), 0);
        }
    }
    /// (`bits` 32: through scratch `FX[1]`.)
    pub fn fstx(&mut self, a: Fr, base: R, index: R, bits: u8) {
        if bits == 32 {
            self.rr(Some(0xf2), false, &[0x0f, 0x5a], FX[1], a);
            self.rm(Some(0xf3), false, &[0x0f, 0x11], FX[1], base, Some(index), 0);
        } else {
            self.rm(Some(0xf2), false, &[0x0f, 0x11], a, base, Some(index), 0);
        }
    }
    /// The word at base + 8 * index + off.
    pub fn ld8x(&mut self, d: R, base: R, index: R, off: i32) {
        self.rm(None, true, &[0x8b], d, base, Some(index), off);
        self.scale8();
    }
    /// (Publishes, as `publish`.)
    pub fn st8x(&mut self, a: R, base: R, index: R, off: i32) {
        self.rm(None, true, &[0x89], a, base, Some(index), off);
        self.scale8();
    }
    /// The scale bits of the SIB byte before an 8-bit displacement.
    fn scale8(&mut self) {
        let at = self.code.len() - 2;
        self.code[at] |= 3 << 6;
    }
    fn alu_rr(&mut self, op: Op, d: R, b: R) {
        let opc = match op {
            Op::Add => 0x01,
            Op::Sub => 0x29,
            Op::And => 0x21,
            Op::Or => 0x09,
            Op::Xor => 0x31,
            Op::Mul => return self.rr(None, true, &[0x0f, 0xaf], d, b),
        };
        self.rr(None, true, &[opc], b, d);
    }
    /// d = a op b.
    pub fn alu(&mut self, op: Op, d: R, a: R, b: R) {
        if op == Op::Add && d != a && d != b {
            // lea d, [a + b]
            self.rm(None, true, &[0x8d], d, a, Some(b), 0);
        } else if d == b && d != a {
            if op == Op::Sub {
                // d = a - d
                self.rr(None, true, &[0xf7], 3, d);
                self.alu_rr(Op::Add, d, a);
            } else {
                self.alu_rr(op, d, a);
            }
        } else {
            self.mov(d, a);
            self.alu_rr(op, d, b);
        }
    }
    /// d = a op imm; changes the flags or not (use `alu_v` for overflow).
    pub fn alui(&mut self, op: Op, d: R, a: R, imm: i32) {
        match op {
            Op::Mul => {
                self.rr(None, true, &[0x69], d, a);
                self.code.extend(imm.to_le_bytes());
            }
            Op::Add if d != a => self.rm(None, true, &[0x8d], d, a, None, imm),
            Op::Sub if d != a => self.rm(None, true, &[0x8d], d, a, None, -imm),
            _ => {
                self.mov(d, a);
                let n = match op {
                    Op::Add => 0,
                    Op::Or => 1,
                    Op::And => 4,
                    Op::Sub => 5,
                    Op::Xor => 6,
                    Op::Mul => unreachable!(),
                };
                self.group(n, d, imm);
            }
        }
    }
    /// d = a op b, a signed overflow going to `l`. d is neither a nor b.
    pub fn alu_v(&mut self, op: Op, d: R, a: R, b: R, l: Lab) {
        self.mov(d, a);
        self.alu_rr(op, d, b);
        self.jump(&[0x0f, 0x80], l);
    }
    pub fn alui_v(&mut self, op: Op, d: R, a: R, imm: i32, l: Lab) {
        if op == Op::Mul {
            self.alui(op, d, a, imm);
        } else {
            self.mov(d, a);
            self.group(if op == Op::Add { 0 } else { 5 }, d, imm);
        }
        self.jump(&[0x0f, 0x80], l);
    }
    pub fn shi(&mut self, op: Sh, d: R, a: R, n: u8) {
        self.mov(d, a);
        if n != 0 {
            self.rr(None, true, &[0xc1], Self::sh(op), d);
            self.code.push(n);
        }
    }
    fn sh(op: Sh) -> u8 {
        match op {
            Sh::Ror => 1,
            Sh::Shl => 4,
            Sh::Shr => 5,
            Sh::Sar => 7,
        }
    }
    /// d = a shifted by b (taken modulo 64). d is not b; rcx is scratch.
    pub fn shift(&mut self, op: Sh, d: R, a: R, b: R) {
        debug_assert!(d != b && d != 1 && a != 1);
        self.mov(1, b);
        self.mov(d, a);
        self.rr(None, true, &[0xd3], Self::sh(op), d);
    }
    /// How many bits of r are set. (A machine the stencils run on has it.)
    pub fn popcnt(&mut self, r: R) {
        self.rr(Some(0xf3), true, &[0x0f, 0xb8], r, r);
    }
    /// q = a / b truncated, r = the remainder (`X[0]`, `X[2]`; b is
    /// neither).
    pub fn div(&mut self, a: R, b: R) -> (R, R) {
        self.mov(0, a);
        self.code.extend([0x48, 0x99]);
        self.rr(None, true, &[0xf7], 7, b);
        (0, 2)
    }
    pub fn cmp(&mut self, a: R, b: R) {
        self.rr(None, true, &[0x39], b, a);
    }
    pub fn cmpi(&mut self, a: R, imm: i32) {
        if imm == 0 {
            self.rr(None, true, &[0x85], a, a);
        } else {
            self.group(7, a, imm);
        }
    }
    /// Flags of a & mask.
    pub fn tsti(&mut self, a: R, mask: u8) {
        if a == 0 {
            self.code.extend([0xa8, mask]);
        } else {
            self.code.push(0x40 | a >> 3);
            self.code.extend([0xf6, 0xc0 | (a & 7), mask]);
        }
    }
    pub fn jcc(&mut self, c: Cc, l: Lab) {
        self.jump(&[0x0f, 0x80 | cc(c)], l);
    }
    pub fn jmp(&mut self, l: Lab) {
        self.jump(&[0xe9], l);
    }
    pub fn fop(&mut self, op: FOp, d: Fr, a: Fr, b: Fr) {
        let opc = match op {
            FOp::Add => 0x58,
            FOp::Sub => 0x5c,
            FOp::Mul => 0x59,
            FOp::Div => 0x5e,
        };
        let (a, b) = if d == b && matches!(op, FOp::Add | FOp::Mul) { (b, a) } else { (a, b) };
        if d == b && d != a {
            self.fmov(FX[1], b);
            self.fmov(d, a);
            self.rr(Some(0xf2), false, &[0x0f, opc], d, FX[1]);
        } else {
            self.fmov(d, a);
            self.rr(Some(0xf2), false, &[0x0f, opc], d, b);
        }
    }
    /// To `l` when `a` is a NaN.
    pub fn jnan(&mut self, a: Fr, l: Lab) {
        self.rr(Some(0x66), false, &[0x0f, 0x2e], a, a);
        self.jump(&[0x0f, 0x8a], l);
    }
    pub fn fsqrt(&mut self, d: Fr, a: Fr) {
        self.rr(Some(0xf2), false, &[0x0f, 0x51], d, a);
    }
    pub fn int_to_f(&mut self, d: Fr, a: R) {
        // (cvtsi2sd keeps d's upper half: cut the false dependency.)
        self.rr(None, false, &[0x0f, 0x57], d, d);
        self.rr(Some(0xf2), true, &[0x0f, 0x2a], d, a);
    }
    /// Jump to `l` when `a c b` is `want` (c: Eq, Slt or Sle); a NaN
    /// makes every comparison false.
    pub fn fjump(&mut self, c: Cc, a: Fr, b: Fr, want: bool, l: Lab) {
        if c == Cc::Eq {
            self.rr(Some(0x66), false, &[0x0f, 0x2e], a, b);
            if want {
                let over = self.label();
                self.jump(&[0x0f, 0x8a], over);
                self.jcc(Cc::Eq, l);
                self.bind(over);
            } else {
                self.jump(&[0x0f, 0x8a], l);
                self.jcc(Cc::Ne, l);
            }
            return;
        }
        // b > a: "above" is false on NaN.
        self.rr(Some(0x66), false, &[0x0f, 0x2e], b, a);
        let c = if c == Cc::Slt { Cc::Ugt } else { Cc::Uge };
        self.jcc(if want { c } else { c.not() }, l);
    }
}
