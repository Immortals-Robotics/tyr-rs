# base: geometry

All C# lines are at commit 568d84c. "Measured" means the C# formulas were rerun in `f32`
outside the test suite and compared with the exact answer.

### Line representation
- Kind: bug
- TyrSharp: `Common/Math/Shapes/Line.cs:12`, `:81`, `Common/Math/Geometry.cs:35`
- What C# does: stores `ay + bx + c = 0` with `a` forced to 0 or 1, and takes anything
  within 0.001 of vertical as vertical (likewise near-horizontal lines when they go through
  `TangentLine`). The slope and intercept of a steep line are huge and lose their low bits.
  Measured, for a point 3 m along the line: `ClosestPoint` is off by 2.5 mm at 0.05° and at
  89.95°, and by 0.2 mm to 0.7 mm at several angles between. Two coincident points give a
  vertical line.
- What Rust does: stores a point and a unit direction, exact to rounding at every angle.
  `Line::through` returns `None` for coincident points.
- Test: `base::geom::shapes::tests::line_has_no_special_directions`, `line_basics`
- Parity: closest points and line intersections differ by up to a few millimetres

### Steep line against a circle
- Kind: bug
- TyrSharp: `Common/Math/Geometry.cs:91` (through `Common/Math/Utils.cs:18`)
- What C# does: solves a quadratic in x whose terms grow with the fourth power of the slope,
  in `f32`. Measured, for a line through the middle of a 111 mm circle near (4000, -500): the points are 2 mm
  off at 88°, 10 mm off at 89°, collapse into one at the centre at 89.5°, and vanish at
  89.9°. `RobotCollisionShape.FirstCircleIntersection` (`Vision/Data/RobotCollisionShape.cs:142`)
  is the caller, so the collision of a ball moving almost along y is missed or misplaced.
- What Rust does: projects the centre onto the line and steps half a chord each way.
- Test: `base::geom::intersect::tests::steep_line_hits_a_circle`
- Parity: mask ball-robot collisions when the relative ball velocity is within 2° of ±y

### Way out of a rectangle's margin beyond a corner
- Kind: bug
- TyrSharp: `Common/Math/Shapes/Rectangle.cs:51`
- What C# does: picks the side by the distance to the sides of the rectangle without its
  margin, unsigned. In the margin beyond a corner that can pick the wrong side: (5, 1080)
  against a 1000 mm square with a 100 mm margin goes 105 mm left instead of 20 mm up. Used
  for penalty area margins in `Soccer/Knowledge/BallReceiving.cs:129`, `:134`, `:274`, `:277`.
- What Rust does: `expanded(margin).nearest_outside(p)` measures to the grown sides.
- Test: `base::geom::shapes::tests::rect_nearest_outside`
- Parity: receive destinations within the margin of a penalty area corner

### Points that are already outside
- Kind: bug
- TyrSharp: `Common/Math/Shapes/Rectangle.cs:51`, `Common/Math/Shapes/Circle.cs:18`
- What C# does: `NearestOutside` moves a point that is already outside, to the edge of a
  circle or to the line through a side of a rectangle. Every current caller tests `Inside`
  first, and `Robot.NearestOutside` returns such a point unchanged.
- What Rust does: returns the point unchanged, for every shape.
- Test: `base::geom::shapes::tests::circle_nearest_outside`, `rect_nearest_outside`
- Parity: none

### Rectangle distance beyond a corner
- Kind: bug
- TyrSharp: `Common/Math/Shapes/Rectangle.cs:35`
- What C# does: returns the larger of the two axis distances, 40 for a point 30 and 40 away
  from a corner. The callers in play only use the sign or compare with a margin.
- What Rust does: returns the distance to the corner, 50. Containment with a margin keeps the
  C# meaning (square corners) through `expanded(margin).contains(p)`.
- Test: `base::geom::shapes::tests::rect_distance_beyond_a_corner_is_to_the_corner`
- Parity: `Map.Distance`, which only its tests and benchmark call

### Nearest inside with a margin over half the size
- Kind: bug
- TyrSharp: `Common/Math/Shapes/Rectangle.cs:44`
- What C# does: calls `Math.Clamp` with the lower bound above the upper one, which throws.
- What Rust does: the axis collapses to its centre.
- Test: `base::geom::shapes::tests::rect_nearest_inside_with_a_margin_wider_than_the_rect`
- Parity: none

### Angle between two directions
- Kind: bug
- TyrSharp: `Common/Extensions/Vector2Extensions.cs:13`, used wrongly at
  `Vision/Util/KickValidator.DirectionBacktrack.cs:55`
- What C# does: `AngleWith` is documented as the angle between two vectors but returns the
  direction from one point to the other, which is what all its callers want except the kick
  validator. That one passes two unit directions, so a kick one degree off the robot's facing
  reads as about 90° plus the facing, and the best group is picked by a meaningless number.
- What Rust does: `direction_to` for points, `rotation_to` for directions.
- Test: `base::geom::vec::tests::rotation_between_directions_is_not_the_direction_between_points`
- Parity: the kick position chosen by the direction backtrack

### Robot shape with a margin
- Kind: bug
- TyrSharp: `Common/Math/Shapes/Robot.cs:105`
- What C# does: `WithMargin` scales the shape, so a 21 mm margin moves the round part by
  21 mm and the flat front by 17.5 mm. The one caller that needs a margin
  (`Vision/Data/RobotCollisionShape.cs:49`) adds it to both by hand instead.
- What Rust does: `RobotShape::expanded` moves both by the margin.
- Test: `base::geom::shapes::tests::robot_shape`
- Parity: none

### Tolerances
- Kind: design
- TyrSharp: `Common/Math/Utils.cs:7`
- What C# does: one absolute 0.001 for millimetres, squared millimetres, slopes and
  discriminants. As a squared length it makes every vector shorter than 0.03 zero.
- What Rust does: `TOUCH_MM` (0.01 mm) for positions and a sine of 1e-4 for parallel lines.
  Only an exactly zero vector has no direction.
- Test: `base::geom::vec::tests::lengths`, `base::geom::intersect::tests::line_against_rect`
- Parity: none

### Segment that starts on another
- Kind: bug
- TyrSharp: `Vision/Data/RobotCollisionShape.cs:187`
- What C# does: tests the position along both segments against exactly 0 and 1. Whether a ball that
  touches the front of a robot meets it then depends on rounding: of random segments that start on
  another one, about a third are missed.
- What Rust does: `segment_segment` accepts an end that is within `TOUCH_MM` of the other segment.
- Test: `base::geom::intersect::tests::segments`
- Parity: collisions of a ball that starts within 0.01 mm of a robot's front

### NaN and negative radii
- Kind: design
- TyrSharp: `Common/Math/Shapes/Rectangle.cs`, `Common/Math/Shapes/Circle.cs`, `Common/Math/Geometry.cs`
- What C# does: nothing in particular; what comes out depends on how each comparison is written.
- What Rust does: with NaN there is no hit, `contains` and `hits_segment` are `false`, and distances
  and closest points are NaN. A circle with a negative or NaN radius contains and hits nothing.
- Test: `base::geom::intersect::tests::nan_and_negative_radius_hit_nothing`,
  `base::geom::shapes::tests::nan_is_in_nothing_and_stays_nan`, `a_circle_with_a_negative_radius_is_empty`
- Parity: none for finite input

### Defects in code that was not ported
Nothing calls these in TyrSharp, so they have no Rust counterpart and no test. All are
established by reading.
- `Common/Math/Shapes/Robot.cs:135`: `ClosestBoundaryPoint` considers the arc that the flat
  front cuts off, so `Distance` for a point 200 mm straight ahead of a 90 mm robot with its
  front at 75 mm is 110 instead of 125.
- `Common/Math/Geometry.cs:13`: circles that touch from inside report no intersection
  although they share a point.
- `Common/Math/Shapes/Triangle.cs:37`: `Distance` throws `NotImplementedException`, and
  `Inside` calls it.
