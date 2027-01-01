//! What the field shows of a recorded world frame, read by field name through the schema in
//! the recording, so that one written by another build still shows what it has.

use base::field::FieldGeometry;
use base::msg::BallModel;
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use record::reader::{Body, Reader, StreamId};
use record::schema::Value;
use record::store::Kind;

use crate::index::field;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub field: FieldGeometry,
    pub robots: Vec<Robot>,
    pub ball: Option<Ball>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Robot {
    pub team: TeamColor,
    pub id: RobotId,
    pub position: Vec2,
    pub velocity: Vec2,
    pub angle: Option<Angle>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ball {
    pub position: Vec3,
    /// `None` when the recording does not tell all of it: it is then unknown where the ball lands.
    pub velocity: Option<Vec3>,
    pub model: BallModel,
    /// How long before the frame it was last detected.
    pub unseen: Duration,
}

/// The stream of world frames: messages that have the fields of one, whatever their type is
/// called.
pub fn stream(reader: &Reader) -> Option<StreamId> {
    reader.streams().filter(|id| id.kind == Kind::Message).find(|id| {
        let ty = reader.types().iter().find(|ty| ty.number == id.ty);
        ty.is_some_and(|ty| {
            ["field", "robots", "ball", "referee"].iter().all(|name| field(&ty.schema, name).is_some())
        })
    })
}

/// The world frame in record `number`. `None` when it cannot be read.
pub fn read(reader: &Reader, number: u64) -> Option<World> {
    let Body::Message(message) = reader.get(number).ok()?.body else { return None };
    Some(from_value(&message.decode().ok()?))
}

/// Takes what is there. A missing or impossible number of the geometry is replaced by that of
/// division A, and a robot or a ball without a position is left out.
pub fn from_value(frame: &Value<'_>) -> World {
    let mut world = World::default();
    if let Some(geometry) = frame.field("field") {
        world.field = geometry_from(geometry);
    }
    if let Some(Value::List(teams)) = frame.field("robots") {
        for (team, robots) in TeamColor::BOTH.into_iter().zip(teams) {
            let Value::Robots(robots) = robots else { continue };
            world.robots.extend(robots.iter().filter_map(|(id, state)| robot_from(team, *id, state)));
        }
    }
    let time = frame.field("time").and_then(nanos);
    world.ball = frame.field("ball").and_then(present).and_then(|ball| {
        let position = ball.field("position").and_then(vec3)?;
        let seen = ball.field("last_seen").and_then(nanos);
        Some(Ball {
            position,
            velocity: ball.field("velocity").filter(|velocity| velocity.field("z").is_some()).and_then(vec3),
            model: frame.field("ball_model").map(model_from).unwrap_or_default(),
            unseen: time.zip(seen).map_or(Duration::ZERO, |(time, seen)| age(seen, time)),
        })
    });
    world
}

/// How long `then` was before `now`. Times in a file can be anything, so this cannot overflow.
pub fn age(then: Timestamp, now: Timestamp) -> Duration {
    Duration::from_nanos(now.as_nanos().saturating_sub(then.as_nanos()))
}

fn geometry_from(value: &Value<'_>) -> FieldGeometry {
    let mut geometry = FieldGeometry::DIVISION_A;
    for (name, number) in [
        ("length", &mut geometry.length),
        ("width", &mut geometry.width),
        ("goal_width", &mut geometry.goal_width),
        ("goal_depth", &mut geometry.goal_depth),
        ("penalty_area_depth", &mut geometry.penalty_area_depth),
        ("penalty_area_width", &mut geometry.penalty_area_width),
        ("boundary_width", &mut geometry.boundary_width),
        ("boundary_width_goal_line", &mut geometry.boundary_width_goal_line),
        ("center_circle_radius", &mut geometry.center_circle_radius),
        ("line_thickness", &mut geometry.line_thickness),
        ("robot_radius", &mut geometry.robot_radius),
    ] {
        if let Some(recorded) = value.field(name).and_then(length) {
            *number = recorded;
        }
    }
    geometry
}

/// What drawing the ball and its next landing takes. The other numbers are the defaults.
fn model_from(value: &Value<'_>) -> BallModel {
    let mut model = BallModel::default();
    for (name, number) in [("radius", &mut model.radius), ("min_hop_height", &mut model.min_hop_height)] {
        if let Some(recorded) = value.field(name).and_then(length) {
            *number = recorded;
        }
    }
    model
}

fn robot_from(team: TeamColor, id: usize, state: &Value<'_>) -> Option<Robot> {
    Some(Robot {
        team,
        id: RobotId::new(id as u32)?,
        position: state.field("position").and_then(vec2)?,
        velocity: state.field("velocity").and_then(vec2).unwrap_or(Vec2::ZERO),
        angle: state.field("angle").and_then(number).map(Angle::from_rad),
    })
}

/// The value itself, or what an option holds.
pub fn present<'a, 'b>(value: &'b Value<'a>) -> Option<&'b Value<'a>> {
    match value {
        Value::Option(inner) => inner.as_deref(),
        _ => Some(value),
    }
}

/// A finite number, also one in a wrapper such as `Angle { rad }`.
pub fn number(value: &Value<'_>) -> Option<f32> {
    let number = match value {
        Value::F32(number) => *number,
        Value::F64(number) => *number as f32,
        Value::Uint(number) => *number as f32,
        Value::Int(number) => *number as f32,
        Value::Struct(fields) => match fields.as_slice() {
            [(_, inner)] => return self::number(inner),
            _ => return None,
        },
        _ => return None,
    };
    number.is_finite().then_some(number)
}

/// A length that a field can have, in mm. Zero is one: there are fields without a boundary.
fn length(value: &Value<'_>) -> Option<f32> {
    number(value).filter(|length| (0.0..=100_000.0).contains(length))
}

/// A point whose two coordinates are finite.
pub fn vec2(value: &Value<'_>) -> Option<Vec2> {
    Some(Vec2::new(number(value.field("x")?)?, number(value.field("y")?)?))
}

fn vec3(value: &Value<'_>) -> Option<Vec3> {
    Some(vec2(value)?.extend(value.field("z").and_then(number).unwrap_or(0.0)))
}

/// A moment, also in its wrapper.
pub fn nanos(value: &Value<'_>) -> Option<Timestamp> {
    match value {
        Value::Int(ns) => Some(Timestamp::from_nanos(*ns)),
        Value::Struct(fields) => match fields.as_slice() {
            [(_, inner)] => nanos(inner),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Recording, at};
    use base::msg::WorldFrame;

    #[test]
    fn a_demo_frame_reads_the_same_by_name_as_by_type() {
        let recording = Recording::demo("world", 1.0);
        let reader = &recording.reader;
        let stream = stream(reader).unwrap();
        let record = reader.at(stream, at(0.5)).unwrap();

        let world = read(reader, record).unwrap();
        let Body::Message(message) = reader.get(record).unwrap().body else { panic!() };
        let typed: WorldFrame = message.read().unwrap();
        assert_eq!(world.field, FieldGeometry::DIVISION_B);
        assert_eq!(world.robots.len(), 12);
        for robot in &world.robots {
            let state = typed.team(robot.team).get(robot.id).unwrap();
            assert_eq!((robot.position, robot.velocity), (state.position, state.velocity));
            assert_eq!(robot.angle, Some(state.angle));
        }
        let ball = world.ball.unwrap();
        let state = typed.ball.unwrap();
        assert_eq!((ball.position, ball.velocity), (state.position, Some(state.velocity)));
        assert_eq!(ball.model, typed.ball_model);
        assert_eq!(ball.unseen, Duration::ZERO);

        // A record that is no world frame, and one that is not there yet.
        assert_eq!(read(reader, 0), None);
        assert_eq!(read(reader, u64::MAX), None);
    }

    fn point(x: f32, y: f32) -> Value<'static> {
        Value::Struct(vec![("x", Value::F32(x)), ("y", Value::F32(y))])
    }

    #[test]
    fn what_a_frame_lacks_falls_back_field_by_field() {
        let frame = Value::Struct(vec![
            (
                "field",
                Value::Struct(vec![
                    ("length", Value::F64(9000.0)),
                    ("breadth", Value::F32(6000.0)),
                    ("goal_width", Value::F32(f32::NAN)),
                    ("goal_depth", Value::F32(-5.0)),
                    ("line_thickness", Value::Str("thick")),
                ]),
            ),
            (
                "robots",
                Value::List(vec![
                    Value::Robots(vec![
                        (3, Value::Struct(vec![("position", point(1.0, 2.0))])),
                        (4, Value::Struct(vec![("place", point(1.0, 2.0))])),
                        (5, Value::Struct(vec![("position", point(f32::INFINITY, 2.0))])),
                        (900, Value::Struct(vec![("position", point(1.0, 2.0))])),
                    ]),
                    Value::Bool(true),
                    Value::Robots(vec![(1, Value::Struct(vec![("position", point(0.0, 0.0))]))]),
                ]),
            ),
            ("ball", Value::Struct(vec![("position", point(7.0, 8.0)), ("velocity", point(1.0, 2.0))])),
            (
                "ball_model",
                Value::Struct(vec![("radius", Value::F32(30.0)), ("min_hop_height", Value::F32(50.0))]),
            ),
        ]);
        let world = from_value(&frame);
        assert_eq!(world.field, FieldGeometry { length: 9000.0, ..FieldGeometry::DIVISION_A });
        let expected = Robot {
            team: TeamColor::Yellow,
            id: RobotId::from_index(3),
            position: Vec2::new(1.0, 2.0),
            velocity: Vec2::ZERO,
            angle: None,
        };
        assert_eq!(world.robots, [expected]);
        let ball = world.ball.unwrap();
        assert_eq!((ball.position, ball.velocity), (Vec3::new(7.0, 8.0, 0.0), None));
        assert_eq!(ball.model, BallModel { radius: 30.0, min_hop_height: 50.0, ..Default::default() });
    }

    #[test]
    fn a_value_of_another_shape_is_an_empty_field() {
        let odd = [
            Value::Bool(true),
            Value::List(Vec::new()),
            Value::Struct(vec![("ball", Value::Option(None)), ("robots", Value::Uint(3))]),
            Value::Struct(vec![("field", Value::Option(None)), ("ball", Value::F32(0.0))]),
        ];
        for value in odd {
            assert_eq!(from_value(&value), World::default());
        }
    }
}
