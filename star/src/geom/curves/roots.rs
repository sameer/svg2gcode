//! Real polynomial root solvers used by curve intersections and bounding-box extrema.
//!
//! Three solver families are provided, chosen by domain and degree:
//! - **Degree 2 on `ℝ`** ([`solve_quadratic`]): Citardauq's cancellation-free quadratic formula
//!   using Kahan 2-FMA [`diff_of_products`].
//! - **Degrees 3–4 on `ℝ` and ≤ 6 on `[0, 1]`** ([`solve_cubic`], [`solve_quartic`],
//!   [`solve_poly_on_unit_interval`]): recursive Rolle's-theorem partitioning at derivative
//!   extrema followed by safeguarded Newton-bisection (`rtsafe`).
//! - **Degrees ≤ 9 on `[0, 1]` in Bernstein basis** ([`solve_bernstein_on_unit_interval`]):
//!   Farouki–Rajan Bernstein arithmetic + iterative de Casteljau subdivision + Descartes'
//!   variation-diminishing rule, avoiding power-basis ill-conditioning on Bézout resultants.

use smallvec::SmallVec;

use crate::geom::primitives::diff_of_products;

/// Relative leading-coefficient threshold below which a normalized `O(1)` polynomial drops degree
/// (`64 * ε ≈ 1.4e-14`).
const DEGENERATE_COEFF_TOL: f64 = 64.0 * f64::EPSILON;

/// Residual floor for accepting a tangential (zero-derivative) or boundary root on a normalized
/// `O(1)` polynomial (`4.5e4 * ε ≈ 1e-11`, comfortably above `O(deg * ε)` Horner/de Casteljau
/// evaluation noise while staying far below `PARAM_EPSILON`).
const NORMALIZED_ZERO_TOL: f64 = 4.5e4 * f64::EPSILON;

/// Tighter zero threshold (`64 * ε ≈ 1.4e-14`) for detecting a root landing directly on an
/// exact de Casteljau dyadic split point.
const SPLIT_ZERO_TOL: f64 = 64.0 * f64::EPSILON;

/// Relative deduplication distance between distinct roots (`4.5e4 * ε ≈ 1e-11`).
const ROOT_DEDUP_TOL: f64 = 4.5e4 * f64::EPSILON;

/// Bracket convergence tolerance for `rtsafe` (`4 * ε ≈ 8.9e-16`, within 2 ULPs of the root).
const BRACKET_REL_TOL: f64 = 4.0 * f64::EPSILON;

/// Solves `a * t^2 + b * t + c = 0` for real roots using Citardauq's formula.
pub(crate) fn solve_quadratic(a: f64, b: f64, c: f64) -> SmallVec<[f64; 2]> {
    let mut roots = SmallVec::new();
    let max_coeff = a.abs().max(b.abs()).max(c.abs());
    if max_coeff == 0.0 {
        return roots;
    }

    if a.abs() <= DEGENERATE_COEFF_TOL * max_coeff {
        if b.abs() > DEGENERATE_COEFF_TOL * max_coeff {
            roots.push(-c / b);
        }
        return roots;
    }

    let disc = diff_of_products(b, b, 4.0 * a, c);
    if disc < 0.0 {
        // Treat tiny negative roundoff (`~4096 * ε`) as a double root only if the residual vanishes.
        if disc >= -(4096.0 * f64::EPSILON) * max_coeff * max_coeff {
            let r = -b / (2.0 * a);
            let res = ((a * r + b) * r + c).abs();
            if res <= 1e-9 * max_coeff * (1.0 + r * r) {
                roots.push(r);
            }
        }
        return roots;
    }

    let sqrt_disc = disc.sqrt();
    let q = -0.5 * (b + sqrt_disc.copysign(b));
    let t1 = q / a;
    if t1.is_finite() {
        roots.push(t1);
    }
    if q != 0.0 {
        let t2 = c / q;
        if t2.is_finite() && (roots.is_empty() || (t2 - t1).abs() > 4096.0 * f64::EPSILON) {
            roots.push(t2);
        }
    }
    roots
}

/// Bracketed Newton-bisection on `[lo, hi]` where `eval(lo)` and `eval(hi)` have opposite signs.
fn solve_bracket(
    eval: impl Fn(f64) -> f64,
    deriv: impl Fn(f64) -> f64,
    mut lo: f64,
    mut hi: f64,
) -> f64 {
    let mut v_lo = eval(lo);
    let v_hi = eval(hi);
    if v_lo == 0.0 {
        return lo;
    }
    if v_hi == 0.0 {
        return hi;
    }
    let mut mid = f64::midpoint(lo, hi);
    let mut stalled = false;
    for _ in 0..128 {
        let val = eval(mid);
        let width = hi - lo;
        if val == 0.0 || width <= BRACKET_REL_TOL * lo.abs().max(hi.abs()).max(1.0) {
            return mid;
        }
        if (val > 0.0) == (v_lo > 0.0) {
            lo = mid;
            v_lo = val;
        } else {
            hi = mid;
        }
        let new_width = hi - lo;
        // Standard safeguarded Newton-bisection (rtsafe): if a Newton step failed to
        // halve the bracket width, force a bisection step so convergence is at least
        // as fast as bisection globally while staying quadratic near the root.
        if stalled && new_width > 0.5 * width {
            mid = f64::midpoint(lo, hi);
            stalled = false;
            continue;
        }
        let dv = deriv(mid);
        let newton = if dv == 0.0 { f64::NAN } else { mid - val / dv };
        if newton > lo && newton < hi {
            mid = newton;
            stalled = new_width > 0.5 * width;
        } else {
            mid = f64::midpoint(lo, hi);
            stalled = false;
        }
    }
    mid
}

/// Expands from `start` in `dir` (`-1.0` or `+1.0`) until `eval` changes sign.
fn bracket_ray(eval: impl Fn(f64) -> f64, start: f64, dir: f64) -> Option<(f64, f64)> {
    let v_start = eval(start);
    let mut step = start.abs().max(1.0);
    let mut prev = start;
    for _ in 0..100 {
        let next = start + dir * step;
        if !next.is_finite() {
            return None;
        }
        let v_next = eval(next);
        if v_next == 0.0 || (v_next > 0.0) != (v_start > 0.0) {
            return Some(if dir < 0.0 {
                (next, prev)
            } else {
                (prev, next)
            });
        }
        prev = next;
        step *= 2.0;
    }
    None
}

/// Solves `a * t^3 + b * t^2 + c * t + d = 0` for real roots by partitioning `ℝ` into
/// monotonic intervals at the derivative's roots and solving each sign change with
/// bracketed Newton-bisection.
pub(crate) fn solve_cubic(cubic: f64, quad: f64, linear: f64, constant: f64) -> SmallVec<[f64; 3]> {
    let max_coeff = cubic
        .abs()
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == 0.0 {
        return SmallVec::new();
    }

    // Scale to O(1) and orient so `c3 >= 0` (so p(-∞) = -∞ and p(+∞) = +∞).
    let sign = if cubic < 0.0 { -1.0 } else { 1.0 };
    let inv = sign / max_coeff;
    let (c3, c2, c1, c0) = (cubic * inv, quad * inv, linear * inv, constant * inv);

    if c3 <= DEGENERATE_COEFF_TOL {
        return solve_quadratic(c2, c1, c0).into_iter().collect();
    }

    let eval = |t: f64| ((c3 * t + c2) * t + c1) * t + c0;
    let deriv = |t: f64| (3.0 * c3 * t + 2.0 * c2) * t + c1;

    let mut roots = SmallVec::<[f64; 3]>::new();
    let mut push_root = |r: f64| {
        if r.is_finite()
            && !roots
                .iter()
                .any(|&existing| (existing - r).abs() <= ROOT_DEDUP_TOL * r.abs().max(1.0))
        {
            roots.push(r);
        }
    };

    // Extrema of p(t) are roots of p'(t) = 3*c3*t^2 + 2*c2*t + c1 = 0.
    let mut extrema = solve_quadratic(3.0 * c3, 2.0 * c2, c1);
    if let [e0, e1] = extrema.as_mut_slice()
        && *e0 > *e1
    {
        core::mem::swap(e0, e1);
    }

    if let &[e1, e2] = extrema.as_slice() {
        // Since c3 > 0, e1 is the local maximum and e2 is the local minimum.
        let v1 = eval(e1);
        let v2 = eval(e2);
        let tol1 = NORMALIZED_ZERO_TOL * (1.0 + e1.abs().powi(3));
        let tol2 = NORMALIZED_ZERO_TOL * (1.0 + e2.abs().powi(3));

        if v1 > 0.0 {
            if let Some((lo, hi)) = bracket_ray(eval, e1, -1.0) {
                push_root(solve_bracket(eval, deriv, lo, hi));
            }
        } else if v1.abs() <= tol1 {
            push_root(e1);
        }

        if v1 > 0.0 && v2 < 0.0 {
            push_root(solve_bracket(eval, deriv, e1, e2));
        }

        if v2 < 0.0 {
            if let Some((lo, hi)) = bracket_ray(eval, e2, 1.0) {
                push_root(solve_bracket(eval, deriv, lo, hi));
            }
        } else if v2.abs() <= tol2 {
            push_root(e2);
        }
    } else {
        // Strictly monotonic on ℝ: unique real root.
        let inflection = -c2 / (3.0 * c3);
        let v_inf = eval(inflection);
        if v_inf == 0.0 {
            push_root(inflection);
        } else {
            let dir = if v_inf > 0.0 { -1.0 } else { 1.0 };
            if let Some((lo, hi)) = bracket_ray(eval, inflection, dir) {
                push_root(solve_bracket(eval, deriv, lo, hi));
            }
        }
    }

    roots
}

/// Solves `c4 * t^4 + c3 * t^3 + c2 * t^2 + c1 * t + c0 = 0` for real roots by partitioning `ℝ`
/// into monotonic intervals at the cubic derivative's roots and solving each sign change with
/// bracketed Newton-bisection.
pub(crate) fn solve_quartic(
    quartic: f64,
    cubic: f64,
    quad: f64,
    linear: f64,
    constant: f64,
) -> SmallVec<[f64; 4]> {
    let max_coeff = quartic
        .abs()
        .max(cubic.abs())
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == 0.0 {
        return SmallVec::new();
    }

    // Scale to O(1) and orient so `c4 >= 0` (so p(±∞) = +∞).
    let sign = if quartic < 0.0 { -1.0 } else { 1.0 };
    let inv = sign / max_coeff;
    let (c4, c3, c2, c1, c0) = (
        quartic * inv,
        cubic * inv,
        quad * inv,
        linear * inv,
        constant * inv,
    );

    if c4 <= DEGENERATE_COEFF_TOL {
        return solve_cubic(c3, c2, c1, c0).into_iter().collect();
    }

    let eval = |t: f64| (((c4 * t + c3) * t + c2) * t + c1) * t + c0;
    let deriv = |t: f64| ((4.0 * c4 * t + 3.0 * c3) * t + 2.0 * c2) * t + c1;

    let mut roots = SmallVec::<[f64; 4]>::new();
    let mut push_root = |r: f64| {
        if r.is_finite()
            && !roots
                .iter()
                .any(|&existing| (existing - r).abs() <= ROOT_DEDUP_TOL * r.abs().max(1.0))
        {
            roots.push(r);
        }
    };

    let mut extrema = solve_cubic(4.0 * c4, 3.0 * c3, 2.0 * c2, c1);
    extrema.sort_by(f64::total_cmp);

    let vals: SmallVec<[f64; 3]> = extrema.iter().map(|&e| eval(e)).collect();
    let mut crossed: SmallVec<[bool; 3]> = SmallVec::from_elem(false, extrema.len());

    if let (Some(&first), Some(&v_first)) = (extrema.first(), vals.first())
        && v_first < 0.0
    {
        if let Some(c) = crossed.first_mut() {
            *c = true;
        }
        if let Some((lo, hi)) = bracket_ray(eval, first, -1.0) {
            push_root(solve_bracket(eval, deriv, lo, hi));
        }
    }

    for i in 0..extrema.len().saturating_sub(1) {
        if let (Some(&e1), Some(&e2), Some(&v1), Some(&v2)) = (
            extrema.get(i),
            extrema.get(i + 1),
            vals.get(i),
            vals.get(i + 1),
        ) && ((v1 > 0.0 && v2 < 0.0) || (v1 < 0.0 && v2 > 0.0))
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
        && v_last < 0.0
    {
        if let Some(c) = crossed.last_mut() {
            *c = true;
        }
        if let Some((lo, hi)) = bracket_ray(eval, last, 1.0) {
            push_root(solve_bracket(eval, deriv, lo, hi));
        }
    }

    // Only emit an extremum as a tangential (even-multiplicity) root if neither adjacent
    // interval already crossed zero there.
    for ((&ext, &v), &was_crossed) in extrema.iter().zip(&vals).zip(&crossed) {
        let tol = NORMALIZED_ZERO_TOL * (1.0 + ext.abs().powi(4));
        if !was_crossed && v.abs() <= tol {
            push_root(ext);
        }
    }

    roots
}

/// Evaluates `coeffs[0] + coeffs[1]*t + ... + coeffs[n]*t^n` via Horner's method.
fn eval_poly(coeffs: &[f64], t: f64) -> f64 {
    coeffs.iter().rev().fold(0.0, |acc, &c| acc * t + c)
}

/// Evaluates the derivative of `coeffs` at `t` via Horner's method.
fn eval_poly_deriv(coeffs: &[f64], t: f64) -> f64 {
    coeffs
        .iter()
        .enumerate()
        .skip(1)
        .rev()
        .fold(0.0, |acc, (k, &c)| acc * t + (k as f64) * c)
}

/// Solves `coeffs[0] + coeffs[1]*t + ... + coeffs[n]*t^n = 0` for all real roots in `[0, 1]`
/// using recursive Rolle's-theorem monotonic partitioning and bracketed Newton-bisection.
pub(crate) fn solve_poly_on_unit_interval(coeffs: &[f64]) -> SmallVec<[f64; 6]> {
    let max_coeff = coeffs.iter().map(|c| c.abs()).fold(0.0_f64, f64::max);
    if max_coeff == 0.0 {
        return SmallVec::new();
    }

    // Normalize and trim leading near-zero terms.
    let mut norm: SmallVec<[f64; 7]> = coeffs.iter().map(|&c| c / max_coeff).collect();
    while norm.len() > 1
        && norm
            .last()
            .is_some_and(|&c| c.abs() <= DEGENERATE_COEFF_TOL)
    {
        norm.pop();
    }

    let mut roots = SmallVec::<[f64; 6]>::new();
    let mut push_root = |r: f64| {
        if r.is_finite()
            && (-1e-12..=1.0 + 1e-12).contains(&r)
            && !roots
                .iter()
                .any(|&existing| (existing - r.clamp(0.0, 1.0)).abs() <= 1e-10)
        {
            roots.push(r.clamp(0.0, 1.0));
        }
    };

    match norm.as_slice() {
        [] | [_] => return roots,
        &[c0, c1] => {
            push_root(-c0 / c1);
            return roots;
        }
        &[c0, c1, c2] => {
            for r in solve_quadratic(c2, c1, c0) {
                push_root(r);
            }
            return roots;
        }
        &[c0, c1, c2, c3] => {
            for r in solve_cubic(c3, c2, c1, c0) {
                push_root(r);
            }
            return roots;
        }
        _ => {}
    }

    let dcoeffs: SmallVec<[f64; 6]> = norm
        .iter()
        .enumerate()
        .skip(1)
        .map(|(k, &c)| (k as f64) * c)
        .collect();
    let mut extrema = solve_poly_on_unit_interval(&dcoeffs);
    extrema.sort_by(f64::total_cmp);

    let mut stops = SmallVec::<[f64; 8]>::new();
    stops.push(0.0);
    for e in extrema {
        if e > 0.0 && e < 1.0 {
            stops.push(e);
        }
    }
    stops.push(1.0);

    let eval = |t: f64| eval_poly(&norm, t);
    let deriv = |t: f64| eval_poly_deriv(&norm, t);

    let vals: SmallVec<[f64; 8]> = stops.iter().map(|&s| eval(s)).collect();
    let mut crossed: SmallVec<[bool; 8]> = SmallVec::from_elem(false, stops.len());

    for i in 0..stops.len().saturating_sub(1) {
        if let (Some(&a), Some(&b), Some(&va), Some(&vb)) =
            (stops.get(i), stops.get(i + 1), vals.get(i), vals.get(i + 1))
            && ((va > 0.0 && vb < 0.0) || (va < 0.0 && vb > 0.0))
        {
            if let Some(c) = crossed.get_mut(i) {
                *c = true;
            }
            if let Some(c) = crossed.get_mut(i + 1) {
                *c = true;
            }
            push_root(solve_bracket(eval, deriv, a, b));
        }
    }

    for ((&s, &v), &was_crossed) in stops.iter().zip(&vals).zip(&crossed) {
        if !was_crossed && v.abs() <= NORMALIZED_ZERO_TOL {
            push_root(s);
        }
    }

    roots.sort_by(f64::total_cmp);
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
pub(crate) fn eval_bernstein(coeffs: &[f64], t: f64) -> f64 {
    let n = coeffs.len();
    if n == 0 {
        return 0.0;
    }
    let mut work = [0.0; 10];
    let len = n.min(10);
    if let Some(dst) = work.get_mut(..len)
        && let Some(src) = coeffs.get(..len)
    {
        dst.copy_from_slice(src);
    }
    let one_minus_t = 1.0 - t;
    for level in 1..len {
        for i in 0..(len - level) {
            if let (Some(&a), Some(&b)) = (work.get(i), work.get(i + 1))
                && let Some(slot) = work.get_mut(i)
            {
                *slot = one_minus_t * a + t * b;
            }
        }
    }
    work[0]
}

/// Evaluates the derivative of a Bernstein polynomial of degree `coeffs.len() - 1 <= 9` at `t`.
fn eval_bernstein_deriv(coeffs: &[f64], t: f64) -> f64 {
    let n = coeffs.len();
    if n <= 1 {
        return 0.0;
    }
    let deg = (n - 1) as f64;
    let mut diff = [0.0; 9];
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
fn split_bernstein_half(coeffs: &[f64]) -> (SmallVec<[f64; 10]>, SmallVec<[f64; 10]>) {
    let n = coeffs.len();
    let mut work: SmallVec<[f64; 10]> = SmallVec::from_slice(coeffs);
    let mut left: SmallVec<[f64; 10]> = SmallVec::with_capacity(n);
    let mut right: SmallVec<[f64; 10]> = SmallVec::from_elem(0.0, n);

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
                *slot = f64::midpoint(a, b);
            }
        }
    }
    (left, right)
}

/// Multiplies two Bernstein polynomials of degrees `deg_a` and `deg_b` (`deg_a + deg_b <= 9`)
/// in Bernstein basis (Farouki & Rajan 1988).
pub(crate) fn bernstein_mul(lhs: &[f64], rhs: &[f64]) -> SmallVec<[f64; 10]> {
    if lhs.is_empty() || rhs.is_empty() {
        return SmallVec::new();
    }
    let deg_a = lhs.len() - 1;
    let deg_b = rhs.len() - 1;
    let deg = deg_a + deg_b;
    let mut out = SmallVec::from_elem(0.0, deg + 1);
    for (i, &ai) in lhs.iter().enumerate() {
        let cm_i = binom(deg_a, i);
        for (j, &bj) in rhs.iter().enumerate() {
            if let Some(slot) = out.get_mut(i + j) {
                *slot += cm_i * binom(deg_b, j) * ai * bj;
            }
        }
    }
    for (k, slot) in out.iter_mut().enumerate() {
        let coeff = binom(deg, k);
        if coeff > 0.0 {
            *slot /= coeff;
        }
    }
    out
}

/// Degree-elevates a Bernstein polynomial to `target_deg` (`>= coeffs.len() - 1`).
pub(crate) fn bernstein_elevate(coeffs: &[f64], target_deg: usize) -> SmallVec<[f64; 10]> {
    let mut cur: SmallVec<[f64; 10]> = SmallVec::from_slice(coeffs);
    if cur.is_empty() {
        return cur;
    }
    while cur.len() - 1 < target_deg {
        let d = cur.len() - 1;
        let next_d = (d + 1) as f64;
        let mut next = SmallVec::with_capacity(d + 2);
        if let Some(&first) = cur.first() {
            next.push(first);
        }
        for k in 1..=d {
            if let (Some(&prev), Some(&curr)) = (cur.get(k - 1), cur.get(k)) {
                let alpha = (k as f64) / next_d;
                next.push(alpha * prev + (1.0 - alpha) * curr);
            }
        }
        if let Some(&last) = cur.last() {
            next.push(last);
        }
        cur = next;
    }
    cur
}

/// Counts sign variations in a slice, ignoring exact zeros.
fn sign_variations(coeffs: &[f64]) -> usize {
    let mut variations = 0;
    let mut prev_sign = 0_i8;
    for &c in coeffs {
        let s = if c > 0.0 {
            1
        } else if c < 0.0 {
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
pub(crate) fn solve_bernstein_on_unit_interval(coeffs: &[f64]) -> SmallVec<[f64; 9]> {
    let mut roots = SmallVec::<[f64; 9]>::new();
    if coeffs.len() < 2 {
        return roots;
    }

    let max_abs = coeffs.iter().map(|c| c.abs()).fold(0.0_f64, f64::max);
    if max_abs == 0.0 || !max_abs.is_finite() {
        return roots;
    }

    let norm: SmallVec<[f64; 10]> = coeffs.iter().map(|&c| c / max_abs).collect();
    let eval = |t: f64| eval_bernstein(&norm, t);
    let deriv = |t: f64| eval_bernstein_deriv(&norm, t);

    let mut push_root = |r: f64| {
        if r.is_finite() && (-1e-12..=1.0 + 1e-12).contains(&r) {
            let clamped = r.clamp(0.0, 1.0);
            if !roots
                .iter()
                .any(|&existing| (existing - clamped).abs() <= 1e-9)
            {
                roots.push(clamped);
            }
        }
    };

    if let Some(&first) = norm.first()
        && first.abs() <= NORMALIZED_ZERO_TOL
    {
        push_root(0.0);
    }
    if let Some(&last) = norm.last()
        && last.abs() <= NORMALIZED_ZERO_TOL
    {
        push_root(1.0);
    }

    type BernsteinWorkItem = (f64, f64, SmallVec<[f64; 10]>);
    let mut stack: SmallVec<[BernsteinWorkItem; 64]> = SmallVec::new();
    stack.push((0.0, 1.0, norm.clone()));

    while let Some((lo, hi, b)) = stack.pop() {
        let Some(&b0) = b.first() else {
            continue;
        };
        let Some(&bn) = b.last() else {
            continue;
        };
        let variations = sign_variations(&b);
        let min_abs = b.iter().map(|c| c.abs()).fold(f64::INFINITY, f64::min);

        if variations == 0 {
            if min_abs > NORMALIZED_ZERO_TOL {
                continue;
            }
            // Check derivative sign variations first: if p is monotonic on [lo, hi] (even on a
            // flat tail like (1 - t)^9 near 1.0), only the endpoint can be a root; if p has a
            // unique extremum (e.g. (t - r)^4), bisect p'(t) = 0 directly without subdividing.
            let mut db = SmallVec::<[f64; 9]>::new();
            for pair in b.windows(2) {
                if let [a, c] = *pair {
                    db.push(c - a);
                }
            }
            let d_vars = sign_variations(&db);
            let check_global_endpoints = |push: &mut dyn FnMut(f64)| {
                if lo <= 0.0 && b0.abs() <= NORMALIZED_ZERO_TOL {
                    push(0.0);
                }
                if hi >= 1.0 && bn.abs() <= NORMALIZED_ZERO_TOL {
                    push(1.0);
                }
            };
            if d_vars == 0 {
                check_global_endpoints(&mut push_root);
                continue;
            }
            if d_vars == 1
                && let (Some(&d0), Some(&dn)) = (db.first(), db.last())
                && d0 * dn < 0.0
            {
                let d_eval = |t: f64| eval_bernstein_deriv(&norm, t);
                let (mut a, mut c) = (lo, hi);
                let mut da = d_eval(a);
                let dc = d_eval(c);
                if (da > 0.0 && dc < 0.0) || (da < 0.0 && dc > 0.0) {
                    for _ in 0..56 {
                        let m = f64::midpoint(a, c);
                        if m <= a || m >= c {
                            break;
                        }
                        let dm = d_eval(m);
                        if (da > 0.0 && dm < 0.0) || (da < 0.0 && dm > 0.0) {
                            c = m;
                        } else {
                            a = m;
                            da = dm;
                        }
                    }
                    let ext = f64::midpoint(a, c);
                    if eval(ext).abs() <= 10.0 * NORMALIZED_ZERO_TOL {
                        push_root(ext);
                    }
                }
                check_global_endpoints(&mut push_root);
                continue;
            }
            let max_sub = b.iter().map(|c| c.abs()).fold(0.0_f64, f64::max);
            if max_sub <= NORMALIZED_ZERO_TOL || hi - lo <= 1e-9 {
                let mid = f64::midpoint(lo, hi);
                if eval(mid).abs() <= 10.0 * NORMALIZED_ZERO_TOL {
                    push_root(mid);
                }
                continue;
            }
        } else if variations == 1 && b0 * bn < 0.0 {
            // Descartes' rule guarantees a unique odd-multiplicity root in (lo, hi).
            push_root(solve_bracket(eval, deriv, lo, hi));
            continue;
        } else if hi - lo <= 1e-9 {
            let mid = f64::midpoint(lo, hi);
            let mut best_t = mid;
            let mut best_val = eval(mid).abs();
            for cand in [lo, hi] {
                let v = eval(cand).abs();
                if v < best_val {
                    best_val = v;
                    best_t = cand;
                }
            }
            if best_val <= 100.0 * NORMALIZED_ZERO_TOL {
                push_root(best_t);
            }
            continue;
        }

        let mid = f64::midpoint(lo, hi);
        if mid <= lo || mid >= hi {
            if eval(lo).abs() <= 100.0 * NORMALIZED_ZERO_TOL {
                push_root(lo);
            }
            continue;
        }
        let (left, right) = split_bernstein_half(&b);
        // Check if `mid` itself is a root (odd or even multiplicity) using the exact
        // left/right Bernstein control polygons, without firing on monotone flat tails.
        if let Some(&b_mid) = left.last()
            && b_mid.abs() <= SPLIT_ZERO_TOL
            && let Some(&left_near) = left
                .iter()
                .rev()
                .skip(1)
                .find(|&&c| (c - b_mid).abs() > SPLIT_ZERO_TOL)
            && let Some(&right_near) = right
                .iter()
                .skip(1)
                .find(|&&c| (c - b_mid).abs() > SPLIT_ZERO_TOL)
        {
            let crosses = left_near * right_near < 0.0;
            let extremum = (left_near - b_mid) * (right_near - b_mid) > 0.0;
            if crosses || extremum {
                push_root(mid);
            }
        }
        stack.push((mid, hi, right));
        stack.push((lo, mid, left));
    }

    roots.sort_by(f64::total_cmp);
    roots
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::{
        bernstein_mul, eval_bernstein, solve_bernstein_on_unit_interval, solve_cubic,
        solve_poly_on_unit_interval, solve_quadratic, solve_quartic,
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
        for expected in [r1, r2, r3] {
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= 1e-3),
                "missed planted cubic root {expected} in {roots:?} for ({a}, {b}, {c}, {d})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness & sign-change completeness on [0, 1]
        let ([ca, cb, cc, cd], max_c) = nonzero_poly::<4>(&tc);
        if ca.abs() <= 1e-12 * max_c {
            tc.event("cubic/degenerate_leading");
        }

        let eval = |t: f64| ((ca * t + cb) * t + cc) * t + cd;
        let croots = solve_cubic(ca, cb, cc, cd);
        assert!(croots.len() <= 3, "cubic returned >3 roots: {croots:?}");
        tc.event_value("cubic/arb_root_count", croots.len() as f64);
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
        for expected in [r1, r2, r3, r4] {
            assert!(
                roots.iter().any(|&r| (r - expected).abs() <= 5e-3),
                "missed planted quartic root {expected} in {roots:?} for ({a}, {b}, {c}, {d}, {e})"
            );
        }

        // Arbitrary & log-scale coefficients: residual soundness & sign-change completeness on [0, 1]
        let ([qa, qb, qc, qd, qe], max_c) = nonzero_poly::<5>(&tc);
        if qa.abs() <= 1e-12 * max_c {
            tc.event("quartic/degenerate_leading");
        }

        let eval = |t: f64| (((qa * t + qb) * t + qc) * t + qd) * t + qe;
        let qroots = solve_quartic(qa, qb, qc, qd, qe);
        assert!(qroots.len() <= 4, "quartic returned >4 roots: {qroots:?}");
        tc.event_value("quartic/arb_root_count", qroots.len() as f64);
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
        }
    }

    #[hegel::test]
    fn solve_poly_on_unit_interval_recovers_planted_roots_and_is_sound(tc: TestCase) {
        // Degree 6 polynomial with planted roots in [0, 1] (matching Arc × CubicBezier).
        let scale = nonzero_scale(&tc, 0.1, 20.0);
        let r1 = tc.draw(coord(0.0, 1.0));
        let r2 = tc.draw(coord(0.0, 1.0));
        let r3 = tc.draw(coord(0.0, 1.0));
        let r4 = tc.draw(coord(-2.0, 3.0));
        let r5 = tc.draw(coord(-2.0, 3.0));
        let r6 = tc.draw(coord(-2.0, 3.0));
        let planted = [r1, r2, r3, r4, r5, r6];

        // Multiply out scale * prod(t - ri) in ascending power order.
        let mut coeffs = [0.0; 7];
        coeffs[0] = scale;
        for (deg, &ri) in planted.iter().enumerate() {
            for k in (1..=deg + 1).rev() {
                if let Some(&prev) = coeffs.get(k - 1)
                    && let Some(curr) = coeffs.get_mut(k)
                {
                    *curr = prev - ri * *curr;
                }
            }
            coeffs[0] *= -ri;
        }

        let roots = solve_poly_on_unit_interval(&coeffs);
        let in_unit_count = planted
            .iter()
            .filter(|&&r| (0.0..=1.0).contains(&r))
            .count();
        tc.event_value("poly6/planted_unit_roots", in_unit_count as f64);
        for &expected in &planted {
            if (0.0..=1.0).contains(&expected) {
                assert!(
                    roots.iter().any(|&r| (r - expected).abs() <= 5e-3),
                    "missed planted unit-interval root {expected} in {roots:?} for {coeffs:?}"
                );
            }
        }

        // Arbitrary degree-6 polynomial: residual soundness & sign-change completeness on [0, 1].
        let (arb, max_c) = nonzero_poly::<7>(&tc);

        let eval = |t: f64| arb.iter().rev().fold(0.0, |acc, &c| acc * t + c);
        let aroots = solve_poly_on_unit_interval(&arb);
        assert!(
            aroots.len() <= 6,
            "degree-6 poly returned >6 roots: {aroots:?}"
        );
        tc.event_value("poly6/arb_unit_root_count", aroots.len() as f64);
        for &r in &aroots {
            assert!((0.0..=1.0).contains(&r), "root {r} outside [0, 1]");
            let res = eval(r).abs();
            let bound = 1e-6 * max_c;
            assert!(
                res <= bound,
                "unit-interval poly residual {res} > {bound} at r={r}"
            );
        }
        let p0 = eval(0.0);
        let p1 = eval(1.0);
        if p0 * p1 < 0.0 && p0.abs() > 1e-9 * max_c && p1.abs() > 1e-9 * max_c {
            tc.event("poly6/sign_change_in_unit_interval");
            assert!(
                !aroots.is_empty(),
                "missed sign-change root in [0, 1]: p0={p0}, p1={p1}"
            );
        }
    }

    #[hegel::test]
    fn solve_bernstein_on_unit_interval_recovers_planted_roots_and_is_sound(tc: TestCase) {
        // Test degree 4, 6, and 9 Bernstein polynomials (matching Quad×Quad, Quad×Cubic, Cubic×Cubic).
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

        let scale = nonzero_scale(&tc, 0.1, 20.0);
        let mut planted = smallvec::SmallVec::<[f64; 9]>::new();
        // Plant at least 2 roots in [0, 1] (including occasional exact double root),
        // and the remaining roots in [-1.5, 2.5].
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

        // Build exact Bernstein form of scale * prod(t - ri):
        // linear factor (t - r) in Bernstein basis on [0, 1] is [-r, 1 - r].
        let mut b = smallvec::SmallVec::<[f64; 10]>::from_slice(&[scale]);
        for &ri in &planted {
            b = bernstein_mul(&b, &[-ri, 1.0 - ri]);
        }

        let roots = solve_bernstein_on_unit_interval(&b);
        for &expected in &planted {
            if (0.0..=1.0).contains(&expected) {
                assert!(
                    roots.iter().any(|&r| (r - expected).abs() <= 5e-3),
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
}
