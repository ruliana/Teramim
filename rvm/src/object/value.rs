//! The value word. Kernel: every instruction decodes it.
//!
//! A `Value` is a 64-bit tagged word (low three bits):
//!   - `000` heap pointer (objects are 8-aligned; the word is the address
//!     of the object's header)
//!   - `011` pair: the address of its car, plus 3. A pair is two words,
//!     car and cdr, with no header (docs/memory-plan.md, H1)
//!   - `x01` fixnum, 62-bit signed payload (same range as Guile)
//!   - `010` special constant (`#f`, `#t`, `'()`, ...)
//!   - `100` character
//!   - `110`, `111` self-tagged flonum (two-tag variant of float
//!     self-tagging, Melançon, Serrano, Feeley, OOPSLA 2025)
//!
//! Flonum encoding: rotate the IEEE bits left by 5, add 7. The double is
//! immediate when the result's low bits are `110` or `111`, that is when
//! the three exponent bits below the top one are `000` or `111`. That
//! covers 0.0, every magnitude from about 5.9e-39 to 6.8e38 (the whole
//! single-float range), tiny numbers below 3.8e-270, and huge numbers from
//! 1.1e270 up to infinity and NaN. Other doubles are boxed on the heap.
//! The mapping is a bijection on 64-bit words, so decoding is exact.

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Value(pub u64);

pub const FIX_MIN: i64 = -(1 << 61);
pub const FIX_MAX: i64 = (1 << 61) - 1;

const SPECIAL: u64 = 2;
/// Tag of a pair pointer.
pub const PAIR_TAG: u64 = 3;
// The three values Scheme and Elisp take for false or for the empty
// list are numbered so that each test is one OR and one compare, as in
// Guile: #f = 0, #nil = 1, () = 3, and 2 is not a value.
pub const FALSE: Value = Value(SPECIAL);
/// Guile's #nil (Elisp nil): false like #f, an empty list like ().
pub const ELISP_NIL: Value = Value(SPECIAL | (1 << 3));
pub const NIL: Value = Value(SPECIAL | (3 << 3));
pub const TRUE: Value = Value(SPECIAL | (4 << 3));
pub const UNSPECIFIED: Value = Value(SPECIAL | (5 << 3));
pub const UNDEFINED: Value = Value(SPECIAL | (6 << 3));
pub const EOF: Value = Value(SPECIAL | (7 << 3));
/// `v | FALSE_MASK == FALSE.0 | FALSE_MASK` exactly for #f and #nil.
pub const FALSE_MASK: u64 = FALSE.0 ^ ELISP_NIL.0;
/// `v | NULL_MASK == NIL.0 | NULL_MASK` exactly for () and #nil.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))] // used by the JIT (x86-64 only for now)
pub const NULL_MASK: u64 = NIL.0 ^ ELISP_NIL.0;
/// `v | LISP_FALSE_MASK == NIL.0 | LISP_FALSE_MASK` exactly for #f, #nil
/// and () (what Elisp takes for false).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))] // used by the JIT (x86-64 only for now)
pub const LISP_FALSE_MASK: u64 = FALSE_MASK | NULL_MASK;

const FLO_ROT: u32 = 5;
const FLO_BIAS: u64 = 7;

impl Value {
    #[inline(always)]
    pub const fn fix(i: i64) -> Value {
        Value(((i << 2) as u64) | 1)
    }
    #[inline(always)]
    pub fn is_fix(self) -> bool {
        self.0 & 3 == 1
    }
    #[inline(always)]
    pub fn fix_val(self) -> i64 {
        (self.0 as i64) >> 2
    }
    #[inline(always)]
    pub fn fits_fix(i: i64) -> bool {
        (FIX_MIN..=FIX_MAX).contains(&i)
    }
    /// A pointer to heap memory: an object with a header, or a pair.
    #[inline(always)]
    pub fn is_heap(self) -> bool {
        (self.0 & 7 == 0 && self.0 != 0) || self.0 & 7 == PAIR_TAG
    }
    #[inline(always)]
    pub fn is_pair(self) -> bool {
        self.0 & 7 == PAIR_TAG
    }
    #[inline(always)]
    pub fn bool(b: bool) -> Value {
        if b { TRUE } else { FALSE }
    }
    #[inline(always)]
    pub fn is_true(self) -> bool {
        (self.0 | FALSE_MASK) != (FALSE.0 | FALSE_MASK)
    }
    #[inline(always)]
    pub fn chr(c: char) -> Value {
        Value(((c as u64) << 3) | 4)
    }
    #[inline(always)]
    pub fn is_char(self) -> bool {
        self.0 & 7 == 4
    }
    #[inline(always)]
    pub fn char_val(self) -> char {
        char::from_u32((self.0 >> 3) as u32).unwrap_or('\u{fffd}')
    }

    /// Self-tagged flonum, if `f` is in the immediate ranges.
    #[inline(always)]
    pub fn imm_flonum(f: f64) -> Option<Value> {
        // One NaN: `eqv?` on immediates is bit equality, and Guile's
        // `eqv?` holds for any two NaNs (0.0/0.0 has the sign bit set on
        // x86, f64::NAN has not).
        let f = if f.is_nan() { f64::NAN } else { f };
        let r = f.to_bits().rotate_left(FLO_ROT).wrapping_add(FLO_BIAS);
        if r & 6 == 6 { Some(Value(r)) } else { None }
    }
    #[inline(always)]
    pub fn is_imm_flonum(self) -> bool {
        self.0 & 6 == 6
    }
    #[inline(always)]
    pub fn imm_flonum_val(self) -> f64 {
        f64::from_bits(self.0.wrapping_sub(FLO_BIAS).rotate_right(FLO_ROT))
    }
}


impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", crate::printer::to_string(*self, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_tagging_round_trips() {
        let samples = [
            0.0, -0.0, 1.0, -1.0, 0.5, 3.141592653589793, 1e30, -1e-30, 1e38, 6e-39,
            f64::INFINITY, f64::NEG_INFINITY, 1e300, 1e-300, 1e100, 1e-100, 5e-324,
        ];
        for &f in &samples {
            match Value::imm_flonum(f) {
                Some(v) => {
                    assert!(v.is_imm_flonum());
                    assert!(!v.is_fix() && !v.is_heap() && !v.is_char());
                    assert_eq!(v.imm_flonum_val().to_bits(), f.to_bits(), "{}", f);
                }
                None => {
                    assert!(f.abs() > 1e38 || f.abs() < 1e-38, "{} should be immediate", f)
                }
            }
        }
        assert!(Value::imm_flonum(0.0).is_some());
        assert!(Value::imm_flonum(f64::NAN).is_some());
        assert!(Value::imm_flonum(f64::INFINITY).is_some());
        assert!(Value::imm_flonum(1e100).is_none());
    }

    #[test]
    fn tags_are_disjoint() {
        let all = [FALSE, TRUE, NIL, UNSPECIFIED, EOF, UNDEFINED, ELISP_NIL];
        for v in all {
            assert!(!v.is_imm_flonum() && !v.is_fix() && !v.is_char() && !v.is_heap());
            // The one-compare tests hold for exactly the values they name.
            assert_eq!(v.0 | FALSE_MASK == FALSE.0 | FALSE_MASK, v == FALSE || v == ELISP_NIL);
            assert_eq!(v.0 | NULL_MASK == NIL.0 | NULL_MASK, v == NIL || v == ELISP_NIL);
            assert_eq!(v.0 | LISP_FALSE_MASK == NIL.0 | LISP_FALSE_MASK, v == FALSE || v == NIL || v == ELISP_NIL);
        }
        assert!(!Value::fix(-5).is_imm_flonum());
        assert!(!Value::chr('x').is_imm_flonum());
    }
}
