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

    // Scale extreme coefficients by an exact power of 2 (bit-exact in IEEE 754) when the
    // exponent exceeds half the square-safe range (`MAX_EXP / 4 = 256`), preventing
    // `b^2 - 4*a*c` overflow/underflow without introducing mantissa rounding on normal inputs.
    let (a, b, c, max_coeff) = S::scale_pow2_for_quadratic(a, b, c, max_coeff);

    if a.abs() <= S::DEGENERATE_COEFF_TOL * max_coeff {
        if b.abs() > S::DEGENERATE_COEFF_TOL * max_coeff {
            roots.push(-c / b);
        }
        return roots;
    }

    let four = S::from_f64(4.0);
    let two = S::from_f64(2.0);
    let disc = S::diff_of_products(b, b, four * a, c);
    if disc < S::ZERO {
        // Treat tiny negative roundoff (`ε^(3/4)`) as a double root only if the residual vanishes.
        if disc >= -S::TIGHT_TOL * max_coeff * max_coeff {
            let r = -b / (two * a);
            let res = a.mul_add(r, b).mul_add(r, c).abs();
            if res <= S::NORMALIZED_ZERO_TOL * max_coeff * (S::ONE + r * r) {
                roots.push(r);
            }
        }
        return roots;
    }

    let sqrt_disc = disc.sqrt();
    let q = S::from_f64(-0.5) * (b + sqrt_disc.copysign(b));
    let t1 = q / a;
    if t1.is_finite() {
        roots.push(t1);
    }
    if q != S::ZERO {
        let t2 = c / q;
        if t2.is_finite()
            && (roots.is_empty() || (t2 - t1).abs() > S::TIGHT_TOL * t1.abs().max(S::ONE))
        {
            roots.push(t2);
        }
    }
    roots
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
    let half = S::from_f64(0.5);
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
        if new_width > half * width {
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
fn bracket_ray<S: Scalar>(eval: impl Fn(S) -> S, start: S, dir: S) -> Option<Bracket<S>> {
    let v_start = eval(start);
    let two = S::from_f64(2.0);
    let mut step = start.abs().max(S::ONE);
    let mut prev = start;
    for _ in 0..f64::MAX_EXP {
        let next = start + dir * step;
        if !next.is_finite() {
            return None;
        }
        let v_next = eval(next);
        if v_next == S::ZERO || (v_next > S::ZERO) != (v_start > S::ZERO) {
            return Some(if dir < S::ZERO {
                Bracket { lo: next, hi: prev }
            } else {
                Bracket { lo: prev, hi: next }
            });
        }
        prev = next;
        step = step * two;
    }
    None
}

/// Solves `eval(t) = 0` on `[lo, hi]` given sorted strictly-interior derivative extrema
/// `interior_extrema ⊂ (lo, hi)` (Yuksel 2022 bounded-interval Rolle partitioning).
fn solve_bounded_intervals<S: Scalar>(
    eval: impl Fn(S) -> S,
    deriv: impl Fn(S) -> S,
    lo: S,
    hi: S,
    interior_extrema: &[S],
    degree: i32,
    mut push_root: impl FnMut(S),
) {
    let mut pts = SmallVec::<[S; 5]>::new();
    pts.push(lo);
    pts.extend(
        interior_extrema
            .iter()
            .copied()
            .filter(|&e| e > lo && e < hi),
    );
    pts.push(hi);

    let vals: SmallVec<[S; 5]> = pts.iter().map(|&x| eval(x)).collect();
    let mut crossed: SmallVec<[bool; 5]> = SmallVec::from_elem(false, pts.len());

    for i in 0..pts.len().saturating_sub(1) {
        if let (Some(&p1), Some(&p2), Some(&v1), Some(&v2)) =
            (pts.get(i), pts.get(i + 1), vals.get(i), vals.get(i + 1))
            && ((v1 > S::ZERO && v2 < S::ZERO) || (v1 < S::ZERO && v2 > S::ZERO))
        {
            if let Some(c) = crossed.get_mut(i) {
                *c = true;
            }
            if let Some(c) = crossed.get_mut(i + 1) {
                *c = true;
            }
            push_root(solve_bracket(&eval, &deriv, p1, p2));
        }
    }

    let last = pts.len().saturating_sub(1);
    for (i, ((&pt, &v), &was_crossed)) in pts.iter().zip(&vals).zip(&crossed).enumerate() {
        if was_crossed {
            continue;
        }
        if i == 0 || i == last {
            if v == S::ZERO {
                push_root(pt);
            }
        } else {
            let tol = S::NORMALIZED_ZERO_TOL * (S::ONE + pt.abs().powi(degree));
            if v.abs() <= tol {
                push_root(pt);
            }
        }
    }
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
    let max_coeff = cubic
        .abs()
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == S::ZERO || !max_coeff.is_finite() {
        return SmallVec::new();
    }

    let sign = if cubic < S::ZERO { -S::ONE } else { S::ONE };
    let inv = sign / max_coeff;
    let (c3, c2, c1, c0) = (cubic * inv, quad * inv, linear * inv, constant * inv);

    if c3 <= S::DEGENERATE_COEFF_TOL {
        return solve_quadratic(c2, c1, c0)
            .into_iter()
            .filter(|&r| r >= lo && r <= hi)
            .collect();
    }

    let three = S::from_f64(3.0);
    let two = S::from_f64(2.0);
    let eval = |t: S| c3.mul_add(t, c2).mul_add(t, c1).mul_add(t, c0);
    let deriv = |t: S| (three * c3).mul_add(t, two * c2).mul_add(t, c1);

    let mut extrema = solve_quadratic(three * c3, two * c2, c1);
    if let [e0, e1] = extrema.as_mut_slice()
        && *e0 > *e1
    {
        core::mem::swap(e0, e1);
    }

    let mut roots = SmallVec::<[S; 3]>::new();
    solve_bounded_intervals(eval, deriv, lo, hi, &extrema, 3, |r| {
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
    let max_coeff = cubic
        .abs()
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == S::ZERO || !max_coeff.is_finite() {
        return SmallVec::new();
    }

    // Scale to O(1) and orient so `c3 >= 0` (so p(-∞) = -∞ and p(+∞) = +∞).
    let sign = if cubic < S::ZERO { -S::ONE } else { S::ONE };
    let inv = sign / max_coeff;
    let (c3, c2, c1, c0) = (cubic * inv, quad * inv, linear * inv, constant * inv);

    if c3 <= S::DEGENERATE_COEFF_TOL {
        return solve_quadratic(c2, c1, c0).into_iter().collect();
    }

    let three = S::from_f64(3.0);
    let two = S::from_f64(2.0);
    let eval = |t: S| c3.mul_add(t, c2).mul_add(t, c1).mul_add(t, c0);
    let deriv = |t: S| (three * c3).mul_add(t, two * c2).mul_add(t, c1);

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
    let mut extrema = solve_quadratic(three * c3, two * c2, c1);
    if let [e0, e1] = extrema.as_mut_slice()
        && *e0 > *e1
    {
        core::mem::swap(e0, e1);
    }

    if let &[e1, e2] = extrema.as_slice() {
        // Since c3 > 0, e1 is the local maximum and e2 is the local minimum.
        let v1 = eval(e1);
        let v2 = eval(e2);
        let tol1 = S::NORMALIZED_ZERO_TOL * (S::ONE + e1.abs().powi(3));
        let tol2 = S::NORMALIZED_ZERO_TOL * (S::ONE + e2.abs().powi(3));

        if v1 > S::ZERO {
            if let Some(bracket) = bracket_ray(eval, e1, -S::ONE) {
                push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
            }
        } else if v1.abs() <= tol1 {
            push_root(e1);
        }

        if v1 > S::ZERO && v2 < S::ZERO {
            push_root(solve_bracket(eval, deriv, e1, e2));
        }

        if v2 < S::ZERO {
            if let Some(bracket) = bracket_ray(eval, e2, S::ONE) {
                push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
            }
        } else if v2.abs() <= tol2 {
            push_root(e2);
        }
    } else {
        // Strictly monotonic on ℝ: unique real root.
        let inflection = -c2 / (three * c3);
        let v_inf = eval(inflection);
        if v_inf == S::ZERO {
            push_root(inflection);
        } else {
            let dir = if v_inf > S::ZERO { -S::ONE } else { S::ONE };
            if let Some(bracket) = bracket_ray(eval, inflection, dir) {
                push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
            }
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
    let max_coeff = quartic
        .abs()
        .max(cubic.abs())
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == S::ZERO || !max_coeff.is_finite() {
        return SmallVec::new();
    }

    let sign = if quartic < S::ZERO { -S::ONE } else { S::ONE };
    let inv = sign / max_coeff;
    let (c4, c3, c2, c1, c0) = (
        quartic * inv,
        cubic * inv,
        quad * inv,
        linear * inv,
        constant * inv,
    );

    if c4 <= S::DEGENERATE_COEFF_TOL {
        return solve_cubic_on(c3, c2, c1, c0, lo, hi).into_iter().collect();
    }

    let four = S::from_f64(4.0);
    let three = S::from_f64(3.0);
    let two = S::from_f64(2.0);
    let eval = |t: S| {
        c4.mul_add(t, c3)
            .mul_add(t, c2)
            .mul_add(t, c1)
            .mul_add(t, c0)
    };
    let deriv = |t: S| {
        (four * c4)
            .mul_add(t, three * c3)
            .mul_add(t, two * c2)
            .mul_add(t, c1)
    };

    let mut extrema = solve_cubic_on(four * c4, three * c3, two * c2, c1, lo, hi);
    extrema.sort_by(S::total_cmp);

    let mut roots = SmallVec::<[S; 4]>::new();
    solve_bounded_intervals(eval, deriv, lo, hi, &extrema, 4, |r| {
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
    let max_coeff = quartic
        .abs()
        .max(cubic.abs())
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == S::ZERO || !max_coeff.is_finite() {
        return SmallVec::new();
    }

    // Scale to O(1) and orient so `c4 >= 0` (so p(±∞) = +∞).
    let sign = if quartic < S::ZERO { -S::ONE } else { S::ONE };
    let inv = sign / max_coeff;
    let (c4, c3, c2, c1, c0) = (
        quartic * inv,
        cubic * inv,
        quad * inv,
        linear * inv,
        constant * inv,
    );

    if c4 <= S::DEGENERATE_COEFF_TOL {
        return solve_cubic(c3, c2, c1, c0).into_iter().collect();
    }

    let four = S::from_f64(4.0);
    let three = S::from_f64(3.0);
    let two = S::from_f64(2.0);
    let eval = |t: S| {
        c4.mul_add(t, c3)
            .mul_add(t, c2)
            .mul_add(t, c1)
            .mul_add(t, c0)
    };
    let deriv = |t: S| {
        (four * c4)
            .mul_add(t, three * c3)
            .mul_add(t, two * c2)
            .mul_add(t, c1)
    };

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

    let mut extrema = solve_cubic(four * c4, three * c3, two * c2, c1);
    extrema.sort_by(S::total_cmp);

    let vals: SmallVec<[S; 3]> = extrema.iter().map(|&e| eval(e)).collect();
    let mut crossed: SmallVec<[bool; 3]> = SmallVec::from_elem(false, extrema.len());

    if let (Some(&first), Some(&v_first)) = (extrema.first(), vals.first())
        && v_first < S::ZERO
    {
        if let Some(c) = crossed.first_mut() {
            *c = true;
        }
        if let Some(bracket) = bracket_ray(eval, first, -S::ONE) {
            push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
        }
    }

    for i in 0..extrema.len().saturating_sub(1) {
        if let (Some(&e1), Some(&e2), Some(&v1), Some(&v2)) = (
            extrema.get(i),
            extrema.get(i + 1),
            vals.get(i),
            vals.get(i + 1),
        ) && ((v1 > S::ZERO && v2 < S::ZERO) || (v1 < S::ZERO && v2 > S::ZERO))
        {
            if let Some(c) = crossed.get_mut(i) {
                *c = true;
            }
            if let Some(c) = crossed.get_mut(i + 1) {
                *c = true;
            }
            push_root(solve_bracket(eval, deriv, e1, e2));
        }
    }

    if let (Some(&last), Some(&v_last)) = (extrema.last(), vals.last())
        && v_last < S::ZERO
    {
        if let Some(c) = crossed.last_mut() {
            *c = true;
        }
        if let Some(bracket) = bracket_ray(eval, last, S::ONE) {
            push_root(solve_bracket(eval, deriv, bracket.lo, bracket.hi));
        }
    }

    // Only emit an extremum as a tangential (even-multiplicity) root if neither adjacent
    // interval already crossed zero there.
    for ((&ext, &v), &was_crossed) in extrema.iter().zip(&vals).zip(&crossed) {
        let tol = S::NORMALIZED_ZERO_TOL * (S::ONE + ext.abs().powi(4));
        if !was_crossed && v.abs() <= tol {
            push_root(ext);
        }
    }

    roots
}

/// Precomputed binomial coefficients `C(n, k)` for `0 <= n <= 9`.
const BINOM: [[f64; 10]; 10] = [
    [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    [1.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    [1.0, 3.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    [1.0, 4.0, 6.0, 4.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    [1.0, 5.0, 10.0, 10.0, 5.0, 1.0, 0.0, 0.0, 0.0, 0.0],
    [1.0, 6.0, 15.0, 20.0, 15.0, 6.0, 1.0, 0.0, 0.0, 0.0],
    [1.0, 7.0, 21.0, 35.0, 35.0, 21.0, 7.0, 1.0, 0.0, 0.0],
    [1.0, 8.0, 28.0, 56.0, 70.0, 56.0, 28.0, 8.0, 1.0, 0.0],
    [1.0, 9.0, 36.0, 84.0, 126.0, 126.0, 84.0, 36.0, 9.0, 1.0],
];

fn binom(n: usize, k: usize) -> f64 {
    BINOM
        .get(n)
        .and_then(|row| row.get(k))
        .copied()
        .unwrap_or(0.0)
}

/// Evaluates a Bernstein polynomial of degree `coeffs.len() - 1 <= 9` at `t` via de Casteljau.
pub(in crate::geom) fn eval_bernstein<S: Scalar>(coeffs: &[S], t: S) -> S {
    let n = coeffs.len();
    debug_assert!(
        n <= 10,
        "eval_bernstein supports degree <= 9, got {}",
        n - 1
    );
    if n == 0 {
        return S::ZERO;
    }
    let mut work = [S::ZERO; 10];
    let len = n.min(10);
    if let Some(dst) = work.get_mut(..len)
        && let Some(src) = coeffs.get(..len)
    {
        dst.copy_from_slice(src);
    }
    for level in 1..len {
        for i in 0..(len - level) {
            if let (Some(&a), Some(&b)) = (work.get(i), work.get(i + 1))
                && let Some(slot) = work.get_mut(i)
            {
                *slot = a.lerp(b, t);
            }
        }
    }
    work[0]
}

/// Evaluates the derivative of a Bernstein polynomial of degree `coeffs.len() - 1 <= 9` at `t`.
fn eval_bernstein_deriv<S: Scalar>(coeffs: &[S], t: S) -> S {
    let n = coeffs.len();
    debug_assert!(
        n <= 10,
        "eval_bernstein_deriv supports degree <= 9, got {}",
        n - 1
    );
    if n <= 1 {
        return S::ZERO;
    }
    let deg = S::from_f64((n - 1) as f64);
    let mut diff = [S::ZERO; 9];
    let diff_len = (n - 1).min(9);
    for i in 0..diff_len {
        if let (Some(&a), Some(&b), Some(slot)) =
            (coeffs.get(i), coeffs.get(i + 1), diff.get_mut(i))
        {
            *slot = deg * (b - a);
        }
    }
    eval_bernstein(diff.get(..diff_len).unwrap_or(&[]), t)
}

/// Splits a Bernstein polynomial on `[0, 1]` at `t = 0.5` via exact de Casteljau subdivision.
fn split_bernstein_half<S: Scalar>(coeffs: &[S]) -> (SmallVec<[S; 10]>, SmallVec<[S; 10]>) {
    let n = coeffs.len();
    let mut work: SmallVec<[S; 10]> = SmallVec::from_slice(coeffs);
    let mut left: SmallVec<[S; 10]> = SmallVec::with_capacity(n);
    let mut right: SmallVec<[S; 10]> = SmallVec::from_elem(S::ZERO, n);

    for level in 0..n {
        if let Some(&first) = work.first() {
            left.push(first);
        }
        if let Some(&last) = work.get(n - 1 - level)
            && let Some(slot) = right.get_mut(n - 1 - level)
        {
            *slot = last;
        }
        for i in 0..(n - 1 - level) {
            if let (Some(&a), Some(&b)) = (work.get(i), work.get(i + 1))
                && let Some(slot) = work.get_mut(i)
            {
                *slot = a.midpoint(b);
            }
        }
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
    let mut out = SmallVec::from_elem(S::ZERO, deg + 1);
    for (i, &ai) in lhs.iter().enumerate() {
        let cm_i = binom(deg_a, i);
        for (j, &bj) in rhs.iter().enumerate() {
            if let Some(slot) = out.get_mut(i + j) {
                let w = S::from_f64(cm_i * binom(deg_b, j));
                *slot = w.mul_add(ai * bj, *slot);
            }
        }
    }
    for (k, slot) in out.iter_mut().enumerate() {
        let coeff = binom(deg, k);
        if coeff > 0.0 {
            *slot = *slot / S::from_f64(coeff);
        }
    }
    out
}

/// Degree-elevates a Bernstein polynomial to `target_deg` (`>= coeffs.len() - 1`).
pub(in crate::geom) fn bernstein_elevate<S: Scalar>(
    coeffs: &[S],
    target_deg: usize,
) -> SmallVec<[S; 10]> {
    let mut cur: SmallVec<[S; 10]> = SmallVec::from_slice(coeffs);
    if cur.is_empty() {
        return cur;
    }
    while cur.len() - 1 < target_deg {
        let d = cur.len() - 1;
        let next_d = S::from_f64((d + 1) as f64);
        let mut next = SmallVec::with_capacity(d + 2);
        if let Some(&first) = cur.first() {
            next.push(first);
        }
        for k in 1..=d {
            if let (Some(&prev), Some(&curr)) = (cur.get(k - 1), cur.get(k)) {
                let alpha = S::from_f64(k as f64) / next_d;
                next.push(curr.lerp(prev, alpha));
            }
        }
        if let Some(&last) = cur.last() {
            next.push(last);
        }
        cur = next;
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
    let deriv = |t: S| eval_bernstein_deriv(&norm, t);

    let mut push_root = |r: S| {
        if r.is_finite() && r >= -S::TIGHT_TOL && r <= S::ONE + S::TIGHT_TOL {
            let clamped = r.clamp_unit();
            if !roots
                .iter()
                .any(|&existing| (existing - clamped).abs() <= S::UNIT_DEDUP_TOL)
            {
                roots.push(clamped);
            }
        }
    };

    if let Some(&first) = norm.first()
        && first.abs() <= S::NORMALIZED_ZERO_TOL
    {
        push_root(S::ZERO);
    }
    if let Some(&last) = norm.last()
        && last.abs() <= S::NORMALIZED_ZERO_TOL
    {
        push_root(S::ONE);
    }

    struct BernsteinSpan<S> {
        lo: S,
        hi: S,
        coeffs: SmallVec<[S; 10]>,
    }
    let mut stack: SmallVec<[BernsteinSpan<S>; 64]> = SmallVec::new();
    stack.push(BernsteinSpan {
        lo: S::ZERO,
        hi: S::ONE,
        coeffs: norm.clone(),
    });

    let sixteen = S::from_f64(16.0);
    let inv_phi = S::from_f64(0.618_033_988_749_894_9);

    while let Some(BernsteinSpan { lo, hi, coeffs: b }) = stack.pop() {
        let Some(&b0) = b.first() else {
            continue;
        };
        let Some(&bn) = b.last() else {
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
            let mut db = SmallVec::<[S; 9]>::new();
            for pair in b.windows(2) {
                if let [a, c] = *pair {
                    db.push(c - a);
                }
            }
            let d_vars = sign_variations(&db);
            let check_global_endpoints = |push: &mut dyn FnMut(S)| {
                if lo <= S::ZERO && b0.abs() <= S::NORMALIZED_ZERO_TOL {
                    push(S::ZERO);
                }
                if hi >= S::ONE && bn.abs() <= S::NORMALIZED_ZERO_TOL {
                    push(S::ONE);
                }
            };
            if d_vars == 0 {
                check_global_endpoints(&mut push_root);
                continue;
            }
            if d_vars == 1
                && let (Some(&d0), Some(&dn)) = (db.first(), db.last())
                && d0 * dn < S::ZERO
            {
                let (mut a, mut c) = (lo, hi);
                let mut da = deriv(a);
                let dc = deriv(c);
                if (da > S::ZERO && dc < S::ZERO) || (da < S::ZERO && dc > S::ZERO) {
                    for _ in 0..S::MANTISSA_BITS {
                        let m = a.midpoint(c);
                        if m <= a || m >= c {
                            break;
                        }
                        let dm = deriv(m);
                        if (da > S::ZERO && dm < S::ZERO) || (da < S::ZERO && dm > S::ZERO) {
                            c = m;
                        } else {
                            a = m;
                            da = dm;
                        }
                    }
                    let ext = a.midpoint(c);
                    if eval(ext).abs() <= S::NORMALIZED_ZERO_TOL {
                        push_root(ext);
                    }
                }
                check_global_endpoints(&mut push_root);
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
                check_global_endpoints(&mut push_root);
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
            // Verify that the global normalized polynomial actually changes sign on `[lo, hi]`
            // (de Casteljau roundoff in a flat zero band can flip `b0 * bn` without a real root).
            let v_lo = eval(lo);
            let v_hi = eval(hi);
            if (v_lo > S::ZERO && v_hi < S::ZERO) || (v_lo < S::ZERO && v_hi > S::ZERO) {
                push_root(solve_bracket(eval, deriv, lo, hi));
                continue;
            }
            if hi - lo <= S::UNIT_DEDUP_TOL {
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
        if mid <= lo || mid >= hi {
            if eval(lo).abs() <= S::NORMALIZED_ZERO_TOL {
                push_root(lo);
            }
            continue;
        }
        let (left, right) = split_bernstein_half(&b);
        // Check if `mid` itself is a root (odd or even multiplicity) using the exact
        // left/right Bernstein control polygons, without firing on monotone flat tails.
        if let Some(&b_mid) = left.last()
            && b_mid.abs() <= S::NORMALIZED_ZERO_TOL
        {
            let rel_tol = (sixteen * b_mid.abs())
                .max(S::BERNSTEIN_EVAL_TOL * max_sub)
                .max(S::MIN_POSITIVE);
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
                if (crosses || extremum) && eval(mid).abs() <= S::NORMALIZED_ZERO_TOL {
                    push_root(mid);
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

    // Fundamental theorem of algebra: a degree-`deg` polynomial has at most `deg` real roots.
    // Only coalesce when roundoff duplicates inside a flat multiple-root band push the count
    // above `deg`, so closely-spaced distinct simple roots are never merged prematurely.
    let deg = norm.len() - 1;
    while roots.len() > deg {
        let mut best_pair = 0;
        let mut best_mid_val = S::INFINITY;
        for i in 0..roots.len() - 1 {
            if let (Some(&a), Some(&b)) = (roots.get(i), roots.get(i + 1)) {
                let v = eval(a.midpoint(b)).abs();
                if v < best_mid_val {
                    best_mid_val = v;
                    best_pair = i;
                }
            }
        }
        if let (Some(&a), Some(&b)) = (roots.get(best_pair), roots.get(best_pair + 1)) {
            let keep = if eval(b).abs() < eval(a).abs() { b } else { a };
            if let Some(slot) = roots.get_mut(best_pair) {
                *slot = keep;
            }
            roots.remove(best_pair + 1);
        } else {
            break;
        }
    }

    roots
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
            if let Some(slot) = coeffs.get_mut(idx) {
                *slot = val;
            }
            max_c = val.abs();
        }
        (coeffs, max_c)
    }

    #[hegel::test]
    fn solve_quadratic_recovers_planted_roots_and_is_sound(tc: TestCase) {
        let scale = nonzero_scale(&tc, 0.1, 100.0);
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
        tc.event_value("quadratic/arb_root_count", qroots.len() as f64);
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

        // Triple roots have O(cbrt(eps)) ~ 6e-6 sensitivity in f64.
        let bounded = solve_cubic_on(a, b, c, d, -5.5, 5.5);
        for expected in [r1, r2, r3] {
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= 1e-3),
                "missed planted cubic root {expected} in {roots:?} for ({a}, {b}, {c}, {d})"
            );
            assert!(
                bounded.iter().any(|&r| (r - expected).abs() <= 1e-3),
                "missed planted bounded cubic root {expected} in {bounded:?} for ({a}, {b}, {c}, {d})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness & sign-change completeness on [0, 1]
        let ([ca, cb, cc, cd], max_c) = nonzero_poly::<4>(&tc);
        if ca.abs() <= 1e-12 * max_c {
            tc.event("cubic/degenerate_leading");
        }

        let eval = |t: f64| ((ca * t + cb) * t + cc) * t + cd;
        let croots = solve_cubic(ca, cb, cc, cd);
        let broots = solve_cubic_on(ca, cb, cc, cd, -1e-6, 1.0 + 1e-6);
        assert!(croots.len() <= 3, "cubic returned >3 roots: {croots:?}");
        assert!(
            broots.len() <= 3,
            "bounded cubic returned >3 roots: {broots:?}"
        );
        tc.event_value("cubic/arb_root_count", croots.len() as f64);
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
            let bound = 1e-7 * max_c * (1.0 + r.abs().powi(3));
            assert!(res <= bound, "cubic residual {res} > {bound} at r={r}");
        }
        let p0 = eval(0.0);
        let p1 = eval(1.0);
        if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
            tc.event("cubic/sign_change_in_unit_interval");
            assert!(
                croots.iter().any(|&r| (-1e-9..=1.0 + 1e-9).contains(&r)),
                "missed sign-change root in [0, 1]: p0={p0}, p1={p1}, roots={croots:?}"
            );
            assert!(
                broots.iter().any(|&r| (-1e-6..=1.0 + 1e-6).contains(&r)),
                "missed bounded sign-change root in [0, 1]: p0={p0}, p1={p1}, broots={broots:?}"
            );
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

        // Quadruple roots have O(eps^(1/4)) ~ 1.2e-4 sensitivity in f64.
        let bounded = solve_quartic_on(a, b, c, d, e, -4.5, 4.5);
        for expected in [r1, r2, r3, r4] {
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= 5e-3),
                "missed planted quartic root {expected} in {roots:?} for ({a}, {b}, {c}, {d}, {e})"
            );
            assert!(
                bounded.iter().any(|&r| (r - expected).abs() <= 5e-3),
                "missed planted bounded quartic root {expected} in {bounded:?} for ({a}, {b}, {c}, {d}, {e})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness & sign-change completeness on [0, 1]
        let ([qa, qb, qc, qd, qe], max_c) = nonzero_poly::<5>(&tc);
        if qa.abs() <= 1e-12 * max_c {
            tc.event("quartic/degenerate_leading");
        }

        let eval = |t: f64| (((qa * t + qb) * t + qc) * t + qd) * t + qe;
        let qroots = solve_quartic(qa, qb, qc, qd, qe);
        let broots = solve_quartic_on(qa, qb, qc, qd, qe, -1e-6, 1.0 + 1e-6);
        assert!(qroots.len() <= 4, "quartic returned >4 roots: {qroots:?}");
        assert!(
            broots.len() <= 4,
            "bounded quartic returned >4 roots: {broots:?}"
        );
        tc.event_value("quartic/arb_root_count", qroots.len() as f64);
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
            let bound = 1e-6 * max_c * (1.0 + r.abs().powi(4));
            assert!(res <= bound, "quartic residual {res} > {bound} at r={r}");
        }
        let p0 = eval(0.0);
        let p1 = eval(1.0);
        if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
            tc.event("quartic/sign_change_in_unit_interval");
            assert!(
                qroots.iter().any(|&r| (-1e-9..=1.0 + 1e-9).contains(&r)),
                "missed sign-change root in [0, 1]: p0={p0}, p1={p1}, roots={qroots:?}"
            );
            assert!(
                broots.iter().any(|&r| (-1e-6..=1.0 + 1e-6).contains(&r)),
                "missed bounded sign-change root in [0, 1]: p0={p0}, p1={p1}, broots={broots:?}"
            );
        }
    }

    #[hegel::test]
    fn solve_bernstein_on_unit_interval_recovers_planted_roots_and_is_sound(tc: TestCase) {
        let scale = nonzero_scale(&tc, 0.1, 20.0);
        let mut planted = smallvec::SmallVec::<[f64; 9]>::new();
        let (deg, tol) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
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
                let r0 = tc.draw(coord(0.0, 1.0));
                planted.push(r0);
                let r1 = if tc.draw(gs::booleans()) {
                    tc.event("bernstein/planted_double_root");
                    r0
                } else {
                    tc.draw(coord(0.0, 1.0))
                };
                planted.push(r1);
                for _ in 2..deg {
                    planted.push(tc.draw(coord(-1.5, 2.5)));
                }
                (deg, 5e-3)
            }
            1 => {
                // Degree-8 with four distinct double roots in [0.05, 0.95] (stresses degree cap).
                tc.event("bernstein/four_double_roots");
                let r0 = tc.draw(coord(0.05, 0.25));
                let r1 = tc.draw(coord(r0 + 0.05, 0.5));
                let r2 = tc.draw(coord(r1 + 0.05, 0.75));
                let r3 = tc.draw(coord(r2 + 0.05, 0.95));
                for r in [r0, r1, r2, r3] {
                    planted.push(r);
                    planted.push(r);
                }
                (8, 5e-3)
            }
            2 => {
                // Degree-8 with two distinct quadruple roots (stresses flat zero-band recovery).
                tc.event("bernstein/two_quadruple_roots");
                let r0 = tc.draw(coord(0.1, 0.45));
                let r1 = tc.draw(coord(r0 + 0.1, 0.9));
                for r in [r0, r1] {
                    for _ in 0..4 {
                        planted.push(r);
                    }
                }
                (8, 5e-3)
            }
            _ => {
                // Degree-9 with an octuple root + nearby simple root (stresses unverified-bracket
                // guard and Wilkinson ε^(1/9) conditioning).
                tc.event("bernstein/octuple_plus_simple");
                let r0 = tc.draw(coord(0.15, 0.85));
                let delta = tc.draw(coord(0.005, 0.08));
                let r1 = if tc.draw(gs::booleans()) {
                    r0 + delta
                } else {
                    r0 - delta
                };
                for _ in 0..8 {
                    planted.push(r0);
                }
                planted.push(r1);
                (9, 2e-2)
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
        for &expected in &planted {
            if (0.0..=1.0).contains(&expected) {
                assert!(
                    roots.iter().any(|&r| (r - expected).abs() <= tol),
                    "missed planted Bernstein root {expected} (deg={deg}) in {roots:?} for {b:?}"
                );
            }
        }

        // Arbitrary Bernstein coefficients of degree 9: soundness & sign-change completeness.
        let (arb, max_c) = nonzero_poly::<10>(&tc);
        let aroots = solve_bernstein_on_unit_interval(&arb);
        tc.event_value("bernstein/arb_deg9_root_count", aroots.len() as f64);
        assert!(
            aroots.len() <= 9,
            "deg-9 Bernstein returned >9 roots: {aroots:?}"
        );
        for &r in &aroots {
            assert!((0.0..=1.0).contains(&r), "root {r} outside [0, 1]");
            let res = eval_bernstein(&arb, r).abs();
            let bound = 1e-6 * max_c;
            assert!(res <= bound, "Bernstein residual {res} > {bound} at r={r}");
        }
        let p0 = eval_bernstein(&arb, 0.0);
        let p1 = eval_bernstein(&arb, 1.0);
        if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
            tc.event("bernstein/sign_change_in_unit_interval");
            assert!(
                !aroots.is_empty(),
                "missed sign-change root in [0, 1]: p0={p0}, p1={p1}"
            );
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
}
