//! 2^x - 1 and y * log2(x) to the 64 bits of an 80-bit register, as a 387
//! gives them (F2XM1, FYL2X, FYL2XP1), with double-double arithmetic
//! (about 106 bits). Done in doubles they lose the last bits that
//! programs count on: Visual Basic's `12 ^ 2` (FYL2X, F2XM1, FSCALE) is
//! 144 on an x87 and 143.99999999999997 in doubles, so a counter that
//! waits for it to equal 144 never does.

use crate::f80::{F80, F80_EXP_BIAS};

/// A number as hi + lo, |lo| at most half an ulp of hi.
#[derive(Clone, Copy, Debug)]
struct Dd {
    hi: f64,
    lo: f64,
}

const LN2: Dd = Dd { hi: std::f64::consts::LN_2, lo: 2.319_046_813_846_299_6e-17 };
const LOG2_E: Dd = Dd { hi: std::f64::consts::LOG2_E, lo: 2.035_527_374_093_103_3e-17 };

fn two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    let v = s - a;
    Dd { hi: s, lo: (a - (s - v)) + (b - v) }
}

fn quick_two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    Dd { hi: s, lo: b - (s - a) }
}

impl Dd {
    fn from_f64(hi: f64) -> Self {
        Dd { hi, lo: 0.0 }
    }

    fn add(self, b: Dd) -> Dd {
        let s = two_sum(self.hi, b.hi);
        let t = two_sum(self.lo, b.lo);
        let s = quick_two_sum(s.hi, s.lo + t.hi);
        quick_two_sum(s.hi, s.lo + t.lo)
    }

    fn mul(self, b: Dd) -> Dd {
        let p = self.hi * b.hi;
        let e = self.hi.mul_add(b.hi, -p) + (self.hi * b.lo + self.lo * b.hi);
        quick_two_sum(p, e)
    }

    fn neg(self) -> Dd {
        Dd { hi: -self.hi, lo: -self.lo }
    }

    fn div(self, b: Dd) -> Dd {
        let q1 = self.hi / b.hi;
        let r = self.add(b.mul(Dd::from_f64(q1)).neg());
        let q2 = r.hi / b.hi;
        let r = r.add(b.mul(Dd::from_f64(q2)).neg());
        let q3 = r.hi / b.hi;
        quick_two_sum(q1, q2).add(Dd::from_f64(q3))
    }

    fn div_f64(self, b: f64) -> Dd {
        self.div(Dd::from_f64(b))
    }
}

/// 2^k for k in the range of normal doubles.
fn exp2i(k: i32) -> f64 {
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// A finite non-zero register as (significand in [1, 2) exactly, exponent).
fn split(x: F80) -> (Dd, i32) {
    let m = x.get_mantissa();
    let up = m.leading_zeros() as i32;
    let m = m << up;
    let exp = (x.get_exponent() as i32).max(1) - F80_EXP_BIAS - up;
    let hi = (m >> 11) << 11;
    let sig = Dd { hi: hi as f64 * exp2i(-63), lo: (m - hi) as f64 * exp2i(-63) };
    (if x.get_sign() { sig.neg() } else { sig }, exp)
}

/// A register's value as a double-double, when its exponent is well inside
/// the doubles' (None otherwise).
fn to_dd(x: F80) -> Option<Dd> {
    if x.is_zero() {
        return Some(Dd::from_f64(if x.get_sign() { -0.0 } else { 0.0 }));
    }
    let (sig, exp) = split(x);
    (-960..=960).contains(&exp).then(|| {
        let s = exp2i(exp);
        Dd { hi: sig.hi * s, lo: sig.lo * s }
    })
}

/// A double-double rounded to nearest to an 80-bit register (None when it
/// is past the doubles' normal range, which these results never are).
fn from_dd(v: Dd) -> Option<F80> {
    let mut out = F80::new();
    if v.hi == 0.0 {
        out.set_f64(v.hi);
        return Some(out);
    }
    if !v.hi.is_finite() || v.hi.abs() < exp2i(-960) {
        return None;
    }
    let neg = v.hi < 0.0;
    let (hi, lo) = if neg { (-v.hi, -v.lo) } else { (v.hi, v.lo) };
    // hi = 2^e * [1, 2): scaled by 2^(63-e) it is an integer below 2^64.
    let mut e = ((hi.to_bits() >> 52) as i32 & 0x7FF) - 1023;
    let scale = exp2i(63 - e);
    let mut n = (hi * scale) as i128 + (lo * scale).round() as i128;
    if n >= 1 << 64 {
        n = (n + 1) >> 1;
        e += 1;
    }
    if n < 1 << 63 {
        n <<= 1;
        e -= 1;
    }
    out.set_mantissa(n as u64);
    out.set_exponent((e + F80_EXP_BIAS) as u16);
    out.set_sign(neg);
    Some(out)
}

/// ln(1 + x) for 1 + x in [sqrt(1/2), sqrt(2)], from x and 1 + x (which
/// keep a tiny x): 2 atanh(s) with s = x / (2 + x), |s| below 0.172.
fn ln_1p_near_one(x: Dd, one_plus_x: Dd) -> Dd {
    let s = x.div(one_plus_x.add(Dd::from_f64(1.0)));
    let s2 = s.mul(s);
    let (mut term, mut sum) = (s, s);
    for k in 1..=24 {
        term = term.mul(s2);
        sum = sum.add(term.div_f64((2 * k + 1) as f64));
    }
    sum.add(sum)
}

/// log2 of a positive finite register.
fn log2(x: F80) -> Dd {
    let (mut sig, mut exp) = split(x);
    if sig.hi > std::f64::consts::SQRT_2 {
        sig = Dd { hi: sig.hi * 0.5, lo: sig.lo * 0.5 };
        exp += 1;
    }
    let ln = ln_1p_near_one(sig.add(Dd::from_f64(-1.0)), sig);
    Dd::from_f64(exp as f64).add(ln.mul(LOG2_E))
}

/// F2XM1 for a finite x with |x| <= 1 (None for anything else, which the
/// caller does as before): 2^x - 1 = expm1(x ln 2).
pub fn f2xm1(x: F80) -> Option<F80> {
    if x.is_zero() {
        return Some(x);
    }
    if x.is_nan() || x.is_infinite() || x.is_unsupported() || x.get_exponent() as i32 >= F80_EXP_BIAS + 1 {
        return None;
    }
    let t = to_dd(x)?.mul(LN2);
    let (mut term, mut sum) = (t, t);
    for n in 2..=30 {
        term = term.mul(t).div_f64(n as f64);
        sum = sum.add(term);
        if term.hi.abs() < sum.hi.abs() * 1e-34 {
            break;
        }
    }
    from_dd(sum)
}

/// FYL2X's y * log2(x) for finite y and x > 0, x and y not denormal or
/// zero (None for anything else, and where y is too large for doubles).
pub fn fyl2x(y: F80, x: F80) -> Option<F80> {
    if !usable(x) || !usable(y) || x.get_sign() {
        return None;
    }
    from_dd(to_dd(y)?.mul(log2(x)))
}

/// FYL2XP1's y * log2(1 + x) for finite y and |x| below 1 - sqrt(1/2),
/// as FYL2XP1 takes (None for anything else).
pub fn fyl2xp1(y: F80, x: F80) -> Option<F80> {
    if !usable(y) || x.is_nan() || x.is_infinite() {
        return None;
    }
    let xd = to_dd(x)?;
    if xd.hi.abs() >= 1.0 - std::f64::consts::FRAC_1_SQRT_2 {
        return None;
    }
    if x.is_zero() {
        return None;
    }
    let ln = ln_1p_near_one(xd, xd.add(Dd::from_f64(1.0)));
    from_dd(to_dd(y)?.mul(ln.mul(LOG2_E)))
}

fn usable(v: F80) -> bool {
    !v.is_zero() && !v.is_nan() && !v.is_infinite() && !v.is_denormal() && !v.is_unsupported()
}
