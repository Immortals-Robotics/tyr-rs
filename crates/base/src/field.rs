//! The dimensions of the field and the shapes that follow from them.
//!
//! "Own" shapes are at -x and "opponent" shapes at +x, which is what the soccer AI sees after
//! side normalisation. In world coordinates they are simply the goals at -x and +x.

use glam::Vec2;

/// Which size of field, for the dimensions that vision may leave out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Division {
    #[default]
    A,
    B,
}

/// Everything in mm. Lengths between lines are measured between line centres.
// + Record
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct FieldGeometry {
    /// Between the goal lines, along x.
    pub length: f32,
    /// Between the touch lines, along y.
    pub width: f32,
    /// Between the inner edges of the posts.
    pub goal_width: f32,
    /// From the goal line to the back of the goal.
    pub goal_depth: f32,
    /// How far a penalty area reaches into the field.
    pub penalty_area_depth: f32,
    /// Along the goal line.
    pub penalty_area_width: f32,
    /// From a touch line to the wall behind it.
    pub boundary_width: f32,
    /// From a goal line to the wall behind it.
    pub boundary_width_goal_line: f32,
    pub center_circle_radius: f32,
    pub line_thickness: f32,
    /// The largest robot the rules allow. Used as the radius of every robot.
    pub robot_radius: f32,
}

/// An axis-aligned rectangle with `min <= max` on both axes.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Rect {
    pub min: Vec2,
    pub max: Vec2,
}

impl FieldGeometry {
    pub const DIVISION_A: Self = Self {
        length: 12000.0,
        width: 9000.0,
        goal_width: 1800.0,
        goal_depth: 180.0,
        penalty_area_depth: 1800.0,
        penalty_area_width: 3600.0,
        boundary_width: 700.0,
        boundary_width_goal_line: 700.0,
        center_circle_radius: 500.0,
        line_thickness: 10.0,
        robot_radius: 90.0,
    };

    pub const DIVISION_B: Self = Self {
        length: 9000.0,
        width: 6000.0,
        goal_width: 1000.0,
        penalty_area_depth: 1000.0,
        penalty_area_width: 2000.0,
        ..Self::DIVISION_A
    };

    /// A field from the dimensions that a vision packet always has. The caller overwrites the
    /// optional ones that the packet has too; the others come from `division`, except for the
    /// boundary at the goal lines, which is most likely as wide as this field's other one.
    pub fn from_required(
        length: f32,
        width: f32,
        goal_width: f32,
        goal_depth: f32,
        boundary_width: f32,
        division: Division,
    ) -> Self {
        let defaults = match division {
            Division::A => Self::DIVISION_A,
            Division::B => Self::DIVISION_B,
        };
        Self {
            length,
            width,
            goal_width,
            goal_depth,
            boundary_width,
            boundary_width_goal_line: boundary_width,
            ..defaults
        }
    }

    /// The x of the goal line at +x.
    pub fn half_length(&self) -> f32 {
        self.length / 2.0
    }

    /// The y of the touch line at +y.
    pub fn half_width(&self) -> f32 {
        self.width / 2.0
    }

    /// The middle of our goal line.
    pub fn own_goal(&self) -> Vec2 {
        Vec2::new(-self.half_length(), 0.0)
    }

    /// The middle of the opponent's goal line.
    pub fn opp_goal(&self) -> Vec2 {
        Vec2::new(self.half_length(), 0.0)
    }

    /// The ends of our goal line, lower y first.
    pub fn own_goal_posts(&self) -> [Vec2; 2] {
        self.posts(self.own_goal())
    }

    /// The ends of the opponent's goal line, lower y first.
    pub fn opp_goal_posts(&self) -> [Vec2; 2] {
        self.posts(self.opp_goal())
    }

    fn posts(&self, goal: Vec2) -> [Vec2; 2] {
        let half = Vec2::new(0.0, self.goal_width / 2.0);
        [goal - half, goal + half]
    }

    /// The area between the lines, grown by `margin` on every side.
    pub fn playing_area(&self, margin: f32) -> Rect {
        let max = Vec2::new(self.half_length() + margin, self.half_width() + margin);
        Rect { min: -max, max }
    }

    /// The area between the walls, shrunk by `inset` on every side. With `robot_radius` it is
    /// where the centre of a robot can be.
    pub fn walled_area(&self, inset: f32) -> Rect {
        let max = Vec2::new(
            self.half_length() + self.boundary_width_goal_line - inset,
            self.half_width() + self.boundary_width - inset,
        );
        Rect { min: -max, max }
    }

    /// The opponent's half, up to the walls.
    pub fn opp_half(&self) -> Rect {
        let Rect { min, max } = self.walled_area(0.0);
        Rect { min: Vec2::new(0.0, min.y), max }
    }

    /// Our penalty area, grown by `margin` into the field and to both sides, and reaching
    /// `behind` past the goal line. `margin` may be negative.
    pub fn own_penalty_area(&self, margin: f32, behind: f32) -> Rect {
        let half_width = self.penalty_area_width / 2.0 + margin;
        let goal_line = -self.half_length();
        Rect {
            min: Vec2::new(goal_line - behind, -half_width),
            max: Vec2::new(goal_line + self.penalty_area_depth + margin, half_width),
        }
    }

    /// The opponent's penalty area, with the same margins as [`Self::own_penalty_area`].
    pub fn opp_penalty_area(&self, margin: f32, behind: f32) -> Rect {
        let Rect { min, max } = self.own_penalty_area(margin, behind);
        Rect { min: -max, max: -min }
    }
}

/// Division A, so that geometry-dependent code has a sane field before the first packet.
impl Default for FieldGeometry {
    fn default() -> Self {
        Self::DIVISION_A
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: FieldGeometry = FieldGeometry::DIVISION_A;
    const B: FieldGeometry = FieldGeometry::DIVISION_B;

    fn rect(min: (f32, f32), max: (f32, f32)) -> Rect {
        Rect { min: min.into(), max: max.into() }
    }

    #[test]
    fn missing_fields_come_from_the_division() {
        let from = |full: FieldGeometry, division| {
            FieldGeometry::from_required(
                full.length,
                full.width,
                full.goal_width,
                full.goal_depth,
                full.boundary_width,
                division,
            )
        };
        assert_eq!(from(A, Division::A), A);
        assert_eq!(from(B, Division::B), B);
        assert_eq!((B.penalty_area_depth, B.penalty_area_width), (1000.0, 2000.0));
    }

    #[test]
    fn missing_goal_line_boundary_follows_the_packet() {
        // A lab field with narrow margins. TyrSharp put the walls 700 mm out here.
        let lab = FieldGeometry::from_required(4000.0, 3000.0, 800.0, 180.0, 250.0, Division::B);
        assert_eq!(lab.boundary_width_goal_line, 250.0);
        assert_eq!(lab.walled_area(0.0), rect((-2250.0, -1750.0), (2250.0, 1750.0)));
    }

    #[test]
    fn goals() {
        assert_eq!(A.own_goal(), Vec2::new(-6000.0, 0.0));
        assert_eq!(A.opp_goal(), Vec2::new(6000.0, 0.0));
        assert_eq!(A.own_goal_posts(), [Vec2::new(-6000.0, -900.0), Vec2::new(-6000.0, 900.0)]);
        assert_eq!(B.opp_goal_posts(), [Vec2::new(4500.0, -500.0), Vec2::new(4500.0, 500.0)]);
    }

    #[test]
    fn areas() {
        assert_eq!(A.playing_area(100.0), rect((-6100.0, -4600.0), (6100.0, 4600.0)));
        assert_eq!(A.opp_half(), rect((0.0, -5200.0), (6700.0, 5200.0)));
        assert_eq!(A.own_penalty_area(0.0, 0.0), rect((-6000.0, -1800.0), (-4200.0, 1800.0)));
        assert_eq!(A.opp_penalty_area(0.0, 0.0), rect((4200.0, -1800.0), (6000.0, 1800.0)));
        assert_eq!(A.own_penalty_area(220.0, 300.0), rect((-6300.0, -2020.0), (-3980.0, 2020.0)));
        assert_eq!(A.opp_penalty_area(220.0, 300.0), rect((3980.0, -2020.0), (6300.0, 2020.0)));
        assert_eq!(B.own_penalty_area(-100.0, 0.0), rect((-4500.0, -900.0), (-3600.0, 900.0)));
    }

    #[test]
    fn each_wall_uses_its_own_boundary() {
        // TyrSharp's navigation limited x by the boundary at the touch lines.
        let field = FieldGeometry { boundary_width: 700.0, boundary_width_goal_line: 300.0, ..B };
        assert_eq!(field.walled_area(field.robot_radius), rect((-4710.0, -3610.0), (4710.0, 3610.0)));
    }
}
