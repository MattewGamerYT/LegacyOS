#![no_std]

//! LegacyOS integer & fixed-point math library (`liblegacy_math.kl`). No floating point is used,
//! so it is safe in kernel and early-boot contexts where the FPU/SSE state is not saved.

pub const MATH_ABI_VERSION: u32 = 0x0001_0000;

/// Q16.16 fixed point.
pub type Fx = i32;
pub const FX_ONE: Fx = 1 << 16;

pub const fn fx_from_int(v: i32) -> Fx {
    v << 16
}
pub const fn fx_to_int(v: Fx) -> i32 {
    v >> 16
}
pub fn fx_mul(a: Fx, b: Fx) -> Fx {
    (((a as i64) * (b as i64)) >> 16) as Fx
}
pub fn fx_div(a: Fx, b: Fx) -> Option<Fx> {
    if b == 0 {
        None
    } else {
        Some((((a as i64) << 16) / b as i64) as Fx)
    }
}

/// Floor integer square root (Newton, exact for all u64).
pub fn isqrt(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    // Start above the root without overflowing: 2^ceil(bits/2) >= sqrt(n).
    let bits = 64 - n.leading_zeros();
    let mut x: u64 = 1u64 << ((bits + 1) / 2);
    loop {
        let y = (x + n / x) / 2;
        if y >= x {
            return x;
        }
        x = y;
    }
}

pub fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

pub fn lcm(a: u64, b: u64) -> Option<u64> {
    if a == 0 || b == 0 {
        return Some(0);
    }
    (a / gcd(a, b)).checked_mul(b)
}

pub fn pow_mod(base: u64, mut exp: u64, m: u64) -> u64 {
    if m == 1 {
        return 0;
    }
    let mut r: u128 = 1;
    let mm = m as u128;
    let mut b = base as u128 % mm;
    while exp > 0 {
        if exp & 1 == 1 {
            r = r * b % mm;
        }
        b = b * b % mm;
        exp >>= 1;
    }
    r as u64
}

/// Deterministic Miller-Rabin, correct for every u64.
pub fn is_prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for p in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if n % p == 0 {
            return n == p;
        }
    }
    let mut d = n - 1;
    let mut s = 0;
    while d % 2 == 0 {
        d /= 2;
        s += 1;
    }
    'witness: for a in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let mut x = pow_mod(a, d, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        for _ in 0..s - 1 {
            x = (x as u128 * x as u128 % n as u128) as u64;
            if x == n - 1 {
                continue 'witness;
            }
        }
        return false;
    }
    true
}

/// Sine over a 0..65536 full-turn angle, returning Q16.16 in [-1, 1]. 1024-entry quarter table
/// is generated at compile time with an integer-only Taylor series (no libm).
const QUARTER: usize = 1024;

const fn build_quarter() -> [i32; QUARTER + 1] {
    let mut t = [0i32; QUARTER + 1];
    let mut i = 0;
    while i <= QUARTER {
        // angle in radians * 2^32 : x = i/(4*QUARTER) * 2*pi
        // pi/2 in Q32 = 6746518852 (0x1_921F_B544)
        let x: i128 = (6_746_518_852i128 * i as i128) / QUARTER as i128; // Q32 radians
        // Taylor: sin x = x - x^3/6 + x^5/120 - x^7/5040 + x^9/362880 - x^11/39916800
        let x2 = (x * x) >> 32;
        let mut term = x;
        let mut sum = x;
        let mut k = 1;
        while k <= 6 {
            term = -((term * x2) >> 32) / (((2 * k) * (2 * k + 1)) as i128);
            sum += term;
            k += 1;
        }
        t[i] = ((sum + (1 << 15)) >> 16) as i32; // Q32 -> Q16
        i += 1;
    }
    t
}

static SIN_Q: [i32; QUARTER + 1] = build_quarter();

/// `angle` is a full turn in 0..=65535. Result is Q16.16.
pub fn sin_q16(angle: u16) -> Fx {
    let a = angle as usize;
    let quad = a >> 14;
    let off = (a & 0x3FFF) * QUARTER / 0x4000;
    let rem = (a & 0x3FFF) * QUARTER % 0x4000;
    let (lo, hi) = match quad {
        0 | 2 => (SIN_Q[off], SIN_Q[(off + 1).min(QUARTER)]),
        _ => (SIN_Q[QUARTER - off], SIN_Q[QUARTER - (off + 1).min(QUARTER)]),
    };
    let v = lo + (((hi - lo) as i64 * rem as i64) / 0x4000) as i32;
    if quad >= 2 { -v } else { v }
}

pub fn cos_q16(angle: u16) -> Fx {
    sin_q16(angle.wrapping_add(16384))
}

pub fn clamp_i32(v: i32, lo: i32, hi: i32) -> i32 {
    if v < lo { lo } else if v > hi { hi } else { v }
}

pub fn lerp_i32(a: i32, b: i32, num: i32, den: i32) -> i32 {
    if den == 0 { a } else { a + ((b - a) as i64 * num as i64 / den as i64) as i32 }
}

#[no_mangle]
pub extern "C" fn math_abi_version() -> u32 {
    MATH_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn math_isqrt(n: u64) -> u64 {
    isqrt(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isqrt_exact() {
        for n in [0u64, 1, 2, 3, 4, 15, 16, 17, 99, 100, 1 << 40, u64::MAX] {
            let r = isqrt(n);
            assert!((r as u128) * (r as u128) <= n as u128);
            assert!(((r + 1) as u128) * ((r + 1) as u128) > n as u128, "n={}", n);
        }
    }

    #[test]
    fn number_theory() {
        assert_eq!(gcd(48, 18), 6);
        assert_eq!(lcm(4, 6), Some(12));
        assert_eq!(lcm(u64::MAX, 2), None);
        assert_eq!(pow_mod(2, 10, 1000), 24);
        assert_eq!(pow_mod(5, 0, 7), 1);
        assert!(is_prime(2) && is_prime(97) && is_prime(1_000_000_007) && is_prime(18446744073709551557));
        assert!(!is_prime(0) && !is_prime(1) && !is_prime(561) && !is_prime(1_000_000_007u64 * 3));
    }

    #[test]
    fn fixed_point() {
        assert_eq!(fx_mul(fx_from_int(3), fx_from_int(4)), fx_from_int(12));
        assert_eq!(fx_div(fx_from_int(1), fx_from_int(2)), Some(FX_ONE / 2));
        assert_eq!(fx_div(1, 0), None);
        assert_eq!(fx_to_int(fx_from_int(-7)), -7);
    }

    #[test]
    fn sine_accuracy_within_one_part_in_ten_thousand() {
        // Compare against std f64 on the host.
        for a in (0u32..65536).step_by(37) {
            let want = ((a as f64) * core::f64::consts::TAU / 65536.0).sin();
            let got = sin_q16(a as u16) as f64 / 65536.0;
            assert!((want - got).abs() < 1e-4, "angle {} want {} got {}", a, want, got);
            let wc = ((a as f64) * core::f64::consts::TAU / 65536.0).cos();
            let gc = cos_q16(a as u16) as f64 / 65536.0;
            assert!((wc - gc).abs() < 1e-4, "cos angle {}", a);
        }
        assert_eq!(sin_q16(0), 0);
        assert_eq!(sin_q16(16384), FX_ONE);
    }
}
