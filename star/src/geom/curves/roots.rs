use core::f64::consts::TAU;

use smallvec::SmallVec;

use crate::geom::primitives::diff_of_products;

/// Solves `a * t^2 + b * t + c = 0` for real roots using Citardauq's formula.
pub(crate) fn solve_quadratic(a: f64, b: f64, c: f64) -> SmallVec<[f64; 2]> {
    let mut roots = SmallVec::new();
    let max_coeff = a.abs().max(b.abs()).max(c.abs());
    if max_coeff == 0.0 {
        return roots;
    }

    if a.abs() <= 1e-14 * max_coeff {
        if b.abs() > 1e-14 * max_coeff {
            roots.push(-c / b);
        }
        return roots;
    }

    let disc = diff_of_products(b, b, 4.0 * a, c);
    if disc < 0.0 {
        // Treat tiny negative roundoff as a double root.
        if disc >= -1e-12 * max_coeff * max_coeff {
            roots.push(-b / (2.0 * a));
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
        if t2.is_finite() && (roots.is_empty() || (t2 - t1).abs() > 1e-12) {
            roots.push(t2);
        }
    }
    roots
}

/// Solves `a * t^3 + b * t^2 + c * t + d = 0` for real roots.
pub(crate) fn solve_cubic(cubic: f64, quad: f64, linear: f64, constant: f64) -> SmallVec<[f64; 3]> {
    let max_coeff = cubic
        .abs()
        .max(quad.abs())
        .max(linear.abs())
        .max(constant.abs());
    if max_coeff == 0.0 {
        return SmallVec::new();
    }

    // Scale to O(1) so intermediate cubes never overflow or underflow.
    let (cubic, quad, linear, constant) = (
        cubic / max_coeff,
        quad / max_coeff,
        linear / max_coeff,
        constant / max_coeff,
    );

    // Degenerate leading coefficient: fall back to the quadratic approximation.
    let mut candidates = SmallVec::<[f64; 3]>::new();
    if cubic.abs() <= 1e-6 {
        for root in solve_quadratic(quad, linear, constant) {
            candidates.push(root);
        }
        // Also check the large root ~ -quad/cubic if it could be relevant (rarely in [0, 1]).
        if cubic != 0.0 && quad != 0.0 {
            let far = -quad / cubic;
            if far.abs() < 1e4 {
                candidates.push(far);
            }
        }
    } else {
        // Depressed cubic y^3 + depressed_p*y + depressed_q = 0 where t = y - bn/3.
        let bn = quad / cubic;
        let cn = linear / cubic;
        let dn = constant / cubic;
        let shift = bn / 3.0;
        let depressed_p = cn - bn * bn / 3.0;
        let depressed_q = (2.0 * bn * bn * bn - 9.0 * bn * cn + 27.0 * dn) / 27.0;

        let half_q = 0.5 * depressed_q;
        let third_p = depressed_p / 3.0;
        let disc = half_q * half_q + third_p * third_p * third_p;

        if disc > 0.0 {
            let sqrt_disc = disc.sqrt();
            // Pick the larger-magnitude branch of -half_q ± sqrt_disc.
            let cbrt_u = (-half_q - sqrt_disc.copysign(half_q)).cbrt();
            let cbrt_v = if cbrt_u == 0.0 {
                0.0
            } else {
                -third_p / cbrt_u
            };
            candidates.push(cbrt_u + cbrt_v - shift);
        } else if disc == 0.0 {
            if half_q == 0.0 {
                candidates.push(-shift);
            } else {
                let cbrt_u = (-half_q).cbrt();
                candidates.push(2.0 * cbrt_u - shift);
                candidates.push(-cbrt_u - shift);
            }
        } else {
            // Three distinct real roots (casus irreducibilis).
            let radius = (-third_p).sqrt();
            let cos_arg = (-half_q / (radius * radius * radius)).clamp(-1.0, 1.0);
            let theta = cos_arg.acos();
            let two_r = 2.0 * radius;
            candidates.push(two_r * (theta / 3.0).cos() - shift);
            candidates.push(two_r * ((theta + TAU) / 3.0).cos() - shift);
            candidates.push(two_r * ((theta + 2.0 * TAU) / 3.0).cos() - shift);
        }
    }

    // Polish each root with Horner 1D Newton-Raphson and deduplicate.
    let mut roots = SmallVec::new();
    for mut root in candidates {
        if !root.is_finite() {
            continue;
        }
        for _ in 0..6 {
            let value = ((cubic * root + quad) * root + linear) * root + constant;
            let deriv = (3.0 * cubic * root + 2.0 * quad) * root + linear;
            if deriv == 0.0 {
                break;
            }
            let step = value / deriv;
            let next_root = root - step;
            let next_value =
                ((cubic * next_root + quad) * next_root + linear) * next_root + constant;
            if next_value.abs() < value.abs() {
                root = next_root;
            } else {
                break;
            }
            if step.abs() <= 1e-14 * root.abs().max(1.0) {
                break;
            }
        }
        if !roots
            .iter()
            .any(|&existing: &f64| (existing - root).abs() <= 1e-11)
        {
            roots.push(root);
        }
    }

    roots
}
