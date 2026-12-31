//! Real polynomial root solvers used by curve intersections and bounding-box extrema.
//!
//! Three solver families are provided, chosen by domain and degree:
//! - **Degree 2 on `ℝ`** ([`solve_quadratic`]): Citardauq's cancellation-free quadratic formula
//!   using Kahan 2-FMA [`diff_of_products`].
//! - **Degrees 3–4 on `ℝ`** ([`solve_cubic`], [`solve_quartic`]): recursive Rolle's-theorem
//!   partitioning at derivative extrema followed by safeguarded Newton–bisection (`rtsafe`).
//! - **Degrees ≤ 9 on `[0, 1]` in Bernstein basis** ([`solve_bernstein_on_unit_interval`]):
//!   Farouki–Rajan Bernstein arithmetic + iterative de Casteljau subdivision + Descartes' rule of
//!   signs, avoiding power-basis ill-conditioning on Bézout resultants and arc–Bézier polynomials.
//!
//! Further reading:
//! - <https://en.wikipedia.org/wiki/Quadratic_equation#Avoiding_loss_of_significance>
//! - <https://en.wikipedia.org/wiki/Rolle%27s_theorem>
//! - <https://en.wikipedia.org/wiki/Bernstein_polynomial>
//! - <https://en.wikipedia.org/wiki/De_Casteljau%27s_algorithm>
//! - <https://en.wikipedia.org/wiki/Descartes%27_rule_of_signs>

use smallvec::SmallVec;

pub(in crate::geom) use crate::geom::primitives::Scalar;

/// Solves `a * t^2 + b * t + c = 0` for real roots using Citardauq's formula.
pub(in crate::geom) fn solve_quadratic<S: Scalar>(a: S, b: S, c: S) -> SmallVec<[S; 2]> {
    let mut roots = SmallVec::new();
    let max_coeff = a.abs().max(b.abs()).max(c.abs());
    if max_coeff == S::ZERO || !max_coeff.is_finite() {
        return roots;
    }

    if a == S::ZERO {
        if b.abs() > S::DEGENERATE_COEFF_TOL * max_coeff {
            let r = -c / b;
            if r.is_finite() {
                roots.push(r);
            }
        }
        return roots;
    }
    if c == S::ZERO {
        if a.abs() <= S::DEGENERATE_COEFF_TOL * max_coeff {
            if b.abs() > S::DEGENERATE_COEFF_TOL * max_coeff {
                roots.push(S::ZERO);
            }
            return roots;
        }
        let t1 = -b / a;
        if t1.is_finite() {
            roots.push(t1);
        }
        if roots.is_empty() || t1.abs() > S::TIGHT_TOL * t1.abs().max(S::ONE) {
            roots.push(S::ZERO);
        }
        return roots;
    }

    // Exact IEEE-754 power-of-2 balancing substitution `t = 2^m · s` with `m = (e_c - e_a) / 2`
    // and equation scaling by `2^{-e_c}`: maps `|a_s| ∈ [0.5, 4)` and `|c_s| ∈ [1, 2)` with
    // 0 ULP mantissa loss across the entire IEEE-754 exponent range, preventing `b^2` and
    // `4*a*c` from ever overflowing or underflowing into subnormals.
    let e_a = a.pow2_exp();
    let e_c = c.pow2_exp();
    let root_exp = (e_c - e_a) / 2;
    let b_shift = root_exp - e_c;
    let a_s = a.scale_pow2(2 * root_exp - e_c);
    let c_s = c.scale_pow2(-e_c);

    // Extreme linear-dominated regime: `|b_s| > 2^400` implies `4|a_s·c_s| < 2^{-796} · b_s^2`,
    // so `sqrt(b^2 - 4ac) == |b|` to >796 bits (far beyond 106-bit `DoubleDouble`).
    let b_s_exp = if b == S::ZERO {
        i32::MIN
    } else {
        b.pow2_exp() + b_shift
    };
    if b_s_exp > 400 {
        if a.abs() <= S::DEGENERATE_COEFF_TOL * max_coeff {
            let root = -c / b;
            if root.is_finite() {
                roots.push(root);
            }
            return roots;
        }
        let t1 = -b / a;
        if t1.is_finite() {
            roots.push(t1);
        }
        let t2 = -c / b;
        if t2.is_finite()
            && (roots.is_empty() || (t2 - t1).abs() > S::TIGHT_TOL * t1.abs().max(S::ONE))
        {
            roots.push(t2);
        }
        return roots;
    }

    // If `|b_s| < 2^{-400}`, `b_s^2 < 2^{-800}` while `|4·a_s·c_s| >= 2`, so `b_s^2` vanishes
    // to >800 bits relative to `4·a_s·c_s`.
    let b_s = if b_s_exp < -400 {
        S::ZERO
    } else {
        b.scale_pow2(b_shift)
    };

    if a.abs() <= S::DEGENERATE_COEFF_TOL * max_coeff
        && (a_s * c_s).abs().mul_pow2(4.0) <= S::DEGENERATE_COEFF_TOL * (b_s * b_s)
    {
        if b.abs() > S::DEGENERATE_COEFF_TOL * max_coeff {
            let root = -c / b;
            if root.is_finite() {
                roots.push(root);
            }
        }
        return roots;
    }

    let disc = S::diff_of_products(b_s, b_s, a_s.mul_pow2(4.0), c_s);
    if disc < S::ZERO {
        // Treat tiny negative cancellation roundoff (`|disc| <= TIGHT_TOL * b_s^2`, where
        // `b_s^2 ≈ 4*a_s*c_s`) as a double root only if the Horner residual at `-b_s / (2*a_s)`
        // vanishes relative to the true Horner running-error scale `|a_s|r^2 + |b_s||r| + |c_s|`.
        if disc >= -S::TIGHT_TOL * (b_s * b_s) {
            let root = -b_s / a_s.mul_pow2(2.0);
            let res = a_s.mul_add(root, b_s).mul_add(root, c_s).abs();
            let ar = root.abs();
            let scale = a_s.abs().mul_add(ar, b_s.abs()).mul_add(ar, c_s.abs());
            if res <= S::NORMALIZED_ZERO_TOL * scale {
                let ru = root.scale_pow2(root_exp);
                if ru.is_finite() {
                    roots.push(ru);
                }
            }
        }
        return roots;
    }

    let sqrt_disc = disc.sqrt();
    let q = (b_s + sqrt_disc.copysign(b_s)).mul_pow2(-0.5);
    let t1 = (q / a_s).scale_pow2(root_exp);
    if t1.is_finite() {
        roots.push(t1);
    }
    if q != S::ZERO {
        let t2 = (c_s / q).scale_pow2(root_exp);
        if t2.is_finite()
            && (roots.is_empty() || (t2 - t1).abs() > S::TIGHT_TOL * t1.abs().max(S::ONE))
        {
            roots.push(t2);
        }
    }
    roots
}

/// Bracketed Newton-bisection on `[lo, hi]` where `eval_and_deriv` returns `(p(t), p'(t))`
/// and `v_lo = p(lo)` and `v_hi = p(hi)` have opposite signs.
fn solve_bracket_with_deriv<S: Scalar>(
    eval_and_deriv: impl Fn(S) -> (S, S),
    mut lo: S,
    mut hi: S,
    mut v_lo: S,
    v_hi: S,
) -> S {
    if v_lo == S::ZERO {
        return lo;
    }
    if v_hi == S::ZERO {
        return hi;
    }
    let mut mid = lo.midpoint(hi);
    // Strict 2-iteration halving guarantee: any step that fails to halve the bracket immediately
    // forces bisection next, guaranteeing full mantissa convergence even on high-order roots.
    for _ in 0..(2 * (S::MANTISSA_BITS + 64)) {
        let (val, dv) = eval_and_deriv(mid);
        let width = hi - lo;
        if val == S::ZERO
            || mid <= lo
            || mid >= hi
            || width <= S::BRACKET_REL_TOL * lo.abs().max(hi.abs()).max(S::ONE)
        {
            return mid;
        }
        if (val > S::ZERO) == (v_lo > S::ZERO) {
            lo = mid;
            v_lo = val;
        } else {
            hi = mid;
        }
        let new_width = hi - lo;
        if new_width > width.mul_pow2(0.5) {
            mid = lo.midpoint(hi);
            continue;
        }
        let newton = if dv == S::ZERO {
            S::NAN
        } else {
            mid - val / dv
        };
        if newton > lo && newton < hi {
            mid = newton;
        } else {
            mid = lo.midpoint(hi);
        }
    }
    mid
}

/// Bracketed Newton-bisection on `[lo, hi]` where `eval(lo)` and `eval(hi)` have opposite signs.
fn solve_bracket<S: Scalar>(
    eval: impl Fn(S) -> S,
    deriv: impl Fn(S) -> S,
    mut lo: S,
    mut hi: S,
) -> S {
    let mut v_lo = eval(lo);
    let v_hi = eval(hi);
    if v_lo == S::ZERO {
        return lo;
    }
    if v_hi == S::ZERO {
        return hi;
    }
    let mut mid = lo.midpoint(hi);
    // Strict 2-iteration halving guarantee: any step that fails to halve the bracket immediately
    // forces bisection next, guaranteeing full mantissa convergence even on high-order roots.
    for _ in 0..(2 * (S::MANTISSA_BITS + 64)) {
        let val = eval(mid);
        let width = hi - lo;
        if val == S::ZERO
            || mid <= lo
            || mid >= hi
            || width <= S::BRACKET_REL_TOL * lo.abs().max(hi.abs()).max(S::ONE)
        {
            return mid;
        }
        if (val > S::ZERO) == (v_lo > S::ZERO) {
            lo = mid;
            v_lo = val;
        } else {
            hi = mid;
        }
        let new_width = hi - lo;
        if new_width > width.mul_pow2(0.5) {
            mid = lo.midpoint(hi);
            continue;
        }
        let dv = deriv(mid);
        let newton = if dv == S::ZERO {
            S::NAN
        } else {
            mid - val / dv
        };
        if newton > lo && newton < hi {
            mid = newton;
        } else {
            mid = lo.midpoint(hi);
        }
    }
    mid
}

/// Closed interval `[lo, hi]` bracketing a sign change of a scalar polynomial.
#[derive(Copy, Clone)]
struct Bracket<S> {
    lo: S,
    hi: S,
}

/// Expands from `start` in `dir` (`-1` or `+1`) until `eval` changes sign.
///
/// Callers normalize the polynomial (`c_lead > DEGENERATE_COEFF_TOL`, `|c_i| <= 1`) and orient
/// `dir` toward the opposite asymptotic sign, so Cauchy's root bound guarantees a sign change
/// within `<= 86` doublings (well below `f64::MAX_EXP`).
fn bracket_ray<S: Scalar>(eval: impl Fn(S) -> S, start: S, dir: S) -> Bracket<S> {
    let v_start = eval(start);
    let mut step = start.abs().max(S::ONE);
    let mut prev = start;
    loop {
        let next = start + dir * step;
        let v_next = eval(next);
        if v_next == S::ZERO || (v_next > S::ZERO) != (v_start > S::ZERO) {
            return if dir < S::ZERO {
                Bracket { lo: next, hi: prev }
            } else {
                Bracket { lo: prev, hi: next }
            };
        }
        prev = next;
        step = step.mul_pow2(2.0);
    }
}

/// A partition point `x` together with its polynomial value `p(x)` and whether either adjacent
/// subinterval already bracketed a sign-change root touching `x`.
struct BracketSample<S> {
    x: S,
    val: S,
    crossed: bool,
}

/// Solves every adjacent sign-change bracket across sorted `samples`, marking both endpoints
/// of each crossing interval as `crossed` so tangential-root checks do not re-emit them.
fn solve_adjacent_crossings<S: Scalar>(
    samples: &mut [BracketSample<S>],
    eval: impl Fn(S) -> S,
    deriv: impl Fn(S) -> S,
    mut push_root: impl FnMut(S),
) {
    let mut tail = samples;
    while let Some((left, rest)) = tail.split_first_mut() {
        let Some(right) = rest.first_mut() else {
            break;
        };
        if (left.val > S::ZERO && right.val < S::ZERO)
            || (left.val < S::ZERO && right.val > S::ZERO)
        {
            left.crossed = true;
            right.crossed = true;
            push_root(solve_bracket(&eval, &deriv, left.x, right.x));
        }
        tail = rest;
    }
}

/// Solves `eval(t) = 0` on `[lo, hi]` given sorted strictly-interior derivative extrema
/// `interior_extrema ⊂ (lo, hi)` (Yuksel 2022 bounded-interval Rolle partitioning).
/// `eval_abs(t)` evaluates the Horner running-error scale `∑ |c_k| · |t|^k` on the normalized
/// polynomial (`max(|c_k|) == 1`).
fn solve_bounded_intervals<S: Scalar>(
    eval: impl Fn(S) -> S,
    eval_abs: impl Fn(S) -> S,
    deriv: impl Fn(S) -> S,
    lo: S,
    hi: S,
    interior_extrema: &[S],
    mut push_root: impl FnMut(S),
) {
    let mut samples: SmallVec<[BracketSample<S>; 5]> = core::iter::once(lo)
        .chain(
            interior_extrema
                .iter()
                .copied()
                .filter(|&e| e > lo && e < hi),
        )
        .chain(core::iter::once(hi))
        .map(|x| BracketSample {
            x,
            val: eval(x),
            crossed: false,
        })
        .collect();

    solve_adjacent_crossings(&mut samples, &eval, &deriv, &mut push_root);

    let last = samples.len().saturating_sub(1);
    for (i, sample) in samples.iter().enumerate() {
        if sample.crossed {
            continue;
        }
        let scale = eval_abs(sample.x).max(S::ONE);
        // Boundary endpoints `lo`/`hi` are exact (only Horner evaluation roundoff `<= DEGENERATE_COEFF_TOL`),
        // whereas interior critical points have `O(ε^(1/3))` location uncertainty (`<= NORMALIZED_ZERO_TOL`).
        let tol = if i == 0 || i == last {
            S::DEGENERATE_COEFF_TOL * scale
        } else {
            S::NORMALIZED_ZERO_TOL * scale
        };
        if sample.val.abs() <= tol {
            push_root(sample.x);
        }
    }
}

/// Normalizes polynomial coefficients via exact power-of-2 exponent shift (`0 ULP` rounding,
/// subnormal-safe) and flips signs so the leading coefficient is non-negative, returning the
/// normalized `max_coeff ∈ [1, 2)` or `None` if all coefficients are zero or non-finite.
#[inline]
fn normalize_poly_pow2<S: Scalar, const N: usize>(coeffs: &mut [S; N]) -> Option<S> {
    let max_coeff = coeffs.iter().copied().map(S::abs).fold(S::ZERO, S::max);
    if max_coeff == S::ZERO || !max_coeff.is_finite() {
        return None;
    }
    let shift = -max_coeff.pow2_exp();
    let flip = coeffs[0] < S::ZERO;
    for c in coeffs.iter_mut() {
        let scaled = c.scale_pow2(shift);
        *c = if flip { -scaled } else { scaled };
    }
    Some(max_coeff.scale_pow2(shift))
}

/// Solves `a * t^3 + b * t^2 + c * t + d = 0` for real roots in `[lo, hi]` using bounded-interval
/// Rolle partitioning (Yuksel 2022), pruning extrema and brackets outside `[lo, hi]`.
pub(in crate::geom) fn solve_cubic_on<S: Scalar>(
    cubic: S,
    quad: S,
    linear: S,
    constant: S,
    lo: S,
    hi: S,
) -> SmallVec<[S; 3]> {
    if !lo.is_finite() || !hi.is_finite() || lo > hi {
        return SmallVec::new();
    }
    let mut coeffs = [cubic, quad, linear, constant];
    let Some(max_norm) = normalize_poly_pow2(&mut coeffs) else {
        return SmallVec::new();
    };
    let [c3, c2, c1, c0] = coeffs;

    if c3 <= S::DEGENERATE_COEFF_TOL * max_norm {
        return solve_quadratic(c2, c1, c0)
            .into_iter()
            .filter(|&r| r >= lo && r <= hi)
            .collect();
    }

    let d2 = c3.mul_f64(3.0);
    let d1 = c2.mul_pow2(2.0);
    let eval = |t: S| c3.mul_add(t, c2).mul_add(t, c1).mul_add(t, c0);
    let eval_abs = |t: S| {
        let a = t.abs();
        c3.abs()
            .mul_add(a, c2.abs())
            .mul_add(a, c1.abs())
            .mul_add(a, c0.abs())
    };
    let deriv = |t: S| d2.mul_add(t, d1).mul_add(t, c1);

    let mut extrema = solve_quadratic(d2, d1, c1);
    if let [e0, e1] = extrema.as_mut_slice()
        && *e0 > *e1
    {
        core::mem::swap(e0, e1);
    }

    let mut roots = SmallVec::<[S; 3]>::new();
    solve_bounded_intervals(eval, eval_abs, deriv, lo, hi, &extrema, |r| {
        if r.is_finite()
            && !roots
                .iter()
                .any(|&existing| (existing - r).abs() <= S::ROOT_DEDUP_TOL * r.abs().max(S::ONE))
        {
            roots.push(r);
        }
    });
    roots
}

/// Solves `a * t^3 + b * t^2 + c * t + d = 0` for real roots by partitioning `ℝ` into
/// monotonic intervals at the derivative's roots and solving each sign change with
/// bracketed Newton-bisection.
pub(in crate::geom) fn solve_cubic<S: Scalar>(
    cubic: S,
    quad: S,
    linear: S,
    constant: S,
) -> SmallVec<[S; 3]> {
    // Scale to `[1, 2)` via exact power-of-2 shift and orient so `c3 >= 0` (p(±∞) = ±∞).
    let mut coeffs = [cubic, quad, linear, constant];
    let Some(max_norm) = normalize_poly_pow2(&mut coeffs) else {
        return SmallVec::new();
    };
    let [c3, c2, c1, c0] = coeffs;

    if c3 <= S::DEGENERATE_COEFF_TOL * max_norm {
        return solve_quadratic(c2, c1, c0).into_iter().collect();
    }

    let d2 = c3.mul_f64(3.0);
    let d1 = c2.mul_pow2(2.0);
    let eval = |t: S| c3.mul_add(t, c2).mul_add(t, c1).mul_add(t, c0);
    let eval_abs = |t: S| {
        let a = t.abs();
        c3.abs()
            .mul_add(a, c2.abs())
            .mul_add(a, c1.abs())
            .mul_add(a, c0.abs())
    };
    let deriv = |t: S| d2.mul_add(t, d1).mul_add(t, c1);

    let mut roots = SmallVec::<[S; 3]>::new();
    let mut push_root = |r: S| {
        if r.is_finite()
            && !roots
                .iter()
                .any(|&existing| (existing - r).abs() <= S::ROOT_DEDUP_TOL * r.abs().max(S::ONE))
        {
            roots.push(r);
        }
    };

    // Extrema of p(t) are roots of p'(t) = 3*c3*t^2 + 2*c2*t + c1 = 0.
    let mut extrema = solve_quadratic(d2, d1, c1);
    if let [e0, e1] = extrema.as_mut_slice()
        && *e0 > *e1
    {
        core::mem::swap(e0, e1);
    }

    if let &[e1, e2] = extrema.as_slice() {
        // Since c3 > 0, e1 is the local maximum and e2 is the local minimum.
        let v1 = eval(e1);
        let v2 = eval(e2);
        let tol1 = S::NORMALIZED_ZERO_TOL * eval_abs(e1).max(S::ONE);
        let tol2 = S::NORMALIZED_ZERO_TOL * eval_abs(e2).max(S::ONE);

        if v1 > S::ZERO {
            let bracket = bracket_ray(eval, e1, -S::ONE);
            push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
        } else if v1.abs() <= tol1 {
            push_root(e1);
        }

        if v1 > S::ZERO && v2 < S::ZERO {
            push_root(solve_bracket(eval, deriv, e1, e2));
        }

        if v2 < S::ZERO {
            let bracket = bracket_ray(eval, e2, S::ONE);
            push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
        } else if v2.abs() <= tol2 {
            push_root(e2);
        }
    } else {
        // Strictly monotonic on ℝ: unique real root.
        let inflection = -c2 / d2;
        let v_inf = eval(inflection);
        if v_inf == S::ZERO {
            push_root(inflection);
        } else {
            let dir = if v_inf > S::ZERO { -S::ONE } else { S::ONE };
            let bracket = bracket_ray(eval, inflection, dir);
            push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
        }
    }

    roots
}

/// Solves `c4 * t^4 + c3 * t^3 + c2 * t^2 + c1 * t + c0 = 0` for real roots in `[lo, hi]` using
/// bounded-interval Rolle partitioning (Yuksel 2022), pruning extrema and brackets outside `[lo, hi]`.
pub(in crate::geom) fn solve_quartic_on<S: Scalar>(
    quartic: S,
    cubic: S,
    quad: S,
    linear: S,
    constant: S,
    lo: S,
    hi: S,
) -> SmallVec<[S; 4]> {
    if !lo.is_finite() || !hi.is_finite() || lo > hi {
        return SmallVec::new();
    }
    let mut coeffs = [quartic, cubic, quad, linear, constant];
    let Some(max_norm) = normalize_poly_pow2(&mut coeffs) else {
        return SmallVec::new();
    };
    let [c4, c3, c2, c1, c0] = coeffs;

    if c4 <= S::DEGENERATE_COEFF_TOL * max_norm {
        return solve_cubic_on(c3, c2, c1, c0, lo, hi).into_iter().collect();
    }

    let d3 = c4.mul_pow2(4.0);
    let d2 = c3.mul_f64(3.0);
    let d1 = c2.mul_pow2(2.0);
    let eval = |t: S| {
        c4.mul_add(t, c3)
            .mul_add(t, c2)
            .mul_add(t, c1)
            .mul_add(t, c0)
    };
    let eval_abs = |t: S| {
        let a = t.abs();
        c4.abs()
            .mul_add(a, c3.abs())
            .mul_add(a, c2.abs())
            .mul_add(a, c1.abs())
            .mul_add(a, c0.abs())
    };
    let deriv = |t: S| d3.mul_add(t, d2).mul_add(t, d1).mul_add(t, c1);

    let mut extrema = solve_cubic_on(d3, d2, d1, c1, lo, hi);
    extrema.sort_by(S::total_cmp);

    let mut roots = SmallVec::<[S; 4]>::new();
    solve_bounded_intervals(eval, eval_abs, deriv, lo, hi, &extrema, |r| {
        if r.is_finite()
            && !roots
                .iter()
                .any(|&existing| (existing - r).abs() <= S::ROOT_DEDUP_TOL * r.abs().max(S::ONE))
        {
            roots.push(r);
        }
    });
    roots
}

/// Solves `c4 * t^4 + c3 * t^3 + c2 * t^2 + c1 * t + c0 = 0` for real roots by partitioning `ℝ`
/// into monotonic intervals at the cubic derivative's roots and solving each sign change with
/// bracketed Newton-bisection.
pub(in crate::geom) fn solve_quartic<S: Scalar>(
    quartic: S,
    cubic: S,
    quad: S,
    linear: S,
    constant: S,
) -> SmallVec<[S; 4]> {
    // Scale to `[1, 2)` via exact power-of-2 shift and orient so `c4 >= 0` (p(±∞) = +∞).
    let mut coeffs = [quartic, cubic, quad, linear, constant];
    let Some(max_norm) = normalize_poly_pow2(&mut coeffs) else {
        return SmallVec::new();
    };
    let [c4, c3, c2, c1, c0] = coeffs;

    if c4 <= S::DEGENERATE_COEFF_TOL * max_norm {
        return solve_cubic(c3, c2, c1, c0).into_iter().collect();
    }

    let d3 = c4.mul_pow2(4.0);
    let d2 = c3.mul_f64(3.0);
    let d1 = c2.mul_pow2(2.0);
    let eval = |t: S| {
        c4.mul_add(t, c3)
            .mul_add(t, c2)
            .mul_add(t, c1)
            .mul_add(t, c0)
    };
    let eval_abs = |t: S| {
        let a = t.abs();
        c4.abs()
            .mul_add(a, c3.abs())
            .mul_add(a, c2.abs())
            .mul_add(a, c1.abs())
            .mul_add(a, c0.abs())
    };
    let deriv = |t: S| d3.mul_add(t, d2).mul_add(t, d1).mul_add(t, c1);

    let mut roots = SmallVec::<[S; 4]>::new();
    let mut push_root = |r: S| {
        if r.is_finite()
            && !roots
                .iter()
                .any(|&existing| (existing - r).abs() <= S::ROOT_DEDUP_TOL * r.abs().max(S::ONE))
        {
            roots.push(r);
        }
    };

    let mut extrema = solve_cubic(d3, d2, d1, c1);
    extrema.sort_by(S::total_cmp);

    let mut samples: SmallVec<[BracketSample<S>; 3]> = extrema
        .into_iter()
        .map(|x| BracketSample {
            x,
            val: eval(x),
            crossed: false,
        })
        .collect();

    if let Some(first) = samples.first_mut()
        && first.val < S::ZERO
    {
        first.crossed = true;
        let bracket = bracket_ray(eval, first.x, -S::ONE);
        push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
    }

    solve_adjacent_crossings(&mut samples, eval, deriv, &mut push_root);

    if let Some(last) = samples.last_mut()
        && last.val < S::ZERO
    {
        last.crossed = true;
        let bracket = bracket_ray(eval, last.x, S::ONE);
        push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
    }

    // Only emit an extremum as a tangential (even-multiplicity) root if neither adjacent
    // interval already crossed zero there.
    for sample in &samples {
        let tol = S::NORMALIZED_ZERO_TOL * eval_abs(sample.x).max(S::ONE);
        if !sample.crossed && sample.val.abs() <= tol {
            push_root(sample.x);
        }
    }

    roots
}

/// Precomputed binomial coefficients `C(n, k)` for `0 <= n <= 9`.
const BINOM: [[u32; 10]; 10] = [
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [1, 3, 3, 1, 0, 0, 0, 0, 0, 0],
    [1, 4, 6, 4, 1, 0, 0, 0, 0, 0],
    [1, 5, 10, 10, 5, 1, 0, 0, 0, 0],
    [1, 6, 15, 20, 15, 6, 1, 0, 0, 0],
    [1, 7, 21, 35, 35, 21, 7, 1, 0, 0],
    [1, 8, 28, 56, 70, 56, 28, 8, 1, 0],
    [1, 9, 36, 84, 126, 126, 84, 36, 9, 1],
];

/// Performs one in-place de Casteljau reduction `active[i] = combine(active[i], active[i + 1])`
/// and returns the shortened prefix without the trailing element.
#[inline]
pub(in crate::geom) fn de_casteljau_step<T: Copy>(
    active: &mut [T],
    combine: impl Fn(T, T) -> T,
) -> &mut [T] {
    let mut tail = &mut *active;
    while let [slot, rest @ ..] = tail {
        let &[next, ..] = &*rest else {
            break;
        };
        *slot = combine(*slot, next);
        tail = rest;
    }
    match active {
        [init @ .., _] => init,
        [] => &mut [],
    }
}

/// Evaluates a Bernstein polynomial of degree `coeffs.len() - 1 <= 9` at `t` via de Casteljau,
/// hoisting `1 - t` once across all interpolation levels.
pub(in crate::geom) fn eval_bernstein<S: Scalar>(coeffs: &[S], t: S) -> S {
    let n = coeffs.len();
    debug_assert!(
        n <= 10,
        "eval_bernstein supports degree <= 9, got {}",
        n - 1
    );
    let (&first, &last) = match coeffs {
        [] => return S::ZERO,
        [c] => return *c,
        [first, .., last] => (first, last),
    };
    if t == S::ZERO {
        return first;
    }
    if t == S::ONE {
        return last;
    }
    let one_minus_t = S::ONE - t;
    let mut work: SmallVec<[S; 10]> = SmallVec::from_slice(coeffs);
    let mut active = work.as_mut_slice();
    while active.len() > 1 {
        active = de_casteljau_step(active, |a, b| a.lerp_with_complement(b, t, one_minus_t));
    }
    let [val] = *active else {
        return S::ZERO;
    };
    val
}

/// Evaluates both `p(t)` and `p'(t)` of a Bernstein polynomial (`coeffs.len() in 2..=10`) in a
/// single de Casteljau triangle.
fn eval_bernstein_and_deriv<S: Scalar>(coeffs: &[S], t: S) -> (S, S) {
    let n = coeffs.len();
    debug_assert!(
        (2..=10).contains(&n),
        "eval_bernstein_and_deriv expects degree in 1..=9, got len {n}"
    );
    let Ok(deg_u32) = u32::try_from(n.saturating_sub(1)) else {
        return (S::ZERO, S::ZERO);
    };
    let deg = f64::from(deg_u32);
    match *coeffs {
        [] => return (S::ZERO, S::ZERO),
        [c0] => return (c0, S::ZERO),
        [c0, c1, ..] if t == S::ZERO => return (c0, (c1 - c0).mul_f64(deg)),
        [.., cn_prev, cn] if t == S::ONE => return (cn, (cn - cn_prev).mul_f64(deg)),
        _ => {}
    }
    let one_minus_t = S::ONE - t;
    let mut work: SmallVec<[S; 10]> = SmallVec::from_slice(coeffs);
    let mut active = work.as_mut_slice();
    while active.len() > 2 {
        active = de_casteljau_step(active, |a, b| a.lerp_with_complement(b, t, one_minus_t));
    }
    let [a, b] = *active else {
        return (S::ZERO, S::ZERO);
    };
    (
        a.lerp_with_complement(b, t, one_minus_t),
        (b - a).mul_f64(deg),
    )
}

/// Splits a Bernstein polynomial on `[0, 1]` at `t = 0.5` via exact de Casteljau subdivision.
fn split_bernstein_half<S: Scalar>(coeffs: &[S]) -> (SmallVec<[S; 10]>, SmallVec<[S; 10]>) {
    let mut work: SmallVec<[S; 10]> = SmallVec::from_slice(coeffs);
    let mut left: SmallVec<[S; 10]> = SmallVec::from_elem(S::ZERO, coeffs.len());
    let mut right: SmallVec<[S; 10]> = SmallVec::from_elem(S::ZERO, coeffs.len());
    let mut active = work.as_mut_slice();
    for (l_slot, r_slot) in left.iter_mut().zip(right.iter_mut().rev()) {
        let (first, last) = match *active {
            [only] => (only, only),
            [first, .., last] => (first, last),
            [] => break,
        };
        *l_slot = first;
        *r_slot = last;
        active = de_casteljau_step(active, S::midpoint);
    }
    (left, right)
}

/// Multiplies two Bernstein polynomials of degrees `deg_a` and `deg_b` (`deg_a + deg_b <= 9`)
/// in Bernstein basis (Farouki & Rajan 1988).
pub(in crate::geom) fn bernstein_mul<S: Scalar>(lhs: &[S], rhs: &[S]) -> SmallVec<[S; 10]> {
    if lhs.is_empty() || rhs.is_empty() {
        return SmallVec::new();
    }
    let deg_a = lhs.len() - 1;
    let deg_b = rhs.len() - 1;
    let deg = deg_a + deg_b;
    let (Some(row_a), Some(row_b), Some(row_d)) =
        (BINOM.get(deg_a), BINOM.get(deg_b), BINOM.get(deg))
    else {
        debug_assert!(
            deg < BINOM.len(),
            "bernstein_mul supports combined degree <= {}, got {deg}",
            BINOM.len() - 1
        );
        return SmallVec::new();
    };
    let mut out: SmallVec<[S; 10]> = SmallVec::from_elem(S::ZERO, deg + 1);
    for (i, (&ai, &cm_i)) in lhs.iter().zip(row_a).enumerate() {
        for (slot, (&bj, &cn_j)) in out.iter_mut().skip(i).zip(rhs.iter().zip(row_b)) {
            let prod = ai * bj;
            let w = cm_i * cn_j;
            *slot = if w == 1 {
                *slot + prod
            } else {
                *slot + prod.mul_f64(f64::from(w))
            };
        }
    }
    for (slot, &coeff) in out.iter_mut().zip(row_d) {
        if coeff > 1 {
            *slot = slot.div_small_u32(coeff);
        }
    }
    out
}

/// Degree-elevates a Bernstein polynomial to `target_deg` (`>= coeffs.len() - 1`).
pub(in crate::geom) fn bernstein_elevate<S: Scalar>(
    coeffs: &[S],
    target_deg: u32,
) -> SmallVec<[S; 10]> {
    let (&first, &last) = match coeffs {
        [] => return SmallVec::new(),
        [only] => (only, only),
        [first, .., last] => (first, last),
    };
    let mut cur: SmallVec<[S; 10]> = SmallVec::from_slice(coeffs);
    let Ok(mut cur_deg) = u32::try_from(cur.len() - 1) else {
        return cur;
    };
    while cur_deg < target_deg {
        let denom = cur_deg + 1;
        let scaled: SmallVec<[S; 10]> = cur.iter().map(|&c| c.div_small_u32(denom)).collect();
        cur = core::iter::once(first)
            .chain(
                (1_u32..)
                    .zip(scaled.array_windows::<2>())
                    .map(|(k_u32, &[prev, curr])| {
                        curr.mul_f64(f64::from(denom - k_u32)) + prev.mul_f64(f64::from(k_u32))
                    }),
            )
            .chain(core::iter::once(last))
            .collect();
        cur_deg = denom;
    }
    cur
}

/// Evaluates `a + b` element-wise on two equal-length Bernstein coefficient slices.
pub(in crate::geom) fn bernstein_add<S: Scalar>(a: &[S], b: &[S]) -> SmallVec<[S; 10]> {
    a.iter().zip(b).map(|(&x, &y)| x + y).collect()
}

/// Evaluates `a - b` element-wise on two equal-length Bernstein coefficient slices.
pub(in crate::geom) fn bernstein_sub<S: Scalar>(a: &[S], b: &[S]) -> SmallVec<[S; 10]> {
    a.iter().zip(b).map(|(&x, &y)| x - y).collect()
}

/// Scales every Bernstein coefficient by `s`.
pub(in crate::geom) fn bernstein_scale<S: Scalar>(a: &[S], s: S) -> SmallVec<[S; 10]> {
    a.iter().map(|&x| x * s).collect()
}

/// Counts sign variations in a slice, ignoring exact zeros.
fn sign_variations<S: Scalar>(coeffs: &[S]) -> usize {
    let mut variations = 0;
    let mut prev_sign = 0_i8;
    for &c in coeffs {
        let s = if c > S::ZERO {
            1
        } else if c < S::ZERO {
            -1
        } else {
            0
        };
        if s != 0 {
            if prev_sign != 0 && s != prev_sign {
                variations += 1;
            }
            prev_sign = s;
        }
    }
    variations
}

/// Isolates and refines all real roots in `[0, 1]` of a polynomial given in Bernstein basis
/// (degree `<= 9`) using iterative de Casteljau subdivision, Descartes' variation-diminishing
/// rule, and bracketed Newton-bisection.
///
/// By the Lane-Riesenfeld / Farouki-Rajan variation-diminishing theorem, the sum of sign
/// variations across all active subintervals never exceeds the degree (`<= 9`), giving
/// guaranteed `O(deg * log(1/eps))` termination without recursion or heuristic budgets.
pub(in crate::geom) fn solve_bernstein_on_unit_interval<S: Scalar>(
    coeffs: &[S],
) -> SmallVec<[S; 9]> {
    let mut roots = SmallVec::<[S; 9]>::new();
    if coeffs.len() < 2 {
        return roots;
    }

    let max_abs = coeffs.iter().map(|c| c.abs()).fold(S::ZERO, S::max);
    if max_abs == S::ZERO || !max_abs.is_finite() {
        return roots;
    }

    let norm: SmallVec<[S; 10]> = coeffs.iter().map(|&c| c / max_abs).collect();
    let eval = |t: S| eval_bernstein(&norm, t);
    let eval_and_deriv = |t: S| eval_bernstein_and_deriv(&norm, t);

    let mut push_root = |r: S| {
        if r.is_finite() && r >= -S::TIGHT_TOL && r <= S::ONE + S::TIGHT_TOL {
            let clamped = r.clamp_unit();
            if let Some(existing) = roots
                .iter_mut()
                .find(|&&mut e| (e - clamped).abs() <= S::UNIT_DEDUP_TOL)
            {
                if eval(clamped).abs() < eval(*existing).abs() {
                    *existing = clamped;
                }
            } else {
                roots.push(clamped);
            }
        }
    };

    let is_endpoint_root = |val: S, d: S, at_upper: bool| -> bool {
        let av = val.abs();
        let ad = d.abs();
        if av <= S::BERNSTEIN_EVAL_TOL || av <= S::UNIT_DEDUP_TOL * ad {
            return true;
        }
        // For perturbed multiple/tangent roots right at the domain boundary (`|val| <=
        // NORMALIZED_ZERO_TOL`), require a stationary boundary minimum of `|p(t)|` (`p` moving
        // away from zero into `[0, 1]`, i.e., `val * d >= 0` at `0` and `val * d <= 0` at `1`),
        // rejecting retreating flanks of nearby interior roots.
        let moves_away = if at_upper {
            val * d <= S::ZERO
        } else {
            val * d >= S::ZERO
        };
        av <= S::NORMALIZED_ZERO_TOL && moves_away && ad <= S::TWO * S::NORMALIZED_ZERO_TOL.sqrt()
    };

    if let &[first, .., last] = norm.as_slice() {
        if is_endpoint_root(first, eval_and_deriv(S::ZERO).1, false) {
            push_root(S::ZERO);
        }
        if is_endpoint_root(last, eval_and_deriv(S::ONE).1, true) {
            push_root(S::ONE);
        }
    }

    struct BernsteinSpan<S> {
        lo: S,
        hi: S,
        coeffs: SmallVec<[S; 10]>,
    }
    let mut stack: SmallVec<[BernsteinSpan<S>; 64]> = SmallVec::from_iter([BernsteinSpan {
        lo: S::ZERO,
        hi: S::ONE,
        coeffs: norm.clone(),
    }]);

    const GOLDEN_RATIO_CONJUGATE: f64 = 0.618_033_988_749_894_9;

    let inv_phi = S::from_f64(GOLDEN_RATIO_CONJUGATE);

    while let Some(BernsteinSpan { lo, hi, coeffs: b }) = stack.pop() {
        let &[b0, .., bn] = b.as_slice() else {
            continue;
        };
        let variations = sign_variations(&b);
        let min_abs = b.iter().map(|c| c.abs()).fold(S::INFINITY, S::min);
        let max_sub = b.iter().map(|c| c.abs()).fold(S::ZERO, S::max);

        if variations == 0 {
            if min_abs > S::NORMALIZED_ZERO_TOL {
                continue;
            }
            // Check derivative sign variations first: if p is monotonic on [lo, hi] (even on a
            // flat tail like (1 - t)^9 near 1.0), only the endpoint can be a root; if p has a
            // unique extremum (e.g. (t - r)^4), bisect p'(t) = 0 directly without subdividing.
            let db: SmallVec<[S; 9]> = b.array_windows::<2>().map(|&[a, c]| c - a).collect();
            let d_vars = sign_variations(&db);
            if d_vars == 0 {
                continue;
            }
            if d_vars == 1
                && let &[d0, .., dn] = db.as_slice()
                && d0 * dn < S::ZERO
            {
                // Bisect the local subdivided Bernstein derivative `db` directly on `s ∈ [0, 1]`:
                // `d0 * dn < 0` guarantees opposite signs at `s = 0` and `s = 1` without global
                // polynomial cancellation, and `d_vars == 1` guarantees a unique interior extremum.
                let (mut s_lo, mut s_hi) = (S::ZERO, S::ONE);
                let mut da = d0;
                for _ in 0..S::MANTISSA_BITS {
                    let s_mid = s_lo.midpoint(s_hi);
                    if s_mid <= s_lo || s_mid >= s_hi {
                        break;
                    }
                    let dm = eval_bernstein(&db, s_mid);
                    if dm == S::ZERO {
                        s_lo = s_mid;
                        s_hi = s_mid;
                        break;
                    }
                    if (da > S::ZERO && dm < S::ZERO) || (da < S::ZERO && dm > S::ZERO) {
                        s_hi = s_mid;
                    } else {
                        s_lo = s_mid;
                        da = dm;
                    }
                }
                let ext = lo.lerp(hi, s_lo.midpoint(s_hi));
                if eval(ext).abs() <= S::NORMALIZED_ZERO_TOL {
                    push_root(ext);
                }
                continue;
            }
            if max_sub <= S::NORMALIZED_ZERO_TOL {
                // Flat zero band with noisy derivative (`d_vars > 1`, e.g. `(t - r)^4`):
                // locate the minimum of `|eval(t)|` on `[lo, hi]` via golden-section search
                // rather than silently discarding an even-multiplicity root.
                let (mut a, mut c) = (lo, hi);
                let mut x1 = c - inv_phi * (c - a);
                let mut x2 = a + inv_phi * (c - a);
                let mut f1 = eval(x1).abs();
                let mut f2 = eval(x2).abs();
                for _ in 0..S::MANTISSA_BITS {
                    if f1 < f2 {
                        c = x2;
                        x2 = x1;
                        f2 = f1;
                        x1 = c - inv_phi * (c - a);
                        f1 = eval(x1).abs();
                    } else {
                        a = x1;
                        x1 = x2;
                        f1 = f2;
                        x2 = a + inv_phi * (c - a);
                        f2 = eval(x2).abs();
                    }
                }
                let best_t = a.midpoint(c);
                if eval(best_t).abs() <= S::NORMALIZED_ZERO_TOL {
                    push_root(best_t);
                }
                continue;
            }
            if hi - lo <= S::UNIT_DEDUP_TOL {
                let mid = lo.midpoint(hi);
                if eval(mid).abs() <= S::NORMALIZED_ZERO_TOL {
                    push_root(mid);
                }
                continue;
            }
        } else if variations == 1 && b0 * bn < S::ZERO {
            // Only short-circuit to a single `solve_bracket` call when the opposite endpoint
            // signs exceed de Casteljau evaluation roundoff (`BERNSTEIN_EVAL_TOL`); otherwise a
            // near-zero endpoint root (e.g. a quadruple root at `lo` or `hi`) can flip sign by
            // `O(ε)` roundoff and create a spurious `variations == 1` bracket masking a second
            // root on the same span.
            let v_lo = eval(lo);
            let v_hi = eval(hi);
            let certified_crossing = (v_lo > S::BERNSTEIN_EVAL_TOL
                && v_hi < -S::BERNSTEIN_EVAL_TOL)
                || (v_lo < -S::BERNSTEIN_EVAL_TOL && v_hi > S::BERNSTEIN_EVAL_TOL);
            if certified_crossing {
                push_root(solve_bracket_with_deriv(eval_and_deriv, lo, hi, v_lo, v_hi));
                continue;
            }
            if hi - lo <= S::UNIT_DEDUP_TOL {
                if (v_lo > S::ZERO && v_hi < S::ZERO) || (v_lo < S::ZERO && v_hi > S::ZERO) {
                    push_root(solve_bracket_with_deriv(eval_and_deriv, lo, hi, v_lo, v_hi));
                } else {
                    let mid = lo.midpoint(hi);
                    let mut best_t = mid;
                    let mut best_val = eval(mid).abs();
                    for (cand, v) in [(lo, v_lo.abs()), (hi, v_hi.abs())] {
                        if v < best_val {
                            best_val = v;
                            best_t = cand;
                        }
                    }
                    if best_val <= S::NORMALIZED_ZERO_TOL {
                        push_root(best_t);
                    }
                }
                continue;
            }
        } else if hi - lo <= S::UNIT_DEDUP_TOL {
            let mid = lo.midpoint(hi);
            let mut best_t = mid;
            let mut best_val = eval(mid).abs();
            for cand in [lo, hi] {
                let v = eval(cand).abs();
                if v < best_val {
                    best_val = v;
                    best_t = cand;
                }
            }
            if best_val <= S::NORMALIZED_ZERO_TOL {
                push_root(best_t);
            }
            continue;
        }

        let mid = lo.midpoint(hi);
        let (left, right) = split_bernstein_half(&b);
        // Check if `mid` itself is a root:
        // - Crossing (`left_near * right_near < 0`): accept only when `mid` is within
        //   `UNIT_DEDUP_TOL` of the crossing (`|v_mid| <= UNIT_DEDUP_TOL * |f'(mid)|`) or within
        //   evaluation roundoff (`|v_mid| <= BERNSTEIN_EVAL_TOL` for odd-multiplicity inflections).
        // - Extremum (`(left_near - b_mid) * (right_near - b_mid) > 0`): accept when stationary
        //   (`|f'(mid)| <= 2 * sqrt(NORMALIZED_ZERO_TOL)` for even-multiplicity roots).
        // Keeping crossing and extremum gates separate prevents monotone flanks `O(1e-5)` away from
        // a double root (where `|f'|` is small and `|v| <= NORMALIZED_ZERO_TOL`) from being pushed
        // as spurious crossing duplicates.
        if let Some(&b_mid) = left.last()
            && b_mid.abs() <= S::NORMALIZED_ZERO_TOL
        {
            let (v_mid, d_mid_raw) = eval_and_deriv(mid);
            if v_mid.abs() <= S::NORMALIZED_ZERO_TOL {
                let d_mid = d_mid_raw.abs();
                // `norm` has unit scale `1.0`, so subdivided Bernstein coefficients retain
                // `O(BERNSTEIN_EVAL_TOL)` absolute roundoff even when `max_sub << 1`; filter
                // out coefficients within `BERNSTEIN_EVAL_TOL` of `b_mid` so `1e-18` noise
                // adjacent to a flat multiple root cannot spoof a monotone slope.
                let rel_tol = S::BERNSTEIN_EVAL_TOL;
                if let Some(&left_near) = left
                    .iter()
                    .rev()
                    .skip(1)
                    .find(|&&c| (c - b_mid).abs() > rel_tol)
                    && let Some(&right_near) =
                        right.iter().skip(1).find(|&&c| (c - b_mid).abs() > rel_tol)
                {
                    let crosses = left_near * right_near < S::ZERO;
                    let extremum = (left_near - b_mid) * (right_near - b_mid) > S::ZERO;
                    let at_crossing = crosses
                        && (v_mid.abs() <= S::UNIT_DEDUP_TOL * d_mid
                            || v_mid.abs() <= S::BERNSTEIN_EVAL_TOL);
                    let at_extremum = extremum && d_mid <= S::TWO * S::NORMALIZED_ZERO_TOL.sqrt();
                    if at_crossing || at_extremum {
                        push_root(mid);
                    }
                }
            }
        }
        stack.push(BernsteinSpan {
            lo: mid,
            hi,
            coeffs: right,
        });
        stack.push(BernsteinSpan {
            lo,
            hi: mid,
            coeffs: left,
        });
    }

    roots.sort_by(S::total_cmp);

    // Final sorted deduplication pass: in-place replacement in `push_root` can shift two
    // distinct slots to within `UNIT_DEDUP_TOL` of each other; merge adjacent duplicates
    // keeping whichever has the smaller residual.
    let mut deduped: SmallVec<[S; 9]> = SmallVec::with_capacity(roots.len());
    for r in roots {
        if let Some(prev) = deduped.last_mut()
            && r - *prev <= S::UNIT_DEDUP_TOL
        {
            if eval(r).abs() < eval(*prev).abs() {
                *prev = r;
            }
        } else {
            deduped.push(r);
        }
    }
    roots = deduped;

    // Fundamental theorem of algebra: a degree-`deg` polynomial has at most `deg` real roots.
    // Only coalesce when roundoff duplicates inside a flat multiple-root band push the count
    // above `deg`, so closely-spaced distinct simple roots are never merged prematurely.
    let deg = norm.len() - 1;
    while roots.len() > deg {
        let Some((best_pair, &[a, b])) =
            roots
                .array_windows::<2>()
                .enumerate()
                .min_by(|&(_, &[a1, b1]), &(_, &[a2, b2])| {
                    eval(a1.midpoint(b1))
                        .abs()
                        .total_cmp(&eval(a2.midpoint(b2)).abs())
                })
        else {
            break;
        };
        let drop_idx = if eval(b).abs() < eval(a).abs() {
            best_pair
        } else {
            best_pair + 1
        };
        roots.remove(drop_idx);
    }

    roots
}

/// Finds interior non-crossing local extrema `u ∈ [0, 1]` of a Bernstein polynomial `coeffs`
/// where `|p(u)| <= abs_zero_tol` and `p(u)` turns back without crossing zero (`p(u)` and
/// `p''(u)` do not have strictly opposite signs).
///
/// Used by ~106-bit [`DoubleDouble`](crate::geom::primitives::DoubleDouble) implicit solvers
/// (`Arc × Bézier`, `Bézier × Bézier`) where `f64` input quantization (`O(ε_f64 · coord_scale /
/// extent)`) can shift a grazing contact off zero by orders of magnitude more than
/// `DoubleDouble::NORMALIZED_ZERO_TOL`.
pub(in crate::geom) fn solve_bernstein_non_crossing_extrema<S: Scalar>(
    coeffs: &[S],
    abs_zero_tol: S,
) -> SmallVec<[S; 8]> {
    let n = coeffs.len();
    debug_assert!(
        (3..=10).contains(&n),
        "solve_bernstein_non_crossing_extrema expects degree in 2..=9, got len {n}"
    );
    let mut extrema = SmallVec::<[S; 8]>::new();

    // Quick full-interval convex-hull & sign-variation checks before subdividing.
    let (mut min_c, mut max_c) = (S::INFINITY, -S::INFINITY);
    for &c in coeffs {
        if !c.is_finite() {
            return extrema;
        }
        min_c = min_c.min(c);
        max_c = max_c.max(c);
    }
    if min_c > abs_zero_tol || max_c < -abs_zero_tol {
        return extrema;
    }
    let min_abs = coeffs.iter().map(|c| c.abs()).fold(S::INFINITY, S::min);
    if min_abs > abs_zero_tol && sign_variations(coeffs) <= 1 {
        return extrema;
    }

    // Derivative coefficients `db[i] = b_{i+1} - b_i` (up to positive factor `deg`) and
    // second-derivative coefficients `ddb[i] = db[i+1] - db[i]` (up to `deg * (deg - 1)`).
    let db_all: SmallVec<[S; 9]> = coeffs.array_windows::<2>().map(|&[a, b]| b - a).collect();
    if sign_variations(&db_all) == 0 {
        return extrema;
    }
    let db_max = db_all.iter().map(|c| c.abs()).fold(S::ZERO, S::max);
    if db_max == S::ZERO || !db_max.is_finite() {
        return extrema;
    }
    let db_norm: SmallVec<[S; 9]> = db_all.iter().map(|&c| c / db_max).collect();
    let eval_db_and_deriv = |t: S| eval_bernstein_and_deriv(&db_norm, t);

    let ddb: SmallVec<[S; 8]> = db_all.array_windows::<2>().map(|&[a, b]| b - a).collect();

    let mut push_extremum = |u: S| {
        if !u.is_finite() {
            return;
        }
        let u = u.clamp_unit();
        let val = eval_bernstein(coeffs, u);
        if val.abs() <= abs_zero_tol {
            let d2 = eval_bernstein(&ddb, u);
            // Exclude secant bulges between two real crossings (`val` and `d2` strictly opposite
            // in sign); keep 2nd-order (`val·d2 > 0`) and higher even-order (`d2 == 0`) contacts.
            if ((val >= S::ZERO && d2 >= S::ZERO) || (val <= S::ZERO && d2 <= S::ZERO))
                && !extrema.iter().any(|&e| (e - u).abs() <= S::UNIT_DEDUP_TOL)
            {
                extrema.push(u);
            }
        }
    };

    struct ExtremaSpan<S> {
        lo: S,
        hi: S,
        b: SmallVec<[S; 10]>,
    }
    let mut stack: SmallVec<[ExtremaSpan<S>; 64]> = SmallVec::from_iter([ExtremaSpan {
        lo: S::ZERO,
        hi: S::ONE,
        b: SmallVec::from_slice(coeffs),
    }]);

    while let Some(ExtremaSpan { lo, hi, b }) = stack.pop() {
        // 1. Exact Bernstein convex-hull prune: if all coefficients lie strictly above
        //    `+abs_zero_tol` or strictly below `-abs_zero_tol`, `|p(u)| > abs_zero_tol`
        //    everywhere on `[lo, hi]`.
        let (mut sub_min, mut sub_max) = (S::INFINITY, -S::INFINITY);
        for &c in &b {
            sub_min = sub_min.min(c);
            sub_max = sub_max.max(c);
        }
        if sub_min > abs_zero_tol || sub_max < -abs_zero_tol {
            continue;
        }

        // 2. Monotonicity prune: a non-crossing extremum requires `p'` to change sign.
        let db_sub: SmallVec<[S; 9]> = b.array_windows::<2>().map(|&[a, c]| c - a).collect();
        let d_vars = sign_variations(&db_sub);
        if d_vars == 0 {
            continue;
        }

        // 3. Unique derivative sign change: reject strict local maxima above zero (`db: + -> -`
        //    with `max(b0, bn) > eval_tol`) and strict local minima below zero (`db: - -> +` with
        //    `min(b0, bn) < -eval_tol`) immediately; otherwise bracket-solve `db_norm = 0`.
        if d_vars == 1
            && let (&[d0, .., dn], &[b0, .., bn]) = (db_sub.as_slice(), b.as_slice())
            && d0 * dn < S::ZERO
        {
            if (d0 > S::ZERO && (b0 > S::BERNSTEIN_EVAL_TOL || bn > S::BERNSTEIN_EVAL_TOL))
                || (d0 < S::ZERO && (b0 < -S::BERNSTEIN_EVAL_TOL || bn < -S::BERNSTEIN_EVAL_TOL))
            {
                continue;
            }
            let dv_lo = eval_bernstein(&db_norm, lo);
            let dv_hi = eval_bernstein(&db_norm, hi);
            if (dv_lo > S::ZERO && dv_hi < S::ZERO) || (dv_lo < S::ZERO && dv_hi > S::ZERO) {
                push_extremum(solve_bracket_with_deriv(
                    eval_db_and_deriv,
                    lo,
                    hi,
                    dv_lo,
                    dv_hi,
                ));
                continue;
            }
        }

        if hi - lo <= S::UNIT_DEDUP_TOL {
            push_extremum(lo.midpoint(hi));
            continue;
        }

        let mid = lo.midpoint(hi);
        let (left, right) = split_bernstein_half(&b);
        // Catch an exact extremum landing right on a dyadic split boundary `mid` (where both
        // halves become monotone and would be pruned by `d_vars == 0`).
        if let (&[.., l_prev, b_mid], &[_, r_next, ..]) = (left.as_slice(), right.as_slice())
            && b_mid.abs() <= abs_zero_tol
            && (b_mid - l_prev) * (r_next - b_mid) <= S::ZERO
        {
            push_extremum(mid);
        }
        stack.push(ExtremaSpan {
            lo: mid,
            hi,
            b: right,
        });
        stack.push(ExtremaSpan {
            lo,
            hi: mid,
            b: left,
        });
    }

    extrema
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::{
        bernstein_mul, eval_bernstein, solve_bernstein_on_unit_interval, solve_cubic,
        solve_cubic_on, solve_quadratic, solve_quartic, solve_quartic_on,
    };
    use crate::geom::test_generators::coord;

    fn nonzero_scale(tc: &TestCase, min_abs: f64, max_abs: f64) -> f64 {
        let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
        sign * tc.draw(coord(min_abs, max_abs))
    }

    fn log_coeff(tc: &TestCase) -> f64 {
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
            0 => tc.draw(coord(-100.0, 100.0)),
            1 => {
                let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                sign * 10.0_f64.powf(tc.draw(coord(-10.0, 3.0)))
            }
            _ => 0.0,
        }
    }

    fn nonzero_poly<const N: usize>(tc: &TestCase) -> ([f64; N], f64) {
        let mut coeffs = [0.0; N];
        let mut max_c = 0.0_f64;
        for c in &mut coeffs {
            *c = log_coeff(tc);
            max_c = max_c.max(c.abs());
        }
        if max_c < 1e-10 {
            let idx = tc.draw(gs::integers::<usize>().min_value(0).max_value(N - 1));
            let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
            let val = sign * 10.0_f64.powf(tc.draw(coord(-9.0, 3.0)));
            *coeffs.get_mut(idx).expect("idx drawn in 0..N") = val;
            max_c = val.abs();
        }
        (coeffs, max_c)
    }

    /// Draws a unit-interval root mixing continuous values with dyadic split landmarks
    /// `(k / 2^n) + {-1, 0, +1} · ε` so de Casteljau midpoint boundaries are continuously hammered.
    fn draw_unit_root(tc: &TestCase, lo: f64, hi: f64) -> f64 {
        if tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) == 0 {
            let depth = tc.draw(gs::integers::<u32>().min_value(1).max_value(6));
            let denom = 1_u32 << depth;
            let k = tc.draw(gs::integers::<u32>().min_value(1).max_value(denom - 1));
            let ulp_off = tc.draw(gs::integers::<i8>().min_value(-1).max_value(1));
            let cand = f64::from(k) / f64::from(denom) + f64::from(ulp_off) * f64::EPSILON;
            if (lo..=hi).contains(&cand) {
                tc.event("roots/dyadic_landmark");
                return cand;
            }
        }
        tc.draw(coord(lo, hi))
    }

    /// Draws a non-zero quadratic scale mixing normal range with extreme power-of-two exponents
    /// (`2^[-850..-300]` and `2^[300..850]`) where `scale_pow2_for_quadratic` activates.
    fn quadratic_scale(tc: &TestCase) -> f64 {
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
            0 => {
                tc.event("quadratic/extreme_exponent");
                let exp = if tc.draw(gs::booleans()) {
                    tc.draw(gs::integers::<i32>().min_value(300).max_value(850))
                } else {
                    tc.draw(gs::integers::<i32>().min_value(-850).max_value(-300))
                };
                let sign = if tc.draw(gs::booleans()) { 1.0 } else { -1.0 };
                sign * 2.0_f64.powi(exp)
            }
            _ => nonzero_scale(tc, 0.1, 100.0),
        }
    }

    #[hegel::test]
    fn solve_quadratic_recovers_planted_roots_and_is_sound(tc: TestCase) {
        let scale = quadratic_scale(&tc);
        let r1 = tc.draw(coord(-5.0, 5.0));
        let r2 = match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
            0 => {
                tc.event("quadratic/distinct");
                tc.draw(coord(-5.0, 5.0))
            }
            1 => {
                tc.event("quadratic/double");
                r1
            }
            _ => {
                tc.event("quadratic/clustered");
                r1 + 10.0_f64.powf(tc.draw(coord(-8.0, -3.0)))
            }
        };

        let a = scale;
        let b = -scale * (r1 + r2);
        let c = scale * r1 * r2;
        // Require the planted coefficients to remain normal so `c = scale * r1 * r2` does not
        // lose mantissa bits to subnormal quantization before `solve_quadratic` is called
        // (which can perturb a planted double root's discriminant negative beyond `TIGHT_TOL`).
        tc.assume(b.is_finite() && c.is_finite() && (c == 0.0 || c.abs() >= f64::MIN_POSITIVE));
        let roots = solve_quadratic(a, b, c);

        // Double / clustered roots have O(sqrt(eps)) sensitivity in f64.
        let tol = if (r1 - r2).abs() < 1e-4 { 1e-5 } else { 1e-9 };
        for expected in [r1, r2] {
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= tol),
                "missed planted quadratic root {expected} in {roots:?} for ({a}, {b}, {c})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness & sign-change completeness on [0, 1]
        let ([qa, qb, qc], max_c) = nonzero_poly::<3>(&tc);
        if qa.abs() <= 1e-12 * max_c {
            tc.event("quadratic/degenerate_leading");
        }

        let eval = |t: f64| (qa * t + qb) * t + qc;
        let qroots = solve_quadratic(qa, qb, qc);
        assert!(qroots.len() <= 2, "quadratic returned >2 roots: {qroots:?}");
        tc.event_value(
            "quadratic/arb_root_count",
            f64::from(u32::try_from(qroots.len()).expect("quadratic root count fits in u32")),
        );
        for &r in &qroots {
            let res = eval(r).abs();
            let bound = 1e-8 * max_c * (1.0 + r * r);
            assert!(res <= bound, "quadratic residual {res} > {bound} at r={r}");
        }
        let p0 = eval(0.0);
        let p1 = eval(1.0);
        if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
            tc.event("quadratic/sign_change_in_unit_interval");
            assert!(
                qroots.iter().any(|&r| (-1e-9..=1.0 + 1e-9).contains(&r)),
                "missed sign-change root in [0, 1]: p0={p0}, p1={p1}, roots={qroots:?}"
            );
        }
    }

    #[hegel::test]
    fn solve_cubic_recovers_planted_roots_and_is_sound(tc: TestCase) {
        let scale = nonzero_scale(&tc, 0.1, 50.0);
        let r1 = tc.draw(coord(-5.0, 5.0));
        let (r2, r3) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
            0 => {
                tc.event("cubic/distinct");
                (tc.draw(coord(-5.0, 5.0)), tc.draw(coord(-5.0, 5.0)))
            }
            1 => {
                tc.event("cubic/double");
                (r1, tc.draw(coord(-5.0, 5.0)))
            }
            2 => {
                tc.event("cubic/triple");
                (r1, r1)
            }
            _ => {
                tc.event("cubic/clustered");
                let d1 = 10.0_f64.powf(tc.draw(coord(-7.0, -3.0)));
                let d2 = 10.0_f64.powf(tc.draw(coord(-7.0, -3.0)));
                (r1 + d1, r1 + d1 + d2)
            }
        };

        let a = scale;
        let b = -scale * (r1 + r2 + r3);
        let c = scale * (r1 * r2 + r2 * r3 + r3 * r1);
        let d = -scale * r1 * r2 * r3;
        let roots = solve_cubic(a, b, c, d);

        // Wilkinson first-order root conditioning: `|Δr| <= O(ε) · max_c · (1 + |r|³) / |p'(r)|`
        // for simple roots (tight `1e-11` when well-conditioned), capped at `1e-3` for multiple roots.
        let bounded = solve_cubic_on(a, b, c, d, -5.5, 5.5);
        let max_planted_c = a.abs().max(b.abs()).max(c.abs()).max(d.abs());
        let planted = [r1, r2, r3];
        for (idx, &expected) in planted.iter().enumerate() {
            let deriv_mag = planted
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != idx)
                .fold(scale.abs(), |acc, (_, &other)| {
                    acc * (expected - other).abs()
                });
            let poly_mag = max_planted_c * (1.0 + expected.abs().powi(3));
            let tol = if deriv_mag > 0.0 {
                (256.0 * f64::EPSILON * poly_mag / deriv_mag).clamp(1e-11, 1e-3)
            } else {
                1e-3
            };
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= tol),
                "missed planted cubic root {expected} (deriv={deriv_mag:e}, tol={tol:e}) in {roots:?} for ({a}, {b}, {c}, {d})"
            );
            assert!(
                bounded.iter().any(|&r| (r - expected).abs() <= tol),
                "missed planted bounded cubic root {expected} (tol={tol:e}) in {bounded:?} for ({a}, {b}, {c}, {d})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness, bounded consistency, and
        // multi-point interior sign-change completeness on [0, 1].
        let ([ca, cb, cc, cd], max_c) = nonzero_poly::<4>(&tc);
        if ca.abs() <= 1e-12 * max_c {
            tc.event("cubic/degenerate_leading");
        }

        let eval = |t: f64| ((ca * t + cb) * t + cc) * t + cd;
        let croots = solve_cubic(ca, cb, cc, cd);
        let broots = solve_cubic_on(ca, cb, cc, cd, -1e-6, 1.0 + 1e-6);
        assert!(solve_cubic_on(ca, cb, cc, cd, 1.0, 0.0).is_empty());
        // Inflection-point crossing `(t - 0.5)^3 - δ` (zero derivative right at initial midpoint
        // `0.5`, exercising `solve_bracket`'s `dv == 0` bisection fallback) and exact upper-bound
        // root `hi = 1.0` (`v_hi == 0` fast return).
        let infl_delta = 10.0_f64.powf(tc.draw(coord(-13.0, -6.0)));
        let dr = infl_delta.cbrt();
        let infl_r = 0.5 + dr;
        // (t - 0.5)^3 - delta = t^3 - 1.5*t^2 + 0.75*t - (0.125 + delta)
        // First-order Wilkinson root conditioning: `|Δr| <= O(ε) / (3 * dr²)`.
        let infl_tol = (32.0 * f64::EPSILON / (3.0 * dr * dr)).max(1e-11);
        let infl_roots = solve_cubic_on(1.0, -1.5, 0.75, -(0.125 + infl_delta), 0.0, 1.0);
        assert!(
            infl_roots.iter().any(|&r| (r - infl_r).abs() <= infl_tol),
            "missed inflection-crossing cubic root {infl_r} (tol={infl_tol:e}) for delta={infl_delta:e}: {infl_roots:?}"
        );
        // Exact root at upper bracket endpoint `hi = 1.0`: `t^3 - 1 = 0` on `[0.0, 1.0]`.
        let hi_root = solve_cubic_on(1.0, 0.0, 0.0, -1.0, 0.0, 1.0);
        assert!(
            hi_root.iter().any(|&r| (r - 1.0).abs() <= 1e-12),
            "missed exact hi=1.0 cubic root: {hi_root:?}"
        );
        assert!(croots.len() <= 3, "cubic returned >3 roots: {croots:?}");
        assert!(
            broots.len() <= 3,
            "bounded cubic returned >3 roots: {broots:?}"
        );
        tc.event_value(
            "cubic/arb_root_count",
            f64::from(u32::try_from(croots.len()).expect("cubic root count fits in u32")),
        );
        for &r in &broots {
            assert!(
                (-1e-6..=1.0 + 1e-6).contains(&r),
                "bounded cubic root {r} out of [-1e-6, 1+1e-6]"
            );
            let res = eval(r).abs();
            let bound = 1e-7 * max_c * (1.0 + r.abs().powi(3));
            assert!(
                res <= bound,
                "bounded cubic residual {res} > {bound} at r={r}"
            );
        }
        for &r in &croots {
            let res = eval(r).abs();
            let ar = r.abs();
            let horner_scale =
                (((ca.abs() * ar + cb.abs()) * ar + cc.abs()) * ar + cd.abs()).max(max_c);
            let bound = 1e-7 * horner_scale + 18.0 * f64::EPSILON * max_c * ar.powi(3);
            assert!(res <= bound, "cubic residual {res} > {bound} at r={r}");
            // Any root with Horner-level residual must be captured right on a bracket boundary.
            if ar <= 1e50 && res <= 4.0 * f64::EPSILON * horner_scale {
                let at_lo = solve_cubic_on(ca, cb, cc, cd, r, r + 1.0);
                let at_hi = solve_cubic_on(ca, cb, cc, cd, r - 1.0, r);
                assert!(
                    at_lo
                        .iter()
                        .any(|&br| (br - r).abs() <= 1e-6 * r.abs().max(1.0))
                        && at_hi
                            .iter()
                            .any(|&br| (br - r).abs() <= 1e-6 * r.abs().max(1.0)),
                    "solve_cubic_on missed boundary root {r}: at_lo={at_lo:?}, at_hi={at_hi:?}"
                );
            }
            // Every well-interior root of `solve_cubic` must also appear in `solve_cubic_on`.
            if (1e-3..=1.0 - 1e-3).contains(&r) {
                let deriv = (3.0 * ca * r + 2.0 * cb) * r + cc;
                if deriv.abs() > 1e-6 * max_c {
                    assert!(
                        broots.iter().any(|&br| (br - r).abs() <= 1e-6),
                        "solve_cubic_on missed interior simple root {r} from solve_cubic: broots={broots:?}"
                    );
                }
            }
        }
        let grid = [0.0, 0.25, 0.5, 0.75, 1.0];
        for &[g0, g1] in grid.array_windows::<2>() {
            let p0 = eval(g0);
            let p1 = eval(g1);
            if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
                tc.event("cubic/sign_change_in_unit_interval");
                assert!(
                    croots.iter().any(|&r| (g0 - 1e-7..=g1 + 1e-7).contains(&r)),
                    "missed sign-change root in [{g0}, {g1}]: p0={p0}, p1={p1}, roots={croots:?}"
                );
                assert!(
                    broots.iter().any(|&r| (g0 - 1e-6..=g1 + 1e-6).contains(&r)),
                    "missed bounded sign-change root in [{g0}, {g1}]: p0={p0}, p1={p1}, broots={broots:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn solve_quartic_recovers_planted_roots_and_is_sound(tc: TestCase) {
        let scale = nonzero_scale(&tc, 0.1, 50.0);
        let r1 = tc.draw(coord(-4.0, 4.0));
        let (r2, r3, r4) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
            0 => {
                tc.event("quartic/distinct");
                (
                    tc.draw(coord(-4.0, 4.0)),
                    tc.draw(coord(-4.0, 4.0)),
                    tc.draw(coord(-4.0, 4.0)),
                )
            }
            1 => {
                tc.event("quartic/double");
                (r1, tc.draw(coord(-4.0, 4.0)), tc.draw(coord(-4.0, 4.0)))
            }
            2 => {
                tc.event("quartic/triple");
                (r1, r1, tc.draw(coord(-4.0, 4.0)))
            }
            3 => {
                tc.event("quartic/quadruple");
                (r1, r1, r1)
            }
            _ => {
                tc.event("quartic/clustered");
                let d1 = 10.0_f64.powf(tc.draw(coord(-6.0, -3.0)));
                let d2 = 10.0_f64.powf(tc.draw(coord(-6.0, -3.0)));
                let d3 = 10.0_f64.powf(tc.draw(coord(-6.0, -3.0)));
                (r1 + d1, r1 + d1 + d2, r1 + d1 + d2 + d3)
            }
        };

        let a = scale;
        let b = -scale * (r1 + r2 + r3 + r4);
        let c = scale * (r1 * r2 + r1 * r3 + r1 * r4 + r2 * r3 + r2 * r4 + r3 * r4);
        let d = -scale * (r1 * r2 * r3 + r1 * r2 * r4 + r1 * r3 * r4 + r2 * r3 * r4);
        let e = scale * r1 * r2 * r3 * r4;
        let roots = solve_quartic(a, b, c, d, e);

        // Wilkinson first-order root conditioning: `|Δr| <= O(ε) · max_c · (1 + |r|⁴) / |p'(r)|`
        // for simple roots (tight `1e-10` when well-conditioned), capped at `5e-3` for quadruple roots.
        let bounded = solve_quartic_on(a, b, c, d, e, -4.5, 4.5);
        let max_planted_c = a.abs().max(b.abs()).max(c.abs()).max(d.abs()).max(e.abs());
        let planted = [r1, r2, r3, r4];
        for (idx, &expected) in planted.iter().enumerate() {
            let deriv_mag = planted
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != idx)
                .fold(scale.abs(), |acc, (_, &other)| {
                    acc * (expected - other).abs()
                });
            let poly_mag = max_planted_c * (1.0 + expected.abs().powi(4));
            let tol = if deriv_mag > 0.0 {
                (256.0 * f64::EPSILON * poly_mag / deriv_mag).clamp(1e-10, 5e-3)
            } else {
                5e-3
            };
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= tol),
                "missed planted quartic root {expected} (deriv={deriv_mag:e}, tol={tol:e}) in {roots:?} for ({a}, {b}, {c}, {d}, {e})"
            );
            assert!(
                bounded.iter().any(|&r| (r - expected).abs() <= tol),
                "missed planted bounded quartic root {expected} (tol={tol:e}) in {bounded:?} for ({a}, {b}, {c}, {d}, {e})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness, bounded consistency, and
        // multi-point interior sign-change completeness on [0, 1].
        let ([qa, qb, qc, qd, qe], max_c) = nonzero_poly::<5>(&tc);
        if qa.abs() <= 1e-12 * max_c {
            tc.event("quartic/degenerate_leading");
        }

        let eval = |t: f64| (((qa * t + qb) * t + qc) * t + qd) * t + qe;
        let qroots = solve_quartic(qa, qb, qc, qd, qe);
        let broots = solve_quartic_on(qa, qb, qc, qd, qe, -1e-6, 1.0 + 1e-6);
        assert!(solve_quartic_on(qa, qb, qc, qd, qe, 1.0, 0.0).is_empty());
        assert!(solve_quartic_on(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0).is_empty());
        assert!(qroots.len() <= 4, "quartic returned >4 roots: {qroots:?}");
        assert!(
            broots.len() <= 4,
            "bounded quartic returned >4 roots: {broots:?}"
        );
        tc.event_value(
            "quartic/arb_root_count",
            f64::from(u32::try_from(qroots.len()).expect("quartic root count fits in u32")),
        );
        for &r in &broots {
            assert!(
                (-1e-6..=1.0 + 1e-6).contains(&r),
                "bounded quartic root {r} out of [-1e-6, 1+1e-6]"
            );
            let res = eval(r).abs();
            let bound = 1e-6 * max_c * (1.0 + r.abs().powi(4));
            assert!(
                res <= bound,
                "bounded quartic residual {res} > {bound} at r={r}"
            );
        }
        for &r in &qroots {
            let res = eval(r).abs();
            let ar = r.abs();
            let horner_scale =
                ((((qa.abs() * ar + qb.abs()) * ar + qc.abs()) * ar + qd.abs()) * ar + qe.abs())
                    .max(max_c);
            let bound = 1e-6 * horner_scale + 18.0 * f64::EPSILON * max_c * ar.powi(4);
            assert!(res <= bound, "quartic residual {res} > {bound} at r={r}");
            if ar <= 1e50 && res <= 4.0 * f64::EPSILON * horner_scale {
                let at_lo = solve_quartic_on(qa, qb, qc, qd, qe, r, r + 1.0);
                let at_hi = solve_quartic_on(qa, qb, qc, qd, qe, r - 1.0, r);
                assert!(
                    at_lo
                        .iter()
                        .any(|&br| (br - r).abs() <= 1e-5 * r.abs().max(1.0))
                        && at_hi
                            .iter()
                            .any(|&br| (br - r).abs() <= 1e-5 * r.abs().max(1.0)),
                    "solve_quartic_on missed boundary root {r}: at_lo={at_lo:?}, at_hi={at_hi:?}"
                );
            }
            if (1e-3..=1.0 - 1e-3).contains(&r) {
                let deriv = ((4.0 * qa * r + 3.0 * qb) * r + 2.0 * qc) * r + qd;
                if deriv.abs() > 1e-5 * max_c {
                    assert!(
                        broots.iter().any(|&br| (br - r).abs() <= 1e-5),
                        "solve_quartic_on missed interior simple root {r} from solve_quartic: broots={broots:?}"
                    );
                }
            }
        }
        let grid = [0.0, 0.25, 0.5, 0.75, 1.0];
        for &[g0, g1] in grid.array_windows::<2>() {
            let p0 = eval(g0);
            let p1 = eval(g1);
            if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
                tc.event("quartic/sign_change_in_unit_interval");
                assert!(
                    qroots.iter().any(|&r| (g0 - 1e-6..=g1 + 1e-6).contains(&r)),
                    "missed sign-change root in [{g0}, {g1}]: p0={p0}, p1={p1}, roots={qroots:?}"
                );
                assert!(
                    broots.iter().any(|&r| (g0 - 1e-5..=g1 + 1e-5).contains(&r)),
                    "missed bounded sign-change root in [{g0}, {g1}]: p0={p0}, p1={p1}, broots={broots:?}"
                );
            }
        }
    }

    #[hegel::test]
    fn solve_bernstein_on_unit_interval_recovers_planted_roots_and_is_sound(tc: TestCase) {
        let scale = nonzero_scale(&tc, 0.1, 20.0);
        let (planted, deg, tol): (smallvec::SmallVec<[f64; 9]>, usize, f64) =
            match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
                0 => {
                    // General degree 4, 6, or 9 with >= 2 roots in [0, 1] (and occasional double root).
                    let deg = match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
                        0 => {
                            tc.event("bernstein/deg4");
                            4_usize
                        }
                        1 => {
                            tc.event("bernstein/deg6");
                            6_usize
                        }
                        _ => {
                            tc.event("bernstein/deg9");
                            9_usize
                        }
                    };
                    let r0 = draw_unit_root(&tc, 0.0, 1.0);
                    let r1 = if tc.draw(gs::booleans()) {
                        tc.event("bernstein/planted_double_root");
                        r0
                    } else {
                        draw_unit_root(&tc, 0.0, 1.0)
                    };
                    let planted = [r0, r1]
                        .into_iter()
                        .chain((2..deg).map(|_| tc.draw(coord(-1.5, 2.5))))
                        .collect();
                    (planted, deg, 5e-3)
                }
                1 => {
                    // Degree-8 with four distinct double roots in [0.05, 0.95] (stresses degree cap).
                    tc.event("bernstein/four_double_roots");
                    let r0 = tc.draw(coord(0.05, 0.25));
                    let r1 = tc.draw(coord(r0 + 0.05, 0.5));
                    let r2 = tc.draw(coord(r1 + 0.05, 0.75));
                    let r3 = tc.draw(coord(r2 + 0.05, 0.95));
                    (
                        [r0, r0, r1, r1, r2, r2, r3, r3].into_iter().collect(),
                        8,
                        5e-3,
                    )
                }
                2 => {
                    // Degree-8 with two distinct quadruple roots (including dyadic 0.5 mid-splits
                    // that stress flat zero-band & mid-split extremum recovery).
                    tc.event("bernstein/two_quadruple_roots");
                    let (r0, r1) = if tc.draw(gs::booleans()) {
                        (0.5, tc.draw(coord(0.6, 0.9)))
                    } else {
                        let r0 = tc.draw(coord(0.1, 0.45));
                        (r0, tc.draw(coord(r0 + 0.1, 0.9)))
                    };
                    (
                        core::iter::repeat_n(r0, 4)
                            .chain(core::iter::repeat_n(r1, 4))
                            .collect(),
                        8,
                        5e-3,
                    )
                }
                3 => {
                    // Tight positive double-root pair `(t - r1)²(t - r2)²` (`r2 - r1 ∈ [1e-8.5, 1e-6.5]`,
                    // stressing `variations == 0` with `d_vars >= 2` narrow spans & sorted dedup) and
                    // non-dyadic upper-half double root (`r ∈ (0.55, 0.95)` hitting 53-bit `db` ULP).
                    if tc.draw(gs::booleans()) {
                        tc.event("bernstein/tight_double_pair");
                        let r0 = tc.draw(coord(0.15, 0.80));
                        let gap = 10.0_f64.powf(tc.draw(coord(-8.5, -6.5)));
                        let r1 = r0 + gap;
                        ([r0, r0, r1, r1].into_iter().collect(), 4, 5e-3)
                    } else {
                        tc.event("bernstein/non_dyadic_upper_double");
                        let r0 = tc.draw(coord(0.55, 0.95));
                        let r2 = tc.draw(coord(-2.0, -0.5));
                        let r3 = tc.draw(coord(1.5, 3.0));
                        ([r0, r0, r2, r3].into_iter().collect(), 4, 5e-3)
                    }
                }
                _ => {
                    // Degree-9 with an octuple root + nearby simple root (including very close
                    // separations down to `1e-6` stressing small-span recovery & dedup).
                    tc.event("bernstein/octuple_plus_simple");
                    let r0 = tc.draw(coord(0.15, 0.85));
                    let delta = 10.0_f64.powf(tc.draw(coord(-6.0, -1.1)));
                    let r1 = if tc.draw(gs::booleans()) {
                        r0 + delta
                    } else {
                        r0 - delta
                    };
                    (
                        core::iter::repeat_n(r0, 8)
                            .chain(core::iter::once(r1))
                            .collect(),
                        9,
                        2e-2,
                    )
                }
            };

        // Build exact Bernstein form of scale * prod(t - ri):
        // linear factor (t - r) in Bernstein basis on [0, 1] is [-r, 1 - r].
        let mut b = smallvec::SmallVec::<[f64; 10]>::from_slice(&[scale]);
        for &ri in &planted {
            b = bernstein_mul(&b, &[-ri, 1.0 - ri]);
        }

        let roots = solve_bernstein_on_unit_interval(&b);
        assert!(
            roots.len() <= deg,
            "deg-{deg} Bernstein returned {} > {deg} roots: {roots:?}",
            roots.len()
        );
        for &[a, b_r] in roots.array_windows::<2>() {
            assert!(
                a < b_r && b_r - a > crate::geom::SQRT_EPSILON,
                "Bernstein roots not strictly ascending & deduplicated: {roots:?}"
            );
        }
        let max_b = b.iter().map(|c| c.abs()).fold(0.0_f64, f64::max);
        for &r in &roots {
            assert!((0.0..=1.0).contains(&r), "root {r} outside [0, 1]");
            let res = eval_bernstein(&b, r).abs();
            assert!(
                res <= 1e-6 * max_b,
                "planted Bernstein residual {res} > {} at r={r}",
                1e-6 * max_b
            );
        }
        for (idx, &expected) in planted.iter().enumerate() {
            if (0.0..=1.0).contains(&expected) {
                let deriv_mag = planted
                    .iter()
                    .enumerate()
                    .filter(|&(j, _)| j != idx)
                    .fold(scale.abs(), |acc, (_, &other)| {
                        acc * (expected - other).abs()
                    });
                // Wilkinson first-order conditioning on [0, 1] (`|Δr| <= O(ε) · max_b / |p'(r)|`),
                // clamped to `[1e-10, tol]` so well-conditioned simple roots are verified tightly.
                let eff_tol = if deriv_mag > 0.0 {
                    (256.0 * f64::EPSILON * max_b / deriv_mag).clamp(1e-10, tol)
                } else {
                    tol
                };
                assert!(
                    roots.iter().any(|&r| (r - expected).abs() <= eff_tol),
                    "missed planted Bernstein root {expected} (deg={deg}, deriv={deriv_mag:e}, tol={eff_tol:e}) in {roots:?} for {b:?}"
                );
            }
        }

        // Arbitrary Bernstein coefficients of degree 9: soundness, ordering, and 5-point sign-change completeness.
        let (arb, max_c) = nonzero_poly::<10>(&tc);
        let aroots = solve_bernstein_on_unit_interval(&arb);
        tc.event_value(
            "bernstein/arb_deg9_root_count",
            f64::from(u32::try_from(aroots.len()).expect("bernstein root count fits in u32")),
        );
        assert!(
            aroots.len() <= 9,
            "deg-9 Bernstein returned >9 roots: {aroots:?}"
        );
        for &[a, b_r] in aroots.array_windows::<2>() {
            assert!(
                a < b_r,
                "arbitrary Bernstein roots not strictly ascending: {aroots:?}"
            );
        }
        for &r in &aroots {
            assert!((0.0..=1.0).contains(&r), "root {r} outside [0, 1]");
            let res = eval_bernstein(&arb, r).abs();
            let bound = 1e-6 * max_c;
            assert!(res <= bound, "Bernstein residual {res} > {bound} at r={r}");
        }
        let grid = [0.0, 0.25, 0.5, 0.75, 1.0];
        for &[g0, g1] in grid.array_windows::<2>() {
            let p0 = eval_bernstein(&arb, g0);
            let p1 = eval_bernstein(&arb, g1);
            if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
                tc.event("bernstein/sign_change_in_unit_interval");
                assert!(
                    aroots.iter().any(|&r| (g0 - 1e-7..=g1 + 1e-7).contains(&r)),
                    "missed sign-change root in [{g0}, {g1}]: p0={p0}, p1={p1}, aroots={aroots:?}"
                );
            }
        }
    }

    #[test]
    fn root_solvers_degenerate_contracts() {
        use super::bernstein_elevate;

        assert!(solve_quadratic(0.0, 0.0, 0.0).is_empty());
        assert!(solve_cubic(0.0, 0.0, 0.0, 0.0).is_empty());
        assert!(solve_quartic(0.0, 0.0, 0.0, 0.0, 0.0).is_empty());
        assert!(solve_bernstein_on_unit_interval::<f64>(&[]).is_empty());
        assert!(
            solve_bernstein_on_unit_interval::<crate::geom::primitives::DoubleDouble>(&[])
                .is_empty()
        );
        assert!(solve_bernstein_on_unit_interval(&[0.0, 0.0, 0.0]).is_empty());
        assert_eq!(eval_bernstein(&[], 0.5), 0.0);
        assert!(bernstein_mul(&[], &[1.0]).is_empty());
        assert!(bernstein_elevate::<f64>(&[], 3).is_empty());

        // Extreme exponents (above sqrt(f64::MAX) and below sqrt(f64::MIN_POSITIVE)) must not overflow/underflow.
        for scale in [1e200_f64, 1e-200_f64] {
            let mut roots = solve_quadratic(scale, -3.0 * scale, 2.0 * scale);
            roots.sort_by(f64::total_cmp);
            let [r0, r1] = *roots.as_slice() else {
                panic!("expected 2 roots at scale {scale:e}, got {roots:?}");
            };
            assert!((r0 - 1.0).abs() <= 1e-12);
            assert!((r1 - 2.0).abs() <= 1e-12);
        }
    }

    /// Direct oracle for `solve_bracket`: must converge to `BRACKET_REL_TOL` even on
    /// high-multiplicity odd roots `(t - r)^7` / `(t - r)^9` and steep one-sided functions
    /// where Newton steps repeatedly fail to halve the bracket.
    #[hegel::test]
    fn solve_bracket_converges_on_high_order_and_steep_roots(tc: TestCase) {
        use super::solve_bracket;

        let lo = tc.draw(coord(-10.0, 0.0));
        let hi = tc.draw(coord(1.0, 10.0));
        let frac = tc.draw(coord(0.05, 0.95));
        let expected = lo + frac * (hi - lo);
        let tol = 8.0 * f64::EPSILON * lo.abs().max(hi.abs()).max(1.0);

        match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
            0 => {
                // High-multiplicity odd root `(t - r)^7`.
                let found = solve_bracket(
                    |t| (t - expected).powi(7),
                    |t| 7.0 * (t - expected).powi(6),
                    lo,
                    hi,
                );
                assert!(
                    (found - expected).abs() <= tol,
                    "deg-7 root accuracy loss: found={found}, expected={expected}, diff={:e} > tol={tol:e}",
                    (found - expected).abs()
                );
            }
            1 => {
                // High-multiplicity odd root `(t - r)^9`.
                let found = solve_bracket(
                    |t| (t - expected).powi(9),
                    |t| 9.0 * (t - expected).powi(8),
                    lo,
                    hi,
                );
                assert!(
                    (found - expected).abs() <= tol,
                    "deg-9 root accuracy loss: found={found}, expected={expected}, diff={:e} > tol={tol:e}",
                    (found - expected).abs()
                );
            }
            _ => {
                // Steep one-sided function `(t - r) * (1 + k * (t - r)^2)` on wide bracket.
                let k = 10.0_f64.powf(tc.draw(coord(2.0, 8.0)));
                let found = solve_bracket(
                    |t| {
                        let d = t - expected;
                        d * (1.0 + k * d * d)
                    },
                    |t| {
                        let d = t - expected;
                        1.0 + 3.0 * k * d * d
                    },
                    lo,
                    hi,
                );
                assert!(
                    (found - expected).abs() <= tol,
                    "steep root accuracy loss: found={found}, expected={expected}, diff={:e} > tol={tol:e}",
                    (found - expected).abs()
                );
            }
        }
    }

    /// Direct oracle for the ~106-bit [`DoubleDouble`] instantiations of `solve_quadratic`,
    /// `solve_cubic{,_on}`, `solve_quartic{,_on}`, `solve_bernstein_on_unit_interval`, and
    /// `solve_bracket` (including `BRACKET_REL_TOL = 4·ε_dd` and clustered roots closer than `f64::EPSILON`).
    #[hegel::test]
    fn double_double_root_solvers_satisfy_extended_precision(tc: TestCase) {
        use super::solve_bracket;
        use crate::geom::primitives::DoubleDouble;

        let dd = DoubleDouble::from_f64;

        match tc.draw(gs::integers::<u8>().min_value(0).max_value(5)) {
            // 0: DoubleDouble quadratic on double, sub-f64-ULP clustered (`1e-16..1e-6`), and
            //    extreme-exponent (`2^±850`) roots exercising `scale_pow2_for_quadratic`.
            0 => {
                let scale = dd(quadratic_scale(&tc));
                let r1 = dd(tc.draw(coord(-5.0, 5.0)));
                let (r2, is_double) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(2))
                {
                    0 => {
                        tc.event("dd_roots/quad_distinct");
                        (dd(tc.draw(coord(-5.0, 5.0))), false)
                    }
                    1 => {
                        tc.event("dd_roots/quad_double");
                        (r1, true)
                    }
                    _ => {
                        tc.event("dd_roots/quad_sub_f64_clustered");
                        (r1 + dd(10.0_f64.powf(tc.draw(coord(-16.0, -6.0)))), false)
                    }
                };
                let a = scale;
                let b = -(scale * (r1 + r2));
                let c = scale * r1 * r2;
                // Keep `c` above `DoubleDouble`'s `2^-968` gradual-underflow floor so `two_prod`'s
                // `lo` limb does not lose mantissa bits on a planted double root before solving.
                const DD_NORMAL_FLOOR: f64 = f64::from_bits((1023 - 968) << 52);
                tc.assume(
                    b.is_finite()
                        && c.is_finite()
                        && (c == DoubleDouble::ZERO || c.abs().to_f64() >= DD_NORMAL_FLOOR),
                );
                let roots = solve_quadratic(a, b, c);
                let sep = (r1 - r2).abs().to_f64();
                let r_scale = r1.abs().max(r2.abs()).to_f64().max(1.0);
                // Exact quadratic root conditioning in DoubleDouble:
                // `|Δr| <= O(ε_dd / max(sep, √ε_dd)) * r_scale²`.
                let eps_dd = DoubleDouble::EPSILON.to_f64();
                let tol = (128.0 * eps_dd / sep.max(eps_dd.sqrt())) * r_scale * r_scale;
                for expected in [r1, r2] {
                    assert!(
                        roots.iter().any(|&r| (r - expected).abs().to_f64() <= tol),
                        "DD quadratic missed root {expected:?} (tol={tol:e}, sep={sep:e}, is_double={is_double}) in {roots:?}"
                    );
                }
            }
            // 1: DoubleDouble cubic (distinct, double, triple, clustered).
            1 => {
                let scale = dd(nonzero_scale(&tc, 0.1, 50.0));
                let r1 = dd(tc.draw(coord(-4.0, 4.0)));
                let (r2, r3, tol) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
                    0 => {
                        tc.event("dd_roots/cubic_distinct");
                        let r2 = dd(tc.draw(coord(-4.0, 4.0)));
                        let r3 = dd(tc.draw(coord(-4.0, 4.0)));
                        let min_sep = (r1 - r2)
                            .abs()
                            .min((r1 - r3).abs())
                            .min((r2 - r3).abs())
                            .to_f64();
                        (r2, r3, if min_sep > 1e-2 { 1e-24 } else { 1e-7 })
                    }
                    1 => {
                        tc.event("dd_roots/cubic_double");
                        (r1, dd(tc.draw(coord(-4.0, 4.0))), 1e-7)
                    }
                    2 => {
                        tc.event("dd_roots/cubic_triple");
                        (r1, r1, 1e-6)
                    }
                    _ => {
                        tc.event("dd_roots/cubic_clustered");
                        let d1 = dd(10.0_f64.powf(tc.draw(coord(-9.0, -4.0))));
                        let d2 = dd(10.0_f64.powf(tc.draw(coord(-9.0, -4.0))));
                        (r1 + d1, r1 + d1 + d2, 1e-6)
                    }
                };
                let a = scale;
                let b = -(scale * (r1 + r2 + r3));
                let c = scale * (r1 * r2 + r2 * r3 + r3 * r1);
                let d = -(scale * r1 * r2 * r3);
                let roots = solve_cubic(a, b, c, d);
                let bounded = solve_cubic_on(a, b, c, d, dd(-4.5), dd(4.5));
                for expected in [r1, r2, r3] {
                    assert!(
                        roots.iter().any(|&r| (r - expected).abs().to_f64() <= tol),
                        "DD cubic missed root {expected:?} (tol={tol:e}) in {roots:?}"
                    );
                    assert!(
                        bounded
                            .iter()
                            .any(|&r| (r - expected).abs().to_f64() <= tol),
                        "DD bounded cubic missed root {expected:?} (tol={tol:e}) in {bounded:?}"
                    );
                }
            }
            // 2: DoubleDouble quartic (distinct, double, triple, quadruple).
            2 => {
                let scale = dd(nonzero_scale(&tc, 0.1, 50.0));
                let r1 = dd(tc.draw(coord(-3.0, 3.0)));
                let (r2, r3, r4, tol) =
                    match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
                        0 => {
                            tc.event("dd_roots/quartic_distinct");
                            let r2 = dd(tc.draw(coord(-3.0, 3.0)));
                            let r3 = dd(tc.draw(coord(-3.0, 3.0)));
                            let r4 = dd(tc.draw(coord(-3.0, 3.0)));
                            let min_sep = [
                                (r1 - r2).abs(),
                                (r1 - r3).abs(),
                                (r1 - r4).abs(),
                                (r2 - r3).abs(),
                                (r2 - r4).abs(),
                                (r3 - r4).abs(),
                            ]
                            .into_iter()
                            .fold(DoubleDouble::from_f64(f64::INFINITY), DoubleDouble::min)
                            .to_f64();
                            (r2, r3, r4, if min_sep > 1e-2 { 1e-22 } else { 1e-5 })
                        }
                        1 => {
                            tc.event("dd_roots/quartic_double");
                            (
                                r1,
                                dd(tc.draw(coord(-3.0, 3.0))),
                                dd(tc.draw(coord(-3.0, 3.0))),
                                1e-5,
                            )
                        }
                        2 => {
                            tc.event("dd_roots/quartic_triple");
                            (r1, r1, dd(tc.draw(coord(-3.0, 3.0))), 1e-5)
                        }
                        _ => {
                            tc.event("dd_roots/quartic_quadruple");
                            (r1, r1, r1, 2e-3)
                        }
                    };
                let a = scale;
                let b = -(scale * (r1 + r2 + r3 + r4));
                let c = scale * (r1 * r2 + r1 * r3 + r1 * r4 + r2 * r3 + r2 * r4 + r3 * r4);
                let d = -(scale * (r1 * r2 * r3 + r1 * r2 * r4 + r1 * r3 * r4 + r2 * r3 * r4));
                let e = scale * r1 * r2 * r3 * r4;
                let roots = solve_quartic(a, b, c, d, e);
                let bounded = solve_quartic_on(a, b, c, d, e, dd(-3.5), dd(3.5));
                for expected in [r1, r2, r3, r4] {
                    assert!(
                        roots.iter().any(|&r| (r - expected).abs().to_f64() <= tol),
                        "DD quartic missed root {expected:?} (tol={tol:e}) in {roots:?}"
                    );
                    assert!(
                        bounded
                            .iter()
                            .any(|&r| (r - expected).abs().to_f64() <= tol),
                        "DD bounded quartic missed root {expected:?} (tol={tol:e}) in {bounded:?}"
                    );
                }
            }
            // 3: DoubleDouble Bernstein degree 4/6/8/9 with simple, double, and quadruple roots.
            3 => {
                let scale = dd(nonzero_scale(&tc, 0.1, 20.0));
                let (planted, deg, tol): (smallvec::SmallVec<[DoubleDouble; 9]>, usize, f64) =
                    match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
                        0 => {
                            tc.event("dd_roots/bernstein_distinct_deg9");
                            let r0 = dd(draw_unit_root(&tc, 0.05, 0.30));
                            let r1 = dd(draw_unit_root(&tc, 0.35, 0.65));
                            let r2 = dd(draw_unit_root(&tc, 0.70, 0.95));
                            let planted = [r0, r1, r2]
                                .into_iter()
                                .chain((3..9).map(|_| dd(tc.draw(coord(1.2, 2.5)))))
                                .collect();
                            (planted, 9_usize, 1e-24)
                        }
                        1 => {
                            tc.event("dd_roots/bernstein_four_double_roots");
                            let r0 = dd(tc.draw(coord(0.05, 0.25)));
                            let r1 = dd(tc.draw(coord(r0.to_f64() + 0.05, 0.50)));
                            let r2 = dd(tc.draw(coord(r1.to_f64() + 0.05, 0.75)));
                            let r3 = dd(tc.draw(coord(r2.to_f64() + 0.05, 0.95)));
                            (
                                [r0, r0, r1, r1, r2, r2, r3, r3].into_iter().collect(),
                                8,
                                1e-5,
                            )
                        }
                        _ => {
                            tc.event("dd_roots/bernstein_two_quadruple_roots");
                            let r0 = dd(tc.draw(coord(0.1, 0.45)));
                            let r1 = dd(tc.draw(coord(r0.to_f64() + 0.1, 0.9)));
                            (
                                core::iter::repeat_n(r0, 4)
                                    .chain(core::iter::repeat_n(r1, 4))
                                    .collect(),
                                8,
                                5e-3,
                            )
                        }
                    };
                let mut b = smallvec::SmallVec::<[DoubleDouble; 10]>::from_slice(&[scale]);
                for &ri in &planted {
                    b = bernstein_mul(&b, &[-ri, DoubleDouble::ONE - ri]);
                }
                let roots = solve_bernstein_on_unit_interval(&b);
                assert!(
                    roots.len() <= deg,
                    "DD deg-{deg} Bernstein returned {} > {deg} roots",
                    roots.len()
                );
                for &[a, b_r] in roots.array_windows::<2>() {
                    assert!(
                        a < b_r,
                        "DD Bernstein roots not strictly ascending: {roots:?}"
                    );
                }
                let max_b = b
                    .iter()
                    .map(|c| c.abs())
                    .fold(DoubleDouble::ZERO, DoubleDouble::max);
                for &r in &roots {
                    assert!(r >= DoubleDouble::ZERO && r <= DoubleDouble::ONE);
                    let res = eval_bernstein(&b, r).abs();
                    assert!(
                        res <= dd(1e-10) * max_b,
                        "DD Bernstein residual {res:?} > 1e-10 * {max_b:?} at {r:?}"
                    );
                }
                for &expected in &planted {
                    if expected >= DoubleDouble::ZERO && expected <= DoubleDouble::ONE {
                        assert!(
                            roots.iter().any(|&r| (r - expected).abs().to_f64() <= tol),
                            "DD Bernstein missed planted root {expected:?} (tol={tol:e}) in {roots:?}"
                        );
                    }
                }
            }
            // 4: Direct DoubleDouble `solve_bracket` oracle verifying `BRACKET_REL_TOL = 4·ε_dd = 2^-102`.
            4 => {
                let lo = dd(tc.draw(coord(-10.0, 0.0)));
                let hi = dd(tc.draw(coord(1.0, 10.0)));
                let frac = dd(tc.draw(coord(0.05, 0.95)));
                let expected = lo + frac * (hi - lo);
                let tol = DoubleDouble::EPSILON.mul_pow2(8.0)
                    * lo.abs().max(hi.abs()).max(DoubleDouble::ONE);
                let found = match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
                    0 => {
                        tc.event("dd_roots/bracket_deg7");
                        solve_bracket(
                            |t| (t - expected).powi(7),
                            |t| dd(7.0) * (t - expected).powi(6),
                            lo,
                            hi,
                        )
                    }
                    1 => {
                        tc.event("dd_roots/bracket_deg9");
                        solve_bracket(
                            |t| (t - expected).powi(9),
                            |t| dd(9.0) * (t - expected).powi(8),
                            lo,
                            hi,
                        )
                    }
                    _ => {
                        tc.event("dd_roots/bracket_steep");
                        let k = dd(10.0_f64.powf(tc.draw(coord(4.0, 12.0))));
                        solve_bracket(
                            |t| {
                                let d = t - expected;
                                d * (DoubleDouble::ONE + k * d * d)
                            },
                            |t| {
                                let d = t - expected;
                                DoubleDouble::ONE + dd(3.0) * k * d * d
                            },
                            lo,
                            hi,
                        )
                    }
                };
                assert!(
                    (found - expected).abs() <= tol,
                    "DD solve_bracket accuracy loss: diff={:?} > tol={tol:?}",
                    (found - expected).abs()
                );
            }
            // 5: Arbitrary (unfactored) DoubleDouble polynomials: soundness, bounds, ordering,
            //    and 5-point sign-change completeness for quartic and deg-9 Bernstein.
            _ => {
                tc.event("dd_roots/arbitrary_unfactored");
                let ([qa, qb, qc, qd, qe], max_q) = nonzero_poly::<5>(&tc);
                let (qa, qb, qc, qd, qe) = (dd(qa), dd(qb), dd(qc), dd(qd), dd(qe));
                let eval_q = |t: DoubleDouble| (((qa * t + qb) * t + qc) * t + qd) * t + qe;
                let qroots = solve_quartic(qa, qb, qc, qd, qe);
                let broots = solve_quartic_on(qa, qb, qc, qd, qe, dd(-1e-6), dd(1.0 + 1e-6));
                assert!(qroots.len() <= 4 && broots.len() <= 4);
                let dd_zero_tol = 2.0
                    * <DoubleDouble as crate::geom::primitives::Scalar>::NORMALIZED_ZERO_TOL
                        .to_f64();
                for &r in &qroots {
                    let res = eval_q(r).abs().to_f64();
                    let bound = dd_zero_tol * max_q * (1.0 + r.abs().to_f64().powi(4));
                    assert!(
                        res <= bound,
                        "DD arbitrary quartic residual {res:e} > {bound:e} at r={r:?}"
                    );
                }
                for &r in &broots {
                    assert!(r >= dd(-1e-6) && r <= dd(1.0 + 1e-6));
                    let res = eval_q(r).abs().to_f64();
                    let bound = dd_zero_tol * max_q * (1.0 + r.abs().to_f64().powi(4));
                    assert!(
                        res <= bound,
                        "DD bounded quartic residual {res:e} > {bound:e} at r={r:?}"
                    );
                }
                let grid = [0.0, 0.25, 0.5, 0.75, 1.0];
                for &[g0, g1] in grid.array_windows::<2>() {
                    let p0 = eval_q(dd(g0)).to_f64();
                    let p1 = eval_q(dd(g1)).to_f64();
                    if p0 * p1 < 0.0 && p0.abs() > 1e-12 * max_q && p1.abs() > 1e-12 * max_q {
                        assert!(
                            qroots
                                .iter()
                                .any(|&r| (g0 - 1e-9..=g1 + 1e-9).contains(&r.to_f64())),
                            "DD arbitrary quartic missed sign-change root in [{g0}, {g1}]"
                        );
                        assert!(
                            broots
                                .iter()
                                .any(|&r| (g0 - 1e-6..=g1 + 1e-6).contains(&r.to_f64())),
                            "DD bounded quartic missed sign-change root in [{g0}, {g1}]"
                        );
                    }
                }

                let (arb_f, max_b) = nonzero_poly::<10>(&tc);
                let arb_dd: [DoubleDouble; 10] = arb_f.map(dd);
                let aroots = solve_bernstein_on_unit_interval(&arb_dd);
                assert!(aroots.len() <= 9);
                for &[a, b_r] in aroots.array_windows::<2>() {
                    assert!(
                        a < b_r,
                        "DD arbitrary Bernstein roots not strictly ascending: {aroots:?}"
                    );
                }
                for &r in &aroots {
                    assert!(r >= DoubleDouble::ZERO && r <= DoubleDouble::ONE);
                    let res = eval_bernstein(&arb_dd, r).abs().to_f64();
                    // `DoubleDouble::NORMALIZED_ZERO_TOL` is `ε_64^(3/4) ≈ 1.82e-12` so tangential
                    // extrema on `f64`-quantized curve polynomials are preserved.
                    let dd_bern_tol = 2.0
                        * <DoubleDouble as crate::geom::primitives::Scalar>::NORMALIZED_ZERO_TOL
                            .to_f64()
                        * max_b;
                    assert!(
                        res <= dd_bern_tol,
                        "DD arbitrary Bernstein residual {res:e} > {dd_bern_tol:e} at {r:?}"
                    );
                }
                for &[g0, g1] in grid.array_windows::<2>() {
                    let p0 = eval_bernstein(&arb_dd, dd(g0)).to_f64();
                    let p1 = eval_bernstein(&arb_dd, dd(g1)).to_f64();
                    if p0 * p1 < 0.0 && p0.abs() > 1e-12 * max_b && p1.abs() > 1e-12 * max_b {
                        assert!(
                            aroots
                                .iter()
                                .any(|&r| (g0 - 1e-9..=g1 + 1e-9).contains(&r.to_f64())),
                            "DD arbitrary Bernstein missed sign-change root in [{g0}, {g1}]"
                        );
                    }
                }
            }
        }
    }
}
