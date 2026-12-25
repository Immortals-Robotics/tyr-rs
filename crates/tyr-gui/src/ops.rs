//! What the shell recorded about people and robots, at a moment: who commands each robot of a
//! team, why one halts, what a person ordered, what goes to the robots and what they report.
//!
//! It comes from three messages of the module `Shell`, `Operator`, `Arbitrated` and
//! `Feedback`, read by field name through the schema in the recording. So a session of
//! another build shows what it has: what is missing is `None`, and a name that is not known
//! here is kept as it was recorded.

use std::borrow::Cow;

use base::{Angle, Duration, MAX_ROBOTS, RobotId, TeamColor, Timestamp, Vec2};
use record::reader::{Body, Reader, StreamId};
use record::schema::Value;
use record::store::Kind;

use crate::panes::Session;
use crate::panes::field::world::{age, nanos, number, present, vec2};

/// One team at the cursor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TeamOps {
    /// The team's AI is switched on.
    pub run: Option<bool>,
    /// The emergency stop, while it is set.
    pub stop: Option<Stop>,
    /// When the last commands of this team were recorded, which is how old the owners, halts
    /// and commands below are.
    pub commanded: Option<Timestamp>,
    /// When what people told the stack was last recorded for this team, which is how old
    /// the orders below are. Long ago, for a team that nobody plays any more.
    pub ordered: Option<Timestamp>,
    /// By robot id.
    pub robots: [RobotOps; MAX_ROBOTS],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    /// The recorded name, such as `Operator`.
    pub reason: String,
    pub time: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RobotOps {
    /// `None` when it is not recorded.
    pub owner: Option<Owner>,
    /// Why the robot halts although its owner did not ask for that, as the recorded name.
    /// [`halt_reason`] says it in words.
    pub halted_by: Option<String>,
    /// What a person ordered.
    pub order: Option<Order>,
    /// What goes to the robot.
    pub command: Option<Command>,
    pub feedback: Option<Feedback>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Ai,
    Manual,
    Bench,
}

impl Owner {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ai => "AI",
            Self::Manual => "hand",
            Self::Bench => "bench",
        }
    }
}

/// An order by hand, enough to say and to draw it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Order {
    /// The recorded name, such as `GoTo`.
    pub kind: String,
    /// The point to be at, whatever the kind calls it.
    pub target: Option<Vec2>,
    /// The point to look at.
    pub faces: Option<Vec2>,
    pub facing: Option<Angle>,
    /// The point to kick at.
    pub aim: Option<Vec2>,
    pub open_goal: bool,
    /// In words. `None` without a kick.
    pub kick: Option<String>,
    /// Of a robot on the bench.
    pub command: Option<Command>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    pub halt: bool,
    pub discharge: bool,
    /// mm/s, in the frame that `angle` is measured in.
    pub velocity: Vec2,
    pub angle: Option<Angle>,
    pub target_angle: Option<Angle>,
    /// In words. `None` without a kick.
    pub kick: Option<String>,
    /// Speed in mm/s and force in newtons.
    pub dribbler: Option<(f32, f32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Feedback {
    /// When the robot was last heard.
    pub time: Option<Timestamp>,
    pub ball_contact: Option<bool>,
    /// Volts.
    pub battery: Option<f32>,
    /// Of the electronics, °C.
    pub temperature: Option<f32>,
    pub kicker: Option<Kicker>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kicker {
    /// In words.
    pub state: String,
    pub voltage: Option<f32>,
    /// The board reports a fault, also when it does not name one.
    pub fault: bool,
    /// The named ones, in words.
    pub faults: Vec<String>,
}

/// Why a robot halts, for a person. A cause that is not known here is shown by its name.
pub fn halt_reason(cause: &str) -> &str {
    match cause {
        "Stopped" => "emergency stop",
        "ManualTimeout" => "its person is gone",
        "Referee" => "referee halt or silent",
        "StaleWorld" => "vision has nothing new",
        "StaleCommands" => "the AI has not finished a tick",
        "NoCommand" => "nobody commands it",
        "OwnerChanged" => "it changes hands",
        "InvalidOrder" => "impossible numbers in its order",
        "Off" => "the team's AI is off",
        other => other,
    }
}

/// What a robot does, in words: whether it moves for its owner, and if not, why.
pub fn state_text(robot: &RobotOps) -> String {
    if let Some(cause) = &robot.halted_by {
        return format!("halted: {}", halt_reason(cause));
    }
    match (&robot.command, robot.owner) {
        (Some(command), Some(Owner::Ai)) if command.halt => "told to halt by the AI".into(),
        (Some(command), Some(_)) if command.halt => "told to halt by hand".into(),
        (Some(_), Some(Owner::Ai)) => "plays".into(),
        (Some(_), Some(_)) => "obeys".into(),
        _ => "not recorded".into(),
    }
}

/// An order in words, such as `go to 100, 200`.
pub fn order_text(order: &Order) -> String {
    let point = |point: Vec2| format!("{:.0}, {:.0}", point.x.round() + 0.0, point.y.round() + 0.0);
    let mut text = match order.kind.as_str() {
        "Hold" => "hold still".to_string(),
        "GoTo" => "go to".into(),
        "KickBall" => "kick the ball".into(),
        "OneTouch" => "one touch".into(),
        "TurnAndShoot" => "turn and shoot".into(),
        "WaitForBall" => "wait for the ball at".into(),
        "Intercept" => "intercept".into(),
        "Capture" => "capture".into(),
        "Dribble" => "dribble to".into(),
        "Bench" => "bench:".into(),
        other => other.into(),
    };
    let mut add = |part: String| {
        text.push(' ');
        text.push_str(&part);
    };
    if let Some(target) = order.target {
        add(point(target));
    }
    if let Some(aim) = order.aim {
        add(format!("at {}", point(aim)));
    }
    if order.open_goal {
        add("at the open goal".into());
    }
    if let Some(kick) = &order.kick {
        add(format!("({kick})"));
    }
    if let Some(command) = &order.command {
        add(command_text(command));
    }
    text
}

/// What goes to a robot, in words.
pub fn command_text(command: &Command) -> String {
    if command.halt {
        return if command.discharge { "halt, discharge the kicker" } else { "halt" }.into();
    }
    let mut text = format!("{:.0} mm/s", command.velocity.length());
    if let Some(kick) = &command.kick {
        text.push_str(&format!(", kick {kick}"));
    }
    if let Some((speed, _)) = command.dribbler {
        text.push_str(&format!(", dribbler {speed:.0} mm/s"));
    }
    text
}

/// The three message streams of one team.
const MESSAGES: [&str; 3] = ["Operator", "Arbitrated", "Feedback"];

/// The records of [`MESSAGES`] that are current at a moment.
type Records = [Option<u64>; 3];

fn records(reader: &Reader, team: TeamColor, at: Timestamp) -> Records {
    MESSAGES.map(|name| message_at(reader, Some(team), name, at))
}

/// The record of the message type called `name` that is current at `at`, of a team or of
/// none.
pub fn message_at(reader: &Reader, team: Option<TeamColor>, name: &str, at: Timestamp) -> Option<u64> {
    let is_it = |id: &StreamId| {
        id.kind == Kind::Message
            && id.team == team
            && reader.types().iter().any(|ty| ty.number == id.ty && ty.schema.name == name)
    };
    reader.at(reader.streams().find(is_it)?, at)
}

/// A message record, decoded by the schema in the recording, and its time.
pub fn message(reader: &Reader, record: Option<u64>) -> Option<(Timestamp, Value<'_>)> {
    let entry = reader.get(record?).ok()?;
    let Body::Message(message) = entry.body else { return None };
    Some((entry.time, message.decode().ok()?))
}

/// What is recorded of `team` at the moment `at`.
pub fn read(session: &Session<'_>, team: TeamColor, at: Timestamp) -> TeamOps {
    decode(session.reader, records(session.reader, team, at))
}

/// [`TeamOps`] of both teams at the cursor, decoded again only when another record is current.
#[derive(Default)]
pub struct Cache {
    /// The session's serial number and the records that `teams` was read from.
    seen: Option<(u64, [Records; 2])>,
    teams: [TeamOps; 2],
}

impl Cache {
    /// By [`TeamColor::index`].
    pub fn update(&mut self, session: Option<&Session<'_>>, at: Timestamp) -> &[TeamOps; 2] {
        let Some(session) = session else {
            *self = Self::default();
            return &self.teams;
        };
        let new = TeamColor::BOTH.map(|team| records(session.reader, team, at));
        let before = self.seen.filter(|(serial, _)| *serial == session.serial).map(|(_, records)| records);
        for team in [0, 1] {
            if before.is_none_or(|before| before[team] != new[team]) {
                self.teams[team] = decode(session.reader, new[team]);
            }
        }
        self.seen = Some((session.serial, new));
        &self.teams
    }
}

fn decode(reader: &Reader, [operator, arbitrated, feedback]: Records) -> TeamOps {
    let message = |record: Option<u64>| message(reader, record);
    let mut ops = TeamOps::default();
    if let Some((time, value)) = message(operator) {
        ops.ordered = Some(time);
        add_operator(&mut ops, &value);
    }
    if let Some((time, value)) = message(arbitrated) {
        ops.commanded = Some(time);
        add_arbitrated(&mut ops, &value);
    }
    if let Some((_, value)) = message(feedback) {
        for (robot, report) in robots(&mut ops, value.field("robots")) {
            robot.feedback = Some(feedback_from(report));
        }
    }
    ops
}

fn add_operator(ops: &mut TeamOps, value: &Value<'_>) {
    ops.run = value.field("run").and_then(boolean);
    let stop = value.field("latch").and_then(|latch| latch.field("stop")).and_then(present);
    ops.stop = stop.map(|stop| Stop {
        reason: stop.field("reason").and_then(name).unwrap_or("unknown").into(),
        time: stop.field("time").and_then(nanos),
    });
    let orders = value.field("manual").and_then(|manual| manual.field("orders"));
    for (robot, order) in robots(ops, orders) {
        robot.order = order_from(order);
    }
}

fn add_arbitrated(ops: &mut TeamOps, value: &Value<'_>) {
    let commands = value.field("commands").and_then(|commands| commands.field("robots"));
    for (robot, command) in robots(ops, commands) {
        robot.command = Some(command_from(command));
    }
    if let Some(Value::List(owners)) = value.field("owners") {
        for (robot, owner) in ops.robots.iter_mut().zip(owners) {
            robot.owner = match name(owner) {
                Some("Ai") => Some(Owner::Ai),
                Some("Manual") => Some(Owner::Manual),
                Some("Bench") => Some(Owner::Bench),
                _ => None,
            };
        }
    }
    if let Some(Value::List(overruled)) = value.field("overruled") {
        for (robot, cause) in ops.robots.iter_mut().zip(overruled) {
            robot.halted_by = present(cause).and_then(name).map(String::from);
        }
    }
}

/// The robots that `value` has something about, with it. An id that no robot can have is
/// left out.
fn robots<'a, 'v>(
    ops: &'a mut TeamOps,
    value: Option<&'v Value<'v>>,
) -> impl Iterator<Item = (&'a mut RobotOps, &'v Value<'v>)> {
    let entries: &[(usize, Value<'_>)] = match value {
        Some(Value::Robots(robots)) => robots,
        _ => &[],
    };
    ops.robots.iter_mut().enumerate().filter_map(move |(id, robot)| {
        let (_, value) = entries.iter().find(|(entry, _)| *entry == id)?;
        Some((robot, value))
    })
}

fn order_from(value: &Value<'_>) -> Option<Order> {
    let facing = value.field("facing");
    let aim = value.field("aim");
    Some(Order {
        kind: name(value)?.into(),
        target: value.field("target").or(value.field("position")).and_then(vec2),
        faces: facing.and_then(|facing| facing.field("point")).and_then(vec2),
        facing: facing.and_then(|facing| facing.field("angle")).and_then(angle),
        aim: aim.and_then(|aim| aim.field("point")).and_then(vec2),
        open_goal: aim.and_then(name) == Some("OpenGoal"),
        kick: value.field("kick").and_then(kick_text),
        command: value.field("command").map(command_from),
    })
}

fn command_from(value: &Value<'_>) -> Command {
    let flag = |key| value.field(key).and_then(boolean).unwrap_or(false);
    let dribbler = value.field("dribbler").and_then(present);
    Command {
        halt: flag("halt"),
        discharge: flag("discharge"),
        velocity: value.field("velocity").and_then(vec2).unwrap_or(Vec2::ZERO),
        angle: value.field("angle").and_then(angle),
        target_angle: value.field("target_angle").and_then(angle),
        kick: value.field("kick").and_then(kick_text),
        dribbler: dribbler.map(|dribbler| {
            let part = |key| dribbler.field(key).and_then(number).unwrap_or(0.0);
            (part("speed"), part("force"))
        }),
    }
}

fn kick_text(value: &Value<'_>) -> Option<String> {
    let size = |key| value.field(key).and_then(number);
    Some(match (name(value)?, size("speed"), size("distance")) {
        ("None", ..) => return None,
        ("Flat", Some(speed), _) => format!("flat {speed:.0} mm/s"),
        ("Chip", _, Some(distance)) => format!("chip {distance:.0} mm"),
        (other, ..) => other.into(),
    })
}

fn feedback_from(value: &Value<'_>) -> Feedback {
    let reading = |key| value.field(key).and_then(present).and_then(number);
    let kicker = value.field("kicker").and_then(present).map(|kicker| {
        let faults: Vec<String> = match kicker.field("faults") {
            Some(Value::Struct(faults)) => {
                let set = faults.iter().filter(|(_, fault)| boolean(fault) == Some(true));
                set.map(|(name, _)| fault_text(name).into_owned()).collect()
            }
            _ => vec![],
        };
        Kicker {
            state: kicker.field("state").and_then(name).unwrap_or("unknown").to_lowercase(),
            voltage: kicker.field("voltage").and_then(number),
            fault: kicker.field("fault").and_then(boolean).unwrap_or(false) || !faults.is_empty(),
            faults,
        }
    });
    Feedback {
        time: value.field("time").and_then(nanos),
        ball_contact: value.field("ball_contact").and_then(boolean),
        battery: reading("battery"),
        temperature: reading("temperature"),
        kicker,
    }
}

fn fault_text(name: &str) -> Cow<'_, str> {
    match name {
        "invalid_command" => "it was sent an invalid command".into(),
        "charge_timeout" => "charging takes too long".into(),
        "discharge_stuck" => "it does not discharge".into(),
        "kick_a_no_drop" => "no voltage drop after a kick with solenoid A".into(),
        "kick_b_no_drop" => "no voltage drop after a kick with solenoid B".into(),
        other => other.replace('_', " ").into(),
    }
}

/// How old a robot's last report is at `cursor`. `None` when it never reported.
pub fn report_age(robot: &RobotOps, cursor: Timestamp) -> Option<Duration> {
    robot.feedback.as_ref()?.time.map(|time| age(time, cursor))
}

/// The robots that `team` has an order by hand for, with it.
pub fn held(team: &TeamOps) -> impl Iterator<Item = (RobotId, &Order)> {
    RobotId::all().filter_map(|id| Some((id, team.robots[id.index()].order.as_ref()?)))
}

pub fn boolean(value: &Value<'_>) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        _ => None,
    }
}

fn name<'a>(value: &Value<'a>) -> Option<&'a str> {
    match value {
        Value::Enum { variant, .. } => Some(variant),
        _ => None,
    }
}

fn angle(value: &Value<'_>) -> Option<Angle> {
    number(value).map(Angle::from_rad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;
    use crate::testing::{Recording, START, TempDir, at};
    use base::msg::control::Request;
    use base::msg::{Aim, Facing, Kick, Manual, ManualOrder, RobotCommand};

    const BLUE: TeamColor = TeamColor::Blue;

    fn holding(orders: &[(usize, ManualOrder)]) -> Request {
        let mut manual = Manual { team: BLUE, ..Manual::default() };
        for (robot, order) in orders {
            manual.orders.insert(RobotId::from_index(*robot), *order);
        }
        Request::Manual { manual }
    }

    /// A session in which a person holds blue robots, except from 4 s to 5 s, switches blue
    /// off at 6 s, and stops everything at 7 s. The game runs from 7 s on; before it is in
    /// states that let robots move, but for the first two seconds.
    fn session() -> Recording {
        let dir = TempDir::new("ops");
        let point = Vec2::new(100.0, -200.0);
        let go = ManualOrder::GoTo { target: point, facing: Facing::Point { point: Vec2::ZERO } };
        let kick = ManualOrder::KickBall { aim: Aim::OpenGoal, kick: Kick::Flat { speed: 3000.0 } };
        let command = RobotCommand { halt: false, velocity: Vec2::new(300.0, 400.0), ..RobotCommand::HALT };
        let bench = ManualOrder::Bench { command };
        demo::write_with(dir.path(), START, 8.0, |stack, seconds, now| {
            if !(4.0..5.0).contains(&seconds) {
                stack.handle(&holding(&[(3, go), (1, kick), (0, bench)]), now);
            }
            if seconds >= 6.0 {
                stack.handle(&Request::Team { team: BLUE, run: false }, now);
            }
            if seconds >= 7.0 {
                stack.handle(&Request::Stop, now);
            }
        })
        .unwrap();
        Recording::open(dir)
    }

    #[test]
    fn a_robot_held_by_hand_shows_its_owner_order_and_command() {
        let recording = session();
        let index = recording.index();
        let ops = read(&recording.session(&index), BLUE, at(3.0));
        assert_eq!((ops.run, &ops.stop), (Some(true), &None));
        assert!(ops.commanded.is_some_and(|time| at(3.0) - time < Duration::from_millis(20)));

        let [bench, kick, ai, go, ..] = &ops.robots;
        assert_eq!((go.owner, &go.halted_by), (Some(Owner::Manual), &None));
        let order = go.order.as_ref().unwrap();
        assert_eq!((order.target, order.faces), (Some(Vec2::new(100.0, -200.0)), Some(Vec2::ZERO)));
        assert_eq!(order_text(order), "go to 100, -200");
        assert_eq!(state_text(go), "obeys");

        assert_eq!(
            order_text(kick.order.as_ref().unwrap()),
            "kick the ball at the open goal (flat 3000 mm/s)"
        );
        assert_eq!(bench.owner, Some(Owner::Bench));
        assert_eq!(order_text(bench.order.as_ref().unwrap()), "bench: 500 mm/s");
        assert_eq!(bench.command.as_ref().unwrap().velocity, Vec2::new(300.0, 400.0));

        assert_eq!((ai.owner, &ai.order), (Some(Owner::Ai), &None));
        assert_eq!(state_text(ai), "plays");
        assert_eq!(held(&ops).map(|(id, _)| id.index()).collect::<Vec<_>>(), [0, 1, 3]);
    }

    #[test]
    fn every_halt_cause_of_the_stack_is_said_in_words() {
        use base::msg::shell::HaltCause as Cause;
        // Does not compile when the stack gets a cause that is not in this chain.
        let after = |cause| match cause {
            Cause::Stopped => Some(Cause::ManualTimeout),
            Cause::ManualTimeout => Some(Cause::Referee),
            Cause::Referee => Some(Cause::StaleWorld),
            Cause::StaleWorld => Some(Cause::StaleCommands),
            Cause::StaleCommands => Some(Cause::NoCommand),
            Cause::NoCommand => Some(Cause::OwnerChanged),
            Cause::OwnerChanged => Some(Cause::InvalidOrder),
            Cause::InvalidOrder => Some(Cause::Off),
            Cause::Off => None,
        };
        let causes: Vec<_> = std::iter::successors(Some(Cause::Stopped), |cause| after(*cause)).collect();
        assert_eq!(causes.len(), 9);
        for cause in causes {
            // A variant is recorded by its name.
            let name = format!("{cause:?}");
            let words = halt_reason(&name);
            assert!(words != name && words.contains(' '), "{name} is shown as {words}");
        }
        assert_eq!(halt_reason("SomethingNew"), "SomethingNew");
    }

    #[test]
    fn a_halted_robot_says_why() {
        let recording = session();
        let index = recording.index();
        let session = recording.session(&index);
        let halted = |robot: usize, seconds| {
            let ops = read(&session, BLUE, at(seconds));
            state_text(&ops.robots[robot])
        };
        assert_eq!(halted(3, 1.0), "halted: referee halt or silent");
        assert_eq!(halted(3, 4.9), "halted: its person is gone");
        assert_eq!(halted(2, 6.5), "halted: the team's AI is off");
        assert_eq!(halted(3, 6.5), "obeys");
        assert_eq!(halted(3, 7.9), "halted: emergency stop");
        let ops = read(&session, BLUE, at(7.9));
        assert_eq!(ops.run, Some(false));
        assert_eq!(ops.stop.unwrap().reason, "Operator");
        let other = read(&session, TeamColor::Yellow, at(7.9));
        assert_eq!(other.run, Some(true));
        assert!(other.stop.is_some());
    }

    #[test]
    fn a_robot_reports_its_battery_kicker_and_ball() {
        let recording = Recording::demo("ops-feedback", 1.0);
        let index = recording.index();
        let ops = read(&recording.session(&index), BLUE, at(0.95));
        let report = ops.robots[2].feedback.as_ref().unwrap();
        assert!(report.battery.is_some_and(|volts| (23.0..26.0).contains(&volts)));
        assert!(report.temperature.is_some() && report.ball_contact.is_some());
        let kicker = report.kicker.as_ref().unwrap();
        assert!(kicker.fault);
        assert_eq!(kicker.faults, ["charging takes too long"]);
        assert!(report_age(&ops.robots[2], at(0.95)).unwrap() < Duration::from_millis(120));
        assert_eq!(ops.robots[9].feedback, None);
    }

    #[test]
    fn before_the_first_record_nothing_is_known() {
        let recording = Recording::demo("ops-early", 0.1);
        let index = recording.index();
        let ops = read(&recording.session(&index), BLUE, START - Duration::from_secs(1));
        assert_eq!(ops, TeamOps::default());
        assert_eq!(state_text(&ops.robots[0]), "not recorded");
    }

    #[test]
    fn the_cache_shows_what_a_fresh_read_shows() {
        let recording = session();
        let index = recording.index();
        let session = recording.session(&index);
        let mut cache = Cache::default();
        // Also backwards, and twice at one moment.
        for seconds in [1.0, 3.0, 3.0, 7.9, 4.9] {
            let expected = TeamColor::BOTH.map(|team| read(&session, team, at(seconds)));
            assert_eq!(*cache.update(Some(&session), at(seconds)), expected, "{seconds}");
        }
        assert_eq!(*cache.update(None, START), <[TeamOps; 2]>::default());
    }

    fn unit(variant: &'static str) -> Value<'static> {
        Value::Enum { variant, fields: vec![] }
    }

    #[test]
    fn a_name_from_another_build_is_shown_as_it_is() {
        let value = Value::Struct(vec![
            ("owners", Value::List(vec![unit("Committee"), unit("Ai")])),
            (
                "overruled",
                Value::List(vec![Value::Option(Some(Box::new(unit("Earthquake")))), Value::Option(None)]),
            ),
        ]);
        let mut ops = TeamOps::default();
        add_arbitrated(&mut ops, &value);
        assert_eq!(ops.robots[0].owner, None);
        assert_eq!(state_text(&ops.robots[0]), "halted: Earthquake");
        assert_eq!(ops.robots[1].owner, Some(Owner::Ai));

        let order = Value::Enum { variant: "Dance", fields: vec![("kick", unit("Spin"))] };
        assert_eq!(order_text(&order_from(&order).unwrap()), "Dance (Spin)");
        assert_eq!(fault_text("coil_missing"), "coil missing");
    }

    #[test]
    fn a_value_of_another_shape_is_taken_for_nothing() {
        let odd = [
            Value::Bool(true),
            Value::List(vec![]),
            Value::Struct(vec![("owners", Value::Uint(3)), ("commands", Value::Option(None))]),
            Value::Struct(vec![("manual", Value::Str("no")), ("latch", unit("Set")), ("run", Value::Int(1))]),
            Value::Struct(vec![("owners", Value::List(vec![Value::Bool(true); 40]))]),
        ];
        for value in odd {
            let mut ops = TeamOps::default();
            add_operator(&mut ops, &value);
            add_arbitrated(&mut ops, &value);
            assert_eq!(ops, TeamOps::default(), "{value:?}");
        }
        assert_eq!(feedback_from(&Value::Bool(true)), Feedback::default());
        assert_eq!(order_from(&Value::Uint(1)), None);
    }
}
