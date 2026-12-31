use smallvec::{SmallVec, smallvec};

use crate::{
    geom::{curves::LineSegment, intersect::Intersections},
    turtle::elements::DrawCommand,
};

/// Parameter tolerance for deduplicating and filtering endpoint intersections in `turtle::elements`.
pub(super) const PARAM_EPSILON: f64 = 1e-6;

impl Intersections<LineSegment> for DrawCommand {
    fn intersections(&self, line: &LineSegment) -> SmallVec<[(f64, f64); 3]> {
        match self {
            DrawCommand::LineTo(l) => l.intersections(line),
            DrawCommand::CubicBezier(cbs) => cbs.intersections(line),
            DrawCommand::QuadraticBezier(qbs) => qbs.intersections(line),
            DrawCommand::Arc(arc) => arc.intersections(line),
        }
    }
}

impl Intersections<DrawCommand> for DrawCommand {
    fn intersections(&self, clip_cmd: &DrawCommand) -> SmallVec<[(f64, f64); 3]> {
        // Fast check
        let b1 = self.bounding_box();
        let b2 = clip_cmd.bounding_box();
        let coord_scale = b1
            .min
            .x
            .abs()
            .max(b1.max.x.abs())
            .max(b1.min.y.abs())
            .max(b1.max.y.abs())
            .max(b2.min.x.abs())
            .max(b2.max.x.abs())
            .max(b2.min.y.abs())
            .max(b2.max.y.abs());
        if !b1.intersects_with_margin(&b2, 16.0 * f64::EPSILON * coord_scale) {
            return smallvec![];
        }

        match (self, clip_cmd) {
            (DrawCommand::CubicBezier(c1), DrawCommand::CubicBezier(c2)) => c1.intersections(c2),
            (DrawCommand::CubicBezier(c), DrawCommand::QuadraticBezier(q)) => c.intersections(q),
            (DrawCommand::QuadraticBezier(q), DrawCommand::CubicBezier(c)) => q.intersections(c),
            (DrawCommand::QuadraticBezier(q1), DrawCommand::QuadraticBezier(q2)) => {
                q1.intersections(q2)
            }
            (DrawCommand::Arc(a1), DrawCommand::Arc(a2)) => a1.intersections(a2),
            (DrawCommand::Arc(a), DrawCommand::CubicBezier(c)) => a.intersections(c),
            (DrawCommand::CubicBezier(c), DrawCommand::Arc(a)) => c.intersections(a),
            (DrawCommand::Arc(a), DrawCommand::QuadraticBezier(q)) => a.intersections(q),
            (DrawCommand::QuadraticBezier(q), DrawCommand::Arc(a)) => q.intersections(a),
            (d1, DrawCommand::LineTo(l2)) => d1.intersections(l2),
            (DrawCommand::LineTo(l1), d2) => d2
                .intersections(l1)
                .into_iter()
                .map(|(t, u)| (u, t))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;
    use crate::{
        geom::{
            curves::LineSegment,
            primitives::{Box2D, Point, vector},
        },
        turtle::elements::test_generators::{coord, draw_command},
    };

    const BOUNDS: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(50.0, 50.0));

    #[hegel::test]
    fn intersections_are_sound_distinct_and_symmetric(tc: TestCase) {
        let [cmd1, cmd2] = tc.draw(gs::arrays(draw_command(BOUNDS)));

        let forward = cmd1.intersections(&cmd2);
        let reverse = cmd2.intersections(&cmd1);

        // Every parameter must lie in [0, 1], and both curves meet at the same point.
        for &(t, u) in &forward {
            assert!((0.0..=1.0).contains(&t), "t out of range: {t}");
            assert!((0.0..=1.0).contains(&u), "u out of range: {u}");
            let p1 = cmd1.sample(t);
            let p2 = cmd2.sample(u);
            assert!(
                (p1 - p2).length() < 1e-4,
                "intersection mismatch at ({t}, {u}): p1={p1:?}, p2={p2:?}, dist={}",
                (p1 - p2).length()
            );
        }

        // Distinctness: no identical duplicate (t, u) pairs.
        for (i, &(t1, u1)) in forward.iter().enumerate() {
            for &(t2, u2) in forward.iter().skip(i + 1) {
                assert!(
                    (t1 - t2).abs() > 1e-12 || (u1 - u2).abs() > 1e-12,
                    "duplicate intersection: ({t1}, {u1}) and ({t2}, {u2})"
                );
            }
        }

        // Symmetry: every interior intersection in forward appears in reverse (and vice versa).
        // Skipped for Bézier-Bézier pairs because fat-line Bézier clipping clips
        // `lhs` against `rhs`'s fat line asymmetrically and can diverge on extreme foldbacks.
        let is_bezier = |cmd: &DrawCommand| {
            matches!(
                cmd,
                DrawCommand::CubicBezier(_) | DrawCommand::QuadraticBezier(_)
            )
        };
        if is_bezier(&cmd1) && is_bezier(&cmd2) {
            return;
        }
        let is_interior = |t: f64, u: f64| {
            let range = PARAM_EPSILON..(1.0 - PARAM_EPSILON);
            range.contains(&t) && range.contains(&u)
        };
        for &(t, u) in &forward {
            if !is_interior(t, u) {
                continue;
            }
            let pt = cmd1.sample(t);
            assert!(
                reverse.iter().any(|&(u2, t2)| {
                    (cmd2.sample(u2) - pt).length() < 1e-4 && (cmd1.sample(t2) - pt).length() < 1e-4
                }),
                "asymmetric intersection ({t}, {u}) at {pt:?}: forward={forward:?}, reverse={reverse:?}"
            );
        }
        for &(u, t) in &reverse {
            if !is_interior(u, t) {
                continue;
            }
            let pt = cmd2.sample(u);
            assert!(
                forward.iter().any(|&(t2, u2)| {
                    (cmd1.sample(t2) - pt).length() < 1e-4 && (cmd2.sample(u2) - pt).length() < 1e-4
                }),
                "asymmetric reverse intersection ({u}, {t}) at {pt:?}: forward={forward:?}, reverse={reverse:?}"
            );
        }
    }

    #[hegel::test]
    fn disjoint_envelopes_have_no_intersections(tc: TestCase) {
        const LEFT: Box2D = Box2D::new(Point::new(-50.0, -50.0), Point::new(-5.0, -5.0));
        const RIGHT: Box2D = Box2D::new(Point::new(5.0, 5.0), Point::new(50.0, 50.0));

        let cmd1 = tc.draw(draw_command(LEFT));
        let cmd2 = tc.draw(draw_command(RIGHT));
        // An upscaled rotated `SvgArc` can bulge outside its endpoint box (`LEFT`/`RIGHT`);
        // ensure the actual command bounding boxes are genuinely disjoint.
        tc.assume(!cmd1.bounding_box().intersects(&cmd2.bounding_box()));
        assert!(cmd1.intersections(&cmd2).is_empty());
    }

    #[hegel::test]
    fn constructed_transverse_crossing_is_found(tc: TestCase) {
        let cmd = tc.draw(draw_command(BOUNDS));
        let t0 = tc.draw(coord(0.15, 0.85));
        let half_len = tc.draw(coord(1.0, 10.0));

        let crossing_point = cmd.sample(t0);
        let tangent = cmd.sample(t0 + 1e-4) - cmd.sample(t0 - 1e-4);
        let tangent_len = tangent.length();
        // Ensure a genuine transverse crossing (away from cusps/zero-velocity points).
        let bbox = cmd.bounding_box();
        let scale = bbox.width().max(bbox.height()).max(1.0);
        tc.assume(tangent_len > 1e-4 * scale);
        let normal = vector(-tangent.y / tangent_len, tangent.x / tangent_len);
        let line = DrawCommand::LineTo(LineSegment {
            from: crossing_point - normal * half_len,
            to: crossing_point + normal * half_len,
        });

        let isects = cmd.intersections(&line);
        assert!(
            isects
                .iter()
                .any(|&(t, u)| (t - t0).abs() < 5e-3 && (u - 0.5).abs() < 1e-3),
            "missed transverse crossing at t0={t0}, point={crossing_point:?} on {cmd:?}; got {isects:?}"
        );
    }
}
