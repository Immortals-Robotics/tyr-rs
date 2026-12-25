//! Where the edges of two shapes cross. For "does it touch", use the shape's own
//! `hits_segment`, which is cheaper.
//!
//! Points come in the order in which the line's direction, or the segment from its start,
//! reaches them, so `.first()` is the entry. A miss by less than [`TOUCH_MM`] still counts.

use glam::Vec2;

use super::TOUCH_MM;
use super::shapes::{Circle, Line, Rect, Segment};
use crate::containers::FixedVec;

/// Sine of the angle below which two lines count as parallel. Across ten metres, more than
/// the length of any field half, such lines drift apart by one millimetre.
const PARALLEL_SIN: f32 = 1e-4;

/// `None` when the lines are parallel, coincident ones included.
pub fn line_line(a: Line, b: Line) -> Option<Vec2> {
    let sin = a.dir.perp_dot(b.dir);
    let meet = a.at((b.point - a.point).perp_dot(b.dir) / sin);
    (sin.abs() > PARALLEL_SIN && !meet.is_nan()).then_some(meet)
}

/// `None` also when the segment lies along the line, where no single point is the answer.
pub fn line_segment(line: Line, segment: Segment) -> Option<Vec2> {
    let start = line.signed_distance(segment.start);
    let end = line.signed_distance(segment.end);
    if (start - end).is_nan() {
        return None;
    }
    if start.abs() <= TOUCH_MM && end.abs() <= TOUCH_MM {
        return (segment.length() <= TOUCH_MM).then_some(segment.start);
    }
    if (start < 0.0) != (end < 0.0) {
        return Some(segment.start.lerp(segment.end, start / (start - end)));
    }
    if start.abs() <= TOUCH_MM {
        Some(segment.start)
    } else if end.abs() <= TOUCH_MM {
        Some(segment.end)
    } else {
        None
    }
}

/// `None` also when the segments are parallel, even if they overlap.
pub fn segment_segment(a: Segment, b: Segment) -> Option<Vec2> {
    let (line_a, line_b) = (a.line()?, b.line()?);
    if line_a.dir.perp_dot(line_b.dir).abs() <= PARALLEL_SIN {
        return None;
    }
    // The first finds an end of `a` that only touches `b`, the second an end of `b`.
    let on_a = line_segment(line_b, a).filter(|p| b.distance(*p) <= TOUCH_MM);
    on_a.or_else(|| line_segment(line_a, b).filter(|p| a.distance(*p) <= TOUCH_MM))
}

/// Two points, one for a tangent, or none.
pub fn line_circle(line: Line, circle: Circle) -> FixedVec<Vec2, 2> {
    crossings(line, circle).iter().map(|t| line.at(*t)).collect()
}

/// The points of [`line_circle`] that are on the segment. None for a segment of no length.
pub fn segment_circle(segment: Segment, circle: Circle) -> FixedVec<Vec2, 2> {
    let Some(line) = segment.line() else {
        return FixedVec::new();
    };
    let length = segment.length();
    let on_segment = -TOUCH_MM..=length + TOUCH_MM;
    crossings(line, circle)
        .iter()
        .filter(|t| on_segment.contains(*t))
        .map(|t| line.at(t.clamp(0.0, length)))
        .collect()
}

/// Two points, one where the line only touches a corner, or none. A line along a side gives
/// the ends of that side.
pub fn line_rect(line: Line, rect: Rect) -> FixedVec<Vec2, 2> {
    let mut points = FixedVec::new();
    let clip = |rect: Rect| rect.clip(line.point, line.dir, f32::NEG_INFINITY, f32::INFINITY);
    // The second try catches a corner or a side that rounding alone puts out of reach.
    let Some((enter, exit)) = clip(rect).or_else(|| clip(rect.expanded(TOUCH_MM))) else {
        return points;
    };
    let (first, last) = (rect.nearest_inside(line.at(enter)), rect.nearest_inside(line.at(exit)));
    if first.is_nan() {
        return points; // The line has no direction.
    }
    let _ = points.push(first);
    // Not `exit - enter`, which the second try measures on the larger rectangle.
    if first.distance(last) > TOUCH_MM {
        let _ = points.push(last);
    }
    points
}

/// Where along the line it crosses the circle, in rising order.
fn crossings(line: Line, circle: Circle) -> FixedVec<f32, 2> {
    let mut found = FixedVec::new();
    let offset = line.distance(circle.center);
    let meets = circle.radius >= 0.0 && offset <= circle.radius + TOUCH_MM;
    if !meets {
        return found;
    }
    let middle = line.project(circle.center);
    let half_chord = ((circle.radius - offset) * (circle.radius + offset)).max(0.0).sqrt();
    if 2.0 * half_chord <= TOUCH_MM {
        let _ = found.push(middle);
    } else {
        let _ = found.push(middle - half_chord);
        let _ = found.push(middle + half_chord);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::super::testing::{assert_near, point};
    use super::*;
    use crate::angle::Angle;
    use crate::rng::Rng;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }
    fn line(ax: f32, ay: f32, bx: f32, by: f32) -> Line {
        Line::through(v(ax, ay), v(bx, by)).unwrap()
    }
    fn segment(ax: f32, ay: f32, bx: f32, by: f32) -> Segment {
        Segment::new(v(ax, ay), v(bx, by))
    }

    #[test]
    fn lines() {
        let hit = line_line(line(0.0, 1.0, 1.0, 3.0), line(0.0, 4.0, 1.0, 3.0)).unwrap();
        assert_near(hit, v(1.0, 3.0), 1e-5);
        let hit = line_line(line(3.0, 0.0, 3.0, 5.0), line(0.0, 2.0, 9.0, 2.0)).unwrap();
        assert_near(hit, v(3.0, 2.0), 1e-5);
        assert_eq!(line_line(line(3.0, 0.0, 3.0, 5.0), line(5.0, 5.0, 5.0, 0.0)), None);
        assert_eq!(line_line(line(0.0, 0.0, 1.0, 1.0), line(2.0, 2.0, 7.0, 7.0)), None, "coincident");
    }

    #[test]
    fn random_lines_meet_on_both() {
        let seed = 11;
        let mut rng = Rng::new(seed);
        let mut met = 0;
        for _ in 0..5000 {
            let a = Line::through(point(&mut rng, 6000.0), point(&mut rng, 6000.0)).unwrap();
            let b = Line::through(point(&mut rng, 6000.0), point(&mut rng, 6000.0)).unwrap();
            let sin = a.dir.perp_dot(b.dir).abs();
            if let Some(p) = line_line(a, b) {
                met += 1;
                // Rounding grows with the distance to the point, and that with 1 / sin.
                let tolerance = 0.01 / sin.min(1.0);
                assert!(a.distance(p) < tolerance && b.distance(p) < tolerance, "seed {seed}: {a:?} {b:?}");
            }
        }
        assert!(met > 4990, "{met}");
    }

    #[test]
    fn line_against_segment() {
        let x2 = line(2.0, 0.0, 2.0, 5.0);
        assert_eq!(line_segment(x2, segment(0.0, 3.0, 4.0, 3.0)), Some(v(2.0, 3.0)));
        assert_eq!(line_segment(x2, segment(3.0, 3.0, 4.0, 3.0)), None);
        assert_eq!(line_segment(x2, segment(2.0, 3.0, 4.0, 3.0)), Some(v(2.0, 3.0)), "starts on it");
        assert_eq!(line_segment(x2, segment(0.0, 3.0, 2.0, 3.0)), Some(v(2.0, 3.0)), "ends on it");
        assert_eq!(line_segment(x2, segment(2.0, 3.0, 2.0, 9.0)), None, "lies along it");
        assert_eq!(line_segment(x2, segment(3.0, 0.0, 3.0, 9.0)), None, "parallel");
        assert_eq!(line_segment(x2, segment(2.0, 3.0, 2.0, 3.0)), Some(v(2.0, 3.0)), "a point on it");
        assert_eq!(line_segment(x2, segment(3.0, 3.0, 3.0, 3.0)), None, "a point off it");

        let seed = 12;
        let mut rng = Rng::new(seed);
        for _ in 0..5000 {
            let l = Line::through(point(&mut rng, 6000.0), point(&mut rng, 6000.0)).unwrap();
            let s = Segment::new(point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let crosses = l.signed_distance(s.start) * l.signed_distance(s.end) < 0.0;
            match line_segment(l, s) {
                Some(p) => assert!(l.distance(p) < 0.02 && s.distance(p) < 0.02, "seed {seed}: {l:?} {s:?}"),
                None => assert!(!crosses, "seed {seed}: {l:?} {s:?}"),
            }
        }
    }

    #[test]
    fn segments() {
        let a = segment(0.0, 0.0, 10.0, 10.0);
        assert_near(segment_segment(a, segment(0.0, 10.0, 10.0, 0.0)).unwrap(), v(5.0, 5.0), 1e-5);
        assert_eq!(segment_segment(a, segment(0.0, 10.0, 4.0, 6.0)), None, "stops short");
        assert_eq!(segment_segment(a, segment(1.0, 0.0, 11.0, 10.0)), None, "parallel");
        assert_eq!(segment_segment(a, segment(5.0, 5.0, 20.0, 20.0)), None, "overlapping");
        assert_eq!(segment_segment(a, segment(5.0, 5.0, 5.0, 5.0)), None, "a point");
        assert_eq!(segment_segment(a, segment(10.0, 10.0, 20.0, 0.0)), Some(v(10.0, 10.0)), "shared end");

        let seed = 13;
        let mut rng = Rng::new(seed);
        for _ in 0..5000 {
            let a = Segment::new(point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let b = Segment::new(point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let (la, lb) = (a.line().unwrap(), b.line().unwrap());
            let crosses = la.signed_distance(b.start) * la.signed_distance(b.end) < 0.0
                && lb.signed_distance(a.start) * lb.signed_distance(a.end) < 0.0;
            let hit = segment_segment(a, b);
            assert_eq!(hit.is_some(), crosses, "seed {seed}: {a:?} {b:?}");
            if let Some(p) = hit {
                assert!(a.distance(p).max(b.distance(p)) < 0.02, "seed {seed}: {a:?} {b:?}");
            }
            // A segment that starts or ends on another meets it, however rounding falls.
            let on_a = a.start.lerp(a.end, rng.f32());
            for t in [Segment::new(on_a, b.end), Segment::new(b.start, on_a)] {
                let sin = la.dir.perp_dot(t.line().unwrap().dir).abs();
                if sin <= PARALLEL_SIN {
                    continue;
                }
                for hit in [segment_segment(a, t), segment_segment(t, a)] {
                    let hit = hit.unwrap_or_else(|| panic!("seed {seed}: {a:?} {t:?} {sin}"));
                    assert!(hit.distance(on_a) < 0.02 / sin, "seed {seed}: {a:?} {t:?} {hit}");
                }
            }
        }
        let a = segment(0.0, 0.0, 100.0, 0.0);
        assert_eq!(segment_segment(a, segment(50.0, 0.005, 50.0, 9.0)), Some(v(50.0, 0.0)), "short by less");
        assert_eq!(segment_segment(a, segment(50.0, 0.02, 50.0, 9.0)), None, "short by more");
    }

    #[test]
    fn line_against_circle() {
        let c = Circle::new(v(3.0, 2.0), 2.0);
        let hits = line_circle(line(0.0, 2.0, 1.0, 2.0), c);
        assert_eq!(hits.as_slice(), [v(1.0, 2.0), v(5.0, 2.0)]);
        let hits = line_circle(line(1.0, 2.0, 0.0, 2.0), c);
        assert_eq!(hits.as_slice(), [v(5.0, 2.0), v(1.0, 2.0)], "ordered along the direction");
        assert_eq!(line_circle(line(0.0, 4.0, 1.0, 4.0), c).as_slice(), [v(3.0, 4.0)], "tangent");
        assert!(line_circle(line(0.0, 4.1, 1.0, 4.1), c).is_empty());
        let dot = Circle::new(v(3.0, 2.0), 0.0);
        assert_eq!(line_circle(line(0.0, 2.0, 1.0, 2.0), dot).as_slice(), [v(3.0, 2.0)]);
    }

    #[test]
    fn steep_line_hits_a_circle() {
        // A line straight through a robot-sized circle three metres down the field. TyrSharp
        // finds no point at 89.9°, one wrong one at 89.5°, and is 10 mm off at 89°.
        for deg in [0.0_f32, 45.0, 88.0, 89.0, 89.5, 89.9, 89.95, 90.0, 90.1, 91.0] {
            let l = Line::at_angle(v(4000.0, 2500.0), Angle::from_deg(deg));
            let c = Circle::new(l.at(-3000.0), 111.0);
            let hits = line_circle(l, c);
            assert_eq!(hits.len(), 2, "{deg}°");
            assert_near(hits[0], l.at(-3111.0), 0.01);
            assert_near(hits[1], l.at(-2889.0), 0.01);
        }
    }

    #[test]
    fn segment_against_circle() {
        let c = Circle::new(v(0.0, 0.0), 10.0);
        let hits = segment_circle(segment(20.0, 0.0, -20.0, 0.0), c);
        assert_eq!(hits.as_slice(), [v(10.0, 0.0), v(-10.0, 0.0)]);
        assert_eq!(segment_circle(segment(2.0, 0.0, 20.0, 0.0), c).as_slice(), [v(10.0, 0.0)], "from inside");
        assert!(segment_circle(segment(-5.0, 0.0, 5.0, 0.0), c).is_empty(), "all inside");
        assert!(segment_circle(segment(20.0, 0.0, 30.0, 0.0), c).is_empty(), "points away");
        assert_eq!(
            segment_circle(segment(10.0, 0.0, 30.0, 0.0), c).as_slice(),
            [v(10.0, 0.0)],
            "on the edge"
        );
        assert!(segment_circle(segment(10.0, 0.0, 10.0, 0.0), c).is_empty(), "no length");
    }

    #[test]
    fn random_circle_hits_are_on_both() {
        let seed = 14;
        let mut rng = Rng::new(seed);
        for _ in 0..5000 {
            let s = Segment::new(point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let l = s.line().unwrap();
            let c = Circle::new(point(&mut rng, 6000.0), rng.range(1.0, 3000.0));
            let on_line = line_circle(l, c);
            // The distance from the centre once more, from the two points and in f64.
            let (along, to_center) = ((s.end - s.start).as_dvec2(), (c.center - s.start).as_dvec2());
            let offset = along.perp_dot(to_center).abs() / along.length();
            if (offset - c.radius as f64).abs() > 0.02 {
                let expected = if offset < c.radius as f64 { 2 } else { 0 };
                assert_eq!(on_line.len(), expected, "seed {seed}: {l:?} {c:?}");
            }
            for p in &on_line {
                assert!(l.distance(*p) < 0.02 && c.distance(*p).abs() < 0.02, "seed {seed}: {l:?} {c:?} {p}");
            }
            let on_segment = segment_circle(s, c);
            for p in &on_segment {
                assert!(s.distance(*p) < 0.02 && c.distance(*p).abs() < 0.03, "seed {seed}: {s:?} {c:?} {p}");
            }
            if c.contains(s.start) != c.contains(s.end) {
                assert_eq!(on_segment.len(), 1, "seed {seed}: {s:?} {c:?}");
            }
            if let [a, b] = on_segment.as_slice() {
                assert!(a.distance(s.start) <= b.distance(s.start), "seed {seed}: {s:?} {c:?}");
            }
        }
    }

    #[test]
    fn line_against_rect() {
        let r = Rect::from_corners(Vec2::ZERO, v(4.0, 4.0));
        assert_eq!(line_rect(line(0.0, 2.0, 1.0, 2.0), r).as_slice(), [v(0.0, 2.0), v(4.0, 2.0)]);
        assert_eq!(line_rect(line(2.0, 9.0, 2.0, 0.0), r).as_slice(), [v(2.0, 4.0), v(2.0, 0.0)]);
        assert_eq!(line_rect(line(0.0, 0.0, 1.0, 1.0), r).len(), 2, "corner to corner");
        assert_eq!(line_rect(line(-1.0, 4.0, 5.0, 4.0), r).as_slice(), [v(0.0, 4.0), v(4.0, 4.0)], "a side");
        let corner = line_rect(line(-1.0, 1.0, 1.0, -1.0), r);
        assert_eq!(corner.len(), 1);
        assert_near(corner[0], Vec2::ZERO, 1e-5);
        assert!(line_rect(line(0.0, 5.0, 1.0, 5.0), r).is_empty());
        assert!(line_rect(line(-2.0, 1.0, 1.0, -2.0), r).is_empty(), "past the corner");
        // A side that rounding moved by a few thousandths is still that side.
        assert_eq!(line_rect(line(-1.0, 4.004, 5.0, 4.004), r).as_slice(), [v(0.0, 4.0), v(4.0, 4.0)]);
    }

    #[test]
    fn random_rect_hits_are_on_both() {
        let seed = 15;
        let mut rng = Rng::new(seed);
        for _ in 0..5000 {
            let l = Line::through(point(&mut rng, 6000.0), point(&mut rng, 6000.0)).unwrap();
            let r = Rect::from_corners(point(&mut rng, 6000.0), point(&mut rng, 6000.0));
            let hits = line_rect(l, r);
            for p in &hits {
                assert!(l.distance(*p) < 0.03 && r.distance(*p).abs() < 0.01, "seed {seed}: {l:?} {r:?} {p}");
            }
            if let [a, b] = hits.as_slice() {
                assert!(l.project(*a) < l.project(*b), "seed {seed}: {l:?} {r:?}");
            }
            // The line meets the rectangle when it has corners on both sides.
            let corners = [r.min, v(r.max.x, r.min.y), r.max, v(r.min.x, r.max.y)];
            let sides = corners.map(|corner| l.signed_distance(corner));
            if sides.iter().all(|s| *s > 0.05) || sides.iter().all(|s| *s < -0.05) {
                assert!(hits.is_empty(), "seed {seed}: {l:?} {r:?}");
            } else if sides.iter().any(|s| *s > 0.05) && sides.iter().any(|s| *s < -0.05) {
                assert!(!hits.is_empty(), "seed {seed}: {l:?} {r:?}");
            }
        }
    }

    #[test]
    fn a_line_grazing_a_corner_gives_one_point() {
        let r = Rect::from_corners(v(-6000.0, -4500.0), v(6000.0, 4500.0));
        let down = |past: f32| Line::along(v(6000.0 + past, 4500.0), v(1.0, -1.0)).unwrap();
        for past in [0.0, 0.005] {
            let hits = line_rect(down(past), r);
            assert_eq!(hits.len(), 1, "{past}: {hits:?}");
            assert_near(hits[0], r.max, 0.01);
        }
        assert_eq!(line_rect(down(-1.0), r).len(), 2);
    }

    #[test]
    fn nan_and_negative_radius_hit_nothing() {
        const NAN: f32 = f32::NAN;
        let good = line(0.0, 1.0, 9.0, 1.0);
        let across = segment(3.0, -9.0, 3.0, 9.0);
        let circle = Circle::new(v(5.0, 0.0), 2.0);
        let rect = Rect::from_corners(Vec2::ZERO, v(4.0, 4.0));
        let is_hit = [
            line_line(good, across.line().unwrap()).is_some(),
            line_segment(good, across).is_some(),
            segment_segment(segment(0.0, 1.0, 9.0, 1.0), across).is_some(),
            !line_circle(good, circle).is_empty(),
            !segment_circle(segment(0.0, 1.0, 9.0, 1.0), circle).is_empty(),
            !line_rect(good, rect).is_empty(),
        ];
        assert_eq!(is_hit, [true; 6], "all of them hit before NaN comes in");

        for bad in [v(NAN, 1.0), v(1.0, NAN), Vec2::NAN] {
            for l in [Line { point: bad, ..good }, Line { dir: bad, ..good }] {
                for (a, b) in [(l, across.line().unwrap()), (across.line().unwrap(), l)] {
                    assert_eq!(line_line(a, b), None, "{a:?} {b:?}");
                }
                assert_eq!(line_segment(l, across), None, "{l:?}");
                assert!(line_circle(l, circle).is_empty(), "{l:?}");
                assert!(line_rect(l, rect).is_empty(), "{l:?}");
            }
            // The other end is on the line, on the segment, on the circle.
            for s in [Segment::new(bad, v(3.0, 1.0)), Segment::new(v(3.0, 1.0), bad)] {
                assert_eq!(line_segment(good, s), None, "{s:?}");
                assert_eq!(segment_segment(s, across), None, "{s:?}");
                assert_eq!(segment_segment(across, s), None, "{s:?}");
                assert!(segment_circle(s, circle).is_empty(), "{s:?}");
            }
            assert!(line_circle(good, Circle::new(bad, 2.0)).is_empty(), "{bad}");
            for r in [Rect { min: bad, ..rect }, Rect { max: bad, ..rect }, Rect::from_corners(bad, rect.max)]
            {
                assert!(line_rect(good, r).is_empty(), "{r:?}");
            }
        }
        for radius in [NAN, -2.0, -0.005] {
            let c = Circle::new(v(5.0, 1.0), radius);
            assert!(line_circle(good, c).is_empty(), "{radius}");
            assert!(segment_circle(segment(0.0, 1.0, 9.0, 1.0), c).is_empty(), "{radius}");
        }
        let no_direction = Line { point: v(1.0, 1.0), dir: Vec2::ZERO };
        assert!(line_rect(no_direction, rect).is_empty());
    }
}
